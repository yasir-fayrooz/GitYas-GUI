//! Client-side git hooks (`pre-commit`, `prepare-commit-msg`, `commit-msg`, `post-commit`, `pre-push`), which libgit2
//! never runs. Teams rely on them for checks, and Git LFS uploads its files from `pre-push`: without it a push
//! publishes pointers to files nobody else can download.
//!
//! They run through `git hook run`, so `core.hooksPath`, `#!` lines and the environment work as they do for the git
//! CLI on every platform. A repository without the hook (the usual case) starts no program at all. A hook that cannot
//! be run because git is missing counts as failed: a check must not be skipped silently.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use git2::Repository;
use gityas_core::{GitYasError, Result};

const POLL: Duration = Duration::from_millis(20);

/// Most of a failed hook's output shown to the user (its end: that is where the reason is).
const MAX_OUTPUT: usize = 4000;

/// The hook `name` if the repository has one.
fn find(repo: &Repository, name: &str) -> Option<PathBuf> {
    let configured = repo.config().ok().and_then(|c| c.get_path("core.hooksPath").ok());
    let dir = match configured {
        Some(dir) if dir.is_absolute() => dir,
        Some(dir) => run_dir(repo).join(dir),
        None => repo.commondir().join("hooks"),
    };
    let candidates = [Some(dir.join(name)), cfg!(windows).then(|| dir.join(format!("{name}.exe")))];
    candidates.into_iter().flatten().find(|p| is_runnable(p))
}

#[cfg(unix)]
fn is_runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_runnable(path: &Path) -> bool {
    path.is_file()
}

pub(crate) fn exists(repo: &Repository, name: &str) -> bool {
    find(repo, name).is_some()
}

fn run_dir(repo: &Repository) -> &Path {
    repo.workdir().unwrap_or_else(|| repo.path())
}

/// Runs hook `name` if there is one, with `args` and `stdin`. A non-zero exit is an error carrying the hook's output;
/// setting `cancel` stops it with `Cancelled`.
pub(crate) fn run(repo: &Repository, name: &str, args: &[&str], stdin: Option<&str>, cancel: Option<&AtomicBool>) -> Result<()> {
    if !exists(repo, name) {
        return Ok(());
    }
    let mut command = Command::new(gix::path::env::exe_invocation());
    command
        .current_dir(run_dir(repo))
        // No terminal to ask on, and no editor to open.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", ":")
        .args(["hook", "run", "--ignore-missing"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // git reads the hook's input from a file.
    let input = match stdin {
        Some(text) => {
            let path = repo.path().join(format!("gityas-{name}-{}", std::process::id()));
            std::fs::write(&path, text)?;
            let mut arg = std::ffi::OsString::from("--to-stdin=");
            arg.push(&path);
            command.arg(arg);
            Some(path)
        }
        None => None,
    };
    command.arg(name).arg("--").args(args);
    own_group(&mut command);
    let result = wait(command, name, cancel);
    if let Some(path) = input {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn wait(mut command: Command, name: &str, cancel: Option<&AtomicBool>) -> Result<()> {
    let mut child = command.spawn().map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => GitYasError::Git(format!(
            "this repository has a {name} hook, and running it needs Git, which was not found"
        )),
        _ => GitYasError::Io(format!("cannot run the {name} hook: {err}")),
    })?;
    // `git hook run` sends everything the hook prints to stderr.
    let output = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            // The reader is not joined: something the hook started may keep the pipe open.
            kill_tree(&mut child);
            return Err(GitYasError::Cancelled);
        }
        std::thread::sleep(POLL);
    };
    if status.success() {
        return Ok(());
    }
    let bytes = output.and_then(|reader| reader.join().ok()).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim();
    let text = match text.char_indices().rev().nth(MAX_OUTPUT) {
        Some((start, _)) => format!("…{}", &text[start..]),
        None if text.is_empty() => "it gave no reason".to_owned(),
        None => text.to_owned(),
    };
    Err(GitYasError::Git(format!("stopped by the repository's {name} hook: {text}")))
}

/// The hook and everything it starts can be stopped together (see [`kill_tree`]); no console window on Windows.
#[cfg(windows)]
fn own_group(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(unix)]
fn own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    let mut kill = Command::new("taskkill");
    #[cfg(windows)]
    kill.args(["/T", "/F", "/PID", &child.id().to_string()]);
    #[cfg(unix)]
    let mut kill = Command::new("kill");
    #[cfg(unix)]
    kill.args(["-KILL", "--", &format!("-{}", child.id())]);
    #[cfg(windows)]
    own_group(&mut kill);
    let _ = kill.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = child.kill();
    let _ = child.wait();
}
