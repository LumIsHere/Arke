// SPDX-License-Identifier: AGPL-3.0-only
//! Local modification (2026-12-25): Windows folder icon picker.
//! The picker lives in the existing isolated shell-dialog process. Let Windows
//! update the icon fields rather than rewriting desktop.ini and losing metadata.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    GetFileInformationByHandle,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::UI::Shell::{
    FCS_FORCEWRITE, FCS_READ, FCSM_ICONFILE, PickIconDlg, SHFOLDERCUSTOMSETTINGS,
    SHGetSetFolderCustomSettings,
};
use windows::core::{PCWSTR, PWSTR};

use crate::error::PlatformError;
use crate::types::WindowRef;
use crate::windows::{fileops::Com, icons, shell_notify};

const MAX_PATH: usize = 260;
const MAX_INI_BYTES: u64 = 256 * 1024;

fn invalid(reason: &str) -> PlatformError {
    io::Error::new(io::ErrorKind::InvalidInput, reason).into()
}

/// Cheap check for the menu: only a non-root folder on a DOS drive, within
/// the length supported by SHGetSetFolderCustomSettings. No disk access here.
pub(super) fn candidate(folder: &Path) -> bool {
    plain_path(folder)
        && folder.file_name().is_some()
        && !arke_core::path::over_max_path(&folder.join("desktop.ini"))
}

fn plain_path(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && !arke_core::path::over_max_path(path)
        && path.components().all(|c| match c {
            Component::ParentDir => false,
            Component::Normal(n) => !n.encode_wide().any(|v| v == 0 || v == u16::from(b':')),
            _ => true,
        })
}

/// Check all ancestors without traversing a junction or other reparse point.
/// Recheck after the picker returns: another program may have moved the folder.
fn ordinary_local(path: &Path) -> Result<(), PlatformError> {
    if !plain_path(path) || !icons::is_local_disk(path) {
        return Err(invalid("Only local, ordinary paths are supported"));
    }
    let parents: Vec<_> = path.ancestors().collect();
    for part in parents.into_iter().rev() {
        let meta = fs::symlink_metadata(part)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(invalid("Reparse points and links are not supported"));
        }
    }
    Ok(())
}

fn information(path: &Path) -> Result<BY_HANDLE_FILE_INFORMATION, PlatformError> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file handle is held by file until after the call, and info is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &raw mut info) }?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(invalid("An item is a link or reparse point"));
    }
    Ok(info)
}

fn folder_identity(folder: &Path) -> Result<(u32, u32, u32), PlatformError> {
    if !candidate(folder) {
        return Err(invalid("This folder cannot be customized"));
    }
    ordinary_local(folder)?;
    let info = information(folder)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Err(invalid("The selected item is no longer a folder"));
    }
    let ini = folder.join("desktop.ini");
    match fs::symlink_metadata(&ini) {
        Ok(meta) => {
            if !meta.is_file()
                || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                || meta.len() > MAX_INI_BYTES
            {
                return Err(invalid(
                    "The existing desktop.ini is not an ordinary settings file",
                ));
            }
            let info = information(&ini)?;
            if info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                return Err(invalid("The existing desktop.ini is linked or not a file"));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

/// Expand Windows variables without lossy conversion; only a locally stored
/// icon will subsequently be accepted.
fn from_buffer(buffer: &[u16]) -> Option<PathBuf> {
    let end = buffer.iter().position(|&n| n == 0)?;
    if end == 0 {
        return None;
    }
    let mut out = vec![0u16; MAX_PATH];
    // SAFETY: the input contains a NUL, and out is a writable buffer.
    let count =
        unsafe { ExpandEnvironmentStringsW(PCWSTR(buffer.as_ptr()), Some(&mut out)) } as usize;
    if count == 0 || count > out.len() {
        return None;
    }
    let n = out.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(OsString::from_wide(&out[..n])))
}

fn icon_path(folder: &Path, buffer: &[u16]) -> Option<PathBuf> {
    let path = from_buffer(buffer)?;
    // Older desktop.ini files may refer to a relative icon. Resolve only
    // against the selected folder, not the process working directory.
    let path = if path.is_relative() {
        folder.join(path)
    } else {
        path
    };
    valid_icon(&path).ok()?;
    Some(path)
}

fn valid_icon(path: &Path) -> Result<(), PlatformError> {
    ordinary_local(path)?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !["ico", "icl", "dll", "exe"]
        .iter()
        .any(|s| ext.eq_ignore_ascii_case(s))
        || !fs::metadata(path)?.is_file()
    {
        return Err(invalid(
            "Choose a local ICO or icon resource file (DLL, EXE or ICL)",
        ));
    }
    Ok(())
}

fn settings(buffer: &mut [u16], read: bool, index: i32) -> SHFOLDERCUSTOMSETTINGS {
    SHFOLDERCUSTOMSETTINGS {
        dwSize: size_of::<SHFOLDERCUSTOMSETTINGS>() as u32,
        dwMask: FCSM_ICONFILE,
        pszIconFile: PWSTR(buffer.as_mut_ptr()),
        cchIconFile: if read { buffer.len() as u32 } else { 0 },
        iIconIndex: index,
        ..Default::default()
    }
}

/// Open the native Windows Change Icon dialog and, on OK only, write its
/// selection to the actual folder. No unrelated INI settings are touched.
pub(super) fn choose(folder: &Path, owner: Option<WindowRef>) -> Result<bool, PlatformError> {
    let identity = folder_identity(folder)?;
    let _com = Com::init()?;
    let folder_wide = arke_core::wide(folder.as_os_str());
    let mut buffer = vec![0u16; MAX_PATH];
    let mut config = settings(&mut buffer, true, 0);
    // SAFETY: both paths/buffers live throughout the call; settings uses the icon mask only.
    let existing = unsafe {
        SHGetSetFolderCustomSettings(&raw mut config, PCWSTR(folder_wide.as_ptr()), FCS_READ)
    }
    .ok()
    .and_then(|()| icon_path(folder, &buffer));
    let (start, mut index) = if let Some(path) = existing {
        (path, config.iIconIndex)
    } else {
        let root =
            std::env::var_os("SystemRoot").ok_or_else(|| invalid("Windows folder not found"))?;
        (PathBuf::from(root).join("System32").join("shell32.dll"), 0)
    };
    valid_icon(&start)?;
    let start = arke_core::wide(start.as_os_str());
    if start.len() > buffer.len() {
        return Err(invalid("The icon path is too long"));
    }
    buffer.fill(0);
    buffer[..start.len()].copy_from_slice(&start);
    let owner = owner.map(|h| HWND(h.raw() as *mut core::ffi::c_void));
    // SAFETY: the Windows picker owns no data beyond this synchronous call, and the mutable
    // path buffer is MAX_PATH wide characters. It returns 1 only on an accepted selection.
    if unsafe { PickIconDlg(owner, &mut buffer, Some(&mut index)) } != 1 {
        return Ok(false);
    }
    let picked = from_buffer(&buffer).ok_or_else(|| invalid("The icon path is not valid"))?;
    valid_icon(&picked)?;
    if icons::resource_icon(&picked, index, 32).is_none() {
        return Err(invalid(
            "The selected file does not contain the chosen icon",
        ));
    }

    if folder_identity(folder)? != identity {
        return Err(invalid("The folder changed while the icon picker was open"));
    }
    let mut icon_wide = arke_core::wide(picked.as_os_str());
    let mut config = settings(&mut icon_wide, false, index);
    // SAFETY: all pointers remain valid. FCS_FORCEWRITE with FCSM_ICONFILE changes only the
    // icon fields using Windows' own desktop.ini mechanism; it also sets the necessary flags.
    unsafe {
        SHGetSetFolderCustomSettings(
            &raw mut config,
            PCWSTR(folder_wide.as_ptr()),
            FCS_FORCEWRITE,
        )
    }?;
    shell_notify::tell_updated(&[folder.to_path_buf()]);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_only_offers_ordinary_windows_subfolders() {
        assert!(candidate(Path::new(r"C:\Temp\Example")));
        assert!(!candidate(Path::new(r"E:\")));
        assert!(!candidate(Path::new(r"\\server\share\folder")));
        assert!(!candidate(Path::new(r"\\?\C:\Temp\Example")));
        assert!(!candidate(Path::new(r"relative\Example")));
        assert!(!candidate(Path::new(r"C:\Temp\..\Example")));
        assert!(!candidate(Path::new(r"C:\Temp\Example:stream")));
    }
}
