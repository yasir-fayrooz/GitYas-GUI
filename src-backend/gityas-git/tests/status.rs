//! Status: every delta kind maps, renames, untracked recursion, conflicts once, submodules,
//! ignored excluded, deterministic order; `git status --porcelain` as the oracle.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test crate: helpers outside #[test] fns too

mod worktree_support;

use std::collections::BTreeMap;
use std::path::PathBuf;

use gityas_core::GitYasError;
use gityas_core::models::{Delta, DeltaChange, FileState};
use gityas_git::status::{delta_change, get_status};
use worktree_support::{TestRepo, delta, renamed};

fn code(change: DeltaChange) -> char {
    match change {
        DeltaChange::Added => 'A',
        DeltaChange::Deleted => 'D',
        DeltaChange::Modified => 'M',
        DeltaChange::Renamed => 'R',
        DeltaChange::Copied => 'C',
        DeltaChange::Typechange => 'T',
        DeltaChange::Conflicted => 'U',
        DeltaChange::Untracked => '?',
        DeltaChange::Ignored => '!',
        DeltaChange::Unreadable => 'X',
    }
}

/// Renders our `FileState` like `git status --porcelain=v1` (see `TestRepo::porcelain`).
fn as_porcelain(state: &FileState) -> Vec<String> {
    let mut rows: BTreeMap<PathBuf, (char, char, Option<PathBuf>)> = BTreeMap::new();
    for d in &state.staged {
        let e = rows.entry(d.path.clone()).or_insert((' ', ' ', None));
        e.0 = code(d.change);
        e.2 = d.old_path.clone();
    }
    for d in &state.unstaged {
        let e = rows.entry(d.path.clone()).or_insert((' ', ' ', None));
        match d.change {
            DeltaChange::Untracked => *e = ('?', '?', None),
            DeltaChange::Conflicted => *e = ('U', 'U', None),
            other => e.1 = code(other),
        }
    }
    let mut out: Vec<String> = rows
        .into_iter()
        .map(|(path, (x, y, old))| match old {
            Some(old) => format!("{x}{y} {} <- {}", path.display(), old.display()),
            None => format!("{x}{y} {}", path.display()),
        })
        .collect();
    out.sort();
    out
}

#[test]
fn status_matches_git_porcelain_for_mixed_changes() {
    let repo = TestRepo::init();
    for f in ["mod.txt", "del.txt", "staged_del.txt", "both.txt", "old_name.txt"] {
        repo.write(f, format!("content of {f}\nwith a few lines\nso renames are detected\n"));
    }
    repo.write(".gitignore", "*.log\nbuild/\n");
    repo.commit_all("base");
    repo.write("mod.txt", "changed\n");
    repo.remove("del.txt");
    repo.git(&["rm", "-q", "staged_del.txt"]);
    repo.write("both.txt", "staged\n");
    repo.git(&["add", "both.txt"]);
    repo.write("both.txt", "staged then unstaged\n");
    repo.git(&["mv", "old_name.txt", "new_name.txt"]);
    repo.write("added.txt", "added\n");
    repo.git(&["add", "added.txt"]);
    repo.write("untracked/deep/dir/file.txt", "u\n");
    repo.write("top_untracked.txt", "u\n");
    repo.write("ignored.log", "ignored\n");
    repo.write("build/out.bin", "ignored\n");

    let state = get_status(&repo.open()).unwrap();
    assert_eq!(as_porcelain(&state), repo.porcelain());
    assert!(state.unstaged.iter().all(|d| d.change != DeltaChange::Ignored), "ignored excluded");
    assert!(
        state
            .unstaged
            .contains(&delta("untracked/deep/dir/file.txt", DeltaChange::Untracked)),
        "dirs recursed"
    );
    assert!(state.staged.contains(&renamed("old_name.txt", "new_name.txt")));
}

#[test]
fn status_is_sorted_by_path() {
    let repo = TestRepo::with_commit();
    for f in ["z.txt", "B.txt", "a/b.txt", "a.txt2", "_x"] {
        repo.write(f, "x");
    }
    let state = get_status(&repo.open()).unwrap();
    let paths: Vec<&PathBuf> = state.unstaged.iter().map(|d| &d.path).collect();
    let mut sorted = paths.clone();
    sorted.sort_by(|a, b| a.as_os_str().as_encoded_bytes().cmp(b.as_os_str().as_encoded_bytes()));
    assert_eq!(paths, sorted);
}

#[cfg(unix)]
#[test]
fn bug6_typechange_does_not_abort_status() {
    let repo = TestRepo::with_commit();
    repo.write("b.txt", "b\n");
    repo.commit_all("b");
    repo.remove("b.txt");
    std::os::unix::fs::symlink("a.txt", repo.path().join("b.txt")).unwrap();
    repo.write("other.txt", "still listed\n");
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(
        state.unstaged,
        vec![delta("b.txt", DeltaChange::Typechange), delta("other.txt", DeltaChange::Untracked)]
    );
    assert_eq!(as_porcelain(&state), repo.porcelain());
    // staged typechange too
    repo.git(&["add", "b.txt"]);
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(state.staged, vec![delta("b.txt", DeltaChange::Typechange)]);
}

#[test]
fn bug6_every_libgit2_delta_kind_maps() {
    use git2::Delta as D;
    for kind in [
        D::Added,
        D::Deleted,
        D::Modified,
        D::Renamed,
        D::Copied,
        D::Ignored,
        D::Untracked,
        D::Typechange,
        D::Unreadable,
        D::Conflicted,
    ] {
        assert!(delta_change(kind).is_some(), "{kind:?}");
    }
    assert_eq!(delta_change(D::Unmodified), None);
}

#[cfg(unix)]
#[test]
fn bug6_unreadable_file_does_not_abort_status() {
    use std::os::unix::fs::PermissionsExt;
    let repo = TestRepo::with_commit();
    repo.write("secret.txt", "x");
    std::fs::set_permissions(repo.path().join("secret.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
    repo.write("visible.txt", "y");
    let result = get_status(&repo.open());
    std::fs::set_permissions(repo.path().join("secret.txt"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let state = result.unwrap();
    assert!(state.unstaged.contains(&delta("visible.txt", DeltaChange::Untracked)), "{state:?}");
    assert!(
        state.unstaged.iter().any(|d| d.path == std::path::Path::new("secret.txt")),
        "{state:?}"
    );
}

#[test]
fn conflicted_file_listed_once_in_unstaged() {
    let repo = TestRepo::init();
    repo.write("c.txt", "base\n");
    repo.write("d.txt", "base\n");
    repo.commit_all("base");
    repo.git(&["checkout", "-qb", "other"]);
    repo.write("c.txt", "theirs\n");
    repo.write("clean.txt", "from other\n");
    repo.commit_all("theirs");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("c.txt", "ours\n");
    repo.commit_all("ours");
    assert!(!repo.git_try(&["merge", "other"]).status.success());
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(state.unstaged, vec![delta("c.txt", DeltaChange::Conflicted)]);
    assert_eq!(state.staged, vec![delta("clean.txt", DeltaChange::Added)]);
    assert_eq!(as_porcelain(&state), repo.porcelain());
}

#[test]
fn workdir_rename_detected_index_to_workdir() {
    let repo = TestRepo::init();
    repo.write("old.txt", "line\n".repeat(20));
    repo.commit_all("base");
    std::fs::rename(repo.path().join("old.txt"), repo.path().join("new.txt")).unwrap();
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(state.unstaged, vec![renamed("old.txt", "new.txt")]);
}

#[test]
fn status_on_unborn_repo() {
    let repo = TestRepo::init();
    repo.write("a.txt", "a");
    repo.write("b.txt", "b");
    repo.git(&["add", "a.txt"]);
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(state.staged, vec![delta("a.txt", DeltaChange::Added)]);
    assert_eq!(state.unstaged, vec![delta("b.txt", DeltaChange::Untracked)]);
}

#[test]
fn status_on_bare_repo_is_a_clear_error() {
    let src = TestRepo::with_commit();
    let bare = tempfile::tempdir().unwrap();
    worktree_support::git_ok(bare.path(), &["clone", "-q", "--bare", src.path().to_str().unwrap(), "."]);
    let err = get_status(&git2::Repository::open(bare.path()).unwrap()).unwrap_err();
    assert!(matches!(err, GitYasError::InvalidInput(ref m) if m.contains("bare")), "{err:?}");
}

#[test]
fn clean_repo_has_empty_status() {
    let repo = TestRepo::with_commit();
    assert_eq!(get_status(&repo.open()).unwrap(), FileState::default());
}

#[test]
fn deltas_never_have_empty_paths() {
    let repo = TestRepo::with_commit();
    repo.remove("a.txt");
    repo.write("n", "n");
    let state = get_status(&repo.open()).unwrap();
    let all: Vec<&Delta> = state.staged.iter().chain(&state.unstaged).collect();
    assert!(!all.is_empty());
    assert!(all.iter().all(|d| !d.path.as_os_str().is_empty()));
}

/// Tool installers link `.claude/skills/x -> .agents/skills/x` with NTFS junctions. Git for Windows walks them as
/// directories; libgit2 alone reported the junction as untracked and every tracked file under it as deleted.
#[cfg(windows)]
#[test]
fn junction_with_tracked_files_is_walked_like_git_for_windows() {
    let repo = TestRepo::init();
    repo.write(".gitignore", "real/\n*.log\n");
    repo.write("skills/x/same.txt", "same\n");
    repo.write("skills/x/sub/changed.txt", "before\n");
    repo.write("skills/x/gone.txt", "gone\n");
    repo.commit_all("base");

    let real = repo.path().join("real/x");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::rename(repo.path().join("skills/x"), &real).unwrap();
    let win = |p: std::path::PathBuf| p.to_string_lossy().replace('/', r"\");
    let mklink = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(win(repo.path().join("skills").join("x")))
        .arg(win(real))
        .output()
        .unwrap();
    assert!(mklink.status.success(), "{mklink:?}");
    repo.write("real/x/sub/changed.txt", "after\n");
    repo.remove("real/x/gone.txt");
    repo.write("real/x/new.txt", "new\n");
    repo.write("real/x/noise.log", "ignored\n");

    let state = get_status(&repo.open()).unwrap();
    assert_eq!(as_porcelain(&state), repo.porcelain());
    assert_eq!(
        state.unstaged,
        vec![
            delta("skills/x/gone.txt", DeltaChange::Deleted),
            delta("skills/x/new.txt", DeltaChange::Untracked),
            delta("skills/x/sub/changed.txt", DeltaChange::Modified),
        ]
    );

    gityas_git::worktree::stage_files(&repo.open(), &state.unstaged).unwrap();
    let state = get_status(&repo.open()).unwrap();
    assert!(state.unstaged.is_empty(), "{state:?}");
    assert_eq!(as_porcelain(&state), repo.porcelain());
}

// --- Large untracked folders are listed as one entry ---------------------------------------------------------------

use gityas_git::status::UNTRACKED_DIR_LIMIT;

fn fill(repo: &TestRepo, dir: &str, files: usize) {
    for i in 0..files {
        repo.write(format!("{dir}/f{i}.txt"), "x\n");
    }
}

fn unstaged_paths(state: &FileState) -> Vec<String> {
    state.unstaged.iter().map(|d| d.path.to_string_lossy().replace('\\', "/")).collect()
}

#[test]
fn untracked_folder_over_the_limit_is_one_entry() {
    let repo = TestRepo::with_commit();
    fill(&repo, "big", UNTRACKED_DIR_LIMIT + 1);
    fill(&repo, "small", 3);
    fill(&repo, "exact", UNTRACKED_DIR_LIMIT);
    let state = get_status(&repo.open()).unwrap();
    let paths = unstaged_paths(&state);
    assert!(paths.contains(&"big/".to_owned()), "{paths:?}");
    assert!(!paths.iter().any(|p| p.starts_with("big/f")), "big/ is not listed file by file");
    assert_eq!(paths.iter().filter(|p| p.starts_with("small/")).count(), 3);
    assert_eq!(paths.iter().filter(|p| p.starts_with("exact/")).count(), UNTRACKED_DIR_LIMIT);
    let big = state.unstaged.iter().find(|d| d.path.to_string_lossy() == "big/").unwrap();
    assert_eq!(big.change, DeltaChange::Untracked);
    assert!(big.is_untracked_dir());
}

#[test]
fn outermost_untracked_folder_is_the_entry() {
    let repo = TestRepo::with_commit();
    repo.write("tracked/keep.txt", "k\n");
    repo.commit_all("tracked dir");
    fill(&repo, "old-app", 2);
    fill(&repo, "old-app/target/debug", UNTRACKED_DIR_LIMIT + 10);
    fill(&repo, "tracked/out", UNTRACKED_DIR_LIMIT + 1);
    let paths = unstaged_paths(&get_status(&repo.open()).unwrap());
    assert_eq!(
        paths,
        ["old-app/", "tracked/out/"],
        "like git status: the outermost untracked folder, also inside tracked folders"
    );
}

#[test]
fn ignored_files_do_not_count_towards_the_limit() {
    let repo = TestRepo::init();
    repo.write(".gitignore", "*.o\n");
    repo.commit_all("ignore");
    for i in 0..(UNTRACKED_DIR_LIMIT + 50) {
        repo.write(format!("obj/f{i}.o"), "o\n");
    }
    fill(&repo, "obj", 2);
    let paths = unstaged_paths(&get_status(&repo.open()).unwrap());
    assert_eq!(paths, ["obj/f0.txt", "obj/f1.txt"]);
}

#[test]
fn folder_removed_from_the_index_is_not_grouped() {
    let repo = TestRepo::with_commit();
    fill(&repo, "committed", UNTRACKED_DIR_LIMIT + 1);
    repo.commit_all("oops, committed a build folder");
    repo.git(&["rm", "-r", "-q", "--cached", "committed"]);
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(state.staged.len(), UNTRACKED_DIR_LIMIT + 1, "every staged deletion is shown");
    assert_eq!(state.unstaged.len(), UNTRACKED_DIR_LIMIT + 1, "and every untracked file");
    assert!(
        state
            .unstaged
            .iter()
            .all(|d| d.change == DeltaChange::Untracked && !d.is_untracked_dir())
    );
}

#[test]
fn grouped_folder_can_be_staged_and_discarded() {
    let repo = TestRepo::init();
    repo.write(".gitignore", "*.keep\n");
    repo.commit_all("ignore");
    fill(&repo, "big/inner", UNTRACKED_DIR_LIMIT + 1);
    repo.write("big/inner/local.keep", "ignored, survives a discard\n");
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(unstaged_paths(&state), ["big/"]);

    gityas_git::worktree::discard_files(&repo.open(), &state.unstaged).unwrap();
    assert!(get_status(&repo.open()).unwrap().is_clean());
    assert!(
        repo.path().join("big/inner/local.keep").exists(),
        "ignored files are kept, like git clean -d"
    );
    assert!(!repo.path().join("big/inner/f0.txt").exists());

    fill(&repo, "big/inner", UNTRACKED_DIR_LIMIT + 1);
    let state = get_status(&repo.open()).unwrap();
    gityas_git::worktree::stage_files(&repo.open(), &state.unstaged).unwrap();
    let state = get_status(&repo.open()).unwrap();
    assert!(state.unstaged.is_empty(), "{:?}", unstaged_paths(&state));
    assert_eq!(state.staged.len(), UNTRACKED_DIR_LIMIT + 1, "every file, ignored ones left out");
}

#[test]
fn discarding_a_grouped_folder_removes_the_emptied_folders() {
    let repo = TestRepo::with_commit();
    fill(&repo, "out/a/b", UNTRACKED_DIR_LIMIT + 1);
    repo.write("out/a/c/empty-after-discard.txt", "x\n");
    let state = get_status(&repo.open()).unwrap();
    assert_eq!(unstaged_paths(&state), ["out/"]);
    gityas_git::worktree::discard_files(&repo.open(), &state.unstaged).unwrap();
    assert!(!repo.path().join("out").exists());
}

#[test]
fn changes_beside_a_grouped_folder_are_all_listed() {
    let repo = TestRepo::init();
    for f in [
        "top.txt",
        "gone.txt",
        "staged_gone.txt",
        "tracked/a.txt",
        "tracked/b.txt",
        "tracked/deep/c.txt",
    ] {
        repo.write(f, format!("{f}\n"));
    }
    repo.commit_all("base");
    fill(&repo, "tracked/out", UNTRACKED_DIR_LIMIT + 1);
    fill(&repo, "big", UNTRACKED_DIR_LIMIT + 1);
    repo.remove("gone.txt");
    repo.remove("tracked/a.txt");
    repo.git(&["rm", "-q", "staged_gone.txt"]);
    repo.git(&["rm", "-q", "--cached", "tracked/deep/c.txt"]);
    repo.write("tracked/b.txt", "changed\n");
    repo.write("tracked/new.txt", "new\n");
    repo.write("new_top.txt", "new\n");
    repo.git(&["mv", "top.txt", "tracked/moved.txt"]);

    let state = get_status(&repo.open()).unwrap();
    let grouped: Vec<String> = state
        .unstaged
        .iter()
        .filter(|d| d.is_untracked_dir())
        .map(|d| d.path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(grouped, ["big/", "tracked/out/"]);
    let ours: Vec<String> = as_porcelain(&state).into_iter().filter(|r| !r.ends_with('/')).collect();
    let git: Vec<String> = repo
        .porcelain()
        .into_iter()
        .filter(|r| !r.starts_with("?? big/") && !r.starts_with("?? tracked/out/"))
        // `as_porcelain` keeps one row per path; the staged deletion is checked below.
        .filter(|r| r != "D  tracked/deep/c.txt")
        .collect();
    assert_eq!(ours, git);
    assert!(state.staged.contains(&delta("tracked/deep/c.txt", DeltaChange::Deleted)));
}

/// Keeps `path` unreadable for other opens until dropped, as another program holding it would.
#[cfg(windows)]
fn lock_file(path: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
}

#[cfg(windows)]
#[test]
fn locked_files_are_listed_and_do_not_hide_the_others() {
    let repo = TestRepo::init();
    for f in ["locked.txt", "locked_staged.txt", "locked_same.txt", "other.txt", "old.txt"] {
        repo.write(f, format!("{f}\nsome content\n"));
    }
    repo.commit_all("base");
    repo.write("locked_staged.txt", "staged\n");
    repo.git(&["add", "locked_staged.txt"]);
    repo.write("locked_staged.txt", "staged and changed\n");
    repo.write("locked.txt", "changed\n");
    repo.write("other.txt", "changed too\n");
    repo.write("new.txt", "new\n");
    repo.write("dir/locked_new.txt", "new and locked\n");
    repo.remove("old.txt");
    let expected = repo.porcelain();
    assert_eq!(expected.len(), 6, "{expected:?}");

    let names = ["locked.txt", "locked_staged.txt", "locked_same.txt", "dir/locked_new.txt"];
    let locks: Vec<_> = names.iter().map(|f| lock_file(&repo.path().join(f))).collect();
    let git = repo.open();
    let state = get_status(&git).unwrap();
    assert_eq!(as_porcelain(&state), expected);
    let some = [PathBuf::from("locked.txt"), PathBuf::from("dir")];
    assert_eq!(
        gityas_git::status::get_status_paths(&git, &some).unwrap(),
        [
            delta("dir/locked_new.txt", DeltaChange::Untracked),
            delta("locked.txt", DeltaChange::Modified)
        ]
    );
    drop(locks);
    assert_eq!(as_porcelain(&get_status(&git).unwrap()), expected);
}
