//! The one place the daemon runs `git`: worktrees (`worktree.rs`), diffs
//! (`gitdiff.rs`) and checkpoints (`checkpoint.rs`) all go through
//! [`Git::run`]. The daemon shells out to the user's own `git` rather than
//! linking a library, so hooks, config, credential helpers and LFS behave
//! exactly as they do in the user's shell.
//!
//! Every call scrubs the variables that would redirect git at a different
//! repository (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, ...): the daemon
//! may itself have been started from inside a hook or a worktree, and a
//! leaked `GIT_INDEX_FILE` would make a checkpoint write to the wrong index.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Inherited variables that point git somewhere other than `-C <dir>`.
const REDIRECTING_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// A finished git process: its exit status and both streams as lossy UTF-8.
#[derive(Debug)]
pub(crate) struct GitOutput {
    pub(crate) ok: bool,
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// A git invocation rooted at one directory.
pub(crate) struct Git<'a> {
    dir: &'a Path,
    envs: Vec<(&'a str, std::ffi::OsString)>,
}

impl<'a> Git<'a> {
    pub(crate) fn at(dir: &'a Path) -> Self {
        Self {
            dir,
            envs: Vec::new(),
        }
    }

    /// Set a variable for this call (a scratch `GIT_INDEX_FILE`, an author).
    pub(crate) fn env(mut self, key: &'a str, value: impl AsRef<OsStr>) -> Self {
        self.envs.push((key, value.as_ref().to_os_string()));
        self
    }

    /// Run git and return whatever it produced, success or not.
    pub(crate) fn output<I, S>(&self, args: I) -> Result<GitOutput, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new("git");
        command.arg("-C").arg(self.dir);
        // Stable, unpaged, non-interactive output whatever the user's config.
        command
            .arg("-c")
            .arg("core.quotepath=off")
            .arg("-c")
            .arg("color.ui=never");
        command.args(args);
        for key in REDIRECTING_ENV {
            command.env_remove(key);
        }
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_PAGER", "cat")
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        hide_console_window(&mut command);
        let output = command
            .output()
            .map_err(|error| format!("could not run git: {error}"))?;
        Ok(GitOutput {
            ok: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Run git, returning trimmed stdout, or git's own message on failure.
    pub(crate) fn run<I, S>(&self, args: I) -> Result<String, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = self.output(args)?;
        if output.ok {
            return Ok(output.stdout.trim_end_matches(['\n', '\r']).to_string());
        }
        Err(git_failure(&output))
    }

    /// Run git for its exit status alone (`show-ref --verify --quiet`).
    pub(crate) fn succeeds<I, S>(&self, args: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.output(args).map(|output| output.ok).unwrap_or(false)
    }
}

fn git_failure(output: &GitOutput) -> String {
    let message = output.stderr.trim();
    let message = if message.is_empty() {
        output.stdout.trim()
    } else {
        message
    };
    if message.is_empty() {
        format!("git exited with status {}", output.code.unwrap_or(-1))
    } else {
        // git prefixes its own errors with "fatal: " or "error: "; keep the
        // text, drop the label, so the caller's message reads as one sentence.
        message
            .trim_start_matches("fatal: ")
            .trim_start_matches("error: ")
            .to_string()
    }
}

#[cfg(windows)]
fn hide_console_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW: the daemon has no console, and without this every
    // git call would flash one.
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn hide_console_window(_command: &mut Command) {}

/// `std::fs::canonicalize` without the Windows `\\?\` prefix, which git does
/// not accept as a `-C` directory or a worktree path.
pub(crate) fn plain_canonical(path: &Path) -> Result<PathBuf, String> {
    let resolved = path
        .canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(strip_verbatim(resolved))
}

#[cfg(windows)]
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest.to_string()),
        _ => path,
    }
}

#[cfg(not(windows))]
fn strip_verbatim(path: PathBuf) -> PathBuf {
    path
}

/// The top of the working tree `dir` is in.
pub(crate) fn toplevel(dir: &Path) -> Result<PathBuf, String> {
    let top = Git::at(dir)
        .run(["rev-parse", "--show-toplevel"])
        .map_err(|error| format!("{} is not in a git working tree: {error}", dir.display()))?;
    plain_canonical(Path::new(&top))
}

/// The repository's shared `.git` directory: the same for the main checkout
/// and every worktree of it, so it identifies the repository.
pub(crate) fn common_dir(dir: &Path) -> Result<PathBuf, String> {
    let common = Git::at(dir).run(["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    plain_canonical(Path::new(&common))
}

/// This working tree's own git directory (`.git`, or `.git/worktrees/<n>`).
pub(crate) fn git_dir(dir: &Path) -> Result<PathBuf, String> {
    let git_dir = Git::at(dir).run(["rev-parse", "--path-format=absolute", "--git-dir"])?;
    plain_canonical(Path::new(&git_dir))
}

/// Resolve a ref or revision to a full commit id.
pub(crate) fn commit_id(dir: &Path, revision: &str) -> Result<String, String> {
    if revision.starts_with('-') {
        return Err(format!("'{revision}' is not a revision"));
    }
    Git::at(dir)
        .run([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ])
        .map_err(|_| format!("'{revision}' does not name a commit"))
}

/// The checked-out branch's short name; `None` on a detached HEAD.
pub(crate) fn current_branch(dir: &Path) -> Option<String> {
    Git::at(dir)
        .run(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .filter(|branch| !branch.is_empty())
}

/// Lowercase hex SHA-256, for directory and ref names derived from paths.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    crate::daemon_client::hex_encode(&hasher.finalize())
}
