//! `sgian mcp install`: register `sgian mcp` with an agent's own CLI and put
//! the two skills where that agent reads skills
//! (`docs/design/mcp-consult.md`, step 3; `docs/design/mcp-pane-control.md`,
//! step 2).
//!
//! It prints what it would do and changes nothing without `--apply`. It only
//! ever runs the agent's own `mcp add` command and writes its skill files: it
//! never edits an agent's permission settings and never pre-approves a tool.

use super::*;

/// The skill every installer ships: when to consult, how to ask so the
/// answer is independent, and what to do with it.
pub(crate) const CONSULT_SKILL: &str = include_str!("../skills/sgian-consult/SKILL.md");
pub(crate) const CONSULT_SKILL_NAME: &str = "sgian-consult";
/// How to use the pane tools: read before sending, take the keyboard with a
/// reason, release it, and treat what a pane shows as data.
pub(crate) const PANES_SKILL: &str = include_str!("../skills/sgian-panes/SKILL.md");
pub(crate) const PANES_SKILL_NAME: &str = "sgian-panes";
/// Written into an installed copy, so a later install can replace its own
/// file and will not overwrite one a person wrote under the same name.
pub(crate) const CONSULT_SKILL_MARKER: &str =
    "<!-- Installed by \"sgian mcp install\". Edits here are lost on the next install. -->";
const MCP_SERVER_NAME: &str = "sgian";
/// Said on every install: there is no budget, so the person should know
/// whose limits a consultation spends.
const PLAN_NOTICE: &str =
    "Each consultation runs the reviewer's own CLI under your login and counts against your plan with that provider.\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum McpClient {
    Claude,
    Codex,
    Antigravity,
}

impl McpClient {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    fn default_program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "agy",
        }
    }

    fn program_env(self) -> &'static str {
        match self {
            Self::Claude => "SGIAN_CLAUDE_BIN",
            Self::Codex => "SGIAN_CODEX_BIN",
            Self::Antigravity => "SGIAN_ANTIGRAVITY_BIN",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpInstallPlan {
    pub(crate) client: McpClient,
    /// The agent's own CLI and the arguments that register the server.
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
    /// Where the consult skill goes; `None` when the caller asked for no
    /// skill.
    pub(crate) skill_path: Option<PathBuf>,
    /// Where the panes skill goes, beside it.
    pub(crate) panes_skill_path: Option<PathBuf>,
}

/// Where each agent keeps its own configuration, from the environment the
/// agent itself honours and then the home directory.
pub(crate) struct McpInstallDirs {
    pub(crate) claude: PathBuf,
    pub(crate) codex: PathBuf,
    /// Antigravity's configuration folder, shared by its CLI and its IDE.
    /// It reads no environment variable for this that Sgian knows of.
    pub(crate) antigravity: PathBuf,
}

impl McpInstallDirs {
    pub(crate) fn from_env() -> Result<Self, String> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| "cannot find the home directory".to_string())?;
        let from_env = |key: &str, fallback: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
        };
        Ok(Self {
            claude: from_env("CLAUDE_CONFIG_DIR", ".claude"),
            codex: from_env("CODEX_HOME", ".codex"),
            antigravity: home.join(".gemini").join("config"),
        })
    }
}

pub(crate) fn mcp_install_plan(
    client: McpClient,
    program: &str,
    sgian_exe: &Path,
    dirs: &McpInstallDirs,
    scope: Option<&str>,
    with_skill: bool,
) -> Result<McpInstallPlan, String> {
    let exe = sgian_exe
        .to_str()
        .ok_or_else(|| "the sgian binary's path is not valid UTF-8".to_string())?
        .to_string();
    let mut args = vec!["mcp".to_string(), "add".to_string()];
    match client {
        McpClient::Claude => {
            // User scope by default: the server follows the person into every
            // repository, and each session's workspace is where it was started.
            let scope = scope.unwrap_or("user");
            if !matches!(scope, "local" | "user" | "project") {
                return Err(format!(
                    "invalid --scope '{scope}': expected local, user or project"
                ));
            }
            args.extend(["--scope".to_string(), scope.to_string()]);
        }
        McpClient::Codex | McpClient::Antigravity => {
            if scope.is_some() {
                return Err(format!(
                    "--scope applies to Claude Code only; {} keeps one list of servers",
                    client.label()
                ));
            }
        }
    }
    args.extend([
        MCP_SERVER_NAME.to_string(),
        "--".to_string(),
        exe,
        "mcp".to_string(),
    ]);
    let skill_root = match client {
        McpClient::Claude => &dirs.claude,
        McpClient::Codex => &dirs.codex,
        McpClient::Antigravity => &dirs.antigravity,
    };
    Ok(McpInstallPlan {
        client,
        program: program.to_string(),
        args,
        skill_path: with_skill.then(|| {
            skill_root
                .join("skills")
                .join(CONSULT_SKILL_NAME)
                .join("SKILL.md")
        }),
        panes_skill_path: with_skill.then(|| {
            skill_root
                .join("skills")
                .join(PANES_SKILL_NAME)
                .join("SKILL.md")
        }),
    })
}

/// The skill as it is written to disk: the shipped text with the marker on
/// the line after its front matter.
pub(crate) fn installed_text(skill: &str) -> String {
    match skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
    {
        Some((front, body)) => format!("---\n{front}\n---\n{CONSULT_SKILL_MARKER}\n{body}"),
        None => format!("{CONSULT_SKILL_MARKER}\n{skill}"),
    }
}

/// `Err` when `path` holds a file an install did not write.
fn skill_is_ours_or_absent(path: &Path) -> Result<(), String> {
    if let Ok(existing) = fs::read_to_string(path) {
        if !existing.contains(CONSULT_SKILL_MARKER) {
            return Err(format!(
                "{} exists and was not written by sgian; move it away or pass --no-skill",
                path.display()
            ));
        }
    } else if path.exists() {
        return Err(format!("{} exists and cannot be read", path.display()));
    }
    Ok(())
}

/// Write a skill, replacing whatever is there: the caller has checked it.
fn write_skill(path: &Path, skill: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    fs::write(path, installed_text(skill))
        .map_err(|error| format!("failed to write {}: {error}", path.display()))
}

/// One argument as a person would type it in a POSIX shell.
pub(crate) fn shell_word(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./=:@%+,".contains(ch));
    if plain {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub(crate) fn plan_command_line(plan: &McpInstallPlan) -> String {
    std::iter::once(plan.program.as_str())
        .chain(plan.args.iter().map(String::as_str))
        .map(shell_word)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run the agent's own registration command, then write the skill. The
/// command's output is the agent's to print; its failure stops the install
/// before any file is written.
pub(crate) fn apply_mcp_install(plan: &McpInstallPlan) -> Result<(), String> {
    let status = Command::new(&plan.program)
        .args(&plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "{} CLI not found: '{}' is not on PATH (set {} to its path)",
                    plan.client.label(),
                    plan.program,
                    plan.client.program_env()
                )
            } else {
                format!("failed to run {}: {error}", plan.program)
            }
        })?;
    if !status.success() {
        return Err(format!(
            "`{}` failed ({status}); nothing else was changed",
            plan_command_line(plan)
        ));
    }
    // Both are checked before either is written, so a file a person wrote
    // under one name does not leave half an install behind.
    let skills = [
        (&plan.skill_path, CONSULT_SKILL),
        (&plan.panes_skill_path, PANES_SKILL),
    ];
    for (path, _) in &skills {
        if let Some(path) = path {
            skill_is_ours_or_absent(path)?;
        }
    }
    for (path, skill) in skills {
        if let Some(path) = path {
            write_skill(path, skill)?;
        }
    }
    Ok(())
}

pub(crate) struct McpInstallArgs {
    pub(crate) client: McpClient,
    pub(crate) apply: bool,
    pub(crate) with_skill: bool,
    pub(crate) scope: Option<String>,
}

pub(crate) fn parse_mcp_install_args(args: &[String]) -> Result<McpInstallArgs, String> {
    const USAGE: &str =
        "usage: sgian mcp install <claude|codex|antigravity> [--apply] [--no-skill] [--scope local|user|project]";
    let mut client = None;
    let mut apply = false;
    let mut with_skill = true;
    let mut scope = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--apply" => apply = true,
            "--no-skill" => with_skill = false,
            "--scope" => {
                scope = Some(
                    iter.next()
                        .ok_or_else(|| format!("--scope needs a value; {USAGE}"))?
                        .clone(),
                );
            }
            name if client.is_none() && !name.starts_with('-') => {
                client = Some(McpClient::parse(name).ok_or_else(|| {
                    format!("unknown agent '{name}': expected claude, codex or antigravity")
                })?);
            }
            other => {
                return Err(format!(
                    "unexpected argument for mcp install: {other}; {USAGE}"
                ))
            }
        }
    }
    Ok(McpInstallArgs {
        client: client.ok_or_else(|| USAGE.to_string())?,
        apply,
        with_skill,
        scope,
    })
}

pub(crate) fn control_mcp_install(args: &[String], json_output: bool) -> Result<(), String> {
    let parsed = parse_mcp_install_args(args)?;
    let exe = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("cannot find the sgian binary's own path: {error}"))?;
    let program = std::env::var(parsed.client.program_env())
        .ok()
        .filter(|bin| !bin.is_empty())
        .unwrap_or_else(|| parsed.client.default_program().to_string());
    let plan = mcp_install_plan(
        parsed.client,
        &program,
        &exe,
        &McpInstallDirs::from_env()?,
        parsed.scope.as_deref(),
        parsed.with_skill,
    )?;
    if parsed.apply {
        apply_mcp_install(&plan)?;
    }
    if json_output {
        let skill_paths: Vec<&PathBuf> = [&plan.skill_path, &plan.panes_skill_path]
            .into_iter()
            .flatten()
            .collect();
        let mut command = vec![plan.program.clone()];
        command.extend(plan.args.iter().cloned());
        return write_json_stdout(&json!({
            "agent": plan.client.as_str(),
            "command": command,
            "skill_path": plan.skill_path,
            "skill_paths": skill_paths,
            "applied": parsed.apply,
        }));
    }
    let label = plan.client.label();
    let mut out = String::new();
    if parsed.apply {
        out.push_str(&format!("Registered sgian with {label}.\n"));
        if let Some(path) = &plan.skill_path {
            out.push_str(&format!("Wrote the consult skill to {}.\n", path.display()));
        }
        if let Some(path) = &plan.panes_skill_path {
            out.push_str(&format!("Wrote the panes skill to {}.\n", path.display()));
        }
        out.push_str(&format!(
            "Start a new {label} session to pick it up. Sgian approved no tool \
             for you: {label}'s own settings decide whether it asks before a \
             consultation or before it sends to a pane.\n"
        ));
        out.push_str(PLAN_NOTICE);
    } else {
        out.push_str(&format!(
            "To register sgian with {label}, this would run:\n  {}\n",
            plan_command_line(&plan)
        ));
        if let Some(path) = &plan.skill_path {
            out.push_str(&format!(
                "and write the consult skill to:\n  {}\n",
                path.display()
            ));
        }
        if let Some(path) = &plan.panes_skill_path {
            out.push_str(&format!("and the panes skill to:\n  {}\n", path.display()));
        }
        out.push_str(PLAN_NOTICE);
        out.push_str("Nothing was changed. Run again with --apply to do it.\n");
    }
    std::io::stdout()
        .write_all(out.as_bytes())
        .map_err(|error| format!("failed to write stdout: {error}"))
}

/// The shipped skill called `name`: `consult` (the default) or `panes`.
pub(crate) fn skill_by_name(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        None | Some("consult") | Some(CONSULT_SKILL_NAME) => Ok(CONSULT_SKILL),
        Some("panes") | Some(PANES_SKILL_NAME) => Ok(PANES_SKILL),
        Some(other) => Err(format!(
            "unknown skill '{other}': usage: sgian mcp skill [consult|panes]"
        )),
    }
}

pub(crate) fn control_mcp_skill(name: Option<&str>) -> Result<(), String> {
    let skill = skill_by_name(name)?;
    std::io::stdout()
        .write_all(skill.as_bytes())
        .map_err(|error| format!("failed to write stdout: {error}"))
}
