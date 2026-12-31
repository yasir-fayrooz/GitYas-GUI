//! Working-tree status, returned as `gityas_core::models::FileState` (no events).
//!
//! Contract (replaces the old `git_files.rs::update_git_status`, which emitted an event and aborted the whole refresh
//! on the first unmapped delta kind):
//! * every libgit2 delta kind maps to a [`DeltaChange`]; no single entry can fail the refresh;
//! * renames are detected HEAD→index and index→workdir (including rewrites);
//! * untracked files are listed individually (untracked directories are recursed), ignored files are excluded;
//!   an untracked folder holding more than [`UNTRACKED_DIR_LIMIT`] files is one `dir/` entry instead, found by a
//!   bounded walk (see `large_untracked_dirs`) and never walked by the status itself;
//! * a conflicted path is listed **once**, in `unstaged`, with `DeltaChange::Conflicted` (that is where the UI
//!   resolves it), never in `staged`;
//! * submodules are included (a moved or dirty submodule shows as `Modified`);
//! * on Windows, a directory junction (or directory symlink) that holds tracked files is walked like a plain
//!   directory, as Git for Windows does; libgit2 alone reports it as an untracked link with everything under it
//!   deleted (see [`follow_linked_dirs`]);
//! * a file that cannot be read (locked by another program) does not hide the others: a tracked one is listed as
//!   modified, an untracked one as untracked (see [`without_unreadable`]);
//! * a file whose line endings differ from the stored ones only as a checkout or `git add` converts them is not
//!   listed: there is nothing to stage or discard (see [`crate::untouched`]);
//! * both lists are sorted by path bytes, then by change kind, so the order is deterministic on every platform
//!   (libgit2 sorts case-insensitively on case-insensitive filesystems).
//!
//! Bare repositories have no working tree: `get_status` returns `InvalidInput` instead of libgit2's raw error.
//!
//! [`get_status`] runs on gitoxide: tracked files are compared with their index entries in parallel, untracked
//! files are found by a directory walk at the same time, and HEAD→index runs on its own thread.
//! [`get_status_paths`] limits the index→worktree part to some paths, for updating a known status after a few
//! files changed (the engine's file watcher). [`get_status_libgit2`] is the previous implementation, kept as the
//! test oracle.

#[cfg(windows)]
use std::path::{Path, PathBuf};

use git2::{Repository, Status, StatusOptions};
use gityas_core::models::{Delta, DeltaChange, FileState};
use gityas_core::{GitYasError, Result};

use crate::git_error;
use crate::gitoxide::{GixRepo, gix_error};
use crate::untouched::Untouched;

/// Repository-relative path from raw git path bytes (`DiffFile::path_bytes`, `StatusEntry::path_bytes`).
/// On Unix the bytes are kept exactly, so non-UTF-8 paths survive a round trip into git2 again. Elsewhere git
/// stores paths as UTF-8; an invalid sequence there is decoded lossily and logged (it cannot round-trip).
pub fn path_from_bytes(bytes: &[u8]) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        match std::str::from_utf8(bytes) {
            Ok(s) => std::path::PathBuf::from(s),
            Err(_) => {
                let lossy = String::from_utf8_lossy(bytes).into_owned();
                tracing::warn!(path = %lossy, "non-UTF-8 path in repository decoded lossily");
                std::path::PathBuf::from(lossy)
            }
        }
    }
}

/// Maps a libgit2 delta kind. `Unmodified` is not a change and returns `None`; it only appears when
/// `INCLUDE_UNMODIFIED` is requested, which this crate never does.
pub fn delta_change(delta: git2::Delta) -> Option<DeltaChange> {
    Some(match delta {
        git2::Delta::Unmodified => return None,
        git2::Delta::Added => DeltaChange::Added,
        git2::Delta::Deleted => DeltaChange::Deleted,
        git2::Delta::Modified => DeltaChange::Modified,
        git2::Delta::Renamed => DeltaChange::Renamed,
        git2::Delta::Copied => DeltaChange::Copied,
        git2::Delta::Ignored => DeltaChange::Ignored,
        git2::Delta::Untracked => DeltaChange::Untracked,
        git2::Delta::Typechange => DeltaChange::Typechange,
        git2::Delta::Unreadable => DeltaChange::Unreadable,
        git2::Delta::Conflicted => DeltaChange::Conflicted,
    })
}

/// Converts a libgit2 diff delta. `path` is the new-side path (old side for deletions); `old_path` is set only
/// for renames and copies. Returns `None` for `Unmodified` (see [`delta_change`]).
pub fn delta_from_git(delta: &git2::DiffDelta<'_>) -> Option<Delta> {
    let change = delta_change(delta.status())?;
    let non_empty = |bytes: &[u8]| (!bytes.is_empty()).then(|| path_from_bytes(bytes));
    let new_path = delta.new_file().path_bytes().and_then(non_empty);
    let old_path = delta.old_file().path_bytes().and_then(non_empty);
    let path = match change {
        DeltaChange::Deleted => old_path.clone().or_else(|| new_path.clone()),
        _ => new_path.clone().or_else(|| old_path.clone()),
    }?;
    let old_path = match change {
        DeltaChange::Renamed | DeltaChange::Copied => old_path.filter(|old| *old != path),
        _ => None,
    };
    Some(Delta { path, old_path, change })
}

/// Fails with a clear message for bare repositories (no working tree, no status, no staging).
pub(crate) fn ensure_workdir(repo: &Repository) -> Result<&std::path::Path> {
    repo.workdir()
        .ok_or_else(|| GitYasError::InvalidInput("this is a bare repository; it has no working tree".into()))
}

fn status_options() -> StatusOptions {
    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .include_unreadable(true)
        .exclude_submodules(false)
        .renames_head_to_index(true)
        .renames_index_to_workdir(true)
        .renames_from_rewrites(true);
    opts
}

/// Working-tree status of `repo` (see the module docs for the exact contract), through gitoxide.
pub fn get_status<R: GixRepo + ?Sized>(repo: &R) -> Result<FileState> {
    let repo = repo.gix()?;
    let workdir = gix_workdir(&repo)?.to_path_buf();
    let index = repo.index_or_empty().map_err(gix_error)?;
    let grouped = large_untracked_dirs(&repo, &index, &workdir)?;
    // Grouped folders are left out of the walk entirely (they hold no index or HEAD entries, so nothing staged or
    // tracked is hidden) and listed as one entry each below.
    let patterns = if grouped.is_empty() {
        Vec::new()
    } else {
        pathspec_without(&repo, &index, &workdir, &grouped)
    };
    let rewrites = gix::diff::Rewrites::default();
    let scan = |index: gix::worktree::IndexPersistedOrInMemory, worktree_rewrites: Option<gix::diff::Rewrites>| -> Result<_> {
        let platform = repo
            .status(gix::progress::Discard)
            .map_err(gix_error)?
            .index(index)
            .untracked_files(gix::status::UntrackedFiles::Files)
            .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
            .index_worktree_rewrites(worktree_rewrites)
            .tree_index_track_renames(gix::status::tree_index::TrackRenames::Given(rewrites));
        let mut unstaged = Vec::new();
        let mut staged_changes = Vec::new();
        let mut untouched = Untouched::new(&repo);
        for item in platform.into_iter(patterns.iter().cloned()).map_err(gix_error)? {
            match item.map_err(gix_error)? {
                gix::status::Item::IndexWorktree(item) => unstaged.extend(worktree_delta(&item, &mut untouched)),
                gix::status::Item::TreeIndex(change) => staged_changes.push(change),
            }
        }
        Ok((unstaged, staged_changes))
    };
    let (unstaged, staged_changes) = match scan(index.clone().into(), Some(rewrites)) {
        Ok(found) => found,
        Err(err) => {
            // Without pairing renames, which reads untracked files: git itself never pairs those either.
            let (readable, locked) = without_unreadable(&index, &workdir, None);
            tracing::debug!(files = locked.len(), "status without files that cannot be read: {err}");
            let (mut unstaged, staged) = scan(readable.into(), None).map_err(|_| err)?;
            unstaged.extend(locked);
            (unstaged, staged)
        }
    };
    let mut state = FileState {
        staged: Vec::new(),
        unstaged,
    };
    // A conflicted path is listed once, in `unstaged`.
    let conflicted: std::collections::HashSet<std::path::PathBuf> = state
        .unstaged
        .iter()
        .filter(|d| d.change == DeltaChange::Conflicted)
        .map(|d| d.path.clone())
        .collect();
    state.unstaged.dedup_by(|a, b| a.change == DeltaChange::Conflicted && a == b);
    state.staged = staged_changes
        .iter()
        .filter_map(staged_delta)
        .filter(|d| !conflicted.contains(&d.path) && d.old_path.as_ref().is_none_or(|old| !conflicted.contains(old)))
        .collect();
    #[cfg(windows)]
    follow_linked_dirs(&workdir, &mut state.unstaged)?;
    #[cfg(not(windows))]
    let _ = workdir;
    state.unstaged.extend(grouped.iter().map(|dir| {
        let mut bytes = dir.to_vec();
        bytes.push(b'/');
        Delta::new(path_from_bytes(&bytes), DeltaChange::Untracked)
    }));
    sort_deltas(&mut state.staged);
    sort_deltas(&mut state.unstaged);
    state.unstaged.dedup();
    Ok(state)
}

pub use gityas_core::models::UNTRACKED_DIR_LIMIT;

/// The untracked folders [`get_status`] lists as one entry (see [`UNTRACKED_DIR_LIMIT`]), repository-relative
/// without a trailing `/`.
///
/// The walk is bounded: each folder is read only until it is known to exceed the limit. Untracked folders are
/// found from the index without walking tracked ones file by file: every child directory of a directory that holds
/// index entries, which itself holds none, is untracked as a whole. A folder known to HEAD is never grouped, so
/// staged deletions under it stay visible; nested repositories are left to the status walk (it lists them as one
/// entry already). Comparisons with index paths ignore ASCII case, which can only keep a folder from being grouped.
fn large_untracked_dirs(repo: &gix::Repository, index: &gix::index::State, workdir: &std::path::Path) -> Result<Vec<Vec<u8>>> {
    use gix::bstr::ByteSlice;

    // Lowercased, for membership; `dirs` keeps each directory as the index spells it, for reading.
    let mut tracked_dirs: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
    let mut dirs: Vec<&[u8]> = vec![b""];
    tracked_dirs.insert(Vec::new());
    for entry in index.entries() {
        let path: &[u8] = entry.path(index);
        let mut dir = path;
        while let Some(slash) = dir.rfind_byte(b'/') {
            dir = &dir[..slash];
            if !tracked_dirs.insert(dir.to_ascii_lowercase()) {
                break;
            }
            dirs.push(dir);
        }
    }

    let mut excludes = repo
        .excludes(
            index,
            None,
            gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        )
        .map_err(gix_error)?;
    let mut counter = DirCounter {
        workdir,
        excludes: &mut excludes,
        big: Vec::new(),
    };
    for dir in dirs {
        let Ok(read) = std::fs::read_dir(workdir.join(path_from_bytes(dir))) else {
            continue;
        };
        for item in read.flatten() {
            if !item.file_type().is_ok_and(|t| t.is_dir()) || item.file_name() == ".git" {
                continue;
            }
            let Some(rel) = rel_join(dir, &item.file_name()) else { continue };
            let lower = rel.to_ascii_lowercase();
            // A submodule (a gitlink entry) is a directory that is also an index path.
            if tracked_dirs.contains(&lower) || index.entry_by_path(rel.as_bstr()).is_some() {
                continue;
            }
            counter.consider(rel);
        }
    }
    let mut big = counter.big;
    if !big.is_empty()
        && let Ok(tree) = repo.head_tree()
    {
        big.retain(|dir| tree.lookup_entry_by_path(path_from_bytes(dir)).ok().flatten().is_none());
    }
    big.sort();
    Ok(big)
}

/// Most patterns [`pathspec_without`] spells out; past this, matching them would cost more than walking the folders.
const MAX_SIBLING_PATTERNS: usize = 2000;

/// A pathspec for "everything but `grouped`". gitoxide never prunes a directory a pathspec *excludes* (it walks it
/// to the bottom and drops what it finds), but skips one that no pattern could match. So the grouped folders are
/// left out positively: every sibling along the way from the root to each grouped folder, from the disk, the index
/// and HEAD (deleted and staged paths must stay matched), as a literal pattern. With more than
/// [`MAX_SIBLING_PATTERNS`] of those, plain exclude patterns instead: the same result, without the speed-up.
fn pathspec_without(
    repo: &gix::Repository,
    index: &gix::index::State,
    workdir: &std::path::Path,
    grouped: &[Vec<u8>],
) -> Vec<gix::bstr::BString> {
    use gix::bstr::{BString, ByteSlice};
    use std::collections::BTreeSet;

    let mut ancestors: BTreeSet<Vec<u8>> = BTreeSet::new();
    for dir in grouped {
        let mut cur: &[u8] = dir;
        ancestors.insert(Vec::new());
        while let Some(slash) = cur.rfind_byte(b'/') {
            cur = &cur[..slash];
            ancestors.insert(cur.to_vec());
        }
    }
    let skip: BTreeSet<&[u8]> = ancestors
        .iter()
        .map(Vec::as_slice)
        .chain(grouped.iter().map(Vec::as_slice))
        .collect();
    let head = repo.head_tree().ok();
    let mut children: BTreeSet<Vec<u8>> = BTreeSet::new();
    for dir in &ancestors {
        // On disk.
        if let Ok(read) = std::fs::read_dir(workdir.join(path_from_bytes(dir))) {
            for item in read.flatten() {
                if item.file_name() != ".git"
                    && let Some(rel) = rel_join(dir, &item.file_name())
                {
                    children.insert(rel);
                }
            }
        }
        // In the index (deleted files).
        let mut prefix = dir.clone();
        if !prefix.is_empty() {
            prefix.push(b'/');
        }
        let entries = if prefix.is_empty() {
            Some(index.entries())
        } else {
            index.prefixed_entries(prefix.as_bstr())
        };
        for entry in entries.into_iter().flatten() {
            let rest = &entry.path(index)[prefix.len()..];
            let name = rest.find_byte(b'/').map_or(rest, |slash| &rest[..slash]);
            let mut rel = prefix.clone();
            rel.extend_from_slice(name);
            children.insert(rel);
        }
        // In HEAD (staged deletions).
        let tree = match &head {
            Some(root) if dir.is_empty() => Some(root.clone()),
            Some(root) => root
                .lookup_entry_by_path(path_from_bytes(dir))
                .ok()
                .flatten()
                .and_then(|entry| entry.object().ok())
                .and_then(|object| object.try_into_tree().ok()),
            None => None,
        };
        if let Some(tree) = tree
            && let Ok(decoded) = tree.decode()
        {
            for entry in &decoded.entries {
                let mut rel = prefix.clone();
                rel.extend_from_slice(entry.filename);
                children.insert(rel);
            }
        }
        if children.len() > MAX_SIBLING_PATTERNS {
            break;
        }
    }
    let spec = |magic: &str, path: &[u8], trailing: &[u8]| {
        let mut spec = BString::from(magic);
        spec.extend_from_slice(path);
        spec.extend_from_slice(trailing);
        spec
    };
    let patterns: Vec<BString> = children
        .iter()
        .filter(|rel| !skip.contains(rel.as_slice()))
        .map(|rel| spec(":(top,literal)", rel, b""))
        .collect();
    if patterns.is_empty() || children.len() > MAX_SIBLING_PATTERNS {
        return grouped.iter().map(|dir| spec(":(top,exclude,literal)", dir, b"/")).collect();
    }
    patterns
}

/// `parent/name` as repository-relative bytes (`name` alone at the root); `None` for a name that is not valid in
/// a git path on this platform.
fn rel_join(parent: &[u8], name: &std::ffi::OsStr) -> Option<Vec<u8>> {
    let name = gix::path::os_str_into_bstr(name).ok()?;
    let mut rel = parent.to_vec();
    if !rel.is_empty() {
        rel.push(b'/');
    }
    rel.extend_from_slice(name);
    Some(rel)
}

/// The bounded count behind [`large_untracked_dirs`].
struct DirCounter<'a, 'repo> {
    workdir: &'a std::path::Path,
    excludes: &'a mut gix::AttributeStack<'repo>,
    /// Untracked folders over the limit found so far.
    big: Vec<Vec<u8>>,
}

impl DirCounter<'_, '_> {
    /// Records the untracked folder `rel` if it holds more than [`UNTRACKED_DIR_LIMIT`] files.
    fn consider(&mut self, rel: Vec<u8>) {
        if self.is_ignored(&rel, true) || self.is_repository(&rel) {
            return;
        }
        if self.count(&rel, 0) > UNTRACKED_DIR_LIMIT {
            self.big.push(rel);
        }
    }

    /// Files under `rel` that are not ignored (a nested repository counts as one), with `before` already counted;
    /// stops as soon as the total passes the limit. An unreadable folder counts as empty: it is never grouped for
    /// that, and the status walk reports what it can.
    fn count(&mut self, rel: &[u8], before: usize) -> usize {
        let Ok(read) = std::fs::read_dir(self.workdir.join(path_from_bytes(rel))) else {
            return before;
        };
        let mut total = before;
        for item in read.flatten() {
            if total > UNTRACKED_DIR_LIMIT {
                break;
            }
            let Some(child) = rel_join(rel, &item.file_name()) else {
                total += 1;
                continue;
            };
            let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
            if self.is_ignored(&child, is_dir) {
                continue;
            }
            if !is_dir || self.is_repository(&child) {
                total += 1;
            } else {
                total = self.count(&child, total);
            }
        }
        total
    }

    fn is_ignored(&mut self, rel: &[u8], is_dir: bool) -> bool {
        let mode = is_dir.then_some(gix::index::entry::Mode::DIR);
        self.excludes
            .at_path(path_from_bytes(rel), mode)
            .is_ok_and(|platform| platform.is_excluded())
    }

    fn is_repository(&self, rel: &[u8]) -> bool {
        std::fs::symlink_metadata(self.workdir.join(path_from_bytes(rel)).join(".git")).is_ok()
    }
}

/// The unstaged (index→worktree) part of [`get_status`] for `paths` only (repository-relative files or
/// directories; a directory covers everything under it), sorted. Renames are not paired: callers that need exact
/// rename pairing must use [`get_status`].
pub fn get_status_paths<R: GixRepo + ?Sized>(repo: &R, paths: &[std::path::PathBuf]) -> Result<Vec<Delta>> {
    let repo = repo.gix()?;
    gix_workdir(&repo)?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let patterns: Vec<gix::bstr::BString> = paths
        .iter()
        .map(|p| format!(":(literal){}", p.to_string_lossy().replace('\\', "/")).into())
        .collect();
    let index = repo.index_or_empty().map_err(gix_error)?;
    let scan = |index: gix::worktree::IndexPersistedOrInMemory| -> Result<Vec<Delta>> {
        let platform = repo
            .status(gix::progress::Discard)
            .map_err(gix_error)?
            .index(index)
            .untracked_files(gix::status::UntrackedFiles::Files)
            .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
            .index_worktree_rewrites(None);
        let mut out = Vec::new();
        let mut untouched = Untouched::new(&repo);
        for item in platform.into_index_worktree_iter(patterns.iter().cloned()).map_err(gix_error)? {
            out.extend(worktree_delta(&item.map_err(gix_error)?, &mut untouched));
        }
        Ok(out)
    };
    let mut out = match scan(index.clone().into()) {
        Ok(out) => out,
        Err(err) => {
            let (readable, locked) = without_unreadable(&index, gix_workdir(&repo)?, Some(paths));
            let mut out = scan(readable.into()).map_err(|_| err)?;
            out.extend(locked);
            out
        }
    };
    sort_deltas(&mut out);
    out.dedup();
    Ok(out)
}

/// For a status that failed because a file cannot be read (another program has it locked, or access is denied): the
/// index with those tracked files marked so that the status skips them, and what to list for them: the ones whose
/// size or time differs from the index are modified, as far as anyone can tell (git lists them too). `paths`: only look there.
fn without_unreadable(
    index: &gix::index::File,
    workdir: &std::path::Path,
    paths: Option<&[std::path::PathBuf]>,
) -> (gix::index::File, Vec<Delta>) {
    use gix::index::entry::{Flags, Mode, Stage};
    let written = index.timestamp();
    let mut readable = index.clone();
    let mut locked = Vec::new();
    for (entry, copy) in index.entries().iter().zip(readable.entries_mut()) {
        if entry.stage() != Stage::Unconflicted || !(entry.mode == Mode::FILE || entry.mode == Mode::FILE_EXECUTABLE) {
            continue;
        }
        let path = path_from_bytes(entry.path(index));
        if paths.is_some_and(|paths| !paths.iter().any(|p| path.starts_with(p))) {
            continue;
        }
        let full = workdir.join(&path);
        let Some(meta) = std::fs::symlink_metadata(&full).ok().filter(std::fs::Metadata::is_file) else {
            continue;
        };
        let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        let same = time.is_some_and(|time| {
            u64::from(entry.stat.size) == meta.len()
                && u64::from(entry.stat.mtime.secs) == time.as_secs()
                && entry.stat.mtime.nsecs == time.subsec_nanos()
        });
        // The status reads changed files, and unchanged ones as new as the index itself, to be sure.
        let recent = time.is_none_or(|time| i64::try_from(time.as_secs()).is_ok_and(|s| s >= written.unix_seconds()));
        if (!same || recent) && !can_read(&full) {
            copy.flags.insert(Flags::ASSUME_VALID);
            if !same {
                locked.push(Delta::new(path, DeltaChange::Modified));
            }
        }
    }
    (readable, locked)
}

/// The whole file can be read (a lock may cover only part of it).
fn can_read(full: &std::path::Path) -> bool {
    std::fs::File::open(full).is_ok_and(|mut file| std::io::copy(&mut file, &mut std::io::sink()).is_ok())
}

/// `rel` (repository-relative) or one of its parent directories is a directory link (a Windows junction or
/// directory symlink): its status needs the whole-tree pass of [`get_status`] (see `follow_linked_dirs`). Always
/// `false` elsewhere, where links are plain entries for both libgit2 and gitoxide.
pub fn under_linked_dir(workdir: &std::path::Path, rel: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        rel.ancestors()
            .filter(|dir| !dir.as_os_str().is_empty())
            .any(|dir| is_linked_dir(&workdir.join(dir)))
    }
    #[cfg(not(windows))]
    {
        let _ = (workdir, rel);
        false
    }
}

fn gix_workdir(repo: &gix::Repository) -> Result<&std::path::Path> {
    repo.workdir()
        .ok_or_else(|| GitYasError::InvalidInput("this is a bare repository; it has no working tree".into()))
}

/// One index→worktree item, or `None` when it is no change (stat refresh, tracked directory contents, a
/// file that only looks modified).
fn worktree_delta(item: &gix::status::index_worktree::Item, untouched: &mut Untouched<'_>) -> Option<Delta> {
    use gix::status::index_worktree::Item;
    use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
    match item {
        Item::Modification {
            entry, rela_path, status, ..
        } => {
            let change = match status {
                EntryStatus::Conflict { .. } => DeltaChange::Conflicted,
                EntryStatus::Change(Change::Removed) => DeltaChange::Deleted,
                EntryStatus::Change(Change::Type { .. }) => DeltaChange::Typechange,
                EntryStatus::Change(Change::Modification {
                    executable_bit_changed: false,
                    ..
                }) if untouched.check(rela_path.as_ref(), &entry.id) => return None,
                EntryStatus::Change(Change::Modification { .. }) => DeltaChange::Modified,
                EntryStatus::Change(Change::SubmoduleModification(change)) => {
                    if change.is_dirty() != Some(true) {
                        return None;
                    }
                    DeltaChange::Modified
                }
                EntryStatus::IntentToAdd => DeltaChange::Added,
                EntryStatus::NeedsUpdate(_) => return None,
            };
            Some(Delta {
                path: path_from_bytes(rela_path),
                old_path: None,
                change,
            })
        }
        Item::DirectoryContents { entry, .. } => (entry.status == gix::dir::entry::Status::Untracked).then(|| Delta {
            path: untracked_path(entry),
            old_path: None,
            change: DeltaChange::Untracked,
        }),
        Item::Rewrite {
            source,
            dirwalk_entry,
            copy,
            ..
        } => Some(Delta {
            path: untracked_path(dirwalk_entry),
            old_path: Some(path_from_bytes(source.rela_path())),
            change: if *copy { DeltaChange::Copied } else { DeltaChange::Renamed },
        }),
    }
}

/// libgit2 names an untracked directory (a nested repository) with a trailing `/`.
fn untracked_path(entry: &gix::dir::Entry) -> std::path::PathBuf {
    let dir = matches!(
        entry.disk_kind,
        Some(gix::dir::entry::Kind::Directory | gix::dir::entry::Kind::Repository)
    );
    if dir {
        let mut bytes = entry.rela_path.to_vec();
        bytes.push(b'/');
        path_from_bytes(&bytes)
    } else {
        path_from_bytes(&entry.rela_path)
    }
}

/// One HEAD→index change.
fn staged_delta(change: &gix::diff::index::Change) -> Option<Delta> {
    use gix::diff::index::ChangeRef;
    let (path, old_path, change) = match change {
        ChangeRef::Addition { location, .. } => (location.as_ref(), None, DeltaChange::Added),
        ChangeRef::Deletion { location, .. } => (location.as_ref(), None, DeltaChange::Deleted),
        ChangeRef::Modification {
            location,
            previous_entry_mode,
            entry_mode,
            ..
        } => {
            let change = if mode_kind(*previous_entry_mode) == mode_kind(*entry_mode) {
                DeltaChange::Modified
            } else {
                DeltaChange::Typechange
            };
            (location.as_ref(), None, change)
        }
        ChangeRef::Rewrite {
            source_location,
            location,
            copy,
            ..
        } => (
            location.as_ref(),
            Some(source_location.as_ref()),
            if *copy { DeltaChange::Copied } else { DeltaChange::Renamed },
        ),
    };
    Some(Delta {
        path: path_from_bytes(path),
        old_path: old_path.map(|p| path_from_bytes(p)),
        change,
    })
}

/// File kind of an index mode: regular file (executable or not), symlink, submodule, or directory.
fn mode_kind(mode: gix::index::entry::Mode) -> u8 {
    use gix::index::entry::Mode;
    if mode.contains(Mode::SYMLINK) {
        1
    } else if mode.contains(Mode::COMMIT) {
        2
    } else if mode.contains(Mode::DIR) {
        3
    } else {
        0
    }
}

/// The previous libgit2 implementation of [`get_status`] (same contract): the oracle of the parity tests.
#[doc(hidden)]
pub fn get_status_libgit2(repo: &Repository) -> Result<FileState> {
    #[cfg_attr(not(windows), allow(unused_variables))]
    let workdir = ensure_workdir(repo)?;
    let mut opts = status_options();
    let statuses = repo.statuses(Some(&mut opts)).map_err(git_error)?;

    let mut state = FileState::default();
    for entry in statuses.iter() {
        if entry.status().contains(Status::CONFLICTED) {
            state.unstaged.push(Delta {
                path: path_from_bytes(entry.path_bytes()),
                old_path: None,
                change: DeltaChange::Conflicted,
            });
            continue;
        }
        if let Some(delta) = entry.head_to_index().as_ref().and_then(delta_from_git) {
            state.staged.push(delta);
        }
        if let Some(delta) = entry.index_to_workdir().as_ref().and_then(delta_from_git) {
            state.unstaged.push(delta);
        }
    }
    #[cfg(windows)]
    follow_linked_dirs(workdir, &mut state.unstaged)?;
    sort_deltas(&mut state.staged);
    sort_deltas(&mut state.unstaged);
    Ok(state)
}

/// libgit2 on Windows lstat()s junctions (and directory symlinks) as symlinks, so a tracked tree reached through one
/// (e.g. `.claude/skills/x -> .agents/skills/x`, as tool installers create) shows as one untracked "file" plus every
/// tracked file under it deleted, and neither can be staged. Git for Windows treats junctions as directories, so for
/// every untracked directory link that holds index entries this re-derives the unstaged state of its contents the
/// way `git status` would: tracked files are re-checked through the link (stat, then filtered content hash), and
/// files the index does not know are listed as untracked unless ignored.
#[cfg(windows)]
fn follow_linked_dirs(workdir: &Path, unstaged: &mut Vec<Delta>) -> Result<()> {
    let links: Vec<PathBuf> = unstaged
        .iter()
        .filter(|d| d.change == DeltaChange::Untracked && is_linked_dir(&workdir.join(&d.path)))
        .map(|d| d.path.clone())
        .collect();
    if links.is_empty() {
        return Ok(());
    }
    // Rare (Windows directory links holding tracked files): handled with libgit2.
    let repo = Repository::open(workdir).map_err(git_error)?;
    let repo = &repo;
    let index = repo.index().map_err(git_error)?;
    for link in links {
        let mut prefix = link.as_os_str().as_encoded_bytes().to_vec();
        prefix.push(b'/');
        let tracked: Vec<git2::IndexEntry> = index
            .iter()
            .filter(|e| e.path.starts_with(&prefix) && index_stage(e) == 0)
            .collect();
        if tracked.is_empty() {
            continue; // a link with nothing tracked under it really is an untracked link
        }
        unstaged.retain(|d| d.path != link && !d.path.as_os_str().as_encoded_bytes().starts_with(&prefix));
        for entry in &tracked {
            let path = path_from_bytes(&entry.path);
            let change = match std::fs::metadata(workdir.join(&path)) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(DeltaChange::Deleted),
                Err(err) => return Err(err.into()),
                Ok(meta) if meta.is_dir() => Some(DeltaChange::Typechange),
                // Unreadable (locked): listed, like everywhere else.
                Ok(meta) => tracked_file_changed(repo, workdir, entry, &path, &meta)
                    .unwrap_or(true)
                    .then_some(DeltaChange::Modified),
            };
            if let Some(change) = change {
                unstaged.push(Delta {
                    path,
                    old_path: None,
                    change,
                });
            }
        }
        let known: std::collections::HashSet<&[u8]> = tracked.iter().map(|e| e.path.as_slice()).collect();
        collect_untracked(repo, workdir, &link, &known, unstaged)?;
    }
    Ok(())
}

/// Is `full` a link (junction or directory symlink) to an existing directory?
#[cfg(windows)]
pub(crate) fn is_linked_dir(full: &Path) -> bool {
    std::fs::symlink_metadata(full).is_ok_and(|m| m.file_type().is_symlink()) && std::fs::metadata(full).is_ok_and(|m| m.is_dir())
}

/// The outermost directory links in the working tree that index entries sit under (see [`follow_linked_dirs`]).
#[cfg(windows)]
pub(crate) fn tracked_linked_dirs(workdir: &Path, index: &git2::Index) -> Vec<PathBuf> {
    let mut checked = std::collections::HashMap::<PathBuf, bool>::new();
    let mut links = std::collections::BTreeSet::new();
    for entry in index.iter().filter(|e| index_stage(e) == 0) {
        let path = path_from_bytes(&entry.path);
        let mut dirs: Vec<&Path> = path.ancestors().skip(1).take_while(|d| !d.as_os_str().is_empty()).collect();
        dirs.reverse();
        for dir in dirs {
            let linked = *checked
                .entry(dir.to_path_buf())
                .or_insert_with(|| is_linked_dir(&workdir.join(dir)));
            if linked {
                links.insert(dir.to_path_buf());
                break;
            }
        }
    }
    links.into_iter().collect()
}

#[cfg(windows)]
pub(crate) fn index_stage(entry: &git2::IndexEntry) -> u16 {
    (entry.flags >> 12) & 0x3
}

/// Has the tracked file at `path` changed against its index entry? Equal size and mtime count as unchanged (git's
/// stat shortcut); otherwise the content is hashed with the repository's filters (autocrlf, attributes). Hashing
/// goes through `blob_path`, which stores the blob if the ODB lacks it, the same object `git add` would write.
#[cfg(windows)]
pub(crate) fn tracked_file_changed(
    repo: &Repository,
    workdir: &Path,
    entry: &git2::IndexEntry,
    path: &Path,
    meta: &std::fs::Metadata,
) -> Result<bool> {
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let same_stat = mtime.is_some_and(|m| {
        i64::try_from(m.as_secs()).is_ok_and(|s| s == i64::from(entry.mtime.seconds())) && m.subsec_nanos() == entry.mtime.nanoseconds()
    }) && u64::from(entry.file_size) == meta.len();
    if same_stat {
        return Ok(false);
    }
    let oid = repo.blob_path(&workdir.join(path)).map_err(git_error)?;
    Ok(oid != entry.id)
}

/// Lists files under `dir` (followed even though it is a link) that are neither in `known` nor ignored. Nested
/// links are listed as entries, not followed, matching how libgit2 treats them everywhere else.
#[cfg(windows)]
fn collect_untracked(
    repo: &Repository,
    workdir: &Path,
    dir: &Path,
    known: &std::collections::HashSet<&[u8]>,
    unstaged: &mut Vec<Delta>,
) -> Result<()> {
    for item in std::fs::read_dir(workdir.join(dir))? {
        let item = item?;
        let name = item.file_name();
        if name == ".git" {
            continue;
        }
        let rel = dir.join(&name);
        let rel_git = rel.to_string_lossy().replace('\\', "/");
        let is_dir = item.file_type()?.is_dir();
        let probe = if is_dir { format!("{rel_git}/") } else { rel_git.clone() };
        if repo.is_path_ignored(Path::new(&probe)).map_err(git_error)? {
            continue;
        }
        let rel = PathBuf::from(&rel_git);
        if is_dir {
            collect_untracked(repo, workdir, &rel, known, unstaged)?;
        } else if !known.contains(rel_git.as_bytes()) {
            unstaged.push(Delta {
                path: rel,
                old_path: None,
                change: DeltaChange::Untracked,
            });
        }
    }
    Ok(())
}

/// Sorts by path bytes, then change kind (the `FileState` ordering contract).
pub fn sort_deltas(deltas: &mut [Delta]) {
    deltas.sort_by(|a, b| {
        a.path
            .as_os_str()
            .as_encoded_bytes()
            .cmp(b.path.as_os_str().as_encoded_bytes())
            .then_with(|| change_rank(a.change).cmp(&change_rank(b.change)))
    });
}

fn change_rank(change: DeltaChange) -> u8 {
    match change {
        DeltaChange::Conflicted => 0,
        DeltaChange::Deleted => 1,
        DeltaChange::Renamed => 2,
        DeltaChange::Copied => 3,
        DeltaChange::Typechange => 4,
        DeltaChange::Modified => 5,
        DeltaChange::Added => 6,
        DeltaChange::Untracked => 7,
        DeltaChange::Unreadable => 8,
        DeltaChange::Ignored => 9,
    }
}
