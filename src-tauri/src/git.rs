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

use crate::child_pipe::{nonblocking, read_available, PipeHandle};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Inherited variables that point git somewhere other than `-C <dir>`.
pub(crate) const REDIRECTING_ENV: &[&str] = &[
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
    pub(crate) truncated: bool,
    pub(crate) stderr: String,
}

/// A git invocation rooted at one directory.
pub(crate) struct Git<'a> {
    dir: &'a Path,
    envs: Vec<(&'a str, std::ffi::OsString)>,
    deadline: Instant,
}

/// A single absolute budget for discovery and all the reads that follow.
pub(crate) fn read_deadline() -> Instant {
    Instant::now() + crate::daemon_client::CLIENT_READ_TIMEOUT
}

impl<'a> Git<'a> {
    pub(crate) fn at(dir: &'a Path) -> Self {
        Self {
            dir,
            envs: Vec::new(),
            deadline: read_deadline(),
        }
    }

    /// Kill git and fail the call if it is still running at `deadline`.
    /// A shorter operation budget or a longer interactive timeout may
    /// override the default. A missing override keeps the default in force.
    pub(crate) fn deadline(mut self, deadline: Option<Instant>) -> Self {
        if let Some(at) = deadline {
            self.deadline = at;
        }
        self
    }

    /// Change working tree without restarting the operation's clock.
    pub(crate) fn in_dir<'b>(&self, dir: &'b Path) -> Git<'b>
    where
        'a: 'b,
    {
        Git {
            dir,
            envs: self.envs.clone(),
            deadline: self.deadline,
        }
    }

    pub(crate) fn check_deadline(&self) -> Result<(), String> {
        if Instant::now() >= self.deadline {
            return Err(GIT_TIMED_OUT.into());
        }
        Ok(())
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
        self.output_with_limit(args, Capture::Complete)
    }

    fn output_with_limit<I, S>(&self, args: I, limit: Capture) -> Result<GitOutput, String>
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
        output_before(&mut command, Some(self.deadline), "git", limit)
    }

    /// Retain no path names. A single byte of status is enough evidence to
    /// refuse removal, but still drain both pipes and check git's exit code.
    pub(crate) fn dirty(&self) -> Result<bool, String> {
        let output = self.output_with_limit(
            ["status", "--porcelain", "--untracked-files=normal"],
            Capture::Prefix(0),
        )?;
        if !output.ok {
            return Err(git_failure(&output));
        }
        Ok(output.truncated)
    }

    /// A display-only prefix. Structured output must use run, which refuses
    /// partial records rather than treating a truncated list as complete.
    pub(crate) fn run_prefix<I, S>(&self, args: I, cap: usize) -> Result<(String, bool), String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = self.output_with_limit(args, Capture::Prefix(cap))?;
        if !output.ok {
            return Err(git_failure(&output));
        }
        let mut text = output.stdout;
        if !output.truncated {
            text.truncate(text.trim_end_matches(['\n', '\r']).len());
        }
        Ok((text, output.truncated))
    }

    /// Run git, returning trimmed stdout, or git's own message on failure.
    pub(crate) fn run<I, S>(&self, args: I) -> Result<String, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.output(args)?.into_text()
    }

    /// Paths and refs that will be used for a write must round-trip exactly.
    pub(crate) fn run_utf8<I, S>(&self, args: I) -> Result<String, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.output_with_limit(args, Capture::Utf8)?.into_text()
    }

    /// Only for quiet queries that document status 1 as "not found".
    /// In particular, a timeout or failed lookup is never proof of absence.
    pub(crate) fn run_optional<I, S>(&self, args: I) -> Result<Option<String>, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = self.output_with_limit(args, Capture::Utf8)?;
        if output.code == Some(1) && output.stdout.is_empty() && output.stderr.is_empty() {
            return Ok(None);
        }
        output.into_text().map(Some)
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

impl GitOutput {
    fn into_text(self) -> Result<String, String> {
        if !self.ok {
            return Err(git_failure(&self));
        }
        Ok(self.stdout.trim_end_matches(['\n', '\r']).to_string())
    }
}

/// The error a call that ran out of time fails with.
pub(crate) const GIT_TIMED_OUT: &str = "git did not finish in time";

const STRUCTURED_MAX_BYTES: usize = 8 * 1024 * 1024;
const STDERR_MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Capture {
    Complete,
    Utf8,
    Prefix(usize),
    Tail(usize),
}

struct Pipe<R> {
    reader: R,
    limit: Capture,
    bytes: VecDeque<u8>,
    truncated: bool,
    eof: bool,
}

impl<R: Read + PipeHandle> Pipe<R> {
    fn new(reader: R, limit: Capture) -> io::Result<Self> {
        nonblocking(&reader)?;
        Ok(Self {
            reader,
            limit,
            bytes: VecDeque::new(),
            truncated: false,
            eof: false,
        })
    }

    /// Drain at most one chunk, including after the retention limit. Taking
    /// turns prevents a busy stdout from starving stderr or the deadline.
    fn drain(&mut self) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        let mut buf = [0u8; 16384];
        let n = match read_available(&mut self.reader, &mut buf) {
            Ok(0) => {
                self.eof = true;
                return Ok(false);
            }
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                return Ok(false)
            }
            Err(e) => return Err(e),
        };
        let cap = match self.limit {
            Capture::Complete | Capture::Utf8 => STRUCTURED_MAX_BYTES,
            Capture::Prefix(n) | Capture::Tail(n) => n,
        };
        let overflow = (self.bytes.len() + n).saturating_sub(cap);
        self.truncated |= overflow > 0;
        if matches!(self.limit, Capture::Tail(_)) {
            self.bytes.drain(..overflow.min(self.bytes.len()));
            self.bytes.extend(&buf[n.saturating_sub(cap)..n]);
        } else {
            self.bytes.extend(&buf[..n - overflow]);
        }
        Ok(true)
    }

    fn text(self) -> String {
        String::from_utf8_lossy(&Vec::from(self.bytes)).into_owned()
    }
}

/// Capture both pipes on this thread, without waiting on a reader thread
/// after the child exits. Leave the leader unreaped until EOF on both pipes:
/// a hook inheriting a pipe is still subject to the same deadline, and on
/// Unix the process group ID cannot be recycled while the leader is unreaped.
pub(crate) fn output_before(
    command: &mut Command,
    deadline: Option<Instant>,
    program: &str,
    limit: Capture,
) -> Result<GitOutput, String> {
    // A previous step may have used the entire budget. Do not even launch
    // a mutating command when it can no longer finish in time.
    if deadline.is_some_and(|at| Instant::now() >= at) {
        return Err(format!("{program} did not finish in time"));
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    let mut child = {
        use std::os::unix::process::CommandExt;
        command
            .process_group(0)
            .spawn()
            .map_err(|error| format!("could not run {program}: {error}"))?
    };
    #[cfg(windows)]
    let (mut child, job) = crate::windows_job::KillOnCloseJob::spawn(command)
        .map_err(|error| format!("could not run {program}: {error}"))?;
    let result = (|| -> io::Result<_> {
        let mut out = Pipe::new(child.stdout.take().unwrap(), limit)?;
        let mut err = Pipe::new(
            child.stderr.take().unwrap(),
            Capture::Tail(STDERR_MAX_BYTES),
        )?;
        loop {
            if deadline.is_some_and(|at| Instant::now() >= at) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let stdout_ready = out.drain()?;
            let stderr_ready = err.drain()?;
            if stdout_ready || stderr_ready {
                continue;
            }
            if out.eof && err.eof {
                if let Some(status) = child.try_wait()? {
                    return Ok((status, out, err));
                }
            }
            #[cfg(unix)]
            if !out.eof || !err.eof {
                use rustix::event::{poll, PollFd, PollFlags, Timespec};
                let mut fds = [
                    PollFd::new(&out.reader, PollFlags::IN),
                    PollFd::new(&err.reader, PollFlags::IN),
                ];
                let fds = if out.eof {
                    &mut fds[1..]
                } else if err.eof {
                    &mut fds[..1]
                } else {
                    &mut fds[..]
                };
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 5_000_000,
                };
                match poll(fds, Some(&timeout)) {
                    Ok(_) | Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    let (status, out, err) = result.map_err(|error| {
        #[cfg(unix)]
        {
            // SAFETY: process_group(0) created this owned, unreaped group.
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        if error.kind() == io::ErrorKind::TimedOut {
            if program == "git" {
                GIT_TIMED_OUT.into()
            } else {
                format!("{program} did not finish in time")
            }
        } else {
            format!("could not collect {program} output: {error}")
        }
    })?;
    if status.success() && out.truncated && matches!(limit, Capture::Complete | Capture::Utf8) {
        return Err(format!(
            "{program} output exceeds the {STRUCTURED_MAX_BYTES}-byte limit"
        ));
    }
    let truncated = out.truncated;
    let stdout = if status.success() && matches!(limit, Capture::Utf8) {
        String::from_utf8(Vec::from(out.bytes))
            .map_err(|_| format!("{program} output contains invalid UTF-8"))?
    } else {
        out.text()
    };
    Ok(GitOutput {
        ok: status.success(),
        code: status.code(),
        truncated,
        stdout,
        stderr: err.text(),
    })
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
pub(crate) fn hide_console_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW: the daemon has no console, and without this every
    // git call would flash one.
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
pub(crate) fn hide_console_window(_command: &mut Command) {}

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
    Git::at(dir).toplevel()
}

/// The repository's shared `.git` directory: the same for the main checkout
/// and every worktree of it, so it identifies the repository.
pub(crate) fn common_dir(dir: &Path) -> Result<PathBuf, String> {
    Git::at(dir).common_dir()
}

/// Resolve a ref or revision to a full commit id.
pub(crate) fn commit_id(dir: &Path, revision: &str) -> Result<String, String> {
    Git::at(dir).commit_id(revision)
}

/// The checked-out branch's short name; `None` on a detached HEAD.
pub(crate) fn current_branch(dir: &Path) -> Option<String> {
    Git::at(dir).current_branch()
}

impl Git<'_> {
    pub(crate) fn common_dir(&self) -> Result<PathBuf, String> {
        let common = self.run_utf8(["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        plain_canonical(Path::new(&common))
    }

    pub(crate) fn toplevel(&self) -> Result<PathBuf, String> {
        let top = self
            .run_utf8(["rev-parse", "--show-toplevel"])
            .map_err(|error| {
                format!(
                    "{} is not in a git working tree: {error}",
                    self.dir.display()
                )
            })?;
        plain_canonical(Path::new(&top))
    }

    /// This working tree's own git directory (`.git`, or `.git/worktrees/<n>`).
    pub(crate) fn git_dir(&self) -> Result<PathBuf, String> {
        let git_dir = self.run_utf8(["rev-parse", "--path-format=absolute", "--git-dir"])?;
        plain_canonical(Path::new(&git_dir))
    }

    pub(crate) fn commit_id(&self, revision: &str) -> Result<String, String> {
        self.optional_commit_id(revision)?
            .ok_or_else(|| format!("'{revision}' does not name a commit"))
    }

    pub(crate) fn optional_commit_id(&self, revision: &str) -> Result<Option<String>, String> {
        if revision.starts_with('-') {
            return Err(format!("'{revision}' is not a revision"));
        }
        self.run_optional([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ])
    }

    /// Read the full ref before stripping its namespace. Git's --short can
    /// include a prefix when the same name exists as a tag.
    pub(crate) fn branch(&self) -> Result<Option<String>, String> {
        self.run_optional(["symbolic-ref", "--quiet", "HEAD"])?
            .map(|name| {
                name.strip_prefix("refs/heads/")
                    .filter(|branch| !branch.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| "HEAD does not point to a local branch".to_string())
            })
            .transpose()
    }

    pub(crate) fn current_branch(&self) -> Option<String> {
        self.branch().ok().flatten()
    }
}

/// Lowercase hex SHA-256, for directory and ref names derived from paths.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    crate::daemon_client::hex_encode(&hasher.finalize())
}
