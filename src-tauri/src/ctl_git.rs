//! `sgian ctl worktree`, `ctl diff` and `ctl checkpoint`: the command-line
//! face of `worktree.rs`, `gitdiff.rs` and `checkpoint.rs`. Parsing is kept
//! apart from the requests so the parsers are testable without a daemon.

use super::*;
use crate::gitdiff::DiffScope;

/// `--pane`, `--worktree` and `--repo`, shared by `diff` and `checkpoint`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TargetArgs {
    pub(crate) pane: Option<String>,
    pub(crate) worktree: Option<String>,
    pub(crate) repo: Option<String>,
}

impl TargetArgs {
    /// Consume a target flag at `args[*index]`; `false` when it is not one.
    fn take(&mut self, args: &[String], index: &mut usize) -> Result<bool, String> {
        let slot = match args[*index].as_str() {
            "--pane" => &mut self.pane,
            "--worktree" => &mut self.worktree,
            "--repo" => &mut self.repo,
            _ => return Ok(false),
        };
        let flag = &args[*index];
        if slot.is_some() {
            return Err(format!("{flag} given more than once"));
        }
        *slot = Some(
            args.get(*index + 1)
                .filter(|value| !value.starts_with("--"))
                .ok_or_else(|| format!("{flag} requires a value"))?
                .clone(),
        );
        *index += 2;
        Ok(true)
    }

    fn is_empty(&self) -> bool {
        self.pane.is_none() && self.worktree.is_none() && self.repo.is_none()
    }

    /// Resolve to the wire target. With no flag, a local invocation acts on
    /// the directory it was run from, so `sgian ctl diff` inside a worktree
    /// pane reviews that worktree rather than the workspace.
    fn resolve(self, client: &DaemonClient, default_to_cwd: bool) -> Result<GitTarget, String> {
        if self.pane.is_some() && (self.worktree.is_some() || self.repo.is_some()) {
            return Err("--pane cannot be combined with --worktree or --repo".to_string());
        }
        let repo = if self.is_empty() {
            cwd_checkout(default_to_cwd)
        } else {
            self.repo
        };
        Ok(GitTarget {
            pane_id: self
                .pane
                .map(|pane| resolve_pane_ref(client, &pane))
                .transpose()?,
            worktree: self.worktree,
            repo,
        })
    }
}

fn flag_value<'a>(args: &'a [String], index: usize, what: &str) -> Result<&'a String, String> {
    args.get(index + 1)
        .ok_or_else(|| format!("{} requires {what}", args[index]))
}

// ----- worktree -----

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorktreeCommand {
    Create {
        name: String,
        branch: Option<String>,
        base: Option<String>,
        repo: Option<String>,
        skip_setup: bool,
    },
    Setup {
        name: String,
        approve: Option<String>,
        repo: Option<String>,
    },
    List {
        repo: Option<String>,
    },
    Remove {
        name: String,
        force: bool,
        delete_branch: bool,
        repo: Option<String>,
    },
}

pub(crate) fn parse_worktree_args(args: &[String]) -> Result<WorktreeCommand, String> {
    let verb = args.first().map(String::as_str).unwrap_or("list");
    let rest = args.get(1..).unwrap_or_default();
    let mut name = None;
    let mut branch = None;
    let mut base = None;
    let mut repo = None;
    let mut force = false;
    let mut delete_branch = false;
    let mut skip_setup = false;
    let mut approve = None;
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "--repo" => {
                repo = Some(flag_value(rest, index, "a path")?.clone());
                index += 2;
            }
            "--branch" if verb == "create" => {
                branch = Some(flag_value(rest, index, "a branch name")?.clone());
                index += 2;
            }
            "--base" if verb == "create" => {
                base = Some(flag_value(rest, index, "a branch or commit")?.clone());
                index += 2;
            }
            "--no-setup" if matches!(verb, "create" | "add") => {
                skip_setup = true;
                index += 1;
            }
            "--approve" if verb == "setup" => {
                approve = Some(flag_value(rest, index, "the script's hash")?.clone());
                index += 2;
            }
            "--force" if matches!(verb, "remove" | "rm") => {
                force = true;
                index += 1;
            }
            "--delete-branch" if matches!(verb, "remove" | "rm") => {
                delete_branch = true;
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unexpected worktree {verb} option: {other}"));
            }
            other => {
                if name.replace(other.to_string()).is_some() {
                    return Err(format!("worktree {verb} takes one name"));
                }
                index += 1;
            }
        }
    }
    match verb {
        "create" | "add" => Ok(WorktreeCommand::Create {
            name: name.ok_or("worktree create requires a name")?,
            branch,
            base,
            repo,
            skip_setup,
        }),
        "setup" => Ok(WorktreeCommand::Setup {
            name: name.ok_or("worktree setup requires a name")?,
            approve,
            repo,
        }),
        "list" | "ls" => {
            if name.is_some() {
                return Err("worktree list takes no name".to_string());
            }
            Ok(WorktreeCommand::List { repo })
        }
        "remove" | "rm" => Ok(WorktreeCommand::Remove {
            name: name.ok_or("worktree remove requires a name")?,
            force,
            delete_branch,
            repo,
        }),
        other => Err(format!(
            "unknown worktree command '{other}': expected create, list, remove or setup"
        )),
    }
}

/// What happened to a worktree's setup script, for people: the pane it runs
/// in, or the script itself with the command that approves it.
fn write_setup(out: &mut impl Write, name: &str, setup: &Value) -> Result<(), String> {
    let wrote = |result: std::io::Result<()>| {
        result.map_err(|error| format!("failed to write stdout: {error}"))
    };
    if setup.is_null() {
        return Ok(());
    }
    if let Some(error) = setup["error"].as_str() {
        return wrote(writeln!(out, "setup	not run	{error}"));
    }
    let file = setup["file"].as_str().unwrap_or(".worktreesetup");
    let hash = setup["hash"].as_str().unwrap_or("");
    if let Some(pane) = setup["pane_id"].as_str() {
        return wrote(writeln!(out, "setup	running	{pane}	{file}"));
    }
    wrote(writeln!(
        out,
        "setup	needs approval	{file}	sha256 {hash}\n\n{}\n\nThis runs with your permissions in every new worktree of this repository. \
         Read it, then approve this content and run it:\n  sgian ctl worktree setup {name} --approve {hash}",
        setup["content"].as_str().unwrap_or("").trim_end()
    ))
}

/// `repo` for a worktree request: the flag, else (run locally) the current
/// directory, so the command works from inside any checkout of the repo.
fn repo_or_cwd(repo: Option<String>, default_to_cwd: bool) -> Option<String> {
    repo.or_else(|| cwd_checkout(default_to_cwd))
}

/// The directory this command was run from, when it is run locally and that
/// directory is inside a git working tree; `None` leaves the daemon to use
/// the workspace (a remote daemon cannot see this machine's directories).
fn cwd_checkout(default_to_cwd: bool) -> Option<String> {
    if !default_to_cwd {
        return None;
    }
    let dir = std::env::current_dir().ok()?;
    crate::git::toplevel(&dir).ok()?;
    Some(dir.to_string_lossy().to_string())
}

pub(crate) fn control_worktree(
    client: &DaemonClient,
    command: WorktreeCommand,
    default_to_cwd: bool,
    json_output: bool,
) -> Result<(), String> {
    let mut stdout = std::io::stdout();
    let wrote = |result: std::io::Result<()>| {
        result.map_err(|error| format!("failed to write stdout: {error}"))
    };
    match command {
        WorktreeCommand::Create {
            name,
            branch,
            base,
            repo,
            skip_setup,
        } => {
            let created: Value = client.request(DaemonRequest::WorktreeCreate {
                repo: repo_or_cwd(repo, default_to_cwd),
                name: name.clone(),
                branch,
                base,
                skip_setup,
            })?;
            if json_output {
                return write_json_stdout(&created);
            }
            wrote(writeln!(
                stdout,
                "{}\t{}\t{}",
                created["name"].as_str().unwrap_or(""),
                created["branch"].as_str().unwrap_or(""),
                created["path"].as_str().unwrap_or("")
            ))?;
            for path in created["copied"].as_array().into_iter().flatten() {
                wrote(writeln!(stdout, "copied\t{}", path.as_str().unwrap_or("")))?;
            }
            for skip in created["skipped"].as_array().into_iter().flatten() {
                wrote(writeln!(
                    stdout,
                    "skipped\t{}\t{}",
                    skip["path"].as_str().unwrap_or(""),
                    skip["reason"].as_str().unwrap_or("")
                ))?;
            }
            write_setup(&mut stdout, &name, &created["setup"])
        }
        WorktreeCommand::Setup {
            name,
            approve,
            repo,
        } => {
            let setup: Value = client.request(DaemonRequest::WorktreeSetup {
                repo: repo_or_cwd(repo, default_to_cwd),
                name: name.clone(),
                approve,
            })?;
            if json_output {
                return write_json_stdout(&setup);
            }
            write_setup(&mut stdout, &name, &setup)
        }
        WorktreeCommand::List { repo } => {
            let listed: Value = client.request(DaemonRequest::WorktreeList {
                repo: repo_or_cwd(repo, default_to_cwd),
            })?;
            if json_output {
                return write_json_stdout(&listed);
            }
            for entry in listed["worktrees"].as_array().into_iter().flatten() {
                let name = match (entry["name"].as_str(), entry["main"].as_bool()) {
                    (Some(name), _) => name,
                    (None, Some(true)) => "(main)",
                    _ => "(unmanaged)",
                };
                let panes: Vec<&str> = entry["panes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                wrote(writeln!(
                    stdout,
                    "{name}\t{}\t{}\t{}\t{}",
                    entry["branch"].as_str().unwrap_or("(detached)"),
                    if entry["dirty"].as_bool() == Some(true) {
                        "dirty"
                    } else {
                        "clean"
                    },
                    if panes.is_empty() {
                        "-".to_string()
                    } else {
                        panes.join(",")
                    },
                    entry["path"].as_str().unwrap_or("")
                ))?;
            }
            Ok(())
        }
        WorktreeCommand::Remove {
            name,
            force,
            delete_branch,
            repo,
        } => {
            let removed: Value = client.request(DaemonRequest::WorktreeRemove {
                repo: repo_or_cwd(repo, default_to_cwd),
                name,
                force,
                delete_branch,
            })?;
            if json_output {
                return write_json_stdout(&removed);
            }
            wrote(writeln!(
                stdout,
                "removed\t{}\t{}",
                removed["name"].as_str().unwrap_or(""),
                removed["path"].as_str().unwrap_or("")
            ))?;
            for pane in removed["closed_panes"].as_array().into_iter().flatten() {
                wrote(writeln!(
                    stdout,
                    "pane closed\t{}",
                    pane.as_str().unwrap_or("")
                ))?;
            }
            if removed["branch_deleted"].as_bool() == Some(true) {
                wrote(writeln!(
                    stdout,
                    "branch deleted\t{}",
                    removed["branch"].as_str().unwrap_or("")
                ))?;
            } else if let Some(reason) = removed["branch_kept"].as_str() {
                wrote(writeln!(
                    stdout,
                    "branch kept\t{}\t{reason}",
                    removed["branch"].as_str().unwrap_or("")
                ))?;
            }
            Ok(())
        }
    }
}

// ----- diff -----

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct DiffArgs {
    pub(crate) target: TargetArgs,
    pub(crate) scope: DiffScope,
    pub(crate) base: Option<String>,
    pub(crate) path: Option<String>,
    pub(crate) stat: bool,
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
}

pub(crate) fn parse_diff_args(args: &[String]) -> Result<DiffArgs, String> {
    let mut parsed = DiffArgs::default();
    let mut scope_flag: Option<&str> = None;
    let mut index = 0;
    while index < args.len() {
        if parsed.target.take(args, &mut index)? {
            continue;
        }
        match args[index].as_str() {
            flag @ ("--staged" | "--unstaged" | "--branch" | "--uncommitted") => {
                if let Some(previous) = scope_flag.replace(flag) {
                    return Err(format!("{previous} and {flag} cannot be combined"));
                }
                parsed.scope = DiffScope::parse(&flag[2..]).unwrap_or_default();
                index += 1;
            }
            "--base" => {
                parsed.base = Some(flag_value(args, index, "a branch or commit")?.clone());
                index += 2;
            }
            "--from" => {
                parsed.from = Some(flag_value(args, index, "a checkpoint")?.clone());
                index += 2;
            }
            "--to" => {
                parsed.to = Some(flag_value(args, index, "a checkpoint")?.clone());
                index += 2;
            }
            "--stat" => {
                parsed.stat = true;
                index += 1;
            }
            "--" => {
                let paths = &args[index + 1..];
                if paths.len() > 1 {
                    return Err("diff takes at most one path".to_string());
                }
                parsed.path = paths.first().cloned();
                break;
            }
            other => {
                return Err(format!(
                    "unexpected diff argument: {other} (a path goes after --)"
                ));
            }
        }
    }
    if parsed.base.is_some() && parsed.scope != DiffScope::Branch {
        return Err("--base applies only with --branch".to_string());
    }
    if parsed.to.is_some() && parsed.from.is_none() {
        return Err("--to requires --from".to_string());
    }
    if parsed.from.is_some() && scope_flag.is_some() {
        return Err(format!(
            "--from compares checkpoints and cannot be combined with {}",
            scope_flag.unwrap_or_default()
        ));
    }
    Ok(parsed)
}

pub(crate) fn control_diff(
    client: &DaemonClient,
    parsed: DiffArgs,
    default_to_cwd: bool,
    json_output: bool,
) -> Result<(), String> {
    let stat = parsed.stat;
    let diff: Value = client.request(DaemonRequest::GitDiff {
        target: parsed.target.resolve(client, default_to_cwd)?,
        scope: parsed.scope,
        base: parsed.base,
        path: parsed.path,
        stat_only: stat,
        from_checkpoint: parsed.from,
        to_checkpoint: parsed.to,
    })?;
    if json_output {
        return write_json_stdout(&diff);
    }
    let mut stdout = std::io::stdout();
    let wrote = |result: std::io::Result<()>| {
        result.map_err(|error| format!("failed to write stdout: {error}"))
    };
    if stat {
        for file in diff["files"].as_array().into_iter().flatten() {
            let count = |key: &str| {
                file[key]
                    .as_u64()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "-".to_string())
            };
            let path = match file["old_path"].as_str() {
                Some(old) => format!("{old} -> {}", file["path"].as_str().unwrap_or("")),
                None => file["path"].as_str().unwrap_or("").to_string(),
            };
            wrote(writeln!(
                stdout,
                "{}\t+{}\t-{}\t{path}",
                file["status"].as_str().unwrap_or(""),
                count("additions"),
                count("deletions")
            ))?;
        }
        wrote(writeln!(
            stdout,
            "{} files\t+{}\t-{}",
            diff["files"].as_array().map(Vec::len).unwrap_or(0),
            diff["additions"].as_u64().unwrap_or(0),
            diff["deletions"].as_u64().unwrap_or(0)
        ))?;
    } else {
        let patch = diff["patch"].as_str().unwrap_or("");
        wrote(stdout.write_all(patch.as_bytes()))?;
        if !patch.is_empty() && !patch.ends_with('\n') {
            wrote(stdout.write_all(b"\n"))?;
        }
    }
    if diff["truncated"].as_bool() == Some(true) {
        eprintln!("sgian: diff truncated at its size limit; narrow it with -- PATH");
    }
    Ok(())
}

// ----- checkpoint -----

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CheckpointVerb {
    Create { label: Option<String> },
    List,
    Restore { id: String },
    Clear,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CheckpointArgs {
    pub(crate) verb: CheckpointVerb,
    pub(crate) target: TargetArgs,
}

pub(crate) fn parse_checkpoint_args(args: &[String]) -> Result<CheckpointArgs, String> {
    let (verb, rest) = match args.first().map(String::as_str) {
        Some(verb) if !verb.starts_with('-') => (verb, &args[1..]),
        _ => ("list", args),
    };
    let mut target = TargetArgs::default();
    let mut label = None;
    let mut positional = None;
    let mut index = 0;
    while index < rest.len() {
        if target.take(rest, &mut index)? {
            continue;
        }
        match rest[index].as_str() {
            "--label" | "-m" if verb == "create" => {
                label = Some(flag_value(rest, index, "text")?.clone());
                index += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!("unexpected checkpoint {verb} option: {other}"));
            }
            other => {
                if positional.replace(other.to_string()).is_some() {
                    return Err(format!("checkpoint {verb} takes one argument"));
                }
                index += 1;
            }
        }
    }
    let verb = match verb {
        "create" => {
            if positional.is_some() {
                return Err("checkpoint create takes --label TEXT, not a bare argument".to_string());
            }
            CheckpointVerb::Create { label }
        }
        "list" | "ls" if positional.is_none() => CheckpointVerb::List,
        "restore" => CheckpointVerb::Restore {
            id: positional.ok_or("checkpoint restore requires a checkpoint number or 'latest'")?,
        },
        "clear" if positional.is_none() => CheckpointVerb::Clear,
        "list" | "ls" | "clear" => return Err(format!("checkpoint {verb} takes no argument")),
        other => {
            return Err(format!(
                "unknown checkpoint command '{other}': expected create, list, restore or clear"
            ))
        }
    };
    Ok(CheckpointArgs { verb, target })
}

pub(crate) fn control_checkpoint(
    client: &DaemonClient,
    parsed: CheckpointArgs,
    default_to_cwd: bool,
    json_output: bool,
) -> Result<(), String> {
    let target = parsed.target.resolve(client, default_to_cwd)?;
    let mut stdout = std::io::stdout();
    let wrote = |result: std::io::Result<()>| {
        result.map_err(|error| format!("failed to write stdout: {error}"))
    };
    match parsed.verb {
        CheckpointVerb::Create { label } => {
            let created: Value =
                client.request(DaemonRequest::CheckpointCreate { target, label })?;
            if json_output {
                return write_json_stdout(&created);
            }
            wrote(writeln!(
                stdout,
                "{}\t{}\t{}",
                created["id"].as_u64().unwrap_or(0),
                if created["unchanged"].as_bool() == Some(true) {
                    "unchanged"
                } else {
                    "created"
                },
                created["label"].as_str().unwrap_or("")
            ))
        }
        CheckpointVerb::List => {
            let listed: Value = client.request(DaemonRequest::CheckpointList { target })?;
            if json_output {
                return write_json_stdout(&listed);
            }
            for checkpoint in listed["checkpoints"].as_array().into_iter().flatten() {
                wrote(writeln!(
                    stdout,
                    "{}\t{}\t{}",
                    checkpoint["id"].as_u64().unwrap_or(0),
                    checkpoint["created_at_ms"].as_u64().unwrap_or(0),
                    checkpoint["label"].as_str().unwrap_or("")
                ))?;
            }
            Ok(())
        }
        CheckpointVerb::Restore { id } => {
            let request = DaemonRequest::CheckpointRestore { target, id };
            let timeout = crate::client_timeout(&request);
            let restored: Value = client.request_with_timeout(request, Some(timeout))?;
            if json_output {
                return write_json_stdout(&restored);
            }
            wrote(writeln!(
                stdout,
                "restored\t{}\tundo with: checkpoint restore {}",
                restored["restored"]["id"].as_u64().unwrap_or(0),
                restored["undo"]["id"].as_u64().unwrap_or(0)
            ))?;
            let paths = restored["removed"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            for path in paths {
                wrote(writeln!(stdout, "removed\t{}", path.as_str().unwrap_or("")))?;
            }
            if let Some(more) = restored["removed_count"]
                .as_u64()
                .and_then(|count| count.checked_sub(paths.len() as u64))
                .filter(|n| *n > 0)
            {
                wrote(writeln!(
                    stdout,
                    "removed\t{more} more paths (list truncated)"
                ))?;
            }
            Ok(())
        }
        CheckpointVerb::Clear => {
            let cleared: Value = client.request(DaemonRequest::CheckpointClear { target })?;
            if json_output {
                return write_json_stdout(&cleared);
            }
            wrote(writeln!(
                stdout,
                "cleared\t{}",
                cleared["cleared"].as_u64().unwrap_or(0)
            ))
        }
    }
}

/// `ctl commit`, `ctl push` and `ctl pr`: the command-line face of `ship.rs`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ShipVerb {
    Commit {
        message: MessageSource,
        staged_only: bool,
    },
    Push,
    PrStatus,
    PrCreate {
        title: String,
        body: MessageSource,
        base: Option<String>,
        draft: bool,
    },
    PrLog {
        job_id: u64,
    },
}

/// Text given inline, or read from a file (`-` for stdin).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MessageSource {
    None,
    Text(String),
    File(String),
}

impl MessageSource {
    fn read(self) -> Result<String, String> {
        match self {
            MessageSource::None => Ok(String::new()),
            MessageSource::Text(text) => Ok(text),
            MessageSource::File(path) if path == "-" => {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                    .map_err(|error| format!("could not read stdin: {error}"))?;
                Ok(text)
            }
            MessageSource::File(path) => {
                fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ShipArgs {
    pub(crate) verb: ShipVerb,
    pub(crate) target: TargetArgs,
}

/// Parse `commit ...`, `push ...` or `pr ...`; `command` is which.
pub(crate) fn parse_ship_args(command: &str, args: &[String]) -> Result<ShipArgs, String> {
    let (name, rest) = match command {
        "pr" => match args.first().map(String::as_str) {
            Some(verb) if !verb.starts_with('-') => (format!("pr {verb}"), &args[1..]),
            _ => ("pr status".to_string(), args),
        },
        other => (other.to_string(), args),
    };
    let mut target = TargetArgs::default();
    let mut text = MessageSource::None;
    let mut title = None;
    let mut base = None;
    let mut staged_only = false;
    let mut draft = false;
    let mut positional: Option<String> = None;
    let mut index = 0;
    let set = |slot: &mut MessageSource, value: MessageSource, flags: &str| {
        if *slot != MessageSource::None {
            return Err(format!("{flags} given more than once"));
        }
        *slot = value;
        Ok(())
    };
    while index < rest.len() {
        if target.take(rest, &mut index)? {
            continue;
        }
        let flag = rest[index].as_str();
        match (name.as_str(), flag) {
            ("commit", "-m" | "--message") => {
                let value = flag_value(rest, index, "message")?.clone();
                set(&mut text, MessageSource::Text(value), "-m/--file")?;
                index += 2;
            }
            ("commit", "-F" | "--file") | ("pr create", "--body-file") => {
                // `-` (stdin) is a value here, not a flag.
                let value = rest
                    .get(index + 1)
                    .filter(|value| *value == "-" || !value.starts_with('-'))
                    .ok_or_else(|| format!("{flag} requires a PATH (or - for stdin)"))?
                    .clone();
                set(&mut text, MessageSource::File(value), "--body/--body-file")?;
                index += 2;
            }
            ("commit", "--staged") => {
                staged_only = true;
                index += 1;
            }
            ("pr create", "--title" | "-t") => {
                title = Some(flag_value(rest, index, "title")?.clone());
                index += 2;
            }
            ("pr create", "--body" | "-b") => {
                let value = flag_value(rest, index, "text")?.clone();
                set(&mut text, MessageSource::Text(value), "--body/--body-file")?;
                index += 2;
            }
            ("pr create", "--base") => {
                base = Some(flag_value(rest, index, "branch")?.clone());
                index += 2;
            }
            ("pr create", "--draft") => {
                draft = true;
                index += 1;
            }
            (_, other) if other.starts_with('-') => {
                return Err(format!("unexpected {name} option: {other}"));
            }
            (_, other) => {
                if positional.replace(other.to_string()).is_some() {
                    return Err(format!("{name} takes at most one argument"));
                }
                index += 1;
            }
        }
    }
    let no_positional = |verb: ShipVerb| match &positional {
        Some(extra) => Err(format!("unexpected {name} argument: {extra}")),
        None => Ok(verb),
    };
    let verb = match name.as_str() {
        "commit" => {
            if text == MessageSource::None {
                return Err("commit needs -m MESSAGE or --file PATH".to_string());
            }
            no_positional(ShipVerb::Commit {
                message: text,
                staged_only,
            })?
        }
        "push" => no_positional(ShipVerb::Push)?,
        "pr status" => no_positional(ShipVerb::PrStatus)?,
        "pr create" => no_positional(ShipVerb::PrCreate {
            title: title.ok_or("pr create needs --title TEXT")?,
            body: text,
            base,
            draft,
        })?,
        "pr log" => ShipVerb::PrLog {
            job_id: positional
                .as_deref()
                .ok_or("pr log needs a job number (from pr status)")?
                .parse()
                .map_err(|_| "the job is a number, as pr status shows it".to_string())?,
        },
        other => {
            return Err(format!(
                "unknown command '{other}': expected pr status, pr create or pr log"
            ))
        }
    };
    Ok(ShipArgs { verb, target })
}

pub(crate) fn control_ship(
    client: &DaemonClient,
    parsed: ShipArgs,
    default_to_cwd: bool,
    json_output: bool,
) -> Result<(), String> {
    let target = parsed.target.resolve(client, default_to_cwd)?;
    let request = match parsed.verb {
        ShipVerb::Commit {
            message,
            staged_only,
        } => DaemonRequest::GitCommit {
            target,
            message: message.read()?,
            staged_only,
        },
        ShipVerb::Push => DaemonRequest::GitPush { target },
        ShipVerb::PrStatus => DaemonRequest::PrStatus { target },
        ShipVerb::PrCreate {
            title,
            body,
            base,
            draft,
        } => DaemonRequest::PrCreate {
            target,
            title,
            body: body.read()?,
            base,
            draft,
        },
        ShipVerb::PrLog { job_id } => DaemonRequest::PrCheckLog { target, job_id },
    };
    let timeout = crate::client_timeout(&request);
    let answer: Value = client.request_with_timeout(request.clone(), Some(timeout))?;
    if json_output {
        return write_json_stdout(&answer);
    }
    let mut stdout = std::io::stdout();
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    let out = match request {
        DaemonRequest::GitCommit { .. } => format!(
            "committed\t{}\t{} file(s)\t{}\n",
            text(&answer["commit"]).chars().take(12).collect::<String>(),
            answer["files"].as_u64().unwrap_or(0),
            text(&answer["subject"])
        ),
        DaemonRequest::GitPush { .. } => format!(
            "pushed\t{}\t{}{}\n",
            text(&answer["branch"]),
            text(&answer["remote"]),
            if answer["set_upstream"].as_bool() == Some(true) {
                "\tupstream set"
            } else {
                ""
            }
        ),
        DaemonRequest::PrCreate { .. } => format!("{}\n", text(&answer["url"])),
        DaemonRequest::PrCheckLog { .. } => {
            let mut out = text(&answer["text"]);
            out.push('\n');
            if answer["truncated"].as_bool() == Some(true) {
                eprintln!("sgian: showing the end of the log only");
            }
            out
        }
        _ => format_pr_status(&answer),
    };
    stdout
        .write_all(out.as_bytes())
        .map_err(|error| format!("failed to write stdout: {error}"))
}

/// `pr status` as text: the branch, then the pull request and its checks.
pub(crate) fn format_pr_status(answer: &Value) -> String {
    let branch = &answer["branch"];
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    let mut out = format!(
        "branch\t{}\t{}\n",
        branch["branch"].as_str().unwrap_or("(detached)"),
        match (
            branch["upstream"].as_str(),
            branch["ahead"].as_u64(),
            branch["behind"].as_u64()
        ) {
            (Some(upstream), Some(ahead), Some(behind)) =>
                format!("{upstream}, {ahead} ahead, {behind} behind"),
            _ => "not pushed".to_string(),
        }
    );
    if let Some(reason) = branch["push_blocked"].as_str() {
        out.push_str(&format!("push\trefused: {reason}\n"));
    }
    let pr = &answer["pull_request"];
    if pr.is_null() {
        out.push_str("pr\tnone\n");
        return out;
    }
    out.push_str(&format!(
        "pr\t#{}\t{}{}\t{}\n",
        pr["number"].as_u64().unwrap_or(0),
        text(&pr["state"]),
        if pr["draft"].as_bool() == Some(true) {
            " (draft)"
        } else {
            ""
        },
        text(&pr["url"])
    ));
    for check in pr["checks"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "check\t{}\t{}{}\n",
            text(&check["state"]),
            text(&check["name"]),
            check["job_id"]
                .as_u64()
                .filter(|_| check["state"] == "failed")
                .map(|job| format!("\tlog: sgian ctl pr log {job}"))
                .unwrap_or_default()
        ));
    }
    out
}

/// `ctl new --worktree NAME`: the worktree's path, creating it when the
/// repository has none by that name.
pub(crate) fn ensure_worktree_for_pane(
    client: &DaemonClient,
    name: &str,
    branch: Option<String>,
    base: Option<String>,
    default_to_cwd: bool,
) -> Result<String, String> {
    let repo = repo_or_cwd(None, default_to_cwd);
    let listed: Value = client.request(DaemonRequest::WorktreeList { repo: repo.clone() })?;
    let existing = listed["worktrees"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["name"].as_str() == Some(name))
        .and_then(|entry| entry["path"].as_str());
    if let Some(path) = existing {
        if branch.is_some() || base.is_some() {
            return Err(format!(
                "worktree '{name}' already exists; --branch and --base apply only when creating it"
            ));
        }
        return Ok(path.to_string());
    }
    let created: Value = client.request(DaemonRequest::WorktreeCreate {
        repo,
        name: name.to_string(),
        branch,
        base,
        skip_setup: false,
    })?;
    // Said on stderr: stdout is the new pane, which scripts read.
    let mut stderr = std::io::stderr();
    let _ = write_setup(&mut stderr, name, &created["setup"]);
    created["path"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "daemon returned no worktree path".to_string())
}
