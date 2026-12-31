//! External filters: `filter=<name>` in `.gitattributes` with `filter.<name>.clean` / `smudge` / `process` in the
//! configuration. Git LFS is the one people use. libgit2 ignores them: staging would store the whole file instead of
//! the small pointer LFS commits, and a checkout would leave the pointer in the working tree instead of the file.
//!
//! gitoxide runs them (its status already does), so this module does the two conversions around libgit2:
//! * [`clean`]: the blobs to stage for filtered files, for the callers that write the index;
//! * [`restore_filtered`]: after an operation wrote the working tree, turns the files it left in their stored form
//!   into the real ones. The engine calls it after every such command.
//!
//! Files without such an attribute stay entirely with libgit2 (line endings and `ident` included).

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use git2::Repository;
use gityas_core::{GitYasError, Result};
use gix::bstr::{BString, ByteSlice};

use crate::gitoxide::{GixRepo, gix_error, oid_to_git2};
use crate::status::path_from_bytes;
use crate::{git_error, gitoxide};

const MODE_BLOB: u32 = 0o100_644;
const MODE_EXEC: u32 = 0o100_755;

/// File systems and clocks round differently: files this much older than the operation still count as written by it.
const CLOCK_SLACK: Duration = Duration::from_secs(2);

/// Longer than the steps in which file times advance: they come from the system's timer, up to 10 ms on Linux and
/// 16 ms on Windows.
const FILE_TIME_STEP: Duration = Duration::from_millis(20);

/// The names of the configured filter drivers.
pub(crate) fn drivers(repo: &gix::Repository) -> Result<HashSet<BString>> {
    let options = gix::filter::Pipeline::options(repo).map_err(gix_error)?;
    Ok(options.drivers.into_iter().map(|d| d.name).collect())
}

/// Looks up which paths have a filter with a configured driver.
pub(crate) struct Lookup<'repo> {
    drivers: HashSet<BString>,
    stack: gix::AttributeStack<'repo>,
    found: gix::attrs::search::Outcome,
}

impl<'repo> Lookup<'repo> {
    pub(crate) fn new(repo: &'repo gix::Repository, index: &gix::index::State, drivers: HashSet<BString>) -> Result<Self> {
        let stack = repo
            .attributes_only(index, gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping)
            .map_err(gix_error)?;
        let found = stack.selected_attribute_matches(["filter"]);
        Ok(Self { drivers, stack, found })
    }

    pub(crate) fn is_filtered(&mut self, path: &Path) -> Result<bool> {
        self.found.reset();
        self.stack
            .at_path(path, None)
            .map_err(gix_error)?
            .matching_attributes(&mut self.found);
        Ok(self.found.iter_selected().any(|m| match m.assignment.state {
            gix::attrs::StateRef::Value(name) => self.drivers.contains(name.as_bstr()),
            _ => false,
        }))
    }
}

/// `path` (repository-relative) goes through an external filter.
pub(crate) fn is_filtered(repo: &Repository, path: &Path) -> Result<bool> {
    let gix_repo = repo.gix()?;
    let drivers = drivers(&gix_repo)?;
    if drivers.is_empty() {
        return Ok(false);
    }
    let index = gix_repo.index_or_empty().map_err(gix_error)?;
    Lookup::new(&gix_repo, &index, drivers)?.is_filtered(path)
}

/// Hunks are computed on the file as it is, but a filtered file is stored in another form: they do not fit together.
pub(crate) fn refuse_hunks(repo: &Repository, path: &Path) -> Result<()> {
    if is_filtered(repo, path)? {
        return Err(GitYasError::InvalidInput(format!(
            "{} is stored through a filter (such as Git LFS); stage or discard the whole file instead of parts of it",
            path.display()
        )));
    }
    Ok(())
}

/// What to stage for a filtered file: the stored blob, and the file's own size and time.
pub(crate) struct Cleaned {
    pub(crate) id: git2::Oid,
    meta: std::fs::Metadata,
}

impl Cleaned {
    /// The index entry for `path`. `existing` is its current mode, kept where the file system has no executable bit.
    pub(crate) fn entry(&self, path: &Path, existing: Option<u32>) -> Result<git2::IndexEntry> {
        let mut entry = git2::IndexEntry {
            ctime: git2::IndexTime::new(0, 0),
            mtime: git2::IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode: file_mode(&self.meta, existing),
            uid: 0,
            gid: 0,
            file_size: 0,
            id: self.id,
            flags: 0,
            flags_extended: 0,
            path: crate::convert::repo_path_bytes(path)?.to_vec(),
        };
        set_stat(&mut entry, &self.meta);
        Ok(entry)
    }
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata, _existing: Option<u32>) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        MODE_EXEC
    } else {
        MODE_BLOB
    }
}

#[cfg(not(unix))]
fn file_mode(_meta: &std::fs::Metadata, existing: Option<u32>) -> u32 {
    if existing == Some(MODE_EXEC) { MODE_EXEC } else { MODE_BLOB }
}

/// Records the size and time of the real file, so the next status and checkout see an unchanged file without
/// running the filter.
pub(crate) fn set_stat(entry: &mut git2::IndexEntry, meta: &std::fs::Metadata) {
    // git keeps the low 32 bits of a size.
    entry.file_size = (meta.len() & u64::from(u32::MAX)) as u32;
    if let Some(time) = meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()) {
        entry.mtime = git2::IndexTime::new(i32::try_from(time.as_secs()).unwrap_or(0), time.subsec_nanos());
    }
}

/// Waits until a file written now is newer than `written` (the entries just updated with [`set_stat`]); call it before
/// writing the index. libgit2 trusts the recorded size and time only of files older than the index. It compares the
/// content of the others, but without external filters: a real file next to its stored pointer then counts as a local
/// change, and the next checkout or stash pop is refused.
pub(crate) fn wait_to_be_newer(written: &std::fs::Metadata) {
    // A time in the future (another machine's clock, on a network drive) has no age: wait one step.
    let age = written.modified().ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
    std::thread::sleep(FILE_TIME_STEP.saturating_sub(age));
}

/// Runs the filter of every filtered file among `paths` (repository-relative; missing files, links and folders are
/// skipped) and writes the results to the object database. Paths not in the result have no filter.
pub(crate) fn clean<'p>(repo: &Repository, paths: impl IntoIterator<Item = &'p Path>) -> Result<HashMap<PathBuf, Cleaned>> {
    let mut cleaned = HashMap::new();
    let gix_repo = repo.gix()?;
    let (Some(workdir), drivers) = (gix_repo.workdir(), drivers(&gix_repo)?) else {
        return Ok(cleaned);
    };
    if drivers.is_empty() {
        return Ok(cleaned);
    }
    let (mut pipeline, index) = gix_repo.filter_pipeline(None).map_err(gix_error)?;
    let mut lookup = Lookup::new(&gix_repo, &index, drivers)?;
    for path in paths {
        if !std::fs::symlink_metadata(workdir.join(path)).is_ok_and(|m| m.is_file()) || !lookup.is_filtered(path)? {
            continue;
        }
        let rel = crate::convert::repo_path_bytes(path)?;
        let stored = pipeline
            .worktree_file_to_object(rel.as_bstr(), &index)
            .map_err(|err| GitYasError::Git(format!("the filter of {} (such as Git LFS) failed: {err:#}", path.display())))?;
        if let Some((id, _, meta)) = stored {
            cleaned.insert(
                path.to_path_buf(),
                Cleaned {
                    id: oid_to_git2(&id)?,
                    meta,
                },
            );
        }
    }
    Ok(cleaned)
}

/// Whether any attributes file could assign a filter: spares every other repository the per-file lookups.
fn may_use_filters(repo: &gix::Repository, index: &gix::index::State, workdir: &Path) -> bool {
    let mentions = |bytes: &[u8]| bytes.find(b"filter=").is_some();
    if repo.config_snapshot().string("core.attributesFile").is_some()
        || std::fs::read(repo.common_dir().join("info/attributes")).is_ok_and(|b| mentions(&b))
    {
        return true;
    }
    index
        .entries()
        .iter()
        .filter(|e| {
            let path = e.path(index);
            path == ".gitattributes" || path.ends_with(b"/.gitattributes")
        })
        .any(|e| match std::fs::read(workdir.join(path_from_bytes(e.path(index)))) {
            Ok(bytes) => mentions(&bytes),
            Err(_) => repo.find_object(e.id).is_ok_and(|o| mentions(&o.data)),
        })
}

/// The repository may have files with an external filter (`true` also when that cannot be ruled out cheaply).
pub(crate) fn in_use(repo: &Repository) -> Result<bool> {
    let gix_repo = repo.gix()?;
    let index = gix_repo.index_or_empty().map_err(gix_error)?;
    Ok(!drivers(&gix_repo)?.is_empty() && gix_repo.workdir().is_some_and(|dir| may_use_filters(&gix_repo, &index, dir)))
}

/// The files a stash holds, with their stored form: popping it writes them, but does not put them in the index, so
/// [`restore_filtered`] has to be told. Empty when the repository uses no filters.
pub fn stashed_files(repo: &mut Repository, index: usize) -> Result<Vec<(PathBuf, git2::Oid)>> {
    if !in_use(repo)? {
        return Ok(Vec::new());
    }
    let mut stash = None;
    repo.stash_foreach(|i, _, oid| {
        if i == index {
            stash = Some(*oid);
        }
        i < index
    })
    .map_err(git_error)?;
    let Some(stash) = stash else { return Ok(Vec::new()) };
    let commit = repo.find_commit(stash).map_err(git_error)?;
    let base = commit.parent(0).and_then(|c| c.tree()).map_err(git_error)?;
    let mut trees = vec![(Some(base), commit.tree().map_err(git_error)?)];
    // The untracked files, if any were stashed, are a third parent.
    if let Ok(untracked) = commit.parent(2) {
        trees.push((None, untracked.tree().map_err(git_error)?));
    }
    let mut files = Vec::new();
    for (old, new) in &trees {
        let diff = repo.diff_tree_to_tree(old.as_ref(), Some(new), None).map_err(git_error)?;
        for delta in diff.deltas() {
            let file = delta.new_file();
            if let (Some(path), false) = (file.path_bytes(), file.id().is_zero()) {
                files.push((path_from_bytes(path), file.id()));
            }
        }
    }
    Ok(files)
}

/// Turns the filtered files that an operation started at `since` wrote in their stored form into the real files
/// (Git LFS downloads them if needed), and records their size and time in the index. `also`: files it may have
/// written that are not in the index in that form ([`stashed_files`]). Returns the files that could
/// not be converted, with the reason: they are left in their stored form.
pub fn restore_filtered(repo: &Repository, since: SystemTime, also: &[(PathBuf, git2::Oid)]) -> Result<Vec<(PathBuf, String)>> {
    let mut failed = Vec::new();
    let Some(workdir) = repo.workdir() else { return Ok(failed) };
    let gix_repo = gitoxide::open(workdir)?;
    let drivers = drivers(&gix_repo)?;
    if drivers.is_empty() {
        return Ok(failed);
    }
    let (mut pipeline, index) = gix_repo.filter_pipeline(None).map_err(gix_error)?;
    if !may_use_filters(&gix_repo, &index, workdir) {
        return Ok(failed);
    }
    let since = since.checked_sub(CLOCK_SLACK).unwrap_or(since);
    let mut lookup = Lookup::new(&gix_repo, &index, drivers)?;
    let mut restored = Vec::new();
    let tracked = index.entries().iter().filter_map(|entry| {
        use gix::index::entry::{Mode, Stage};
        let file = entry.stage() == Stage::Unconflicted && (entry.mode == Mode::FILE || entry.mode == Mode::FILE_EXECUTABLE);
        file.then(|| Ok::<_, GitYasError>((path_from_bytes(entry.path(&index)), entry.id)))
    });
    let also = also.iter().map(|(path, id)| Ok((path.clone(), gitoxide::oid_from_git2(*id)?)));
    for candidate in tracked.chain(also) {
        let (path, id): (PathBuf, gix::ObjectId) = candidate?;
        if !lookup.is_filtered(&path)? {
            continue;
        }
        let full = workdir.join(&path);
        let written = std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t >= since));
        if !written {
            continue;
        }
        let stored = gix_repo.find_object(id).map_err(gix_error)?;
        // Compared by size first: the real files can be huge.
        let is_stored_form = std::fs::metadata(&full).is_ok_and(|m| m.len() == stored.data.len() as u64)
            && std::fs::read(&full).is_ok_and(|bytes| bytes == stored.data);
        if !is_stored_form {
            continue;
        }
        let rel = crate::convert::repo_path_bytes(&path)?;
        let converted = pipeline
            .convert_to_worktree(&stored.data, rel.as_bstr(), Default::default())
            .map_err(|err| format!("{err:#}"))
            .and_then(|content| write_file(&full, content).map_err(|err| err.to_string()));
        match converted {
            Ok(()) => restored.push((path, oid_to_git2(&id)?)),
            Err(reason) => {
                // A partly written file would look like a local change.
                let _ = std::fs::write(&full, &stored.data);
                failed.push((path, reason));
            }
        }
    }
    if !restored.is_empty() {
        let mut index = repo.index().map_err(git_error)?;
        index.read(true).map_err(git_error)?;
        let mut last = None;
        for (path, id) in &restored {
            if let Some(mut entry) = index.get_path(path, 0).filter(|e| e.id == *id) {
                let meta = std::fs::symlink_metadata(workdir.join(path))?;
                set_stat(&mut entry, &meta);
                index.add(&entry).map_err(git_error)?;
                // Restored one after the other: the last one is the newest.
                last = Some(meta);
            }
        }
        if let Some(meta) = &last {
            wait_to_be_newer(meta);
        }
        index.write().map_err(git_error)?;
        tracing::debug!(files = restored.len(), "converted filtered files after a checkout");
    }
    Ok(failed)
}

fn write_file(full: &Path, mut content: gix::filter::plumbing::pipeline::convert::ToWorktreeOutcome<'_, '_>) -> std::io::Result<()> {
    use gix::filter::plumbing::pipeline::convert::ToWorktreeOutcome;
    // The filter had nothing to change.
    if matches!(content, ToWorktreeOutcome::Unchanged(_)) {
        return Ok(());
    }
    // Never delayed: that is only possible when asked for.
    let mut file = std::fs::File::create(full)?;
    std::io::copy(&mut content, &mut file)?;
    file.flush()
}
