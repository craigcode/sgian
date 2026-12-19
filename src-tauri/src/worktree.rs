//! Git worktrees for panes: one isolated checkout per task, so two agents
//! working on the same repository never edit the same files.
//!
//! Layout: `<root>/<repo>-<id>/<name>`, where `<root>` is the configured
//! `worktree_dir` (the app-support `worktrees` directory by default), `<repo>`
//! is the main checkout's directory name and `<id>` is eight hex digits of the
//! SHA-256 of the repository's common git directory, so two clones with the
//! same directory name never share a folder. Worktrees live outside the
//! repository: nothing to add to `.gitignore`, and no tool that walks the
//! repository finds a second copy of it.
//!
//! A new worktree gets a new branch cut from a base (the remote's default
//! branch when there is one, `HEAD` otherwise), created `--no-track` so a
//! first `git push` cannot land on the base branch. The base is recorded in
//! `branch.<name>.sgian-base` for the branch diff (`gitdiff.rs`).
//!
//! Ignored files a checkout needs (`.env`, local config) are not in git, so a
//! fresh worktree lacks them. `.worktreeinclude` at the repository root lists
//! paths to copy across: one literal relative path per line, `#` comments, no
//! globs. Only paths git ignores are copied; anything tracked is already in
//! the checkout, and a listed path that is not ignored is skipped rather than
//! copied over a tracked file.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::git::{
    commit_id, common_dir, current_branch, plain_canonical, sha256_hex, toplevel, Git,
};

pub(crate) const WORKTREE_NAME_MAX_BYTES: usize = 64;
/// `.worktreeinclude` is read up to this size and this many entries.
const INCLUDE_FILE_MAX_BYTES: u64 = 256 * 1024;
const INCLUDE_MAX_ENTRIES: usize = 1000;
/// One `.worktreeinclude` entry copies at most this many files.
const INCLUDE_MAX_FILES_PER_ENTRY: usize = 20_000;
pub(crate) const INCLUDE_FILE: &str = ".worktreeinclude";
/// The git config key (under `branch.<name>.`) recording a branch's base.
pub(crate) const BASE_CONFIG_KEY: &str = "sgian-base";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct WorktreeInfo {
    /// The directory name under the managed root; `None` for a worktree the
    /// daemon did not create (the main checkout, or one made by hand).
    pub(crate) name: Option<String>,
    pub(crate) path: String,
    /// Short branch name; `None` on a detached HEAD.
    pub(crate) branch: Option<String>,
    pub(crate) head: String,
    /// The base recorded when the daemon created the branch.
    pub(crate) base: Option<String>,
    /// The repository's main checkout (first in `git worktree list`).
    pub(crate) main: bool,
    /// Under the managed root, so `worktree remove` will act on it.
    pub(crate) managed: bool,
    /// Tracked changes or untracked files are present.
    pub(crate) dirty: bool,
    pub(crate) locked: bool,
    pub(crate) prunable: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct WorktreeCreated {
    #[serde(flatten)]
    pub(crate) worktree: WorktreeInfo,
    /// The branch did not exist and was created from `base`.
    pub(crate) branch_created: bool,
    /// `.worktreeinclude` paths copied into the new worktree.
    pub(crate) copied: Vec<String>,
    /// `.worktreeinclude` paths left out, each with the reason.
    pub(crate) skipped: Vec<IncludeSkip>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct IncludeSkip {
    pub(crate) path: String,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct WorktreeRemoved {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) branch: Option<String>,
    pub(crate) forced: bool,
    pub(crate) branch_deleted: bool,
    /// Why the branch was kept when deletion was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) branch_kept: Option<String>,
}

/// A worktree name is a single path segment that is also safe in a branch
/// name: letters, digits, `.`, `_` and `-`, not starting with `.` or `-`.
pub(crate) fn validate_worktree_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("worktree name is empty".to_string());
    }
    if name.len() > WORKTREE_NAME_MAX_BYTES {
        return Err(format!(
            "worktree name is longer than {WORKTREE_NAME_MAX_BYTES} bytes"
        ));
    }
    if name.starts_with('.') || name.starts_with('-') {
        return Err("worktree name must not start with '.' or '-'".to_string());
    }
    if name.ends_with('.') || name.ends_with(".lock") || name.contains("..") {
        return Err("worktree name must not end with '.' or '.lock' or contain '..'".to_string());
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("worktree name may contain only letters, digits, '.', '_' and '-'".to_string());
    }
    Ok(name)
}

/// The folder holding every managed worktree of the repository `repo` is in.
pub(crate) fn managed_root(worktree_root: &Path, repo: &Path) -> Result<PathBuf, String> {
    let common = common_dir(repo)?;
    let main = main_checkout(repo)?;
    let label: String = main
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "repo".to_string())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    let id = &sha256_hex(common.to_string_lossy().as_bytes())[..8];
    Ok(worktree_root.join(format!("{label}-{id}")))
}

/// The repository's main checkout: the first entry `git worktree list` gives.
pub(crate) fn main_checkout(repo: &Path) -> Result<PathBuf, String> {
    let entries = parse_worktree_list(&Git::at(repo).run(["worktree", "list", "--porcelain"])?);
    entries
        .into_iter()
        .next()
        .map(|entry| PathBuf::from(entry.path))
        .ok_or_else(|| format!("{} has no worktrees", repo.display()))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ListedWorktree {
    pub(crate) path: String,
    pub(crate) head: String,
    pub(crate) branch: Option<String>,
    pub(crate) bare: bool,
    pub(crate) locked: bool,
    pub(crate) prunable: bool,
}

/// Parse `git worktree list --porcelain`: blank-line separated records of
/// `key value` lines, the first always `worktree <path>`.
pub(crate) fn parse_worktree_list(text: &str) -> Vec<ListedWorktree> {
    let mut entries = Vec::new();
    let mut current: Option<ListedWorktree> = None;
    for line in text.lines() {
        if line.is_empty() {
            entries.extend(current.take());
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        if key == "worktree" {
            entries.extend(current.take());
            current = Some(ListedWorktree {
                path: value.to_string(),
                ..ListedWorktree::default()
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        match key {
            "HEAD" => entry.head = value.to_string(),
            "branch" => {
                entry.branch = Some(
                    value
                        .strip_prefix("refs/heads/")
                        .unwrap_or(value)
                        .to_string(),
                )
            }
            "bare" => entry.bare = true,
            "locked" => entry.locked = true,
            "prunable" => entry.prunable = true,
            _ => {}
        }
    }
    entries.extend(current);
    entries
}

fn is_dirty(path: &Path) -> bool {
    Git::at(path)
        .run(["status", "--porcelain", "--untracked-files=normal"])
        .map(|status| !status.is_empty())
        .unwrap_or(false)
}

fn recorded_base(repo: &Path, branch: &str) -> Option<String> {
    Git::at(repo)
        .run([
            "config",
            "--local",
            "--get",
            &format!("branch.{branch}.{BASE_CONFIG_KEY}"),
        ])
        .ok()
        .filter(|base| !base.is_empty())
}

/// Every worktree of the repository `repo` is in, main checkout first.
pub(crate) fn list(worktree_root: &Path, repo: &Path) -> Result<Vec<WorktreeInfo>, String> {
    let repo = toplevel(repo)?;
    let managed = managed_root(worktree_root, &repo)?;
    let managed = plain_canonical(&managed).unwrap_or(managed);
    let listed = parse_worktree_list(&Git::at(&repo).run(["worktree", "list", "--porcelain"])?);
    Ok(listed
        .into_iter()
        .filter(|entry| !entry.bare)
        .enumerate()
        .map(|(index, entry)| {
            let path = PathBuf::from(&entry.path);
            let resolved = plain_canonical(&path).unwrap_or_else(|_| path.clone());
            let is_managed = resolved.parent() == Some(managed.as_path());
            let exists = resolved.is_dir();
            WorktreeInfo {
                name: is_managed
                    .then(|| {
                        resolved
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                    })
                    .flatten(),
                base: entry
                    .branch
                    .as_deref()
                    .and_then(|branch| recorded_base(&repo, branch)),
                dirty: exists && is_dirty(&resolved),
                path: resolved.to_string_lossy().to_string(),
                branch: entry.branch,
                head: entry.head,
                main: index == 0,
                managed: is_managed,
                locked: entry.locked,
                prunable: entry.prunable,
            }
        })
        .collect())
}

/// The base a new branch is cut from when none is named: the remote's default
/// branch if the repository knows it, the current `HEAD` otherwise.
fn default_base(repo: &Path) -> String {
    Git::at(repo)
        .run([
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ])
        .ok()
        .filter(|base| !base.is_empty() && commit_id(repo, base).is_ok())
        .or_else(|| current_branch(repo))
        .unwrap_or_else(|| "HEAD".to_string())
}

fn branch_exists(repo: &Path, branch: &str) -> bool {
    Git::at(repo).succeeds([
        "show-ref",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch}"),
    ])
}

fn validate_branch_name(repo: &Path, branch: &str) -> Result<(), String> {
    if branch.is_empty() || branch.starts_with('-') {
        return Err(format!("'{branch}' is not a valid branch name"));
    }
    if Git::at(repo).succeeds(["check-ref-format", "--branch", branch]) {
        Ok(())
    } else {
        Err(format!("'{branch}' is not a valid branch name"))
    }
}

/// Create a managed worktree named `name`. `branch` defaults to `name`; an
/// existing branch is checked out as it is, a new one is cut from `base`.
pub(crate) fn create(
    worktree_root: &Path,
    repo: &Path,
    name: &str,
    branch: Option<&str>,
    base: Option<&str>,
) -> Result<WorktreeCreated, String> {
    let name = validate_worktree_name(name)?;
    let repo = toplevel(repo)?;
    let branch = branch
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .unwrap_or(name);
    validate_branch_name(&repo, branch)?;

    let managed = managed_root(worktree_root, &repo)?;
    fs::create_dir_all(&managed)
        .map_err(|error| format!("could not create {}: {error}", managed.display()))?;
    let managed = plain_canonical(&managed)?;
    let path = managed.join(name);
    if path.exists() {
        return Err(format!(
            "worktree '{name}' already exists at {}",
            path.display()
        ));
    }

    let existing = branch_exists(&repo, branch);
    let base_name = if existing {
        if base.is_some() {
            return Err(format!(
                "branch '{branch}' already exists; --base only applies to a new branch"
            ));
        }
        None
    } else {
        Some(
            base.map(str::trim)
                .filter(|b| !b.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| default_base(&repo)),
        )
    };

    let git = Git::at(&repo);
    let path_text = path.to_string_lossy().to_string();
    match base_name.as_deref() {
        Some(base_name) => {
            // Pin the base to a commit id first: `worktree add` would
            // otherwise treat a remote branch name as something to track.
            let start = commit_id(&repo, base_name)?;
            git.run([
                "worktree",
                "add",
                "--no-track",
                "-b",
                branch,
                "--",
                &path_text,
                &start,
            ])
        }
        None => git.run(["worktree", "add", "--", &path_text, branch]),
    }
    .map_err(|error| format!("could not create worktree '{name}': {error}"))?;

    if let Some(base_name) = base_name.as_deref() {
        // Best effort: the worktree is usable without the recorded base, and
        // the branch diff falls back to the default base when it is missing.
        let _ = git.run([
            "config",
            "--local",
            &format!("branch.{branch}.{BASE_CONFIG_KEY}"),
            base_name,
        ]);
    }

    let (copied, skipped) = copy_included(&repo, &path);
    let head = commit_id(&path, "HEAD").unwrap_or_default();
    Ok(WorktreeCreated {
        worktree: WorktreeInfo {
            name: Some(name.to_string()),
            path: path_text,
            branch: Some(branch.to_string()),
            head,
            base: base_name.clone().or_else(|| recorded_base(&repo, branch)),
            main: false,
            managed: true,
            dirty: is_dirty(&path),
            locked: false,
            prunable: false,
        },
        branch_created: !existing,
        copied,
        skipped,
    })
}

/// Find a managed worktree of `repo` by name.
pub(crate) fn find(worktree_root: &Path, repo: &Path, name: &str) -> Result<WorktreeInfo, String> {
    let name = validate_worktree_name(name)?;
    list(worktree_root, repo)?
        .into_iter()
        .find(|worktree| worktree.managed && worktree.name.as_deref() == Some(name))
        .ok_or_else(|| format!("no worktree named '{name}' in this repository"))
}

/// Remove a managed worktree. Without `force`, a worktree with tracked
/// changes or untracked files is refused. `delete_branch` deletes the branch
/// only when git considers it merged (`branch -d`); an unmerged branch is
/// kept and reported, never force-deleted.
pub(crate) fn remove(
    worktree_root: &Path,
    repo: &Path,
    name: &str,
    force: bool,
    delete_branch: bool,
) -> Result<WorktreeRemoved, String> {
    let repo = toplevel(repo)?;
    let worktree = find(worktree_root, &repo, name)?;
    let main = main_checkout(&repo)?;
    if worktree.dirty && !force {
        return Err(format!(
            "worktree '{name}' has uncommitted changes or untracked files; commit them, or pass --force to discard them"
        ));
    }
    // Run from the main checkout: git refuses to remove the worktree it is
    // asked from, and `repo` may be that worktree.
    let git = Git::at(&main);
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.extend(["--", worktree.path.as_str()]);
    git.run(args)
        .map_err(|error| format!("could not remove worktree '{name}': {error}"))?;

    let mut branch_deleted = false;
    let mut branch_kept = None;
    if delete_branch {
        match worktree.branch.as_deref() {
            Some(branch) => match git.run(["branch", "-d", "--", branch]) {
                Ok(_) => {
                    branch_deleted = true;
                    let _ = git.output([
                        "config",
                        "--local",
                        "--remove-section",
                        &format!("branch.{branch}"),
                    ]);
                }
                Err(error) => branch_kept = Some(error),
            },
            None => branch_kept = Some("the worktree was on a detached HEAD".to_string()),
        }
    }
    Ok(WorktreeRemoved {
        name: name.trim().to_string(),
        path: worktree.path,
        branch: worktree.branch,
        forced: force,
        branch_deleted,
        branch_kept,
    })
}

/// A `.worktreeinclude` line as a safe relative path, or the reason it is not.
pub(crate) fn parse_include_line(line: &str) -> Option<Result<PathBuf, String>> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    if line.contains(['*', '?', '[', '!']) {
        return Some(Err(
            "patterns are not supported; list a literal path".to_string()
        ));
    }
    let path = Path::new(line.trim_end_matches('/'));
    if path.as_os_str().is_empty() {
        return Some(Err("not a path".to_string()));
    }
    let safe = path.components().all(|part| match part {
        Component::Normal(segment) => segment != ".git",
        _ => false,
    });
    if !safe {
        return Some(Err(
            "must be a relative path inside the repository, without '..' or '.git'".to_string(),
        ));
    }
    Some(Ok(path.to_path_buf()))
}

/// Copy the ignored paths `.worktreeinclude` lists from `repo` into `target`.
/// Never fails the create: every problem is reported per path.
fn copy_included(repo: &Path, target: &Path) -> (Vec<String>, Vec<IncludeSkip>) {
    let mut copied = Vec::new();
    let mut skipped = Vec::new();
    let include = repo.join(INCLUDE_FILE);
    let Ok(metadata) = fs::metadata(&include) else {
        return (copied, skipped);
    };
    let mut skip = |path: &str, reason: &str| {
        skipped.push(IncludeSkip {
            path: path.to_string(),
            reason: reason.to_string(),
        })
    };
    if metadata.len() > INCLUDE_FILE_MAX_BYTES {
        skip(INCLUDE_FILE, "file is larger than 256 KiB; nothing copied");
        return (copied, skipped);
    }
    let Ok(text) = fs::read_to_string(&include) else {
        skip(INCLUDE_FILE, "could not be read as UTF-8; nothing copied");
        return (copied, skipped);
    };
    for (index, line) in text.lines().enumerate() {
        let Some(parsed) = parse_include_line(line) else {
            continue;
        };
        if index >= INCLUDE_MAX_ENTRIES {
            skip(line.trim(), "past the 1000-entry limit");
            continue;
        }
        let relative = match parsed {
            Ok(relative) => relative,
            Err(reason) => {
                skip(line.trim(), &reason);
                continue;
            }
        };
        let label = relative.to_string_lossy().replace('\\', "/");
        let source = repo.join(&relative);
        let Ok(source_meta) = fs::symlink_metadata(&source) else {
            skip(&label, "does not exist in the repository");
            continue;
        };
        if source_meta.file_type().is_symlink() {
            skip(&label, "is a symbolic link");
            continue;
        }
        // Only ignored paths: a tracked file is already in the checkout, and
        // copying over it would carry uncommitted edits into the new branch.
        if !Git::at(repo).succeeds(["check-ignore", "--quiet", "--", &label]) {
            skip(&label, "is not ignored by git");
            continue;
        }
        let destination = target.join(&relative);
        if destination.exists() {
            skip(&label, "already exists in the worktree");
            continue;
        }
        let mut budget = INCLUDE_MAX_FILES_PER_ENTRY;
        match copy_tree(&source, &destination, &mut budget) {
            Ok(()) => copied.push(label),
            Err(error) => skip(&label, &error),
        }
    }
    (copied, skipped)
}

/// Copy a file or directory, skipping symbolic links and nested `.git`.
fn copy_tree(source: &Path, destination: &Path, budget: &mut usize) -> Result<(), String> {
    let metadata = fs::symlink_metadata(source).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    if metadata.is_dir() {
        fs::create_dir_all(destination).map_err(|error| error.to_string())?;
        for entry in fs::read_dir(source).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if entry.file_name() == ".git" {
                continue;
            }
            copy_tree(&entry.path(), &destination.join(entry.file_name()), budget)?;
        }
        return Ok(());
    }
    if *budget == 0 {
        return Err(format!(
            "has more than {INCLUDE_MAX_FILES_PER_ENTRY} files; copy stopped part-way"
        ));
    }
    *budget -= 1;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    // `fs::copy` keeps permission bits, so a `0600` `.env` stays `0600`.
    fs::copy(source, destination).map_err(|error| error.to_string())?;
    Ok(())
}
