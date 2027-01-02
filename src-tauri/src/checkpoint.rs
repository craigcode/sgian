//! Checkpoints: snapshots of a working tree an agent is changing, so a turn
//! can be reviewed on its own and undone.
//!
//! A checkpoint is an ordinary commit that no branch points at, held by a
//! hidden ref: `refs/sgian/checkpoints/<scope>/<sequence>`, where `<scope>`
//! is sixteen hex digits of the SHA-256 of the working tree's path (each
//! worktree has its own series) and `<sequence>` counts from 1. Hidden refs
//! are not branches or tags, so they never show in `git branch`, are not
//! pushed by default, and keep their objects alive until they are deleted.
//!
//! Capture never touches the user's index, branch or working tree: the tree
//! is built in a scratch copy of the index (`git add -A`, so untracked files
//! are included and ignored ones are not) and committed with `commit-tree`.
//!
//! Restore puts the working tree back to a checkpoint. It first captures the
//! current state as a new checkpoint, so a restore can itself be undone, then
//! deletes files created since and restores the rest. The index is left as
//! it was; ignored files are never touched.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::git::{read_deadline, sha256_hex, toplevel, Git};
use crate::gitdiff::ScratchIndex;

/// Ref namespace for every checkpoint the daemon writes.
pub(crate) const CHECKPOINT_REF_ROOT: &str = "refs/sgian/checkpoints";
/// The oldest checkpoints of a working tree are dropped past this many.
pub(crate) const CHECKPOINT_MAX_PER_SCOPE: usize = 200;
pub(crate) const CHECKPOINT_LABEL_MAX_BYTES: usize = 200;
/// Leave time within the clients' one-minute wait for the undo ID to arrive.
pub(crate) const RESTORE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Checkpoint {
    /// The sequence number within this working tree's series.
    pub(crate) id: u64,
    pub(crate) commit: String,
    pub(crate) label: String,
    pub(crate) created_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct CheckpointCreated {
    #[serde(flatten)]
    pub(crate) checkpoint: Checkpoint,
    /// Nothing had changed since the latest checkpoint, which is returned
    /// instead of a duplicate.
    pub(crate) unchanged: bool,
    pub(crate) root: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct CheckpointRestored {
    pub(crate) root: String,
    /// The checkpoint the working tree now matches.
    pub(crate) restored: Checkpoint,
    /// The state just before the restore; restore this to undo it.
    pub(crate) undo: Checkpoint,
    /// Bounded prefix of the files deleted by the restore.
    pub(crate) removed: Vec<String>,
    pub(crate) removed_count: usize,
}

/// The ref prefix for one working tree's series (with a trailing slash).
pub(crate) fn scope_prefix(root: &Path) -> String {
    let key = &sha256_hex(root.to_string_lossy().as_bytes())[..16];
    format!("{CHECKPOINT_REF_ROOT}/{key}/")
}

fn ref_name(root: &Path, id: u64) -> String {
    // Zero-padded so `for-each-ref`'s name order is sequence order.
    format!("{}{id:08}", scope_prefix(root))
}

/// One line for a commit subject: control characters out, length bounded.
pub(crate) fn clean_label(label: &str) -> String {
    let mut cleaned: String = label
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    crate::gitdiff::truncate_at_char(&mut cleaned, CHECKPOINT_LABEL_MAX_BYTES);
    if cleaned.is_empty() {
        "checkpoint".to_string()
    } else {
        cleaned
    }
}

/// A working tree's checkpoints, oldest first.
pub(crate) fn list(dir: &Path) -> Result<Vec<Checkpoint>, String> {
    list_before(dir, read_deadline())
}

fn list_before(dir: &Path, deadline: Instant) -> Result<Vec<Checkpoint>, String> {
    let git = Git::at(dir).deadline(Some(deadline));
    let root = git.toplevel()?;
    read_refs(&git.in_dir(&root), &root)
}

/// The shared refs can be read from another checkout of the same repository.
pub(crate) fn list_in(repo: &Path, root: &Path) -> Result<Vec<Checkpoint>, String> {
    read_refs(&Git::at(repo), root)
}

fn read_refs(git: &Git, root: &Path) -> Result<Vec<Checkpoint>, String> {
    let prefix = scope_prefix(root);
    let text = git.run([
        "for-each-ref",
        "--sort=refname",
        "--format=%(refname)%09%(objectname)%09%(committerdate:unix)%09%(contents:subject)",
        &prefix,
    ])?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let id = fields.next()?.strip_prefix(&prefix)?.parse().ok()?;
            let commit = fields.next()?.to_string();
            let seconds: u64 = fields.next()?.parse().ok()?;
            Some(Checkpoint {
                id,
                commit,
                label: clean_label(fields.next().unwrap_or("")),
                created_at_ms: seconds.saturating_mul(1000),
            })
        })
        .collect())
}

#[cfg(test)]
pub(crate) fn resolve(dir: &Path, id: &str) -> Result<Checkpoint, String> {
    resolve_before(dir, id, read_deadline())
}

pub(crate) fn resolve_before(
    dir: &Path,
    id: &str,
    deadline: Instant,
) -> Result<Checkpoint, String> {
    find_checkpoint(list_before(dir, deadline)?, id)
}

fn find_checkpoint(checkpoints: Vec<Checkpoint>, id: &str) -> Result<Checkpoint, String> {
    let id = id.trim();
    let found = if id == "latest" {
        checkpoints.into_iter().last()
    } else {
        let wanted: u64 = id
            .parse()
            .map_err(|_| format!("'{id}' is not a checkpoint number or 'latest'"))?;
        checkpoints
            .into_iter()
            .find(|checkpoint| checkpoint.id == wanted)
    };
    found.ok_or_else(|| format!("no checkpoint '{id}' for this working tree"))
}

/// Write the working tree (tracked changes and untracked files; nothing
/// ignored) as a tree object, without touching the user's index.
fn snapshot_tree(git: Git) -> Result<String, String> {
    let scratch = ScratchIndex::copy_of(&git, "checkpoint")?;
    let git = git.env("GIT_INDEX_FILE", scratch.path());
    git.run(["add", "--all", "--", "."])
        .map_err(|error| format!("could not snapshot the working tree: {error}"))?;
    git.run(["write-tree"])
}

/// Capture the working tree `dir` is in as a new checkpoint.
pub(crate) fn create(dir: &Path, label: &str) -> Result<CheckpointCreated, String> {
    create_within(dir, label, None)
}

/// Discovery, snapshot, ref lookup, commit and pruning share one budget.
pub(crate) fn create_within(
    dir: &Path,
    label: &str,
    limit: Option<Duration>,
) -> Result<CheckpointCreated, String> {
    let git = Git::at(dir).deadline(limit.map(|limit| Instant::now() + limit));
    let root = git.toplevel()?;
    create_in(&git.in_dir(&root), &root, label)
}

pub(crate) fn create_in(git: &Git, root: &Path, label: &str) -> Result<CheckpointCreated, String> {
    capture(git, root, label, None)
}

fn capture(
    git: &Git,
    root: &Path,
    label: &str,
    restoring: Option<u64>,
) -> Result<CheckpointCreated, String> {
    let label = clean_label(label);
    let tree = snapshot_tree(git.in_dir(root))?;
    let existing = read_refs(git, root)?;
    if let Some(latest) = existing.last() {
        // A missing old tree must not prevent creating a new undo point.
        let previous = git.run_optional([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{}^{{tree}}", latest.commit),
        ])?;
        if previous.as_deref() == Some(tree.as_str()) {
            return Ok(CheckpointCreated {
                checkpoint: latest.clone(),
                unchanged: true,
                root: root.to_string_lossy().to_string(),
            });
        }
    }

    let mut args = vec!["commit-tree".to_string(), tree];
    if let Some(head) = git.optional_commit_id("HEAD")? {
        args.extend(["-p".to_string(), head]);
    }
    args.extend(["-m".to_string(), label.clone()]);
    // A fixed identity: the user may have none configured, and a checkpoint
    // is the daemon's record, not the user's commit. Signing is off for the
    // same reason (and would prompt).
    let commit = git
        .in_dir(root)
        .env("GIT_AUTHOR_NAME", "Sgian")
        .env("GIT_AUTHOR_EMAIL", "checkpoint@sgian.invalid")
        .env("GIT_COMMITTER_NAME", "Sgian")
        .env("GIT_COMMITTER_EMAIL", "checkpoint@sgian.invalid")
        .run(
            ["-c".to_string(), "commit.gpgsign=false".to_string()]
                .into_iter()
                .chain(args),
        )
        .map_err(|error| format!("could not write the checkpoint: {error}"))?;

    // Two captures can race for the same number: `update-ref` with an empty
    // old value only creates, so the loser moves on to the next one.
    let mut id = existing.last().map(|latest| latest.id + 1).unwrap_or(1);
    let mut attempts = 0;
    loop {
        let created = git.output(["update-ref", &ref_name(root, id), &commit, ""])?;
        if created.ok {
            break;
        }
        attempts += 1;
        if attempts >= 8 {
            return Err(format!(
                "could not record the checkpoint: {}",
                created.stderr.trim()
            ));
        }
        id += 1;
    }

    if existing.len() + 1 > CHECKPOINT_MAX_PER_SCOPE {
        for old in &existing[..existing.len() + 1 - CHECKPOINT_MAX_PER_SCOPE] {
            // Never prune the target while making its undo point. A refused
            // restore must be retryable. The next capture catches up.
            if restoring == Some(old.id) {
                continue;
            }
            if git.check_deadline().is_err() {
                break;
            }
            let _ = git.output(["update-ref", "-d", &ref_name(root, old.id), &old.commit]);
        }
    }

    let created_at_ms = git
        .run(["show", "-s", "--format=%ct", &commit])
        .ok()
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .unwrap_or(0)
        .saturating_mul(1000);
    Ok(CheckpointCreated {
        checkpoint: Checkpoint {
            id,
            commit,
            label,
            created_at_ms,
        },
        unchanged: false,
        root: root.to_string_lossy().to_string(),
    })
}

#[cfg(test)]
pub(crate) fn restore(dir: &Path, id: &str) -> Result<CheckpointRestored, String> {
    restore_before(dir, id, Instant::now() + RESTORE_TIMEOUT)
}

/// Put the working tree back to checkpoint `id`.
pub(crate) fn restore_before(
    dir: &Path,
    id: &str,
    deadline: Instant,
) -> Result<CheckpointRestored, String> {
    let git = Git::at(dir).deadline(Some(deadline));
    let root = git.toplevel()?;
    let git = git.in_dir(&root);
    let target = find_checkpoint(read_refs(&git, &root)?, id)?;
    let undo = capture(
        &git,
        &root,
        &format!("before restoring checkpoint {}", target.id),
        Some(target.id),
    )?
    .checkpoint;
    let (removed, removed_count) = restore_files(&git, &root, &target.commit, &undo.commit)
        .map_err(|error| {
            format!(
                "could not restore checkpoint {}: {error}. Undo checkpoint: {}",
                target.id, undo.id
            )
        })?;
    Ok(CheckpointRestored {
        root: root.to_string_lossy().to_string(),
        restored: target,
        undo,
        removed,
        removed_count,
    })
}

/// A target-only path may already exist outside the undo tree, for example
/// if a draft has since been added to .gitignore. Git restore overwrites
/// such files. Check each component without following a link. A file/dir
/// swap is safe only if every displaced file is in the undo checkpoint.
fn check_destination(
    git: &Git,
    root: &Path,
    relative: &Path,
    removals: &HashSet<&Path>,
) -> Result<(), String> {
    let mut prefix = std::path::PathBuf::new();
    let collision = || {
        format!(
            "refusing to overwrite ignored or unsaved work at {}",
            relative.display()
        )
    };
    for part in relative {
        prefix.push(part);
        let path = root.join(&prefix);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("cannot inspect {}: {e}", prefix.display())),
        };
        if !metadata.is_dir() || crate::worktree::linked(&metadata) {
            return if removals.contains(prefix.as_path()) {
                Ok(())
            } else {
                Err(collision())
            };
        }
    }

    // A directory occupies the destination of a file. Do not let Git
    // replace a directory containing even one unrecorded child.
    let mut dirs = vec![prefix];
    while let Some(dir) = dirs.pop() {
        let mut entries = fs::read_dir(root.join(&dir))
            .map_err(|e| e.to_string())?
            .peekable();
        // Git cannot keep even an empty directory in the undo tree.
        if entries.peek().is_none() {
            return Err(collision());
        }
        for entry in entries {
            git.check_deadline()?;
            let entry = entry.map_err(|e| e.to_string())?;
            let child = dir.join(entry.file_name());
            let metadata = entry.metadata().map_err(|e| e.to_string())?;
            if metadata.is_dir() && !crate::worktree::linked(&metadata) {
                dirs.push(child);
            } else if !removals.contains(child.as_path()) {
                return Err(collision());
            }
        }
    }
    Ok(())
}

/// Even with JSON escaping the preview stays well below the frame limit.
/// Preserve the full count and undo ID regardless of how many paths fit.
pub(crate) fn removal_summary<'a>(paths: impl Iterator<Item = &'a str>) -> (Vec<String>, usize) {
    let mut remaining = 64 * 1024usize;
    let mut preview = Vec::new();
    let mut count = 0;
    for path in paths {
        count += 1;
        let bytes = path.len() + 3;
        if bytes > remaining {
            remaining = 0;
            continue;
        }
        remaining -= bytes;
        preview.push(path.to_owned());
    }
    (preview, count)
}

fn restore_files(
    git: &Git,
    root: &Path,
    target: &str,
    undo: &str,
) -> Result<(Vec<String>, usize), String> {
    // Finish all read-only checks before deleting a single file. An empty
    // tree is the only tree with zero bytes. Querying its size is bounded
    // even when listing its top-level entries would exceed the output cap.
    let has_files = git
        .run(["cat-file", "-s", &format!("{target}^{{tree}}")])?
        .parse::<u64>()
        .map_err(|_| "invalid checkpoint tree size")?
        != 0;
    // Files that exist now and did not at the checkpoint: restoring content
    // alone would leave them behind.
    let created_since = git.run_utf8([
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--diff-filter=A",
        target,
        undo,
    ])?;
    let target_only = git.run_utf8([
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--diff-filter=D",
        target,
        undo,
    ])?;
    let created = created_since.split_terminator('\0');
    let destinations = target_only.split_terminator('\0');
    if created.clone().chain(destinations.clone()).any(|relative| {
        relative.is_empty()
            || !Path::new(relative)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    }) {
        return Err("checkpoint diff contains a path outside the working tree".into());
    }
    if !target_only.is_empty() {
        let removals = created.clone().map(Path::new).collect();
        for relative in destinations {
            git.check_deadline()?;
            check_destination(git, root, Path::new(relative), &removals)?;
        }
    }
    let summary = removal_summary(created.clone());
    for relative in created {
        git.check_deadline()?;
        let path = root.join(relative);
        fs::remove_file(&path).map_err(|e| format!("could not remove {relative}: {e}"))?;
        // Drop directories the removal emptied, up to the root.
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if dir == root || fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }

    // Worktree only: the user's index keeps whatever they had staged.
    if has_files {
        git.run([
            "restore",
            &format!("--source={target}"),
            "--worktree",
            "--",
            ".",
        ])?;
    }
    Ok(summary)
}

/// Delete every checkpoint of the working tree `dir` is in; returns how many.
pub(crate) fn clear(dir: &Path) -> Result<usize, String> {
    let root = toplevel(dir)?;
    let checkpoints = list_in(&root, &root)?;
    clear_refs(&root, &root, &checkpoints)
}

/// Delete only the refs observed before removal, checking their old object
/// IDs so a new checkpoint at the same path cannot be deleted by accident.
pub(crate) fn clear_refs(
    repo: &Path,
    root: &Path,
    checkpoints: &[Checkpoint],
) -> Result<usize, String> {
    let git = Git::at(repo);
    for checkpoint in checkpoints {
        git.run([
            "update-ref",
            "-d",
            &ref_name(root, checkpoint.id),
            &checkpoint.commit,
        ])?;
    }
    Ok(checkpoints.len())
}
