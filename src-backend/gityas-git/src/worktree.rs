//! Stage / unstage / discard (file and hunk, via libgit2 `apply` with a `HunkRef` content-hash check) and
//! path-limited stash. No `git` CLI.
//!
//! File operations act on the *current* state of each path, not on the (possibly stale) `DeltaChange` the UI sent:
//! * [`stage_files`]: path exists in the working tree ⇒ add it (content, mode, submodule gitlink); missing ⇒ remove
//!   it from the index. Renames stage both the new and the old path. (`git add -A -- <paths>`.)
//! * [`unstage_files`]: each path's index entry is reset to HEAD's (removed if HEAD has none, which covers the
//!   unborn-HEAD case). Only the given paths are touched (the old unborn path unstaged *everything*). Literal paths,
//!   never globs. (`git reset -- <paths>`.)
//! * [`discard_files`]: discards **working-tree** changes relative to the index (`git restore -- <paths>`); a path
//!   not in the index (untracked) is deleted (`git clean`), directories are never deleted. Staged changes are kept;
//!   the old code also threw away staged content, which is more destructive than the UI's "discard" suggests.
//! * Files with an external filter (Git LFS) are staged through it (see [`crate::filters`]).
//! * Conflicted paths are refused: conflicts are resolved through the merge-conflict API.
//!
//! Hunk operations live in [`hunks`], stash creation in [`stash`].

use std::path::{Component, Path, PathBuf};

use git2::Repository;
use git2::build::CheckoutBuilder;
use gityas_core::models::{Delta, DeltaChange};
use gityas_core::{GitYasError, Result};
use gix::bstr::ByteSlice;

use crate::commits::head_commit;
use crate::git_error;
use crate::gitoxide::GixRepo;
use crate::status::ensure_workdir;
use crate::untouched::Untouched;

mod hunks;
mod stash;

pub use hunks::{discard_hunk, hunk_diff_options, stage_hunk, unstage_hunk};
pub use stash::{create_stash, stash_files};

/// Rejects paths that could escape the working tree or confuse libgit2: absolute, `..`, `.`, empty, or NUL bytes.
pub(crate) fn validate_rel_path(path: &Path) -> Result<()> {
    let invalid = || GitYasError::InvalidInput(format!("not a repository-relative file path: {}", path.display()));
    if path.as_os_str().is_empty() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(invalid());
    }
    if path.components().all(|c| matches!(c, Component::Normal(_))) {
        Ok(())
    } else {
        Err(invalid())
    }
}

/// The delta's path plus its old path for renames/copies, validated.
pub(crate) fn delta_paths(delta: &Delta) -> Result<Vec<&Path>> {
    let mut paths = vec![delta.path.as_path()];
    if let Some(old) = delta.old_path.as_deref()
        && old != delta.path
    {
        paths.push(old);
    }
    for path in &paths {
        validate_rel_path(path)?;
    }
    Ok(paths)
}

/// Does anything (file, symlink, directory) exist at `path`? Symlinks are not followed.
pub(crate) fn exists_no_follow(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

pub(crate) fn has_conflict(index: &git2::Index, path: &Path) -> bool {
    (1..=3).any(|stage| index.get_path(path, stage).is_some())
}

fn refuse_conflicts(index: &git2::Index, delta: &Delta, paths: &[&Path]) -> Result<()> {
    if delta.change == DeltaChange::Conflicted || paths.iter().any(|p| has_conflict(index, p)) {
        return Err(GitYasError::InvalidInput(format!(
            "{} has merge conflicts; resolve them in the conflict editor",
            delta.path.display()
        )));
    }
    Ok(())
}

/// Removes an untracked file or symlink from the working tree. Directories are refused.
pub(crate) fn remove_worktree_file(full: &Path) -> Result<()> {
    match std::fs::symlink_metadata(full) {
        Ok(meta) if meta.is_dir() => Err(GitYasError::InvalidInput(format!(
            "refusing to delete directory {}",
            full.display()
        ))),
        Ok(_) => Ok(std::fs::remove_file(full)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// An untracked folder entry ([`Delta::is_untracked_dir`]) that holds files to act on: not a nested repository
/// (that one is staged as a whole, like `git add`), validated, without the trailing `/`.
fn untracked_dir(workdir: &Path, delta: &Delta) -> Result<Option<PathBuf>> {
    if !delta.is_untracked_dir() {
        return Ok(None);
    }
    let dir = PathBuf::from(delta.path.to_string_lossy().trim_end_matches('/'));
    validate_rel_path(&dir)?;
    if exists_no_follow(&workdir.join(&dir).join(".git"))? {
        return Ok(None);
    }
    Ok(Some(dir))
}

/// `files` with each untracked folder entry replaced by the untracked files under it (ignored ones left out), and
/// those folders (repository-relative).
pub(crate) fn expand_untracked_dirs(repo: &Repository, files: &[Delta]) -> Result<(Vec<Delta>, Vec<PathBuf>)> {
    let workdir = ensure_workdir(repo)?;
    let mut out = Vec::with_capacity(files.len());
    let mut dirs = Vec::new();
    for file in files {
        match untracked_dir(workdir, file)? {
            Some(dir) => {
                let inside = crate::status::get_status_paths(repo, std::slice::from_ref(&dir))?;
                out.extend(inside.into_iter().filter(|d| d.change == DeltaChange::Untracked));
                dirs.push(dir);
            }
            None => out.push(file.clone()),
        }
    }
    Ok((out, dirs))
}

/// Removes the empty folders under `dir` and `dir` itself if it ends up empty (`git clean -d` after the files
/// went). Folders that still hold something (ignored files) stay; errors are ignored for the same reason.
fn remove_empty_dirs(dir: &Path) {
    if let Ok(read) = std::fs::read_dir(dir) {
        for item in read.flatten() {
            if item.file_type().is_ok_and(|t| t.is_dir()) {
                remove_empty_dirs(&item.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Stages the given files (see the module docs).
pub fn stage_files(repo: &Repository, files: &[Delta]) -> Result<()> {
    let (files, _) = expand_untracked_dirs(repo, files)?;
    let files = files.as_slice();
    let workdir = ensure_workdir(repo)?;
    let mut index = repo.index().map_err(git_error)?;
    index.read(false).map_err(git_error)?;
    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        let of_file = delta_paths(file)?;
        refuse_conflicts(&index, file, &of_file)?;
        paths.extend(of_file);
    }
    let filtered = crate::filters::clean(repo, paths.iter().copied())?;
    for path in paths {
        if let Some(cleaned) = filtered.get(path) {
            let existing = index.get_path(path, 0).map(|e| e.mode);
            index.add(&cleaned.entry(path, existing)?).map_err(git_error)?;
        } else if exists_no_follow(&workdir.join(path))? {
            index.add_path(path).map_err(git_error)?;
        } else if index.get_path(path, 0).is_some() {
            index.remove_path(path).map_err(git_error)?;
        }
    }
    index.write().map_err(git_error)
}

/// Unstages the given files (see the module docs). Works on an unborn HEAD.
pub fn unstage_files(repo: &Repository, files: &[Delta]) -> Result<()> {
    ensure_workdir(repo)?;
    let mut head_index = git2::Index::new().map_err(git_error)?;
    if let Some(head) = head_commit(repo)? {
        head_index.read_tree(&head.tree().map_err(git_error)?).map_err(git_error)?;
    }
    let mut index = repo.index().map_err(git_error)?;
    index.read(false).map_err(git_error)?;
    for file in files {
        let paths = delta_paths(file)?;
        refuse_conflicts(&index, file, &paths)?;
        for path in paths {
            match head_index.get_path(path, 0) {
                Some(entry) => index.add(&entry).map_err(git_error)?,
                None if index.get_path(path, 0).is_some() => index.remove_path(path).map_err(git_error)?,
                None => {}
            }
        }
    }
    index.write().map_err(git_error)
}

/// Discards working-tree changes of the given files (see the module docs).
pub fn discard_files(repo: &Repository, files: &[Delta]) -> Result<()> {
    let (files, dirs) = expand_untracked_dirs(repo, files)?;
    let files = files.as_slice();
    let workdir = ensure_workdir(repo)?.to_path_buf();
    let mut index = repo.index().map_err(git_error)?;
    index.read(false).map_err(git_error)?;
    let mut restore: Vec<PathBuf> = Vec::new();
    for file in files {
        let paths = delta_paths(file)?;
        refuse_conflicts(&index, file, &paths)?;
        for path in paths {
            if index.get_path(path, 0).is_some() {
                restore.push(path.to_path_buf());
            } else {
                remove_worktree_file(&workdir.join(path))?;
            }
        }
    }
    for dir in &dirs {
        remove_empty_dirs(&workdir.join(dir));
    }
    if restore.is_empty() {
        return Ok(());
    }
    let mut checkout = CheckoutBuilder::new();
    checkout.force().disable_pathspec_match(true).update_index(false);
    for path in &restore {
        checkout.path(path.as_path());
    }
    repo.checkout_index(Some(&mut index), Some(&mut checkout)).map_err(git_error)?;
    refresh_index_stat(repo, &restore);
    Ok(())
}

/// Records the current size and time of `paths` in the index where their content matches it (`git update-index
/// --refresh`) or is what a checkout writes for it (as `git checkout` does; see [`crate::untouched`]). A discard can write a file with another size than the index has, for example CRLF instead of LF
/// with `core.autocrlf`, and the status reports a different size as modified without comparing the content. The
/// discard itself is done by then, so a failure (the index is locked) is only logged.
fn refresh_index_stat(repo: &Repository, paths: &[PathBuf]) {
    let Some(workdir) = repo.workdir() else { return };
    let refresh = || -> std::result::Result<(), git2::Error> {
        let mut index = repo.index()?;
        index.read(false)?;
        let gix_repo = repo.gix().map_err(|e| git2::Error::from_str(&e.to_string()))?;
        let mut untouched = Untouched::new(&gix_repo);
        let mut last = None;
        for path in paths {
            let Some(mut before) = index.get_path(path, 0) else { continue };
            // Adding hashes the file through the filters; anything but the same content must not end up staged.
            let same = index.add_path(path).is_ok()
                && index
                    .get_path(path, 0)
                    .is_some_and(|after| after.id == before.id && after.mode == before.mode);
            if !same {
                let as_written = gix::ObjectId::try_from(before.id.as_bytes()).is_ok_and(|id| untouched.check(before.path.as_bstr(), &id));
                if as_written && let Ok(meta) = std::fs::symlink_metadata(workdir.join(path)) {
                    crate::filters::set_stat(&mut before, &meta);
                    last = Some(meta);
                }
                index.add(&before)?;
            }
        }
        // libgit2 would store these files in another form too, so it must not compare their content.
        if let Some(meta) = &last {
            crate::filters::wait_to_be_newer(meta);
        }
        index.write()
    };
    if let Err(err) = refresh() {
        tracing::warn!("could not refresh the index after a discard: {err}");
    }
}
