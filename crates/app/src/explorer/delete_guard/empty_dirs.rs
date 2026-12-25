// SPDX-License-Identifier: AGPL-3.0-only
//! An opt-in shortcut for *only* empty directory trees. The ordinary delete
//! path is never called, even after any failure. A plan records exact
//! filesystem identities before deleting anything.

use std::io;
use std::path::PathBuf;

pub(crate) struct EmptyDirPlan {
    #[cfg(windows)]
    directories: Vec<windows_impl::Directory>,
}

impl EmptyDirPlan {
    /// Called off the UI thread, after the regular count returned exactly zero
    /// files. On unsupported systems/filesystems or any doubt, retain the
    /// ordinary confirmation.
    pub(crate) fn classify(paths: &[PathBuf]) -> Option<Self> {
        #[cfg(windows)]
        { windows_impl::classify(paths).ok().map(|directories| Self { directories }) }
        #[cfg(not(windows))]
        { let _ = paths; None }
    }

    /// Bottom-up, nonrecursive directory removal. False means cancelled. A
    /// changed identity, new file, inaccessible path, or failed kernel removal
    /// stops immediately; callers must not retry it as a regular deletion.
    pub(crate) fn remove(self, progress: &crate::shell::OpProgress) -> io::Result<bool> {
        #[cfg(windows)]
        { windows_impl::remove(self.directories, progress) }
        #[cfg(not(windows))]
        {
            let _ = (self, progress);
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::collections::HashSet;
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::mem::size_of;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::atomic::Ordering;

    use windows::Win32::Foundation::{ERROR_HANDLE_EOF, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileDispositionInfo, FileIdInfo, FindClose, FindFirstStreamW,
        FindStreamInfoStandard, GetFileInformationByHandle, GetFileInformationByHandleEx,
        SetFileInformationByHandle, WIN32_FIND_STREAM_DATA,
    };
    use windows::core::{HRESULT, PCWSTR};

    const MAX_DEPTH: usize = 128;
    const MAX_DIRS: usize = 50_000;
    const MAX_PATH_BYTES: usize = 16 * 1024 * 1024;
    type Identity = (u64, [u8; 16]);

    pub(super) struct Directory {
        path: PathBuf,
        identity: Identity,
    }

    fn changed() -> io::Error { io::Error::from(io::ErrorKind::DirectoryNotEmpty) }

    // All paths must be real absolute drive-letter paths, not roots, a mapped
    // network drive, an archive or a virtual location. Inspect every ancestor
    // without following its final reparse point.
    fn plain_local_path(path: &Path) -> io::Result<()> {
        let mut parts = path.components();
        if !matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || parts.next() != Some(Component::RootDir)
            || !matches!(parts.next(), Some(Component::Normal(n)) if !n.to_string_lossy().contains(':'))
            || !parts.all(|p| matches!(p, Component::Normal(n) if !n.to_string_lossy().contains(':')))
            || arke_core::site::off_disk(path)
            || !arke_platform::windows::icons::is_local_disk(path)
        {
            return Err(changed());
        }
        for ancestor in path.ancestors() {
            // A Windows absolute path's final prefix alone (C:) is not a root.
            if !ancestor.has_root() { break; }
            let meta = fs::symlink_metadata(ancestor)?;
            if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(changed());
            }
        }
        Ok(())
    }

    fn open_directory(path: &Path, deleting: bool) -> io::Result<(File, Identity)> {
        // A handle opened on the final directory itself, never its link target.
        // No FILE_SHARE_DELETE: while this handle is open the directory cannot
        // be renamed or replaced through an ordinary filesystem operation.
        let access = FILE_READ_ATTRIBUTES.0 | if deleting { DELETE.0 } else { 0 };
        let file = OpenOptions::new().access_mode(access)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        let handle = HANDLE(file.as_raw_handle());
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file owns the valid handle; info is writable and in scope.
        unsafe { GetFileInformationByHandle(handle, &mut info) }.map_err(io::Error::other)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        {
            return Err(changed());
        }
        let mut id = FILE_ID_INFO::default();
        // SAFETY: the valid handle and buffer live until the call returns.
        unsafe {
            GetFileInformationByHandleEx(handle, FileIdInfo, (&raw mut id).cast(),
                size_of::<FILE_ID_INFO>() as u32)
        }.map_err(io::Error::other)?;
        if id.FileId.Identifier == [0; 16] { return Err(changed()); }
        Ok((file, (id.VolumeSerialNumber, id.FileId.Identifier)))
    }

    // Directories can carry NTFS named data streams. A stream is payload, not
    // an empty shell. A filesystem unable to answer this query is unknown.
    fn no_streams(path: &Path) -> io::Result<()> {
        let path = arke_core::wide(path.as_os_str());
        let mut stream = WIN32_FIND_STREAM_DATA::default();
        // SAFETY: NUL-terminated path and writable structure for the stream result.
        match unsafe { FindFirstStreamW(PCWSTR(path.as_ptr()), FindStreamInfoStandard,
            (&raw mut stream).cast(), None) }
        {
            Ok(handle) => {
                // A normal directory has no unnamed data stream. Any stream
                // therefore disqualifies the shortcut, even one with zero bytes.
                let _ = unsafe { FindClose(handle) };
                Err(changed())
            }
            Err(error) if error.code() == HRESULT::from_win32(ERROR_HANDLE_EOF.0) => Ok(()),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    #[derive(Default)]
    struct Plan {
        dirs: Vec<Directory>,
        seen: HashSet<Identity>,
        bytes: usize,
    }

    fn collect(path: PathBuf, depth: usize, plan: &mut Plan) -> io::Result<()> {
        if depth >= MAX_DEPTH || plan.seen.len() >= MAX_DIRS { return Err(changed()); }
        let (_file, identity) = open_directory(&path, false)?;
        if !plan.seen.insert(identity) {
            // The selection may include a parent and a child. The whole
            // identity has already been inspected in its own visit.
            return Ok(());
        }
        plan.bytes = plan.bytes.checked_add(path.as_os_str().len()).ok_or_else(changed)?;
        if plan.bytes > MAX_PATH_BYTES { return Err(changed()); }
        no_streams(&path)?;
        // std::fs::read_dir includes hidden and system files. Do not skip any
        // individual entry, or use the UI's filters or display-name conversion.
        for child in fs::read_dir(&path)? {
            let child = child?;
            let kind = child.file_type()?;
            if !kind.is_dir() || kind.is_symlink() { return Err(changed()); }
            // open_directory rejects *all* reparse points including junctions.
            collect(child.path(), depth + 1, plan)?;
        }
        plan.dirs.push(Directory { path, identity });
        Ok(())
    }

    pub(super) fn classify(paths: &[PathBuf]) -> io::Result<Vec<Directory>> {
        if paths.is_empty() { return Err(changed()); }
        let mut plan = Plan::default();
        for path in paths {
            // Validate even an overlapping or duplicate explicit selection.
            plain_local_path(path)?;
            collect(path.clone(), 0, &mut plan)?;
        }
        Ok(plan.dirs)
    }

    pub(super) fn remove(dirs: Vec<Directory>, progress: &crate::shell::OpProgress) -> io::Result<bool> {
        progress.set_work_total(dirs.len() as u64, false);
        for dir in dirs {
            if progress.cancel.load(Ordering::Relaxed) { return Ok(false); }
            plain_local_path(&dir.path)?;
            let (file, identity) = open_directory(&dir.path, true)?;
            if identity != dir.identity { return Err(changed()); }
            no_streams(&dir.path)?;
            // Every planned child has been removed already. Do not enumerate or
            // remove anything newly found here (including a new empty folder).
            if fs::read_dir(&dir.path)?.next().transpose()?.is_some() {
                return Err(changed());
            }
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: mark *this opened directory identity* for ordinary deletion,
            // with no recursive filesystem/shell operation. Windows refuses a
            // nonempty directory, including a file arriving after the read above.
            unsafe {
                SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileDispositionInfo,
                    (&raw const info).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32)
            }.map_err(io::Error::other)?;
            drop(file);
            progress.add_work_done(1);
        }
        Ok(true)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn genuine_empty_shells_are_removed_bottom_up() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("empty");
        let child = root.join("nested");
        fs::create_dir_all(&child).unwrap();
        let plan = EmptyDirPlan::classify(&[root.clone(), child]).unwrap();
        assert!(plan.remove(&crate::shell::OpProgress::default()).unwrap());
        assert!(!root.exists());
    }

    #[test]
    fn files_or_new_contents_are_never_unconfirmed_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("empty");
        let child = root.join("nested");
        fs::create_dir_all(&child).unwrap();
        let file = child.join(".hidden");
        fs::write(&file, b"payload").unwrap();
        assert!(EmptyDirPlan::classify(std::slice::from_ref(&root)).is_none());
        fs::remove_file(&file).unwrap();

        let plan = EmptyDirPlan::classify(std::slice::from_ref(&root)).unwrap();
        fs::write(&file, b"new payload").unwrap();
        assert!(plan.remove(&crate::shell::OpProgress::default()).is_err());
        assert_eq!(fs::read(file).unwrap(), b"new payload");
    }

    #[test]
    fn mixed_selection_cannot_bypass_the_guard() {
        let temp = tempfile::tempdir().unwrap();
        let empty = temp.path().join("empty");
        let file = temp.path().join("file");
        fs::create_dir(&empty).unwrap();
        fs::write(&file, b"").unwrap();
        assert!(EmptyDirPlan::classify(&[empty.clone(), file]).is_none());
        assert!(empty.exists());
    }
}

