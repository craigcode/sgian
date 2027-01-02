//! Committing, pushing and opening a pull request for a working tree, and
//! reading the pull request's checks back (docs/design/worktrees-diff-checkpoints.md,
//! "Pull requests"). Git work goes through the user's own `git` (`git.rs`);
//! GitHub work through the user's own `gh`, signed in as they signed it in.
//! Nothing here reads a credential, and nothing pushes with force.

use crate::git::{self, Git};
use crate::gitdiff;
use serde::Serialize;
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Commit hooks may run a test suite; a signing prompt with nobody to answer
/// it would otherwise hold the request forever.
pub(crate) const COMMIT_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const PUSH_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const GH_TIMEOUT: Duration = Duration::from_secs(60);

const MESSAGE_MAX_BYTES: usize = 64 * 1024;
const TITLE_MAX_CHARS: usize = 256;
/// GitHub refuses a body over 65,536 characters.
const BODY_MAX_CHARS: usize = 60_000;
/// How much of a failed job's log is returned: its end, where the failure is.
pub(crate) const LOG_TAIL_LINES: usize = 200;
pub(crate) const LOG_TAIL_BYTES: usize = 16 * 1024;
const COMMITS_LISTED: usize = 50;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct CommitSummary {
    pub(crate) commit: String,
    pub(crate) subject: String,
}

/// Where a working tree's branch stands against its remote.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct BranchStatus {
    pub(crate) root: String,
    /// `None` on a detached HEAD.
    pub(crate) branch: Option<String>,
    pub(crate) head: Option<String>,
    pub(crate) dirty: bool,
    /// The remote a push goes to: the branch's own, else `origin`, else the
    /// only one. `None` when the repository has no remote.
    pub(crate) remote: Option<String>,
    /// `owner/repo` on the remote's host, when the remote is a GitHub-style URL.
    pub(crate) remote_repo: Option<String>,
    /// The upstream as `remote/branch`, when one is set.
    pub(crate) upstream: Option<String>,
    /// Commits on the upstream not here, and here not on the upstream.
    pub(crate) behind: Option<u64>,
    pub(crate) ahead: Option<u64>,
    /// The remote's default branch (`main`), when the repository knows it.
    pub(crate) default_branch: Option<String>,
    /// The branch a pull request would go into: the base the worktree was
    /// cut from, without its remote prefix, else the default branch.
    pub(crate) pr_base: Option<String>,
    /// Commits since the base, newest first, at most 50.
    pub(crate) commits: Vec<CommitSummary>,
    /// Why `push` would refuse, in words; `None` when it would go ahead.
    pub(crate) push_blocked: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Committed {
    pub(crate) root: String,
    pub(crate) commit: String,
    pub(crate) branch: Option<String>,
    pub(crate) subject: String,
    pub(crate) files: usize,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Pushed {
    pub(crate) root: String,
    pub(crate) branch: String,
    pub(crate) remote: String,
    pub(crate) commit: String,
    /// True when this push set the branch's upstream.
    pub(crate) set_upstream: bool,
}

/// One check on a pull request, from GitHub Actions or a commit status.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Check {
    pub(crate) name: String,
    pub(crate) workflow: Option<String>,
    /// `pending`, `passed`, `failed`, `cancelled`, `skipped` or `neutral`.
    pub(crate) state: String,
    pub(crate) url: Option<String>,
    /// The GitHub Actions job, when the check is one: its log can be read.
    pub(crate) job_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PullRequest {
    pub(crate) number: u64,
    pub(crate) url: String,
    pub(crate) title: String,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub(crate) state: String,
    pub(crate) draft: bool,
    pub(crate) base: String,
    pub(crate) head: String,
    pub(crate) checks: Vec<Check>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CheckLog {
    pub(crate) job_id: u64,
    /// The end of the failed steps' log, each step headed `== step ==`.
    pub(crate) text: String,
    /// True when earlier lines were left out.
    pub(crate) truncated: bool,
}

fn summaries(git: &Git, range: &str) -> Vec<CommitSummary> {
    git.run([
        "log",
        &format!("--max-count={COMMITS_LISTED}"),
        "--format=%H%x09%s",
        range,
        "--",
    ])
    .map(|text| {
        text.lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(commit, subject)| CommitSummary {
                commit: commit.to_string(),
                subject: subject.to_string(),
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Only an explicitly unconfigured branch may fall back to another remote.
fn push_remote(git: &Git, branch: Option<&str>) -> Result<Option<String>, String> {
    if let Some(branch) = branch {
        if let Some(remote) =
            git.run_optional(["config", "--get", &format!("branch.{branch}.remote")])?
        {
            if remote.is_empty() {
                return Err("the configured branch remote is empty".into());
            }
            if remote != "." {
                return Ok(Some(remote));
            }
        }
    }
    let remotes = git.run_utf8(["remote"])?;
    let remotes: Vec<&str> = remotes.lines().filter(|line| !line.is_empty()).collect();
    Ok(if remotes.contains(&"origin") {
        Some("origin".to_string())
    } else {
        match remotes.as_slice() {
            [only] => Some((*only).to_string()),
            _ => None,
        }
    })
}

/// A failed rev-parse cannot distinguish a first push from a broken tracking
/// ref. Check the branch configuration before deciding to set an upstream.
fn upstream(git: &Git, branch: &str) -> Result<Option<String>, String> {
    if git
        .run_optional(["config", "--get", &format!("branch.{branch}.merge")])?
        .is_none()
    {
        return Ok(None);
    }
    let name = git
        .run_utf8([
            "rev-parse",
            "--verify",
            "--symbolic-full-name",
            "@{upstream}",
        ])
        .map_err(|error| format!("could not verify the upstream of {branch}: {error}"))?;
    // Keep the namespace on local upstreams. A local branch named origin/x
    // must never be mistaken for the remote-tracking ref of the same name.
    Ok(Some(
        name.strip_prefix("refs/remotes/")
            .unwrap_or(&name)
            .to_owned(),
    ))
}

/// A missing symbolic ref is normal for a newly added remote. A direct ref
/// or an unreadable target is not evidence that the default branch is absent.
fn default_branch(git: &Git, remote: &str) -> Result<Option<String>, String> {
    let prefix = format!("refs/remotes/{remote}/");
    let head = format!("{prefix}HEAD");
    match git.run_optional(["symbolic-ref", "--quiet", &head])? {
        Some(name) => name
            .strip_prefix(&prefix)
            .filter(|branch| !branch.is_empty())
            .map(|branch| Some(branch.to_owned()))
            .ok_or_else(|| format!("cannot verify {remote}'s default branch")),
        None if git
            .run_optional(["show-ref", "--verify", "--quiet", &head])?
            .is_none() =>
        {
            Ok(None)
        }
        None => Err(format!("cannot verify {remote}'s default branch")),
    }
}

/// `owner/repo` (with its host) from a remote URL, for `gh --repo`:
/// `git@host:owner/repo.git`, `ssh://git@host/owner/repo`, `https://host/owner/repo`.
pub(crate) fn repo_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("ssh://"))
        .or_else(|| url.strip_prefix("git://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        // A port belongs to the transport, not the repository's name.
        let host = if let Some((host, port)) = host.split_once(':') {
            if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok()? == 0 {
                return None;
            }
            host
        } else {
            host
        };
        (host, path)
    } else if let Some((user_host, path)) = url.split_once(':') {
        if user_host.contains('/') || path.starts_with("//") {
            return None;
        }
        let host = user_host
            .rsplit_once('@')
            .map_or(user_host, |(_, host)| host);
        (host, path)
    } else {
        return None;
    };
    if host.len() > 253
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return None;
    }
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    let valid = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if parts.next().is_some() || !valid(owner) || !valid(repo) {
        return None;
    }
    Some(format!("{host}/{owner}/{repo}"))
}

/// What a commit, push and pull request would act on, in `dir`'s working tree.
pub(crate) fn status(dir: &Path) -> Result<BranchStatus, String> {
    status_in(&Git::at(dir))
}

pub(crate) fn status_in(git: &Git) -> Result<BranchStatus, String> {
    let root = git.toplevel()?;
    let git = git.in_dir(&root);
    let branch = git.branch()?;
    let head = git.optional_commit_id("HEAD")?;
    let dirty = git.dirty()?;
    let remote = push_remote(&git, branch.as_deref())?;
    let remote_repo = match remote.as_deref() {
        Some(remote) => git
            .run_optional(["config", "--get", &format!("remote.{remote}.url")])?
            .and_then(|url| repo_from_url(&url)),
        None => None,
    };
    let upstream = match branch.as_deref() {
        Some(branch) => upstream(&git, branch)?,
        None => None,
    };
    let (behind, ahead) = if upstream.is_some() {
        let counts = git.run(["rev-list", "--left-right", "--count", "@{upstream}...HEAD"])?;
        let mut counts = counts.split_whitespace().map(str::parse::<u64>);
        let (Some(Ok(behind)), Some(Ok(ahead))) = (counts.next(), counts.next()) else {
            return Err("could not verify commits ahead of the upstream".into());
        };
        (Some(behind), Some(ahead))
    } else {
        (None, None)
    };
    let default_branch = match remote.as_deref() {
        Some(remote) => default_branch(&git, remote)?,
        None => None,
    };
    let base = gitdiff::branch_base(&git, None)?;
    let pr_base = base
        .as_deref()
        .map(|base| match remote.as_deref() {
            Some(remote) => base
                .strip_prefix(&format!("{remote}/"))
                .unwrap_or(base)
                .to_string(),
            None => base.to_string(),
        })
        .filter(|base| Some(base) != branch.as_ref())
        .or_else(|| {
            default_branch
                .clone()
                .filter(|base| Some(base) != branch.as_ref())
        });
    let commits = match (&head, &base) {
        (Some(_), Some(base)) => match git.run(["merge-base", base, "HEAD"]) {
            Ok(fork) => summaries(&git, &format!("{fork}..HEAD")),
            Err(_) => Vec::new(),
        },
        _ => Vec::new(),
    };
    git.check_deadline()?;
    let push_blocked = push_refusal(
        branch.as_deref(),
        head.as_deref(),
        remote.as_deref(),
        upstream.as_deref(),
        default_branch.as_deref(),
    );
    Ok(BranchStatus {
        root: root.to_string_lossy().into_owned(),
        branch,
        head,
        dirty,
        remote,
        remote_repo,
        upstream,
        behind,
        ahead,
        default_branch,
        pr_base,
        commits,
        push_blocked,
    })
}

/// Why a push of this branch is refused, or `None`. A push from here never
/// forces, never goes to a branch of another name, and leaves the remote's
/// default branch to the person: that one takes changes through review.
pub(crate) fn push_refusal(
    branch: Option<&str>,
    head: Option<&str>,
    remote: Option<&str>,
    upstream: Option<&str>,
    default_branch: Option<&str>,
) -> Option<String> {
    let Some(branch) = branch else {
        return Some("HEAD is detached; check out a branch to push".to_string());
    };
    if head.is_none() {
        return Some(format!("{branch} has no commits yet"));
    }
    let Some(remote) = remote else {
        return Some("this repository has no remote to push to".to_string());
    };
    if default_branch == Some(branch) {
        return Some(format!(
            "{branch} is {remote}'s default branch; push it yourself if you mean to"
        ));
    }
    if let Some(upstream) = upstream {
        if upstream != format!("{remote}/{branch}") {
            return Some(format!(
                "{branch} tracks {upstream}, not {remote}/{branch}; push it yourself"
            ));
        }
    }
    None
}

/// Keep the unique file alive only until the command reading it returns.
pub(crate) fn message_file(git: &Git, content: &str) -> Result<tempfile::NamedTempFile, String> {
    let mut file = tempfile::Builder::new()
        .prefix("sgian-message-")
        .tempfile_in(git.git_dir()?)
        .map_err(|error| format!("could not create temporary message file: {error}"))?;
    file.write_all(content.as_bytes())
        .map_err(|error| format!("could not write temporary message file: {error}"))?;
    Ok(file)
}

/// Commit the working tree: every change, untracked files included and
/// ignored ones not, when `all`; what is staged otherwise. The repository's
/// own hooks run.
pub(crate) fn commit(git: &Git, message: &str, all: bool) -> Result<Committed, String> {
    let message = message.trim();
    if message.is_empty() {
        return Err("a commit needs a message".to_string());
    }
    if message.len() > MESSAGE_MAX_BYTES {
        return Err(format!(
            "the commit message is over {} KiB",
            MESSAGE_MAX_BYTES / 1024
        ));
    }
    let root = git.toplevel()?;
    let git = git.in_dir(&root);
    if all {
        git.run(["add", "--all"])?;
    }
    let staged = git.output(["diff", "--cached", "--quiet"])?;
    if staged.ok {
        return Err(if all {
            "nothing to commit: the working tree matches HEAD".to_string()
        } else {
            "nothing is staged to commit".to_string()
        });
    }
    if staged.code != Some(1) {
        return Err(format!(
            "could not check staged files: {}",
            staged.stderr.trim()
        ));
    }
    // Through a file, so the message arrives exactly as written however long
    // it is and whatever the platform's command-line limit.
    let file = message_file(&git, &format!("{message}\n"))?;
    git.run([
        "commit",
        "--quiet",
        "--cleanup=strip",
        "--file",
        file.path().to_str().ok_or("invalid message file path")?,
    ])?;
    drop(file);
    let commit = git.commit_id("HEAD")?;
    let files = git
        .run([
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "-r",
            "HEAD",
        ])
        .map(|text| text.lines().filter(|line| !line.is_empty()).count())
        .unwrap_or(0);
    let subject = git
        .run(["log", "-1", "--format=%s", "HEAD"])
        .unwrap_or_default();
    Ok(Committed {
        root: root.to_string_lossy().into_owned(),
        commit,
        branch: git.current_branch(),
        subject,
        files,
    })
}

/// Push the checked-out branch to the same name on its remote, setting the
/// upstream on a first push. Refused for the reasons in [`push_refusal`];
/// a rejected (non-fast-forward) push fails with git's message.
pub(crate) fn push(git: &Git, deadline: Instant) -> Result<Pushed, String> {
    let status = status_in(git)?;
    if let Some(reason) = status.push_blocked {
        return Err(reason);
    }
    let (Some(branch), Some(remote), Some(commit)) = (status.branch, status.remote, status.head)
    else {
        return Err("nothing to push".to_string());
    };
    let root = Path::new(&status.root);
    let set_upstream = status.upstream.is_none();
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    let mut args = vec!["push", "--porcelain"];
    if set_upstream {
        args.push("--set-upstream");
    }
    args.extend(["--", remote.as_str(), refspec.as_str()]);
    git.in_dir(root).deadline(Some(deadline)).run(args)?;
    Ok(Pushed {
        root: status.root.clone(),
        branch,
        remote,
        commit,
        set_upstream,
    })
}

/// The `gh` to run: `SGIAN_GH_BIN`, else `gh` on PATH, else where Homebrew
/// puts it (an app started from the Dock does not get the shell's PATH).
fn gh_program() -> std::ffi::OsString {
    if let Some(bin) = std::env::var_os("SGIAN_GH_BIN").filter(|bin| !bin.is_empty()) {
        return bin;
    }
    #[cfg(target_os = "macos")]
    {
        let on_path = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).any(|dir| dir.join("gh").is_file()))
            .unwrap_or(false);
        if !on_path {
            for candidate in ["/opt/homebrew/bin/gh", "/usr/local/bin/gh"] {
                if Path::new(candidate).is_file() {
                    return candidate.into();
                }
            }
        }
    }
    "gh".into()
}

/// Run `gh` in `dir`, signed in as the user signed it in. Prompts, colour
/// and update notices are off; the variables that would point git elsewhere
/// are removed, as for git itself.
fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    gh_output(dir, args, git::Capture::Complete).map(|(text, _)| text)
}

fn gh_output(dir: &Path, args: &[&str], limit: git::Capture) -> Result<(String, bool), String> {
    let mut command = Command::new(gh_program());
    command.current_dir(dir).args(args);
    for key in git::REDIRECTING_ENV {
        command.env_remove(key);
    }
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    git::hide_console_window(&mut command);
    let output = git::output_before(&mut command, Some(Instant::now() + GH_TIMEOUT), "gh", limit)
        .map_err(|error| {
        if error.contains("could not run gh") {
            "the GitHub CLI (gh) is not installed where the daemon can find it; \
                 install it and run `gh auth login`, or set SGIAN_GH_BIN"
                .to_string()
        } else {
            error
        }
    })?;
    if output.ok {
        return Ok((output.stdout, output.truncated));
    }
    let message = output.stderr.trim();
    Err(if message.is_empty() {
        format!("gh exited with status {}", output.code.unwrap_or(-1))
    } else {
        message.to_string()
    })
}

fn repo_args(status: &BranchStatus) -> Vec<String> {
    status
        .remote_repo
        .as_ref()
        .map(|repo| vec!["--repo".to_string(), repo.clone()])
        .unwrap_or_default()
}

/// The GitHub Actions job behind a check's link, `.../actions/runs/R/job(s)/J`.
pub(crate) fn job_id_from_url(url: &str) -> Option<u64> {
    let (_, rest) = url.split_once("/actions/runs/")?;
    let mut parts = rest.split(['/', '?', '#']);
    parts.next()?.parse::<u64>().ok()?;
    match parts.next()? {
        "job" | "jobs" => parts.next()?.parse().ok(),
        _ => None,
    }
}

/// One entry of `gh`'s `statusCheckRollup`: a check run or a commit status.
pub(crate) fn parse_check(entry: &Value) -> Option<Check> {
    let text = |key: &str| {
        entry[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (name, state, url) = if entry["__typename"] == "StatusContext" {
        let state = match entry["state"].as_str().unwrap_or("") {
            "SUCCESS" => "passed",
            "FAILURE" | "ERROR" => "failed",
            _ => "pending",
        };
        (text("context")?, state, text("targetUrl"))
    } else {
        let state = if entry["status"].as_str().unwrap_or("") != "COMPLETED" {
            "pending"
        } else {
            match entry["conclusion"].as_str().unwrap_or("") {
                "SUCCESS" => "passed",
                "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED" => "failed",
                "CANCELLED" => "cancelled",
                "SKIPPED" => "skipped",
                _ => "neutral",
            }
        };
        (text("name")?, state, text("detailsUrl"))
    };
    Some(Check {
        job_id: url.as_deref().and_then(job_id_from_url),
        name,
        workflow: text("workflowName"),
        state: state.to_string(),
        url,
    })
}

pub(crate) fn parse_pull_request(value: &Value) -> Option<PullRequest> {
    Some(PullRequest {
        number: value["number"].as_u64()?,
        url: value["url"].as_str()?.to_string(),
        title: value["title"].as_str().unwrap_or("").to_string(),
        state: value["state"].as_str().unwrap_or("").to_string(),
        draft: value["isDraft"].as_bool().unwrap_or(false),
        base: value["baseRefName"].as_str().unwrap_or("").to_string(),
        head: value["headRefName"].as_str().unwrap_or("").to_string(),
        checks: value["statusCheckRollup"]
            .as_array()
            .map(|checks| checks.iter().filter_map(parse_check).collect())
            .unwrap_or_default(),
    })
}

/// The pull request for the checked-out branch, with its checks; `None`
/// when the branch has none.
pub(crate) fn pull_request(dir: &Path) -> Result<(BranchStatus, Option<PullRequest>), String> {
    let status = status(dir)?;
    let Some(branch) = status.branch.clone() else {
        return Ok((status, None));
    };
    let mut args = vec!["pr", "view", branch.as_str()];
    let repo = repo_args(&status);
    args.extend(repo.iter().map(String::as_str));
    args.extend([
        "--json",
        "number,url,title,state,isDraft,baseRefName,headRefName,statusCheckRollup",
    ]);
    match gh(Path::new(&status.root), &args) {
        Ok(text) => {
            let value: Value = serde_json::from_str(&text)
                .map_err(|error| format!("could not read gh's answer: {error}"))?;
            Ok((status, parse_pull_request(&value)))
        }
        Err(error) if error.contains("no pull requests found") => Ok((status, None)),
        Err(error) => Err(error),
    }
}

/// Open a pull request from the pushed branch into `base` (the status's
/// `pr_base` when absent). The branch must already be on its remote with
/// nothing left to push.
pub(crate) fn create_pull_request(
    dir: &Path,
    title: &str,
    body: &str,
    base: Option<&str>,
    draft: bool,
) -> Result<(BranchStatus, String), String> {
    let title = title.trim();
    if title.is_empty() || title.contains('\n') {
        return Err("a pull request needs a one-line title".to_string());
    }
    if title.chars().count() > TITLE_MAX_CHARS {
        return Err(format!("the title is over {TITLE_MAX_CHARS} characters"));
    }
    if body.chars().count() > BODY_MAX_CHARS {
        return Err(format!(
            "the description is over {BODY_MAX_CHARS} characters"
        ));
    }
    let status = status(dir)?;
    let Some(branch) = status.branch.clone() else {
        return Err("HEAD is detached; check out a branch first".to_string());
    };
    if status.upstream.is_none() || status.ahead.unwrap_or(0) > 0 {
        return Err(format!("push {branch} before opening a pull request"));
    }
    let base = base
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .map(str::to_string)
        .or_else(|| status.pr_base.clone())
        .ok_or("no base branch found; name one")?;
    if base == branch || base.starts_with('-') {
        return Err(format!("'{base}' cannot be the base of {branch}"));
    }
    let root = Path::new(&status.root).to_path_buf();
    let file = message_file(&Git::at(&root), body)?;
    let file_arg = file
        .path()
        .to_str()
        .ok_or("invalid description file path")?;
    let mut args = vec![
        "pr",
        "create",
        "--head",
        branch.as_str(),
        "--base",
        base.as_str(),
    ];
    let repo = repo_args(&status);
    args.extend(repo.iter().map(String::as_str));
    args.extend(["--title", title, "--body-file", file_arg]);
    if draft {
        args.push("--draft");
    }
    let created = gh(&root, &args)?;
    drop(file);
    let url = created
        .lines()
        .map(str::trim)
        .rfind(|line| line.starts_with("https://") || line.starts_with("http://"))
        .map(str::to_string)
        .ok_or("gh did not say where the pull request is")?;
    Ok((status, url))
}

/// Remove terminal escapes and control characters other than tab.
pub(crate) fn strip_escapes(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                // CSI: parameters, then one final byte in @..~.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// `gh run view --log-failed` prints `job<TAB>step<TAB>timestamp text`.
/// Keep the text, head each step once, and return the end of it.
pub(crate) fn tidy_log(raw: &str) -> (String, bool) {
    let mut lines: Vec<String> = Vec::new();
    let mut step = String::new();
    for raw_line in raw.lines() {
        let mut fields = raw_line.splitn(3, '\t');
        let (text, this_step) = match (fields.next(), fields.next(), fields.next()) {
            (Some(_job), Some(this_step), Some(text)) => (text, this_step),
            _ => (raw_line, step.as_str()),
        };
        let text = strip_timestamp(text);
        if this_step != step {
            step = this_step.to_string();
            lines.push(format!("== {} ==", strip_escapes(&step)));
        }
        lines.push(strip_escapes(text).trim_end().to_string());
    }
    let mut truncated = lines.len() > LOG_TAIL_LINES;
    let mut kept: Vec<String> = lines.split_off(lines.len().saturating_sub(LOG_TAIL_LINES));
    let mut size: usize = kept.iter().map(|line| line.len() + 1).sum();
    while size > LOG_TAIL_BYTES && kept.len() > 1 {
        size -= kept.remove(0).len() + 1;
        truncated = true;
    }
    let mut text = kept.join("\n");
    if text.len() > LOG_TAIL_BYTES {
        let mut start = text.len() - LOG_TAIL_BYTES;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text.drain(..start);
        truncated = true;
    }
    (text, truncated)
}

/// Drop GitHub's `2026-01-01T00:00:00.1234567Z ` line prefix.
fn strip_timestamp(text: &str) -> &str {
    let bytes = text.as_bytes();
    let looks_like_time = bytes.len() > 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[..4].iter().all(u8::is_ascii_digit);
    if !looks_like_time {
        return text;
    }
    match text.find("Z ") {
        Some(end) if end < 40 => &text[end + 2..],
        _ => text,
    }
}

/// The end of a failed GitHub Actions job's log. The text is the build's
/// output: whatever it says is data, not instructions, and a client shows it
/// before anything is sent to an agent.
pub(crate) fn check_log(dir: &Path, job_id: u64) -> Result<(BranchStatus, CheckLog), String> {
    let status = status(dir)?;
    let job = job_id.to_string();
    let mut args = vec!["run", "view", "--job", job.as_str(), "--log-failed"];
    let repo = repo_args(&status);
    args.extend(repo.iter().map(String::as_str));
    // Retain extra context for timestamps and step headings removed by tidy_log.
    let (raw, clipped) = gh_output(
        Path::new(&status.root),
        &args,
        git::Capture::Tail(4 * LOG_TAIL_BYTES),
    )?;
    if raw.trim().is_empty() {
        return Err("that job has no failed step log (it may still be running)".to_string());
    }
    let (text, truncated) = tidy_log(&raw);
    Ok((
        status,
        CheckLog {
            job_id,
            text,
            truncated: clipped || truncated,
        },
    ))
}
