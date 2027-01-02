//! Diffs for review: what a pane's agent changed, as a file list with counts
//! and a unified patch.
//!
//! Four scopes, each a pair of "from" and "to":
//!
//! | scope         | from                    | to           |
//! | ------------- | ----------------------- | ------------ |
//! | `uncommitted` | `HEAD`                  | working tree |
//! | `staged`      | `HEAD`                  | index        |
//! | `unstaged`    | index                   | working tree |
//! | `branch`      | merge-base(base, HEAD)  | working tree |
//!
//! plus an explicit pair of commits (two checkpoints, or a checkpoint and the
//! working tree; `checkpoint.rs`).
//!
//! A diff that ends at the working tree includes untracked files: an agent's
//! new files are most of what a reviewer needs to see, and plain `git diff`
//! leaves them out. They are added with intent-to-add to a scratch copy of
//! the index, so the user's own index is never written.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::git::{commit_id, current_branch, Git};
use crate::worktree::BASE_CONFIG_KEY;

/// The patch text returned in one response is cut at this size.
pub(crate) const PATCH_MAX_BYTES: usize = 2 * 1024 * 1024;
/// The file list is cut at this many entries.
pub(crate) const DIFF_MAX_FILES: usize = 5000;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiffScope {
    #[default]
    Uncommitted,
    Staged,
    Unstaged,
    Branch,
}

impl DiffScope {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "uncommitted" => Some(Self::Uncommitted),
            "staged" => Some(Self::Staged),
            "unstaged" => Some(Self::Unstaged),
            "branch" => Some(Self::Branch),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct DiffFile {
    pub(crate) path: String,
    /// The previous path of a renamed or copied file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) old_path: Option<String>,
    /// `added`, `modified`, `deleted`, `renamed`, `copied`, `type_changed`
    /// or `unmerged`.
    pub(crate) status: &'static str,
    /// Line counts; `None` for a binary file.
    pub(crate) additions: Option<u64>,
    pub(crate) deletions: Option<u64>,
    pub(crate) binary: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct DiffResult {
    /// The working tree the diff was taken in.
    pub(crate) root: String,
    /// `uncommitted`, `staged`, `unstaged`, `branch` or `range`.
    pub(crate) scope: String,
    /// The branch checked out in `root`, if any.
    pub(crate) branch: Option<String>,
    /// Branch scope: the base the merge-base was computed against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base: Option<String>,
    /// The commit the diff starts from (`None` when it starts at the index).
    pub(crate) from: Option<String>,
    /// The commit the diff ends at (`None` for the working tree or index).
    pub(crate) to: Option<String>,
    pub(crate) files: Vec<DiffFile>,
    pub(crate) additions: u64,
    pub(crate) deletions: u64,
    /// Unified patch text; empty when only the summary was asked for.
    pub(crate) patch: String,
    /// The patch or the file list was cut at its size limit.
    pub(crate) truncated: bool,
}

/// Where a diff ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DiffEnd {
    WorkingTree,
    Index,
    Commit(String),
}

/// What to compare, after scope and base have been resolved to commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffPlan {
    pub(crate) scope: String,
    pub(crate) base: Option<String>,
    /// `None`: start at the index (`unstaged`).
    pub(crate) from: Option<String>,
    pub(crate) to: DiffEnd,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DiffOptions<'a> {
    /// Limit the diff to one path, relative to the working tree root.
    pub(crate) path: Option<&'a str>,
    /// Leave the patch text out (file list and counts only).
    pub(crate) stat_only: bool,
}

/// The id of the empty tree in this repository's hash format: what "from"
/// is before the first commit.
pub(crate) fn empty_tree(dir: &Path) -> Result<String, String> {
    // `mktree` with no input writes (idempotently) and prints the empty tree.
    Git::at(dir).run(["mktree"])
}

/// `HEAD` as a commit id, or the empty tree in a repository with no commits.
pub(crate) fn head_or_empty(dir: &Path) -> Result<String, String> {
    commit_id(dir, "HEAD").or_else(|_| empty_tree(dir))
}

/// The base a branch diff is measured against: the one named, else the one
/// recorded when the worktree was created, else the remote's default branch.
pub(crate) fn branch_base(dir: &Path, explicit: Option<&str>) -> Result<String, String> {
    if let Some(base) = explicit.map(str::trim).filter(|base| !base.is_empty()) {
        commit_id(dir, base)?;
        return Ok(base.to_string());
    }
    let git = Git::at(dir);
    if let Some(branch) = current_branch(dir) {
        if let Ok(base) = git.run([
            "config",
            "--get",
            &format!("branch.{branch}.{BASE_CONFIG_KEY}"),
        ]) {
            if !base.is_empty() && commit_id(dir, &base).is_ok() {
                return Ok(base);
            }
        }
    }
    for candidate in ["refs/remotes/origin/HEAD", "main", "master"] {
        let name = if candidate.starts_with("refs/") {
            match git.run(["symbolic-ref", "--quiet", "--short", candidate]) {
                Ok(name) if !name.is_empty() => name,
                _ => continue,
            }
        } else {
            candidate.to_string()
        };
        if commit_id(dir, &name).is_ok() {
            return Ok(name);
        }
    }
    Err("no base branch found; name one with --base".to_string())
}

/// Resolve a scope to the commits it compares.
pub(crate) fn plan_scope(
    dir: &Path,
    scope: DiffScope,
    base: Option<&str>,
) -> Result<DiffPlan, String> {
    Ok(match scope {
        DiffScope::Uncommitted => DiffPlan {
            scope: "uncommitted".to_string(),
            base: None,
            from: Some(head_or_empty(dir)?),
            to: DiffEnd::WorkingTree,
        },
        DiffScope::Staged => DiffPlan {
            scope: "staged".to_string(),
            base: None,
            from: Some(head_or_empty(dir)?),
            to: DiffEnd::Index,
        },
        DiffScope::Unstaged => DiffPlan {
            scope: "unstaged".to_string(),
            base: None,
            from: None,
            to: DiffEnd::WorkingTree,
        },
        DiffScope::Branch => {
            let base = branch_base(dir, base)?;
            let merge_base = Git::at(dir)
                .run(["merge-base", "--end-of-options", &base, "HEAD"])
                .map_err(|_| format!("'{base}' and HEAD share no history"))?;
            DiffPlan {
                scope: "branch".to_string(),
                base: Some(base),
                from: Some(merge_base),
                to: DiffEnd::WorkingTree,
            }
        }
    })
}

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A private copy of a working tree's index, deleted on drop. Git commands
/// pointed at it with `GIT_INDEX_FILE` see the user's staged state without
/// being able to change it.
pub(crate) struct ScratchIndex {
    path: PathBuf,
}

impl ScratchIndex {
    pub(crate) fn copy_of(git: &Git, purpose: &str) -> Result<Self, String> {
        let git_dir = git.git_dir()?;
        let path = git_dir.join(format!(
            "sgian-{purpose}-index-{}-{}",
            std::process::id(),
            SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let index = git_dir.join("index");
        if index.exists() {
            fs::copy(&index, &path)
                .map_err(|error| format!("could not copy the git index: {error}"))?;
        }
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let mut lock = self.path.clone().into_os_string();
        lock.push(".lock");
        let _ = fs::remove_file(PathBuf::from(lock));
    }
}

fn validate_diff_path(path: &str) -> Result<&str, String> {
    let path = path.trim();
    let safe = !path.is_empty()
        && !path.starts_with('-')
        && !path.starts_with(':')
        && Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
    if safe {
        Ok(path)
    } else {
        Err(format!("'{path}' is not a path inside the working tree"))
    }
}

fn status_name(code: &str) -> &'static str {
    match code.as_bytes().first() {
        Some(b'A') => "added",
        Some(b'D') => "deleted",
        Some(b'R') => "renamed",
        Some(b'C') => "copied",
        Some(b'T') => "type_changed",
        Some(b'U') => "unmerged",
        _ => "modified",
    }
}

/// Parse `git diff --name-status -z`: `M\0path\0`, or `R100\0old\0new\0`.
pub(crate) fn parse_name_status(text: &str) -> Vec<DiffFile> {
    let mut files = Vec::new();
    let mut fields = text.split('\0').filter(|field| !field.is_empty());
    while let Some(code) = fields.next() {
        let renamed = matches!(code.as_bytes().first(), Some(b'R' | b'C'));
        let Some(first) = fields.next() else { break };
        let (old_path, path) = if renamed {
            match fields.next() {
                Some(second) => (Some(first.to_string()), second.to_string()),
                None => break,
            }
        } else {
            (None, first.to_string())
        };
        files.push(DiffFile {
            path,
            old_path,
            status: status_name(code),
            additions: None,
            deletions: None,
            binary: false,
        });
        // One extra entry distinguishes an exactly full list from a cut one.
        if files.len() > DIFF_MAX_FILES {
            break;
        }
    }
    files
}

/// Parse `git diff --numstat -z` into `(path, additions, deletions)`; the
/// counts are `None` for a binary file. A rename is `a\td\t\0old\0new\0`.
pub(crate) fn parse_numstat(text: &str) -> impl Iterator<Item = (&str, Option<u64>, Option<u64>)> {
    let mut fields = text.split('\0');
    std::iter::from_fn(move || loop {
        let field = fields.next()?;
        if field.is_empty() {
            continue;
        }
        let mut parts = field.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            // Rename: the old and new paths follow as their own fields.
            let _old = fields.next()?;
            fields.next()?
        } else {
            path
        };
        return Some((path, added.parse().ok(), deleted.parse().ok()));
    })
}

/// Index only the displayed files, but count every line in the full diff.
pub(crate) fn summarize(names: &str, stats: &str) -> (Vec<DiffFile>, bool, u64, u64) {
    let mut files = parse_name_status(names);
    let truncated = files.len() > DIFF_MAX_FILES;
    files.truncate(DIFF_MAX_FILES);
    let mut displayed: HashMap<_, _> = files.iter_mut().map(|f| (f.path.clone(), f)).collect();
    let (mut additions, mut deletions) = (0u64, 0u64);
    for (path, added, deleted) in parse_numstat(stats) {
        additions = additions.saturating_add(added.unwrap_or(0));
        deletions = deletions.saturating_add(deleted.unwrap_or(0));
        if let Some(file) = displayed.get_mut(path) {
            file.additions = added;
            file.deletions = deleted;
            file.binary = added.is_none() && deleted.is_none();
        }
    }
    (files, truncated, additions, deletions)
}

/// Cut text at a byte limit without splitting a character.
pub(crate) fn truncate_at_char(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    let mut cut = limit;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    true
}

/// Run a planned diff in the working tree `dir` is in.
pub(crate) fn run(
    dir: &Path,
    plan: &DiffPlan,
    options: &DiffOptions,
) -> Result<DiffResult, String> {
    let deadline = Some(std::time::Instant::now() + crate::daemon_client::CLIENT_READ_TIMEOUT);
    let root = Git::at(dir).deadline(deadline).toplevel()?;
    let path = options.path.map(validate_diff_path).transpose()?;

    // A diff ending at the working tree needs untracked files visible.
    let mut git = Git::at(&root).deadline(deadline);
    let _scratch = if plan.to == DiffEnd::WorkingTree {
        let scratch = ScratchIndex::copy_of(&git, "diff")?;
        git = git.env("GIT_INDEX_FILE", scratch.path());
        git.run(["add", "--intent-to-add", "--", "."])
            .map_err(|error| format!("could not list untracked files: {error}"))?;
        Some(scratch)
    } else {
        None
    };

    let mut range: Vec<String> = Vec::new();
    match (&plan.from, &plan.to) {
        (Some(from), DiffEnd::WorkingTree) => range.push(from.clone()),
        (Some(from), DiffEnd::Index) => range.extend(["--cached".to_string(), from.clone()]),
        (Some(from), DiffEnd::Commit(to)) => range.extend([from.clone(), to.clone()]),
        (None, DiffEnd::WorkingTree) => {}
        (None, _) => {
            return Err("a diff that starts at the index ends at the working tree".to_string())
        }
    }
    let build = |format: &[&str]| -> Vec<String> {
        let mut args = vec!["diff".to_string(), "--find-renames".to_string()];
        args.extend(format.iter().map(|arg| arg.to_string()));
        args.extend(range.iter().cloned());
        args.push("--".to_string());
        if let Some(path) = path {
            args.push(path.to_string());
        }
        args
    };

    let (files, mut truncated, additions, deletions) = summarize(
        &git.run(build(&["--name-status", "-z"]))?,
        &git.run(build(&["--numstat", "-z"]))?,
    );

    let mut patch = if options.stat_only {
        String::new()
    } else {
        let (prefix, clipped) =
            git.run_prefix(build(&["--patch", "--no-ext-diff"]), PATCH_MAX_BYTES)?;
        truncated |= clipped;
        prefix
    };
    truncated |= truncate_at_char(&mut patch, PATCH_MAX_BYTES);

    Ok(DiffResult {
        branch: git.current_branch(),
        root: root.to_string_lossy().to_string(),
        scope: plan.scope.clone(),
        base: plan.base.clone(),
        from: plan.from.clone(),
        to: match &plan.to {
            DiffEnd::Commit(to) => Some(to.clone()),
            _ => None,
        },
        files,
        additions,
        deletions,
        patch,
        truncated,
    })
}
