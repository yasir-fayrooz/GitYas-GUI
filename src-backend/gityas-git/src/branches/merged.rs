//! Whether a branch was merged somewhere other than into its upstream or HEAD, for deleting it without a warning.
//!
//! A branch merged on GitHub / GitLab is usually deleted there too. After the next fetch its upstream is gone and
//! the merge is on `origin/main`, while the local `main` may not be pulled yet. With "squash and merge" and "rebase
//! and merge", the branch's own commits are not in the target at all, only their changes are.

use std::collections::{BTreeSet, HashSet};

use git2::{Commit, Diff, ObjectType, Oid, Patch, Repository, Sort, Tree};

/// Most commits of a target that are compared with the branch: a merge is rarely further back.
const MAX_TARGET_COMMITS: usize = 2000;

/// Branches with more commits of their own are not compared commit by commit.
const MAX_BRANCH_COMMITS: usize = 200;

/// Short names of branches that others are usually merged into, for remotes without a recorded default branch.
const MAIN_BRANCHES: [&str; 5] = ["main", "master", "develop", "dev", "trunk"];

/// The commits of `tip` are all on some remote-tracking branch, or its changes are in HEAD or in a remote's main
/// branch (squashed or rebased).
pub(super) fn is_merged_elsewhere(repo: &Repository, tip: Oid) -> Result<bool, git2::Error> {
    let head = repo.head().ok().and_then(|h| h.target());
    let mut remote_tips = HashSet::new();
    // Where a squashed or rebased branch is looked for.
    let mut targets: BTreeSet<Oid> = head.into_iter().collect();
    for reference in repo.references_glob("refs/remotes/*")? {
        // A symbolic `<remote>/HEAD` may point at a branch that is gone.
        let Ok(reference) = reference else { continue };
        let Some(oid) = reference.resolve().ok().and_then(|r| r.target()) else {
            continue;
        };
        remote_tips.insert(oid);
        let short = reference.name_bytes().rsplit(|b| *b == b'/').next().unwrap_or_default();
        if short == b"HEAD" || MAIN_BRANCHES.iter().any(|name| name.as_bytes() == short) {
            targets.insert(oid);
        }
    }

    let mut missing = repo.revwalk()?;
    missing.push(tip)?;
    for oid in &remote_tips {
        missing.hide(*oid)?;
    }
    if missing.next().transpose()?.is_none() {
        return Ok(true);
    }
    let tip = repo.find_commit(tip)?;
    for target in targets {
        if changes_are_in(repo, &tip, &repo.find_commit(target)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `target` holds the changes `tip` made since they diverged.
fn changes_are_in(repo: &Repository, tip: &Commit<'_>, target: &Commit<'_>) -> Result<bool, git2::Error> {
    let base = match repo.merge_base(tip.id(), target.id()) {
        Ok(base) => repo.find_commit(base)?,
        Err(e) if e.code() == git2::ErrorCode::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    // Commits that cancel each other out leave no trace to look for.
    if base.tree_id() == tip.tree_id() {
        return Ok(false);
    }
    // Merging the branch now would change nothing.
    let mut merge = repo.merge_commits(target, tip, None)?;
    if !merge.has_conflicts() && merge.write_tree_to(repo)? == target.tree_id() {
        return Ok(true);
    }

    // The target changed the same lines again since: look for the commit(s) that brought the changes in.
    let squashed = Change::between(repo, Some(&base.tree()?), &tip.tree()?)?;
    let commits = own_changes(repo, tip, target)?;
    let paths: HashSet<&[Vec<u8>]> = commits
        .iter()
        .flatten()
        .chain([&squashed])
        .map(|change| change.paths.as_slice())
        .collect();
    let mut left: Option<HashSet<Oid>> = match &commits {
        Some(commits) => Some(commits.iter().map(|c| c.fingerprint()).collect::<Result<_, _>>()?),
        None => None,
    };
    let squashed_print = squashed.fingerprint()?;
    let mut walk = repo.revwalk()?;
    walk.push(target.id())?;
    walk.hide(tip.id())?;
    for oid in walk.take(MAX_TARGET_COMMITS) {
        let commit = repo.find_commit(oid?)?;
        if commit.parent_count() != 1 {
            continue;
        }
        let change = Change::of(repo, &commit)?;
        if !paths.contains(change.paths.as_slice()) {
            continue;
        }
        let print = change.fingerprint()?;
        if print == squashed_print {
            return Ok(true);
        }
        if let Some(left) = &mut left
            && left.remove(&print)
            && left.is_empty()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What each commit of `tip` that `target` lacks changed. `None` if they cannot be compared one by one: too many, or
/// a merge among them (its conflict resolution would go unnoticed).
fn own_changes<'r>(repo: &'r Repository, tip: &Commit<'_>, target: &Commit<'_>) -> Result<Option<Vec<Change<'r>>>, git2::Error> {
    let mut walk = repo.revwalk()?;
    walk.set_sorting(Sort::TOPOLOGICAL)?;
    walk.push(tip.id())?;
    walk.hide(target.id())?;
    let mut changes = Vec::new();
    for oid in walk {
        let commit = repo.find_commit(oid?)?;
        if commit.parent_count() != 1 || changes.len() == MAX_BRANCH_COMMITS {
            return Ok(None);
        }
        let change = Change::of(repo, &commit)?;
        if !change.paths.is_empty() {
            changes.push(change);
        }
    }
    Ok(Some(changes))
}

/// The difference between two trees.
struct Change<'r> {
    diff: Diff<'r>,
    /// The changed files, in the order of the diff.
    paths: Vec<Vec<u8>>,
}

impl<'r> Change<'r> {
    fn of(repo: &'r Repository, commit: &Commit<'_>) -> Result<Self, git2::Error> {
        Self::between(repo, Some(&commit.parent(0)?.tree()?), &commit.tree()?)
    }

    fn between(repo: &'r Repository, old: Option<&Tree<'_>>, new: &Tree<'_>) -> Result<Self, git2::Error> {
        let diff = repo.diff_tree_to_tree(old, Some(new), None)?;
        let paths = diff
            .deltas()
            .map(|d| d.new_file().path_bytes().unwrap_or_default().to_vec())
            .collect();
        Ok(Self { diff, paths })
    }

    /// Equal for the same change made at different places in a file's history, like `git patch-id`: the changed lines
    /// and their context count, the line numbers do not. Binary files count with their whole content.
    fn fingerprint(&self) -> Result<Oid, git2::Error> {
        let mut text = Vec::new();
        for (i, path) in self.paths.iter().enumerate() {
            let Some(delta) = self.diff.get_delta(i) else { continue };
            text.extend_from_slice(path);
            text.extend_from_slice(
                format!(
                    "\0{:?} {:?} {:?}\n",
                    delta.status(),
                    delta.old_file().mode(),
                    delta.new_file().mode()
                )
                .as_bytes(),
            );
            let patch = Patch::from_diff(&self.diff, i)?.filter(|p| !p.delta().flags().is_binary());
            let Some(patch) = patch else {
                text.extend_from_slice(format!("{} {}\n", delta.old_file().id(), delta.new_file().id()).as_bytes());
                continue;
            };
            for hunk in 0..patch.num_hunks() {
                text.extend_from_slice(b"@@\n");
                for line in 0..patch.num_lines_in_hunk(hunk)? {
                    let line = patch.line_in_hunk(hunk, line)?;
                    text.push(line.origin() as u8);
                    text.extend_from_slice(line.content());
                }
            }
        }
        Oid::hash_object(ObjectType::Blob, &text)
    }
}
