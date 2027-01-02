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

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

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
    Ok(managed_path(worktree_root, &common, &main))
}

fn managed_path(worktree_root: &Path, common: &Path, main: &Path) -> PathBuf {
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
    worktree_root.join(format!("{label}-{id}"))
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
    // A failed check must never grant permission to remove a worktree.
    Git::at(path).dirty().unwrap_or(true)
}

fn recorded_base(git: &Git, branch: &str) -> Option<String> {
    git.run([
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
    list_in(worktree_root, &Git::at(repo))
}

/// Worktree detection reads each checkout. Giving each status or config a
/// new deadline would multiply the wait by the number of worktrees.
pub(crate) fn list_in(worktree_root: &Path, git: &Git) -> Result<Vec<WorktreeInfo>, String> {
    let repo = git.toplevel()?;
    let git = git.in_dir(&repo);
    let listed = parse_worktree_list(&git.run_utf8(["worktree", "list", "--porcelain"])?);
    let main = listed
        .first()
        .ok_or_else(|| format!("{} has no worktrees", repo.display()))?;
    let managed = managed_path(worktree_root, &git.common_dir()?, Path::new(&main.path));
    let managed = plain_canonical(&managed).unwrap_or(managed);
    listed
        .into_iter()
        .filter(|entry| !entry.bare)
        .enumerate()
        .map(|(index, entry)| {
            git.check_deadline()?;
            let path = PathBuf::from(&entry.path);
            let resolved = plain_canonical(&path).unwrap_or_else(|_| path.clone());
            let is_managed = resolved.parent() == Some(managed.as_path());
            let exists = resolved.is_dir();
            let base = entry
                .branch
                .as_deref()
                .and_then(|branch| recorded_base(&git, branch));
            let dirty = exists && git.in_dir(&resolved).dirty().unwrap_or(true);
            git.check_deadline()?;
            Ok(WorktreeInfo {
                name: is_managed
                    .then(|| {
                        resolved
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                    })
                    .flatten(),
                base,
                dirty,
                path: resolved.to_string_lossy().to_string(),
                branch: entry.branch,
                head: entry.head,
                main: index == 0,
                managed: is_managed,
                locked: entry.locked,
                prunable: entry.prunable,
            })
        })
        .collect()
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
            base: base_name.clone().or_else(|| recorded_base(&git, branch)),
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
    find_before(worktree_root, repo, name, crate::git::read_deadline())
}

pub(crate) fn find_before(
    worktree_root: &Path,
    repo: &Path,
    name: &str,
    deadline: Instant,
) -> Result<WorktreeInfo, String> {
    let name = validate_worktree_name(name)?;
    list_in(worktree_root, &Git::at(repo).deadline(Some(deadline)))?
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
        Component::Normal(segment) => safe_include_name(segment),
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
pub(crate) fn copy_included(repo: &Path, target: &Path) -> (Vec<String>, Vec<IncludeSkip>) {
    let mut copied = Vec::new();
    let mut skipped = Vec::new();
    let include = repo.join(INCLUDE_FILE);
    let Ok(metadata) = fs::symlink_metadata(&include) else {
        return (copied, skipped);
    };
    let mut skip = |path: &str, reason: &str| {
        skipped.push(IncludeSkip {
            path: path.to_string(),
            reason: reason.to_string(),
        })
    };
    if linked(&metadata) || !metadata.is_file() {
        skip(INCLUDE_FILE, "must be a regular file, not a link");
        return (copied, skipped);
    }
    let (Ok(source), Ok(destination)) = (IncludeDir::root(repo), IncludeDir::root(target)) else {
        skip(
            INCLUDE_FILE,
            "could not open the checkout directories safely",
        );
        return (copied, skipped);
    };
    if metadata.len() > INCLUDE_FILE_MAX_BYTES {
        skip(INCLUDE_FILE, "file is larger than 256 KiB; nothing copied");
        return (copied, skipped);
    }
    let mut text = String::new();
    if source
        .read_file(OsStr::new(INCLUDE_FILE))
        .and_then(|file| {
            file.take(INCLUDE_FILE_MAX_BYTES + 1)
                .read_to_string(&mut text)
        })
        .is_err()
        || text.len() as u64 > INCLUDE_FILE_MAX_BYTES
    {
        skip(INCLUDE_FILE, "could not be read as UTF-8; nothing copied");
        return (copied, skipped);
    };
    let git = Git::at(repo);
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
        let label = relative.to_string_lossy();
        let result = (|| {
            let parent = relative.parent().unwrap_or(Path::new(""));
            let name = relative.file_name().ok_or("missing filename")?;
            let src = source.walk(parent, false)?;
            let metadata = src.metadata(name)?;
            if linked(&metadata) {
                return Err("is a symbolic link".to_string());
            }
            if !git.succeeds(["check-ignore", "--quiet", "--", &label]) {
                git.check_deadline()?;
                return Err("is not ignored by git".to_string());
            }
            let dst = destination.walk(parent, true)?;
            if fs::symlink_metadata(dst.path.join(name)).is_ok() {
                return Err("already exists in the worktree".to_string());
            }
            let mut budget = INCLUDE_MAX_FILES_PER_ENTRY;
            copy_tree(&src, &dst, name, &mut budget)
        })();
        match result {
            Ok(()) => copied.push(label.replace(std::path::MAIN_SEPARATOR, "/")),
            Err(error) => skip(&label, &error),
        }
    }
    (copied, skipped)
}

fn safe_include_name(name: &OsStr) -> bool {
    let text = name.to_string_lossy();
    !(text
        .trim_end_matches([' ', '.'])
        .eq_ignore_ascii_case(".git")
        || (cfg!(windows) && text.contains(':')))
}

pub(crate) fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

/// Walk one component at a time on both sides, including every nested copy.
/// Keep the validated directory open. Child operations use no-follow
/// directory-relative handles so a rename cannot redirect a read or write.
struct IncludeDir {
    path: PathBuf,
    handle: fs::File,
}

impl IncludeDir {
    fn root(path: &Path) -> Result<Self, String> {
        if linked(&fs::symlink_metadata(path).map_err(|e| e.to_string())?) {
            return Err("checkout root is a symbolic link".into());
        }
        #[cfg(windows)]
        let handle = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            };
            let file = fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .map_err(|e| e.to_string())?;
            let meta = file.metadata().map_err(|e| e.to_string())?;
            if linked(&meta) || !meta.is_dir() {
                return Err("checkout root must be a directory without reparse points".into());
            }
            file
        };
        let path = plain_canonical(path)?;
        #[cfg(unix)]
        let handle = {
            use rustix::fs::{open, Mode, OFlags};
            open(
                &path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| e.to_string())?
            .into()
        };
        Ok(Self { path, handle })
    }

    fn metadata(&self, name: &OsStr) -> Result<fs::Metadata, String> {
        fs::symlink_metadata(self.path.join(name)).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "does not exist in the repository".into()
            } else {
                e.to_string()
            }
        })
    }

    fn walk(&self, relative: &Path, create: bool) -> Result<Self, String> {
        let mut current = Self {
            path: self.path.clone(),
            handle: self.handle.try_clone().map_err(|e| e.to_string())?,
        };
        for name in relative {
            let path = current.path.join(name);
            if create
                && matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound)
            {
                current.mkdir(name)?;
            }
            current = current.child(name)?;
        }
        Ok(current)
    }

    fn mkdir(&self, name: &OsStr) -> Result<(), String> {
        #[cfg(unix)]
        return rustix::fs::mkdirat(&self.handle, name, rustix::fs::Mode::RWXU)
            .map_err(|e| e.to_string());
        #[cfg(windows)]
        self.open_relative(name, true, true)
            .map(drop)
            .map_err(|e| e.to_string())
    }

    fn child(&self, name: &OsStr) -> Result<Self, String> {
        let meta = self.metadata(name)?;
        if linked(&meta) || !meta.is_dir() {
            return Err("a parent directory is a symbolic link or is not a directory".into());
        }
        let path = plain_canonical(&self.path.join(name))?;
        if path.parent() != Some(self.path.as_path()) {
            return Err("directory resolves outside the checkout".into());
        }
        #[cfg(unix)]
        let handle = {
            use rustix::fs::{openat, Mode, OFlags};
            openat(
                &self.handle,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| e.to_string())?
            .into()
        };
        #[cfg(windows)]
        let handle = self
            .open_relative(name, true, false)
            .map_err(|e| e.to_string())?;
        Ok(Self { path, handle })
    }

    fn read_file(&self, name: &OsStr) -> io::Result<fs::File> {
        let path = self.path.join(name);
        if path.canonicalize()?.parent() != Some(self.path.canonicalize()?.as_path()) {
            return Err(io::Error::other("file resolves outside the checkout"));
        }
        #[cfg(unix)]
        let file: fs::File = {
            use rustix::fs::{openat, Mode, OFlags};
            openat(
                &self.handle,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )?
            .into()
        };
        #[cfg(windows)]
        let file = self.open_relative(name, false, false)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        Ok(file)
    }

    fn create_file(&self, name: &OsStr) -> io::Result<fs::File> {
        #[cfg(unix)]
        {
            use rustix::fs::{openat, Mode, OFlags};
            Ok(openat(
                &self.handle,
                name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )?
            .into())
        }
        #[cfg(windows)]
        self.open_relative(name, false, true)
    }

    /// Open exactly one component relative to the directory we validated.
    /// Opening by a full Win32 path would resolve its parent again, even
    /// when FILE_FLAG_OPEN_REPARSE_POINT protects the leaf.
    #[cfg(windows)]
    fn open_relative(&self, name: &OsStr, directory: bool, create: bool) -> io::Result<fs::File> {
        use std::os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle},
        };
        use windows_sys::Wdk::{
            Foundation::OBJECT_ATTRIBUTES,
            Storage::FileSystem::{
                NtCreateFile, FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
                FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
            },
        };
        use windows_sys::Win32::{
            Foundation::{
                RtlNtStatusToDosError, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, UNICODE_STRING,
            },
            Storage::FileSystem::{
                FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            },
            System::IO::IO_STATUS_BLOCK,
        };

        if Path::new(name).file_name() != Some(name) || !safe_include_name(name) {
            return Err(io::Error::other("invalid worktree path component"));
        }
        let mut wide: Vec<u16> = name.encode_wide().collect();
        let bytes = u16::try_from(std::mem::size_of_val(wide.as_slice()))
            .map_err(|_| io::Error::other("worktree filename too long"))?;
        let component = UNICODE_STRING {
            Buffer: wide.as_mut_ptr(),
            Length: bytes,
            MaximumLength: bytes,
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.handle.as_raw_handle(),
            ObjectName: &component,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let access = if create && !directory {
            FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES
        } else {
            FILE_GENERIC_READ
        };
        let kind = if directory {
            FILE_DIRECTORY_FILE
        } else {
            FILE_NON_DIRECTORY_FILE
        };
        let mut handle = std::ptr::null_mut();
        let mut result = IO_STATUS_BLOCK::default();
        // SAFETY: The parent handle, counted UTF-16 name and all referenced
        // buffers stay live for this synchronous call. FILE_CREATE is
        // exclusive. No reparse object is ever followed or used for data.
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                access,
                &attributes,
                &mut result,
                std::ptr::null(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                if create { FILE_CREATE } else { FILE_OPEN },
                kind | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            // SAFETY: NTSTATUS is returned directly from NtCreateFile.
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(status) } as i32,
            ));
        }
        // SAFETY: a successful NtCreateFile transferred one owned handle.
        let file = unsafe { fs::File::from_raw_handle(handle) };
        let metadata = file.metadata()?;
        if linked(&metadata) || metadata.is_dir() != directory {
            return Err(io::Error::other("unexpected file type or reparse point"));
        }
        Ok(file)
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_include_operations_stay_bound_to_the_opened_directory() {
    let checkout = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    fs::write(checkout.path().join("input"), "inside").unwrap();
    fs::write(other.path().join("input"), "outside").unwrap();
    let mut dir = IncludeDir::root(checkout.path()).unwrap();
    // Model a changed path resolution without needing symlink privileges.
    dir.path = plain_canonical(other.path()).unwrap();
    let mut text = String::new();
    dir.read_file(OsStr::new("input"))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "inside");
    dir.create_file(OsStr::new("output")).unwrap();
    dir.mkdir(OsStr::new("child")).unwrap();
    assert!(checkout.path().join("output").is_file());
    assert!(checkout.path().join("child").is_dir());
    assert!(!other.path().join("output").exists());
    assert!(!other.path().join("child").exists());
    assert!(dir.create_file(OsStr::new("input")).is_err());
    assert!(dir
        .open_relative(OsStr::new("../input"), false, false)
        .is_err());
}

fn copy_tree(
    src: &IncludeDir,
    dst: &IncludeDir,
    name: &OsStr,
    budget: &mut usize,
) -> Result<(), String> {
    let metadata = src.metadata(name)?;
    if linked(&metadata) || !safe_include_name(name) {
        return Ok(());
    }
    if metadata.is_dir() {
        let src = src.child(name)?;
        dst.mkdir(name)?;
        let dst = dst.child(name)?;
        for entry in fs::read_dir(&src.path).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            copy_tree(&src, &dst, &entry.file_name(), budget)?;
        }
        return Ok(());
    }
    if !metadata.is_file() {
        return Err("not a regular file".into());
    }
    if *budget == 0 {
        return Err(format!(
            "has more than {INCLUDE_MAX_FILES_PER_ENTRY} files; copy stopped part-way"
        ));
    }
    *budget -= 1;
    let mut input = src.read_file(name).map_err(|e| e.to_string())?;
    let mut output = dst.create_file(name).map_err(|e| e.to_string())?;
    io::copy(&mut input, &mut output).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = input
            .metadata()
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o777;
        output
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
