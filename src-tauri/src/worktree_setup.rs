//! A repository's setup script for new worktrees (`.worktreesetup`): the
//! commands a fresh checkout needs before work starts, such as installing
//! dependencies. A script from a repository is code from whoever can push to
//! it, so it never runs until the person has read it and approved that exact
//! content. The approval is by SHA-256: a changed script, on any branch, asks
//! again. See docs/design/worktrees-diff-checkpoints.md.
//!
//! The script is read from the new worktree (so a branch's own version is the
//! one that runs), staged as a private copy named by its hash, and that copy
//! is what runs: editing the file after it was read cannot change what was
//! approved. It runs with `/bin/sh` in a shell pane opened in the worktree,
//! so its output is visible and it can ask questions; the pane then becomes
//! an ordinary shell.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::git::sha256_hex;

pub(crate) const SETUP_FILE: &str = ".worktreesetup";
/// A larger script is refused: it is meant to be read before it is approved.
pub(crate) const SETUP_MAX_BYTES: u64 = 64 * 1024;
const APPROVALS_FILE: &str = "worktree-setup.json";
const STAGED_DIR: &str = "worktree-setup";

/// The setup script as read from a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SetupScript {
    pub(crate) hash: String,
    pub(crate) content: String,
}

/// Read `.worktreesetup` from the root of `worktree`. `Ok(None)` when there
/// is none. A symlink, a directory, a file over the size limit or one that is
/// not UTF-8 text is refused rather than run.
pub(crate) fn read(worktree: &Path) -> Result<Option<SetupScript>, String> {
    let path = worktree.join(SETUP_FILE);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{SETUP_FILE}: {error}")),
    };
    if !metadata.file_type().is_file() {
        return Err(format!(
            "{SETUP_FILE} is not a regular file, so it is not run"
        ));
    }
    if metadata.len() > SETUP_MAX_BYTES {
        return Err(format!(
            "{SETUP_FILE} is larger than {} KiB, so it is not run",
            SETUP_MAX_BYTES / 1024
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .and_then(|file| file.take(SETUP_MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("{SETUP_FILE}: {error}"))?;
    if bytes.len() as u64 > SETUP_MAX_BYTES {
        return Err(format!(
            "{SETUP_FILE} is larger than {} KiB, so it is not run",
            SETUP_MAX_BYTES / 1024
        ));
    }
    let hash = sha256_hex(&bytes);
    let content = String::from_utf8(bytes)
        .map_err(|_| format!("{SETUP_FILE} is not UTF-8 text, so it is not run"))?;
    Ok(Some(SetupScript { hash, content }))
}

/// Approved script hashes, per repository (keyed like its ledger).
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Approvals {
    #[serde(default)]
    pub(crate) repos: BTreeMap<String, BTreeSet<String>>,
}

impl Approvals {
    pub(crate) fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(APPROVALS_FILE)
    }

    /// The saved approvals; none when the file is missing. A damaged file is
    /// an error, not an empty list, so it cannot quietly drop approvals and
    /// cannot be mistaken for one that grants them.
    pub(crate) fn load(data_dir: &Path) -> Result<Self, String> {
        let path = Self::path(data_dir);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    pub(crate) fn save(&self, data_dir: &Path) -> Result<(), String> {
        let path = Self::path(data_dir);
        let text = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        crate::daemon_client::write_private_atomic(&path, &text)
    }

    /// Lock a stable file, since each save replaces the approvals file itself.
    /// Release the lock before writing the ledger or starting a shell.
    pub(crate) fn approve_in(data_dir: &Path, repo_key: &str, hash: &str) -> Result<bool, String> {
        let lock =
            crate::daemon_client::open_lock_file(&Self::path(data_dir).with_extension("lock"))?;
        fs4::FileExt::lock(&lock)
            .map_err(|error| format!("could not lock worktree approvals: {error}"))?;
        let mut approvals = Self::load(data_dir)?;
        if !approvals.approve(repo_key, hash) {
            return Ok(false);
        }
        approvals.save(data_dir)?;
        Ok(true)
    }

    pub(crate) fn is_approved(&self, repo_key: &str, hash: &str) -> bool {
        self.repos
            .get(repo_key)
            .is_some_and(|hashes| hashes.contains(hash))
    }

    /// True when this added an approval that was not there.
    pub(crate) fn approve(&mut self, repo_key: &str, hash: &str) -> bool {
        self.repos
            .entry(repo_key.to_string())
            .or_default()
            .insert(hash.to_string())
    }
}

/// Write the approved bytes to a private file named by their hash, and
/// return its path: the copy that runs, whatever happens to the original.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn stage(data_dir: &Path, script: &SetupScript) -> Result<PathBuf, String> {
    let dir = data_dir.join(STAGED_DIR);
    crate::daemon_client::ensure_private_dir(&dir)?;
    let path = dir.join(format!("{}.sh", script.hash));
    crate::daemon_client::write_private_atomic(&path, script.content.as_bytes())?;
    Ok(path)
}

/// The `/bin/sh -c` program that runs a staged script and then hands the pane
/// to the person's own shell. Paths arrive as arguments, never spliced into
/// the program text, so no path can be read as a command.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const RUNNER: &str = r#"script=$1; shift
printf '\033[1m== Running %s (approved) ==\033[0m\n' "$SGIAN_SETUP_FILE"
/bin/sh "$script"
code=$?
if [ "$code" -eq 0 ]; then
  printf '\033[1m== Setup finished ==\033[0m\n'
else
  printf '\033[1;31m== Setup failed (exit %s) ==\033[0m\n' "$code"
fi
exec "$@""#;

/// Arguments for `/bin/sh` that run `staged` and then exec `shell` with
/// `shell_args`.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn runner_args(staged: &Path, shell: &str, shell_args: &[String]) -> Vec<String> {
    let mut args = vec![
        "-c".to_string(),
        RUNNER.to_string(),
        "sgian-setup".to_string(),
        staged.to_string_lossy().to_string(),
        shell.to_string(),
    ];
    args.extend(shell_args.iter().cloned());
    args
}
