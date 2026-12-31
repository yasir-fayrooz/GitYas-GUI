//! External filters (Git LFS and others) and client-side hooks, which libgit2 ignores; the `git` CLI is the oracle.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test crate: helpers outside #[test] fns too

mod worktree_support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use git2::Repository;
use gityas_core::GitYasError;
use gityas_core::models::DeltaChange;
use gityas_git::remote::{NoCredentials, RemoteContext, push_branch};
use gityas_git::status::get_status;
use gityas_git::{branches, commits, filters, stash, worktree};
use worktree_support::{TestRepo, delta, git_ok, hunk_refs, sig};

/// `*.up` is stored in capitals and lower case in the working tree.
fn filtered_repo() -> TestRepo {
    let repo = TestRepo::init();
    repo.git(&["config", "filter.caps.clean", "tr a-z A-Z"]);
    repo.git(&["config", "filter.caps.smudge", "tr A-Z a-z"]);
    repo.git(&["config", "filter.caps.required", "true"]);
    repo.write(".gitattributes", "*.up filter=caps\n");
    repo.write("a.up", "one\n");
    repo.write("plain.txt", "plain\n");
    repo.commit_all("one");
    repo
}

/// Runs `op` the way the engine does: files it leaves in their stored form are converted afterwards.
fn writing<T>(repo: &mut Repository, op: impl FnOnce(&mut Repository) -> T) -> T {
    let stashed = filters::stashed_files(repo, 0).unwrap();
    let started = SystemTime::now();
    let out = op(repo);
    assert_eq!(filters::restore_filtered(repo, started, &stashed).unwrap(), vec![]);
    out
}

fn assert_clean(repo: &TestRepo) {
    let state = get_status(&repo.open()).unwrap();
    assert!(state.staged.is_empty() && state.unstaged.is_empty(), "{state:?}");
    assert_eq!(repo.porcelain(), Vec::<String>::new());
}

#[test]
fn staging_stores_what_the_filter_makes_of_the_file() {
    let repo = filtered_repo();
    repo.write("a.up", "one\ntwo\n");
    repo.write("dir/new.up", "new\n");
    let git = repo.open();
    let files = [delta("a.up", DeltaChange::Modified), delta("dir/new.up", DeltaChange::Untracked)];
    worktree::stage_files(&git, &files).unwrap();
    assert_eq!(repo.git(&["show", ":a.up"]), "ONE\nTWO\n");
    assert_eq!(repo.git(&["show", ":dir/new.up"]), "NEW\n");
    assert_eq!(repo.porcelain(), ["A  dir/new.up", "M  a.up"]);
    assert!(get_status(&git).unwrap().unstaged.is_empty());
}

#[test]
fn a_failing_required_filter_stages_nothing() {
    let repo = filtered_repo();
    repo.git(&["config", "filter.caps.clean", "false"]);
    repo.write("a.up", "changed\n");
    let err = worktree::stage_files(&repo.open(), &[delta("a.up", DeltaChange::Modified)]).unwrap_err();
    assert!(err.to_string().contains("a.up"), "{err}");
    assert_eq!(repo.git(&["show", ":a.up"]), "ONE\n");
}

#[test]
fn checkout_discard_and_reset_leave_the_real_files() {
    let repo = filtered_repo();
    repo.git(&["checkout", "-q", "-b", "other"]);
    repo.write("a.up", "other\n");
    repo.write("b.up", "bee\n");
    repo.commit_all("two");
    let mut git = repo.open();

    writing(&mut git, |g| branches::checkout_branch(g, "refs/heads/main").unwrap());
    assert_eq!(repo.read("a.up"), b"one\n");
    assert_clean(&repo);
    // And back, over files whose size and time are now the real ones.
    writing(&mut git, |g| branches::checkout_branch(g, "refs/heads/other").unwrap());
    assert_eq!((repo.read("a.up"), repo.read("b.up")), (b"other\n".to_vec(), b"bee\n".to_vec()));
    assert_clean(&repo);

    repo.write("a.up", "mess\n");
    writing(&mut git, |g| {
        worktree::discard_files(g, &[delta("a.up", DeltaChange::Modified)]).unwrap();
    });
    assert_eq!(repo.read("a.up"), b"other\n");
    assert_clean(&repo);
}

/// libgit2 compares the content of files that are not older than the index, without the filter, and would refuse the
/// next checkout. Coarse file times (Linux) make them equal when the index is written right after the file.
#[test]
fn restored_files_are_older_than_the_index() {
    let repo = filtered_repo();
    repo.git(&["checkout", "-q", "-b", "other"]);
    repo.write("a.up", "other\n");
    repo.commit_all("two");
    let mut git = repo.open();
    let modified = |path: &str| std::fs::metadata(repo.path().join(path)).unwrap().modified().unwrap();
    for branch in ["refs/heads/main", "refs/heads/other"].repeat(5) {
        writing(&mut git, |g| branches::checkout_branch(g, branch).unwrap());
        let gap = modified(".git/index").duration_since(modified("a.up")).unwrap();
        assert!(gap >= Duration::from_millis(5), "{gap:?}");
    }
}

#[test]
fn a_file_that_cannot_be_converted_is_reported_and_stays_unchanged() {
    let repo = filtered_repo();
    repo.git(&["checkout", "-q", "-b", "other"]);
    repo.write("a.up", "other\n");
    repo.commit_all("two");
    repo.git(&["config", "filter.caps.smudge", "false"]);
    let git = repo.open();
    let started = SystemTime::now();
    branches::checkout_branch(&git, "refs/heads/main").unwrap();
    let failed = filters::restore_filtered(&git, started, &[]).unwrap();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].0, Path::new("a.up"));
    assert_eq!(repo.read("a.up"), b"ONE\n");
}

#[test]
fn stashes_hold_the_stored_form_and_give_the_file_back() {
    let repo = filtered_repo();
    let mut git = repo.open();
    for selected in [true, false] {
        repo.write("a.up", "stash me\n");
        repo.write("plain.txt", "plain too\n");
        let files = [delta("a.up", DeltaChange::Modified), delta("plain.txt", DeltaChange::Modified)];
        writing(&mut git, |g| {
            if selected {
                worktree::stash_files(g, &sig(), &files, None, false).unwrap();
            } else {
                worktree::create_stash(g, &sig(), None, false).unwrap().unwrap();
            }
        });
        assert_eq!(repo.read("a.up"), b"one\n");
        assert_eq!(repo.git(&["show", "stash@{0}:a.up"]), "STASH ME\n");
        assert_clean(&repo);
        writing(&mut git, |g| stash::pop_stash(g, 0).unwrap());
        assert_eq!(repo.read("a.up"), b"stash me\n");
        assert_eq!(repo.read("plain.txt"), b"plain too\n");
        repo.git(&["checkout", "-q", "--", "."]);
    }
}

#[test]
fn hunks_of_filtered_files_are_refused() {
    let repo = filtered_repo();
    repo.write("a.up", "one\ntwo\n");
    let git = repo.open();
    let file = delta("a.up", DeltaChange::Modified);
    let hunk = hunk_refs(&git, &file, false).remove(0);
    for result in [worktree::stage_hunk(&git, &file, &hunk), worktree::discard_hunk(&git, &file, &hunk)] {
        assert!(
            matches!(&result, Err(GitYasError::InvalidInput(m)) if m.contains("whole file")),
            "{result:?}"
        );
    }
}

/// The real thing, where it is installed (Git for Windows ships it): pointers are committed, `pre-push` uploads the
/// file, and a clone that only has the pointers gets the content on checkout.
#[test]
fn git_lfs_round_trip() {
    if !std::process::Command::new("git")
        .args(["lfs", "version"])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipped: git-lfs is not installed");
        return;
    }
    let repo = TestRepo::init();
    let remote = tempfile::tempdir().unwrap();
    git_ok(remote.path(), &["init", "-q", "--bare"]);
    repo.git(&["remote", "add", "origin", remote.path().to_str().unwrap()]);
    repo.git(&["lfs", "install", "--local"]);
    repo.git(&["lfs", "track", "*.bin"]);
    let content = vec![7_u8; 50_000];
    repo.write("big.bin", &content);
    let mut git = repo.open();
    let files = [
        delta(".gitattributes", DeltaChange::Untracked),
        delta("big.bin", DeltaChange::Untracked),
    ];
    worktree::stage_files(&git, &files).unwrap();
    commits::commit_staged_files(&mut git, &sig(), "lfs", None).unwrap();
    assert!(repo.git(&["show", "HEAD:big.bin"]).starts_with("version https://git-lfs"));
    assert_clean(&repo);

    push_branch(&git, "refs/heads/main", None, &RemoteContext::new(&NoCredentials)).unwrap();
    let clone = tempfile::tempdir().unwrap();
    git_ok(clone.path(), &["clone", "-q", remote.path().to_str().unwrap(), "c"]);
    let clone = clone.path().join("c");
    git_ok(&clone, &["lfs", "install", "--local"]);
    git_ok(&clone, &["lfs", "pull"]);
    assert_eq!(std::fs::read(clone.join("big.bin")).unwrap(), content, "the push uploaded the file");

    // Switching away and back.
    repo.git(&["checkout", "-q", "--orphan", "empty"]);
    repo.git(&["rm", "-rfq", "."]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "empty"]);
    writing(&mut git, |g| branches::checkout_branch(g, "refs/heads/main").unwrap());
    assert_eq!(repo.read("big.bin"), content);
    assert_clean(&repo);
}

fn hook(repo: &TestRepo, name: &str, script: &str) {
    let path = repo.path().join(".git/hooks").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn staged_change(repo: &TestRepo) -> Repository {
    repo.write("a.txt", "changed\n");
    repo.git(&["add", "a.txt"]);
    repo.open()
}

#[test]
fn a_failing_pre_commit_hook_stops_the_commit_and_says_why() {
    let repo = TestRepo::with_commit();
    hook(&repo, "pre-commit", "echo 'lint: a.txt is wrong'; exit 1");
    let before = repo.rev("HEAD");
    let err = commits::commit_staged_files(&mut staged_change(&repo), &sig(), "no", None).unwrap_err();
    assert!(
        matches!(&err, GitYasError::Git(m) if m.contains("pre-commit") && m.contains("lint: a.txt is wrong")),
        "{err:?}"
    );
    assert_eq!(repo.rev("HEAD"), before);
    assert_eq!(repo.porcelain(), ["M  a.txt"]);
}

#[test]
fn hooks_can_change_what_is_committed_and_the_message() {
    let repo = TestRepo::with_commit();
    // From the configured directory, as husky and others set it up.
    repo.git(&["config", "core.hooksPath", ".git/hooks"]);
    hook(&repo, "pre-commit", "echo formatted > a.txt; git add a.txt");
    hook(&repo, "prepare-commit-msg", "echo \"kind: $2\" >> \"$1\"");
    hook(&repo, "commit-msg", "grep -q subject \"$1\" && echo checked >> \"$1\"");
    hook(&repo, "post-commit", "git rev-parse HEAD > .git/seen; exit 1");
    let oid = commits::commit_staged_files(&mut staged_change(&repo), &sig(), "subject", None).unwrap();
    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "formatted\n");
    assert_eq!(repo.git(&["log", "-1", "--format=%B"]).trim(), "subject\nkind: message\nchecked");
    assert_eq!(String::from_utf8(repo.read(".git/seen")).unwrap().trim(), oid.to_string());
    assert_eq!(repo.porcelain(), Vec::<String>::new());

    hook(&repo, "pre-commit", "exit 0");
    let err = commits::commit_staged_files(&mut staged_change(&repo), &sig(), "other", None).unwrap_err();
    assert!(matches!(&err, GitYasError::Git(m) if m.contains("commit-msg")), "{err:?}");
}

#[test]
fn a_stuck_hook_can_be_cancelled() {
    let repo = TestRepo::with_commit();
    hook(&repo, "pre-commit", "echo started > .git/started; sleep 30");
    let before = repo.rev("HEAD");
    let mut git = staged_change(&repo);
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !repo.path().join(".git/started").exists() && started.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(20));
            }
            cancel.store(true, Ordering::SeqCst);
        });
        commits::commit_staged_files_cancellable(&mut git, &sig(), "never", None, Some(&cancel))
    });
    assert_eq!(result.err(), Some(GitYasError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(25), "{:?}", started.elapsed());
    assert_eq!(repo.rev("HEAD"), before);
}

#[test]
fn pre_push_sees_the_update_and_can_refuse_it() {
    let repo = TestRepo::with_commit();
    let remote = tempfile::tempdir().unwrap();
    git_ok(remote.path(), &["init", "-q", "--bare"]);
    repo.git(&["remote", "add", "origin", remote.path().to_str().unwrap()]);
    let git = repo.open();
    let ctx = RemoteContext::new(&NoCredentials);
    hook(&repo, "pre-push", "echo \"$1\" > .git/args; cat > .git/input; exit 1");
    let err = push_branch(&git, "refs/heads/main", None, &ctx).unwrap_err();
    assert!(matches!(&err, GitYasError::Git(m) if m.contains("pre-push")), "{err:?}");
    assert_eq!(git_ok(remote.path(), &["for-each-ref"]), "", "nothing was pushed");
    assert_eq!(repo.read(".git/args"), b"origin\n");
    let zero = "0".repeat(40);
    let line = format!("refs/heads/main {} refs/heads/main {zero}\n", repo.rev("HEAD"));
    assert_eq!(String::from_utf8(repo.read(".git/input")).unwrap(), line);

    hook(&repo, "pre-push", "exit 0");
    push_branch(&git, "refs/heads/main", None, &ctx).unwrap();
    assert_eq!(git_ok(remote.path(), &["rev-parse", "main"]).trim(), repo.rev("HEAD"));
}
