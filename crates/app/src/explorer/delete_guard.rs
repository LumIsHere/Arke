// SPDX-License-Identifier: AGPL-3.0-only
//! Local modification, 2026-12-25: guard irreversible deletion in this build.
//! This state never performs an operation. Only a new deliberate confirmation
//! can return Confirmed; a timer or completed file count can only unlock a button.

use arke_core::{Entry, EntryKind, Fs, fs::DirIter};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const FINAL_WAIT: Duration = Duration::from_secs(2);
pub(crate) const BULK_FILES: usize = 100;
// A large count should be exact rather than stopping at 100. Bound only
// extreme scans, and explicitly mark a partial result rather than guessing.
const SCAN_LIMIT: usize = 5_000_000;
const MAX_OPEN_DIRS: usize = 256;
const REPARSE_POINT: u32 = 0x400;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// File count from one snapshot, or a lower bound if some entries could not
/// safely be examined. Links count as one entry, not as their targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeleteCount {
    Exact(usize),
    AtLeast(usize),
}

impl DeleteCount {
    /// An incomplete count is never evidence that the operation is small.
    pub(crate) fn is_large(self) -> bool {
        match self {
            Self::Exact(n) => n >= BULK_FILES,
            Self::AtLeast(_) => true,
        }
    }

    pub(crate) fn count(self) -> usize {
        match self {
            Self::Exact(n) | Self::AtLeast(n) => n,
        }
    }

    /// Compact numeric component; the enclosing prompt supplies localized text.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Exact(n) => n.to_string(),
            Self::AtLeast(0) => "?".to_owned(),
            Self::AtLeast(n) => format!("\u{2265}{n}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Advance {
    Locked,
    Next,
    Confirmed,
}

/// A single dialog. Async classification and UI clicks must identify their
/// original dialog by id; clicks must additionally match the rendered step.
#[derive(Debug)]
pub(crate) struct DeleteGuard {
    id: u64,
    count: Option<DeleteCount>,
    total: Option<u8>,
    step: u8,
    unlock: Instant,
    consumed: bool,
}

impl DeleteGuard {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            count: None,
            total: None,
            step: 1,
            unlock: now,
            consumed: false,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn step(&self) -> u8 {
        self.step
    }

    pub(crate) fn count(&self) -> Option<DeleteCount> {
        self.count
    }

    pub(crate) fn is_counting(&self) -> bool {
        self.count.is_none()
    }

    /// Set exactly once, on receipt of the matching background result. Time
    /// spent scanning is not part of the final confirmation delay.
    pub(crate) fn set_count(&mut self, count: DeleteCount, now: Instant) {
        if self.is_counting() {
            let large = count.is_large();
            self.count = Some(count);
            self.total = Some(if large { 3 } else { 1 });
            self.unlock = if large { now } else { now + FINAL_WAIT };
        }
    }

    pub(crate) fn locked(&self, now: Instant) -> bool {
        self.is_counting() || self.consumed || now < self.unlock
    }

    pub(crate) fn remaining_seconds(&self, now: Instant) -> u64 {
        let remaining = self.unlock.saturating_duration_since(now);
        remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
    }

    pub(crate) fn label(&self, base: &str, now: Instant) -> String {
        let Some(total) = self.total else {
            return format!("{base} (\u{2026})");
        };
        let mut label = if total > 1 {
            format!("{} ({}/{})", base, self.step, total)
        } else {
            base.to_owned()
        };
        let seconds = self.remaining_seconds(now);
        if seconds > 0 {
            use std::fmt::Write as _;
            let _ = write!(label, " ({seconds}s)");
        }
        label
    }

    /// Call only from the explicit mouse confirmation handler, never a timer.
    pub(crate) fn advance(&mut self, now: Instant) -> Advance {
        if self.locked(now) {
            return Advance::Locked;
        }
        if self.total == Some(self.step) {
            self.consumed = true;
            return Advance::Confirmed;
        }
        self.step += 1;
        if self.total == Some(self.step) {
            self.unlock = now + FINAL_WAIT;
        }
        Advance::Next
    }
}

/// Count files, not bytes or top-level selections. On a background thread,
/// stream directory entries and metadata without reading any file contents.
/// Traversing each directory depth-first keeps memory bounded even for a very
/// wide tree. An unreadable subtree gives a lower bound and a bulk confirmation.
pub(crate) fn count_delete(fs: &dyn Fs, paths: &[PathBuf]) -> DeleteCount {
    let selected: HashSet<PathBuf> = paths.iter().cloned().collect();
    let mut roots: Vec<&PathBuf> = selected.iter().collect();
    // Parents first: a selected child already visited while walking its parent
    // must not count again. Only selected paths need to be retained for this.
    roots.sort_unstable_by_key(|p| p.components().count());
    let mut covered = HashSet::new();
    let mut files = 0;
    let mut work = 0;
    let mut complete = true;
    let mut stack: Vec<(PathBuf, DirIter)> = Vec::new();
    for root in roots {
        if !covered.insert(root.clone()) {
            continue;
        }
        work += 1;
        if work > SCAN_LIMIT {
            return DeleteCount::AtLeast(files);
        }
        // stat explicitly does not follow symlinks.
        let Ok(entry) = fs.stat(root) else {
            complete = false;
            continue;
        };
        if let Some(entries) = count_entry(fs, root, &entry, &mut files, &mut complete) {
            stack.push((root.clone(), entries));
        }
        while let Some((path, entries)) = stack.last_mut() {
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            work += 1;
            if work > SCAN_LIMIT {
                return DeleteCount::AtLeast(files);
            }
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            let name = entry.name.as_ref();
            if !single_name(name) {
                complete = false;
                continue;
            }
            let child = path.join(name);
            if selected.contains(&child) && !covered.insert(child.clone()) {
                continue;
            }
            if entry.kind != EntryKind::Dir {
                files += 1;
                continue;
            }
            if stack.len() >= MAX_OPEN_DIRS || entry.attributes & REPARSE_POINT != 0 {
                complete = false;
                continue;
            }
            // Recheck the directory before entering it: a link might have
            // replaced the listed child in the meantime.
            let Ok(current) = fs.stat(&child) else {
                complete = false;
                continue;
            };
            if current.kind != entry.kind {
                complete = false;
            }
            if let Some(entries) = count_entry(fs, &child, &current, &mut files, &mut complete) {
                stack.push((child, entries));
            }
        }
    }
    if complete {
        DeleteCount::Exact(files)
    } else {
        DeleteCount::AtLeast(files)
    }
}

fn count_entry(
    fs: &dyn Fs,
    path: &Path,
    entry: &Entry,
    files: &mut usize,
    complete: &mut bool,
) -> Option<DirIter> {
    if entry.kind != EntryKind::Dir {
        *files += 1;
        return None;
    }
    if entry.attributes & REPARSE_POINT != 0 {
        // E.g. a cloud folder: traversing an unidentified reparse point may
        // recall data or cross to a different tree. Never follow it.
        *complete = false;
        return None;
    }
    match fs.read_dir(path) {
        Ok(entries) => Some(entries),
        Err(_) => {
            *complete = false;
            None
        }
    }
}

fn single_name(name: &str) -> bool {
    // Listings use UTF-8 display names; a lossy or compound name cannot
    // reliably identify its backing filesystem entry.
    !name.contains('\u{fffd}')
        && matches!(Path::new(name).components().next(), Some(Component::Normal(n)) if n == OsStr::new(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::fake::FakeFs;

    #[test]
    fn one_confirmation_waits_from_classification_and_only_runs_once() {
        let opened = Instant::now();
        let counted = opened + Duration::from_secs(30);
        let mut g = DeleteGuard::new(opened);
        assert!(g.is_counting());
        assert_eq!(g.advance(counted), Advance::Locked);
        g.set_count(DeleteCount::Exact(99), counted);
        assert_eq!(g.count(), Some(DeleteCount::Exact(99)));
        assert_eq!(g.label("Delete", counted), "Delete (2s)");
        assert_eq!(
            g.advance(counted + Duration::from_millis(1999)),
            Advance::Locked
        );
        g.set_count(DeleteCount::Exact(100), counted + Duration::from_secs(1));
        assert_eq!(g.count(), Some(DeleteCount::Exact(99)));
        assert_eq!(g.advance(counted + FINAL_WAIT), Advance::Confirmed);
        assert_eq!(g.advance(counted + FINAL_WAIT), Advance::Locked);
    }

    #[test]
    fn bulk_needs_three_distinct_advances_and_final_wait() {
        let now = Instant::now();
        let mut g = DeleteGuard::new(now);
        assert_ne!(g.id(), DeleteGuard::new(now).id());
        g.set_count(DeleteCount::Exact(100), now);
        assert_eq!(g.label("Delete", now), "Delete (1/3)");
        assert_eq!(g.advance(now), Advance::Next);
        assert_eq!(g.step(), 2);
        let second = now + Duration::from_secs(60);
        assert_eq!(g.advance(second), Advance::Next);
        assert_eq!(g.label("Delete", second), "Delete (3/3) (2s)");
        assert_eq!(
            g.advance(second + Duration::from_millis(1999)),
            Advance::Locked
        );
        // Even when unlocked, no operation is committed by the clock.
        assert!(!g.locked(second + FINAL_WAIT));
        assert_eq!(g.advance(second + FINAL_WAIT), Advance::Confirmed);
        assert_eq!(g.advance(second + FINAL_WAIT), Advance::Locked);
    }

    #[test]
    fn nested_empty_files_count_exactly_without_double_counting() {
        let fs = FakeFs::new();
        let root = PathBuf::from("sample");
        let nested = root.join("nested");
        fs.insert_dir(&nested, vec![]);
        for i in 0..99 {
            fs.add_file(&nested, &format!("{i}.txt"), 0);
        }
        let overlapping = [
            nested.join("0.txt"),
            root.clone(),
            nested.clone(),
            root.clone(),
        ];
        assert_eq!(count_delete(&*fs, &overlapping), DeleteCount::Exact(99));
        assert!(!count_delete(&*fs, &overlapping).is_large());
        fs.add_file(&nested, "99.txt", 0);
        assert_eq!(
            count_delete(&*fs, std::slice::from_ref(&root)),
            DeleteCount::Exact(100)
        );
        assert!(count_delete(&*fs, std::slice::from_ref(&root)).is_large());
        fs.add_file(&nested, "100.txt", 0);
        assert_eq!(count_delete(&*fs, &[root]), DeleteCount::Exact(101));
    }

    #[test]
    fn directory_links_are_leaves_and_unknown_folders_use_the_bulk_guard() {
        let fs = FakeFs::new();
        let root = PathBuf::from("sample");
        fs.insert_dir(
            &root,
            vec![Entry::new(
                "shortcut",
                EntryKind::Link { is_dir: true },
                0,
                None,
                REPARSE_POINT,
            )],
        );
        assert_eq!(
            count_delete(&*fs, std::slice::from_ref(&root)),
            DeleteCount::Exact(1)
        );
        assert_eq!(fs.read_dir_calls(), 1);
        let broken = root.join("locked");
        fs.insert_dir(&broken, vec![]);
        fs.fail(&broken, std::io::ErrorKind::PermissionDenied);
        assert_eq!(count_delete(&*fs, &[root]), DeleteCount::AtLeast(1));
        let unknown = count_delete(&*fs, &[PathBuf::from("missing")]);
        assert_eq!(unknown, DeleteCount::AtLeast(0));
        assert!(unknown.is_large());
        assert_eq!(unknown.label(), "?");
        assert_eq!(DeleteCount::AtLeast(1).label(), "\u{2265}1");
        assert_eq!(DeleteCount::Exact(123_456).label(), "123456");
        assert_eq!(DeleteCount::Exact(123_456).count(), 123_456);
    }
}
