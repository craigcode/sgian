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

use std::fs;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::git::{commit_id, sha256_hex, toplevel, Git};
use crate::gitdiff::ScratchIndex;

/// Ref namespace for every checkpoint the daemon writes.
pub(crate) const CHECKPOINT_REF_ROOT: &str = "refs/sgian/checkpoints";
/// The oldest checkpoints of a working tree are dropped past this many.
pub(crate) const CHECKPOINT_MAX_PER_SCOPE: usize = 200;
pub(crate) const CHECKPOINT_LABEL_MAX_BYTES: usize = 200;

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
    /// Files created after the checkpoint and deleted by the restore.
    pub(crate) removed: Vec<String>,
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
    let root = toplevel(dir)?;
    list_in(&root)
}

fn list_in(root: &Path) -> Result<Vec<Checkpoint>, String> {
    let prefix = scope_prefix(root);
    let text = Git::at(root).run([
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
                label: fields.next().unwrap_or("").to_string(),
                created_at_ms: seconds.saturating_mul(1000),
            })
        })
        .collect())
}

/// Resolve `latest`, or a sequence number, to one of `dir`'s checkpoints.
pub(crate) fn resolve(dir: &Path, id: &str) -> Result<Checkpoint, String> {
    let checkpoints = list(dir)?;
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
fn snapshot_tree(root: &Path, deadline: Option<Instant>) -> Result<String, String> {
    let scratch = ScratchIndex::copy_of(root, "checkpoint")?;
    let git = || {
        Git::at(root)
            .env("GIT_INDEX_FILE", scratch.path())
            .deadline(deadline)
    };
    git()
        .run(["add", "--all", "--", "."])
        .map_err(|error| format!("could not snapshot the working tree: {error}"))?;
    git().run(["write-tree"])
}

fn tree_of(root: &Path, commit: &str) -> Option<String> {
    Git::at(root)
        .run([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{commit}^{{tree}}"),
        ])
        .ok()
}

/// Capture the working tree `dir` is in as a new checkpoint.
pub(crate) fn create(dir: &Path, label: &str) -> Result<CheckpointCreated, String> {
    create_within(dir, label, None)
}

/// [`create`], giving up if reading the working tree takes longer than
/// `limit`. Reading the tree is the only step whose cost grows with the
/// repository; a capture abandoned there has written nothing but unreferenced
/// objects, which git collects on its own.
pub(crate) fn create_within(
    dir: &Path,
    label: &str,
    limit: Option<Duration>,
) -> Result<CheckpointCreated, String> {
    let root = toplevel(dir)?;
    let label = clean_label(label);
    let tree = snapshot_tree(&root, limit.map(|limit| Instant::now() + limit))?;
    let existing = list_in(&root)?;
    if let Some(latest) = existing.last() {
        if tree_of(&root, &latest.commit).as_deref() == Some(tree.as_str()) {
            return Ok(CheckpointCreated {
                checkpoint: latest.clone(),
                unchanged: true,
                root: root.to_string_lossy().to_string(),
            });
        }
    }

    let mut args = vec!["commit-tree".to_string(), tree];
    if let Ok(head) = commit_id(&root, "HEAD") {
        args.extend(["-p".to_string(), head]);
    }
    args.extend(["-m".to_string(), label.clone()]);
    // A fixed identity: the user may have none configured, and a checkpoint
    // is the daemon's record, not the user's commit. Signing is off for the
    // same reason (and would prompt).
    let commit = Git::at(&root)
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
        let created = Git::at(&root).output(["update-ref", &ref_name(&root, id), &commit, ""])?;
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
            let _ = Git::at(&root).output(["update-ref", "-d", &ref_name(&root, old.id)]);
        }
    }

    let created_at_ms = Git::at(&root)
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

/// Put the working tree back to checkpoint `id`.
pub(crate) fn restore(dir: &Path, id: &str) -> Result<CheckpointRestored, String> {
    let root = toplevel(dir)?;
    let target = resolve(&root, id)?;
    let undo = create(&root, &format!("before restoring checkpoint {}", target.id))?.checkpoint;

    // Files that exist now and did not at the checkpoint: restoring content
    // alone would leave them behind.
    let created_since = Git::at(&root).run([
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--diff-filter=A",
        &target.commit,
        &undo.commit,
    ])?;
    let mut removed = Vec::new();
    for relative in created_since.split('\0').filter(|path| !path.is_empty()) {
        // git only reports paths inside the tree; refuse anything else
        // rather than trust that.
        let inside = Path::new(relative)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if !inside {
            continue;
        }
        let path = root.join(relative);
        if fs::remove_file(&path).is_ok() {
            removed.push(relative.to_string());
            // Drop directories the removal emptied, up to the root.
            let mut parent = path.parent();
            while let Some(dir) = parent {
                if dir == root || fs::remove_dir(dir).is_err() {
                    break;
                }
                parent = dir.parent();
            }
        }
    }

    // Worktree only: the user's index keeps whatever they had staged.
    let has_files = !Git::at(&root)
        .run(["ls-tree", "--name-only", &target.commit])?
        .is_empty();
    if has_files {
        Git::at(&root)
            .run([
                "restore",
                &format!("--source={}", target.commit),
                "--worktree",
                "--",
                ".",
            ])
            .map_err(|error| format!("could not restore checkpoint {}: {error}", target.id))?;
    }
    Ok(CheckpointRestored {
        root: root.to_string_lossy().to_string(),
        restored: target,
        undo,
        removed,
    })
}

/// Delete every checkpoint of the working tree `dir` is in; returns how many.
pub(crate) fn clear(dir: &Path) -> Result<usize, String> {
    let root = toplevel(dir)?;
    let checkpoints = list_in(&root)?;
    for checkpoint in &checkpoints {
        Git::at(&root).run(["update-ref", "-d", &ref_name(&root, checkpoint.id)])?;
    }
    Ok(checkpoints.len())
}
