//! Cross-provider consultation (`docs/design/mcp-consult.md`, step 1).
//!
//! A consultation is an ordinary chat-native agent pane with three
//! differences: the daemon forces its read-only mode, it starts without the
//! user's MCP servers so it cannot consult in turn, and its start and finish
//! are ledgered. The record here is in memory only; the pane's ledger and
//! conversation log are what last.

use super::*;
use std::collections::VecDeque;

/// The configured-mode string a reviewer is planned with, whatever the
/// workspace's own mode: Codex maps `manual` to its read-only sandbox, and
/// Claude Code's `plan` refuses edits on top of the tool list below.
pub(crate) fn consult_permission_mode(backend: AgentBackendKind) -> &'static str {
    match backend {
        AgentBackendKind::Claude => "plan",
        _ => "manual",
    }
}
/// The only built-in tools a Claude Code reviewer is offered.
pub(crate) const CONSULT_CLAUDE_TOOLS: &str = "Read,Glob,Grep";
/// Antigravity's per-run settings for a reviewer. `request-review` (not
/// `strict`, which also refuses reads) with every action that writes, runs
/// a command, calls an MCP tool or reaches the network denied.
pub(crate) const CONSULT_ANTIGRAVITY_SETTINGS: &str = r#"{"toolPermission":"request-review","enableTerminalSandbox":true,"permissions":{"deny":["write_file(*)","command(*)","mcp(*)","execute_url(*)","download_url(*)","read_url(*)"]}}"#;
/// What a reviewer is told when it asks to do something that needs approval.
const CONSULT_DENY_MESSAGE: &str = "This is a read-only consultation: nothing that needs \
     approval is allowed. Answer from what you can read.";
/// Set in a reviewer's environment; `sgian mcp` refuses to start a
/// consultation when it is present, so depth is one.
pub(crate) const CONSULT_DEPTH_ENV: &str = "SGIAN_CONSULT_DEPTH";
pub(crate) const CONSULT_TIMEOUT_DEFAULT_MS: u64 = 600_000;
pub(crate) const CONSULT_TIMEOUT_MAX_MS: u64 = 3_600_000;
pub(crate) const CONSULT_MAX_RUNNING_DEFAULT: usize = 3;
pub(crate) const CONSULT_MAX_RUNNING_CAP: usize = 16;
/// The answer handed back to the asker is text another agent will act on:
/// bounded here, and already scrubbed when it was logged.
pub(crate) const CONSULT_ANSWER_MAX_BYTES: usize = 64 * 1024;
/// One `ConsultResult` never blocks longer than this, so a caller behind an
/// MCP client with a 60 s tool timeout (Codex's default) always gets a reply.
pub(crate) const CONSULT_WAIT_MAX_MS: u64 = 45_000;
const CONSULT_QUESTION_MAX_BYTES: usize = 32 * 1024;
const CONSULT_PATHS_MAX: usize = 32;
const CONSULT_PATH_MAX_BYTES: usize = 512;
/// Finished records kept for `ConsultResult`; older ones are dropped.
const CONSULT_KEEP_FINISHED: usize = 64;
const CONSULT_POLL: Duration = Duration::from_millis(100);
const CONSULT_LOG_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const CONSULT_LOG_TAIL_EVENTS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConsultState {
    Running,
    Done,
    Failed,
    Cancelled,
    TimedOut,
}

impl ConsultState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ConsultRecord {
    pub(crate) id: String,
    pub(crate) pane_id: String,
    pub(crate) reviewer: AgentBackendKind,
    pub(crate) enforcement: &'static str,
    pub(crate) started: Instant,
    pub(crate) timeout: Duration,
    pub(crate) state: ConsultState,
    pub(crate) elapsed_ms: Option<u64>,
    pub(crate) answer: Option<String>,
    pub(crate) truncated: bool,
    pub(crate) error: Option<String>,
    /// Set when this consultation was started with others by one request.
    pub(crate) group: Option<String>,
}

impl ConsultRecord {
    fn to_json(&self) -> Value {
        let mut out = json!({
            "consult_id": self.id,
            "pane_id": self.pane_id,
            "reviewer": self.reviewer.as_str(),
            "enforcement": self.enforcement,
            "state": self.state.as_str(),
            "elapsed_ms": self
                .elapsed_ms
                .unwrap_or_else(|| self.started.elapsed().as_millis() as u64),
        });
        if let Some(answer) = &self.answer {
            out["answer"] = json!(answer);
            out["truncated"] = json!(self.truncated);
        }
        if let Some(error) = &self.error {
            out["error"] = json!(error);
        }
        if let Some(group) = &self.group {
            out["group_id"] = json!(group);
        }
        out
    }
}

#[derive(Default)]
pub(crate) struct ConsultStore {
    records: HashMap<String, ConsultRecord>,
    /// Ids in start order, for dropping the oldest finished records.
    order: VecDeque<String>,
}

impl ConsultStore {
    /// A group's consultations, in the order they were started.
    fn group_members(&self, group: &str) -> Vec<String> {
        self.order
            .iter()
            .filter(|id| {
                self.records
                    .get(*id)
                    .is_some_and(|record| record.group.as_deref() == Some(group))
            })
            .cloned()
            .collect()
    }

    fn running(&self) -> Vec<String> {
        self.order
            .iter()
            .filter(|id| {
                self.records
                    .get(*id)
                    .is_some_and(|record| record.state == ConsultState::Running)
            })
            .cloned()
            .collect()
    }

    fn insert(&mut self, record: ConsultRecord) {
        self.order.push_back(record.id.clone());
        self.records.insert(record.id.clone(), record);
        let mut finished = self
            .order
            .iter()
            .filter(|id| {
                self.records
                    .get(*id)
                    .is_some_and(|record| record.state != ConsultState::Running)
            })
            .count();
        while finished > CONSULT_KEEP_FINISHED {
            let Some(position) = self.order.iter().position(|id| {
                self.records
                    .get(id)
                    .is_some_and(|record| record.state != ConsultState::Running)
            }) else {
                break;
            };
            if let Some(id) = self.order.remove(position) {
                self.records.remove(&id);
            }
            finished -= 1;
        }
    }
}

/// How read-only is enforced for a backend used as a reviewer, or why it
/// cannot be one yet. `sandboxed` is an operating-system boundary;
/// `tool-restricted` is the CLI declining to offer write tools; `deny-rules`
/// is the CLI offering them and refusing every use by permission rule.
pub(crate) fn consult_reviewer_enforcement(
    backend: AgentBackendKind,
) -> Result<&'static str, &'static str> {
    match backend {
        // A reviewer always runs `codex exec`; the app-server variant is a
        // running session's transport and never a pane's spec.
        AgentBackendKind::Codex | AgentBackendKind::CodexAppServer => Ok("sandboxed"),
        AgentBackendKind::Claude => Ok("tool-restricted"),
        // Likewise a reviewer always runs Antigravity's print path.
        AgentBackendKind::Antigravity | AgentBackendKind::AntigravityAcp => Ok("deny-rules"),
        AgentBackendKind::Gemini => {
            Err("no reviewer: Gemini CLI has no enforced read-only mode Sgian relies on")
        }
        AgentBackendKind::Droid => Err("no reviewer: Droid has no enforced read-only mode"),
    }
}

/// Flags that keep a reviewer from loading the user's own configuration, and
/// with it the user's MCP servers (`sgian mcp` among them).
pub(crate) fn apply_consult_isolation(backend: AgentBackendKind, args: &mut Vec<String>) {
    if backend == AgentBackendKind::Antigravity {
        // Settings for this run only, never saved. Deny rules win over the
        // person's saved allow grants and over every mode, and apply to
        // subagents; reads inside the workspace stay allowed. Checked on
        // agy 1.6.1 against a "turbo" profile with saved command grants.
        args.extend([
            "--sandbox".to_string(),
            "--settings".to_string(),
            CONSULT_ANTIGRAVITY_SETTINGS.to_string(),
        ]);
    }
    if backend == AgentBackendKind::Codex {
        // `codex exec [resume] --json …`: global flags follow the subcommand
        // words. Auth still comes from CODEX_HOME.
        let at = args
            .iter()
            .position(|arg| arg.starts_with('-'))
            .unwrap_or(args.len());
        args.insert(at, "--ignore-user-config".to_string());
    }
    if backend == AgentBackendKind::Claude {
        // Restricted mode drops the tools that run commands, ignores the
        // user, project and local settings files (and so their hooks), and
        // confines the file tools to the working directory. The tool list
        // then leaves only reading, and no MCP server is loaded.
        args.extend(
            [
                "--restricted",
                "--strict-mcp-config",
                "--tools",
                CONSULT_CLAUDE_TOOLS,
            ]
            .map(str::to_string),
        );
    }
}

pub(crate) fn validate_consult_paths(paths: &[String]) -> Result<(), String> {
    if paths.len() > CONSULT_PATHS_MAX {
        return Err(format!(
            "too many paths ({}); at most {CONSULT_PATHS_MAX}",
            paths.len()
        ));
    }
    for path in paths {
        let bad = path.is_empty()
            || path.len() > CONSULT_PATH_MAX_BYTES
            || path.starts_with('-')
            || path.chars().any(char::is_control)
            || Path::new(path).is_absolute()
            || Path::new(path)
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir));
        if bad {
            return Err(format!(
                "invalid path {path:?}: paths are relative to the workspace, without '..'"
            ));
        }
    }
    Ok(())
}

/// The one turn a reviewer is sent. Nothing from the asking session is added:
/// the reviewer gets the question, the paths, and the repository as it is.
pub(crate) fn consult_prompt(question: &str, paths: &[String]) -> String {
    let mut prompt = String::from(
        "You are asked for an independent review. Another agent is working in this \
         repository and wants a second opinion; you have not been shown its conclusions. \
         Read the code yourself, do not modify anything, and answer the question below. \
         Cite files and lines for what you claim, and say plainly what you could not check.\n",
    );
    if !paths.is_empty() {
        prompt.push_str("\nStart with these paths (relative to the working directory):\n");
        for path in paths {
            prompt.push_str("- ");
            prompt.push_str(path);
            prompt.push('\n');
        }
    }
    prompt.push_str("\nQuestion:\n");
    prompt.push_str(question.trim());
    prompt.push('\n');
    prompt
}

/// What the reviewer's turn came to, read from the pane's conversation log.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ConsultOutcome {
    /// `turn_complete`'s subtype; `None` while the log has no end of turn.
    pub(crate) subtype: Option<String>,
    /// The last complete assistant message of the turn.
    pub(crate) answer: Option<String>,
    pub(crate) error: Option<String>,
}

/// Fold the events after the last `user_message` into an outcome. Assistant
/// text arrives as `message_start`, `text_delta`…, `message_complete`; a
/// reviewer may narrate before it answers, so the last complete message wins.
pub(crate) fn consult_outcome(events: &[Value]) -> ConsultOutcome {
    let kind = |event: &Value| {
        event
            .get("kind")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let start = events
        .iter()
        .rposition(|event| kind(event).as_deref() == Some("user_message"))
        .map(|index| index + 1)
        .unwrap_or(0);
    let mut current = String::new();
    let mut outcome = ConsultOutcome {
        subtype: None,
        answer: None,
        error: None,
    };
    for event in &events[start..] {
        match kind(event).as_deref() {
            Some("message_start") => current.clear(),
            Some("text_delta") => {
                if let Some(text) = event.get("text").and_then(Value::as_str) {
                    current.push_str(text);
                }
            }
            Some("message_complete") => {
                if !current.trim().is_empty() {
                    outcome.answer = Some(std::mem::take(&mut current));
                }
                current.clear();
            }
            Some("error") => {
                outcome.error = event
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            Some("turn_complete") => {
                let subtype = event
                    .get("subtype")
                    .and_then(Value::as_str)
                    .unwrap_or("success");
                let result = event
                    .get("result")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty());
                // Claude Code ends a turn it could not run (not signed in,
                // an API error) as `success` with `is_error` set and the
                // reason in `result`. That is a failure with that message,
                // not an answer.
                if event.get("is_error").and_then(Value::as_bool) == Some(true) {
                    outcome.subtype = Some(
                        if subtype == "success" {
                            "error_during_execution"
                        } else {
                            subtype
                        }
                        .to_string(),
                    );
                    outcome.answer = None;
                    if let Some(result) = result {
                        outcome.error = Some(result.to_string());
                    }
                } else {
                    outcome.subtype = Some(subtype.to_string());
                    // A final message that was not streamed is still the
                    // answer when the CLI repeats it in its result.
                    if outcome.answer.is_none() {
                        outcome.answer = result.map(str::to_string);
                    }
                }
            }
            _ => {}
        }
    }
    outcome
}

/// Cut `text` to at most `max` bytes on a character boundary.
pub(crate) fn truncate_answer(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_string(), false);
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn new_consult_id() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    fill_secure_random(&mut bytes)?;
    Ok(format!("c-{}", hex_encode(&bytes)))
}

/// A group's id; the prefix is how `consult_result` tells it from a
/// consultation's.
const CONSULT_GROUP_PREFIX: &str = "g-";

fn new_consult_group_id() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    fill_secure_random(&mut bytes)?;
    Ok(format!("{CONSULT_GROUP_PREFIX}{}", hex_encode(&bytes)))
}

/// What `sgian_agents` answers: each reviewer, whether its CLI is installed
/// and how it is kept read-only, and the limits. It needs a configuration
/// and a folder, not a running daemon, so `sgian mcp` can answer it for a
/// folder that has none.
pub(crate) fn consult_agents_listing(config: &Config, cwd: &Path) -> Value {
    let agent_config = config.agent_config();
    let reviewers: Vec<Value> = [
        AgentBackendKind::Codex,
        AgentBackendKind::Claude,
        AgentBackendKind::Antigravity,
        AgentBackendKind::Gemini,
        AgentBackendKind::Droid,
    ]
    .into_iter()
    .map(|backend| {
        let mut entry = json!({ "reviewer": backend.as_str() });
        match consult_reviewer_enforcement(backend) {
            Ok(enforcement) => {
                let installed = consult_reviewer_installed(&agent_config, backend, cwd);
                entry["available"] = json!(installed.is_ok());
                entry["enforcement"] = json!(enforcement);
                if let Err(reason) = installed {
                    entry["reason"] = json!(reason);
                }
            }
            Err(reason) => {
                entry["available"] = json!(false);
                entry["reason"] = json!(reason);
            }
        }
        entry
    })
    .collect();
    json!({
        "workspace": cwd.to_string_lossy(),
        "reviewers": reviewers,
        "timeout_ms": config.consult_timeout().as_millis() as u64,
        "max_running": config.consult_max_running(),
        "answer_max_bytes": CONSULT_ANSWER_MAX_BYTES,
    })
}

/// The listing for a workspace with no daemon running, from the same two
/// configuration files a daemon started there would read. It starts
/// nothing and creates nothing. A configuration a daemon would refuse to
/// start with is an error here too, not a listing built on defaults.
pub(crate) fn consult_agents_listing_from_disk(cwd: &Path) -> Result<Value, String> {
    let data_dir = workspace_data_dir_for(cwd, &workspace_key(cwd));
    let (config, warnings) = load_config(&data_dir);
    if !warnings.is_empty() {
        return Err(format!("invalid configuration: {}", warnings.join("; ")));
    }
    Ok(consult_agents_listing(&config, cwd))
}

#[cfg(any(unix, windows))]
fn consult_reviewer_installed(
    agent_config: &AgentSpawnConfig,
    backend: AgentBackendKind,
    cwd: &Path,
) -> Result<(), String> {
    let plan = AgentSpawnPlan {
        effective_mode: "manual",
        backend,
        bin: resolve_provider_bin(agent_config, backend),
        args: Vec::new(),
        env: HashMap::new(),
        scrub_env: Vec::new(),
        cwd: cwd.to_path_buf(),
        command_str: String::new(),
        cwd_str: String::new(),
        initial_input: None,
        codex_fresh_thread: None,
        acp: None,
    };
    verify_agent_bin_exists(&plan)
}

#[cfg(not(any(unix, windows)))]
fn consult_reviewer_installed(
    _agent_config: &AgentSpawnConfig,
    _backend: AgentBackendKind,
    _cwd: &Path,
) -> Result<(), String> {
    Err(AGENT_UNSUPPORTED.to_string())
}

impl DaemonServer {
    fn lock_consults(&self) -> Result<MutexGuard<'_, ConsultStore>, String> {
        self.consults
            .lock()
            .map_err(|_| "consult store lock poisoned".to_string())
    }

    pub(crate) fn handle_consult_agents(&self) -> Result<Value, String> {
        Ok(consult_agents_listing(&self.effective_config(), &self.cwd))
    }

    /// Start one consultation (`reviewer`) or several with the same question
    /// (`reviewers`). Several are all-or-nothing up to the point of starting:
    /// every reviewer is checked, and room for all of them is needed, before
    /// any pane is created. Each reviewer gets the same prompt and none sees
    /// another's answer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_consult_start(
        &self,
        holder: &str,
        reviewer: &str,
        reviewers: &[String],
        question: &str,
        paths: &[String],
        model: Option<String>,
        pid: Option<u32>,
    ) -> Result<Value, String> {
        let asker = validate_holder(holder)?;
        let grouped = !reviewers.is_empty();
        if grouped && !reviewer.is_empty() {
            return Err("pass either 'reviewer' or 'reviewers', not both".to_string());
        }
        let names: Vec<&str> = if grouped {
            reviewers.iter().map(String::as_str).collect()
        } else {
            vec![reviewer]
        };
        let config = self.effective_config();
        let timeout = config.consult_timeout();
        let max_running = config.consult_max_running();
        if grouped {
            if names.len() < 2 {
                return Err("'reviewers' needs at least two; use 'reviewer' for one".to_string());
            }
            if names.len() > max_running {
                return Err(format!(
                    "{} reviewers asked for, at most {max_running} consultations may run at once",
                    names.len()
                ));
            }
            if model.is_some() {
                return Err(
                    "'model' cannot be set with 'reviewers': a model name belongs to one provider"
                        .to_string(),
                );
            }
        }
        if question.trim().is_empty() {
            return Err("the question cannot be empty".to_string());
        }
        if question.len() > CONSULT_QUESTION_MAX_BYTES {
            return Err(format!(
                "the question exceeds maximum size ({CONSULT_QUESTION_MAX_BYTES} bytes)"
            ));
        }
        validate_consult_paths(paths)?;
        let agent_config = config.agent_config();
        let mut planned: Vec<(AgentBackendKind, &'static str, AgentPaneSpec)> = Vec::new();
        for name in &names {
            let backend = AgentBackendKind::parse(name)
                .ok_or_else(|| format!("unknown reviewer '{name}'"))?;
            let enforcement = consult_reviewer_enforcement(backend)
                .map_err(|reason| format!("'{name}' cannot review: {reason}"))?;
            if planned.iter().any(|(other, _, _)| *other == backend) {
                return Err(format!(
                    "'{}' is listed twice; each reviewer is asked once",
                    backend.as_str()
                ));
            }
            if grouped {
                // One missing CLI must not leave the others running alone.
                consult_reviewer_installed(&agent_config, backend, &self.cwd)
                    .map_err(|reason| format!("'{name}' cannot review: {reason}"))?;
            }
            let mut spec = AgentPaneSpec::normalized(Some(backend), model.clone())?;
            spec.consult = true;
            planned.push((backend, enforcement, spec));
        }

        let _gate = self
            .consult_start_gate
            .lock()
            .map_err(|_| "consult start gate poisoned".to_string())?;
        // A reviewer that has just finished frees its slot before the count.
        self.reap_consults();
        let running = self.lock_consults()?.running().len();
        if running + planned.len() > max_running {
            return Err(if grouped {
                format!(
                    "consultation limit reached ({running} running, {} asked for, at most \
                     {max_running}); wait for one to finish",
                    planned.len()
                )
            } else {
                format!(
                    "consultation limit reached ({running} running, at most {max_running}); \
                     wait for one to finish"
                )
            });
        }

        let group = if grouped {
            Some(new_consult_group_id()?)
        } else {
            None
        };
        let prompt = consult_prompt(question, paths);
        let question_hash = notes::note_hash(question.as_bytes());
        let mut started = Vec::new();
        for (backend, enforcement, spec) in planned {
            let one = self.start_one_consult(
                &asker,
                backend,
                enforcement,
                spec,
                &prompt,
                &question_hash,
                paths,
                pid,
                timeout,
                group.as_deref(),
            );
            match (one, grouped) {
                (Ok(entry), _) => started.push(entry),
                (Err(error), false) => return Err(error),
                // The others were asked the same question and still answer.
                (Err(error), true) => started.push(json!({
                    "reviewer": backend.as_str(),
                    "state": ConsultState::Failed.as_str(),
                    "error": error,
                })),
            }
        }
        match group {
            None => started
                .pop()
                .ok_or_else(|| "no consultation was started".to_string()),
            Some(group) => Ok(json!({
                "group_id": group,
                "consults": started,
                "timeout_ms": timeout.as_millis() as u64,
            })),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_one_consult(
        &self,
        asker: &str,
        backend: AgentBackendKind,
        enforcement: &'static str,
        spec: AgentPaneSpec,
        prompt: &str,
        question_hash: &str,
        paths: &[String],
        pid: Option<u32>,
        timeout: Duration,
        group: Option<&str>,
    ) -> Result<Value, String> {
        let id = new_consult_id()?;
        let pane = self.handle_create_agent_pane(
            Some(format!("consult: {}", backend.as_str())),
            spec.clone(),
            // A reviewer reads the workspace itself, not a worktree.
            None,
        )?;
        let pane_id = pane
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "created pane has no id".to_string())?
            .to_string();
        if let Some(pid) = pid {
            self.file_consult_under_asker_project(&pane_id, pid);
        }
        let mut payload = json!({
            "consult": id,
            "asker": asker,
            "reviewer": backend.as_str(),
            "enforcement": enforcement,
            "model": spec.model,
            "question_hash": question_hash,
            "paths": paths,
        });
        if let Some(group) = group {
            payload["group"] = json!(group);
        }
        self.ledger_record(&pane_id, "consult.started", payload)?;
        let mut record = ConsultRecord {
            id: id.clone(),
            pane_id: pane_id.clone(),
            reviewer: backend,
            enforcement,
            started: Instant::now(),
            timeout,
            state: ConsultState::Running,
            elapsed_ms: None,
            answer: None,
            truncated: false,
            error: None,
            group: group.map(str::to_string),
        };
        if let Err(error) = self.handle_send_agent_message(&pane_id, prompt, None) {
            // The pane stays, with its ledger, as the record of the attempt.
            record.state = ConsultState::Failed;
            record.elapsed_ms = Some(0);
            record.error = Some(error.clone());
            self.ledger_consult_finished(&record);
            self.lock_consults()?.insert(record);
            return Err(format!("the reviewer could not be started: {error}"));
        }
        let mut out = json!({
            "consult_id": id,
            "pane_id": pane_id,
            "reviewer": backend.as_str(),
            "enforcement": enforcement,
        });
        if group.is_none() {
            out["timeout_ms"] = json!(timeout.as_millis() as u64);
        }
        self.lock_consults()?.insert(record);
        Ok(out)
    }

    /// File the reviewer pane under the project of the pane that owns the
    /// asking process, so the project's merged ledger and dossier include it.
    /// Best-effort: an asker outside any pane or project changes nothing.
    fn file_consult_under_asker_project(&self, pane_id: &str, pid: u32) {
        let Some(parent_of) = process_parent_snapshot_for_hooks() else {
            return;
        };
        let pane_pids = match self.lock_terminals() {
            Ok(terminals) => terminals.live_pane_pids(),
            Err(_) => return,
        };
        let Some(asker_pane) = pane_for_pid(pid, &parent_of, &pane_pids) else {
            return;
        };
        let project = match self.lock_projects() {
            Ok(projects) => projects
                .iter()
                .find(|(_, project)| project.panes.iter().any(|id| id == &asker_pane))
                .map(|(name, _)| name.clone()),
            Err(_) => None,
        };
        if let Some(project) = project {
            let _ = self.handle_project_assign(&project, pane_id);
        }
    }

    fn ledger_consult_finished(&self, record: &ConsultRecord) {
        let mut payload = json!({
            "consult": record.id,
            "state": record.state.as_str(),
            "elapsed_ms": record.elapsed_ms,
        });
        if let Some(answer) = &record.answer {
            payload["answer_hash"] = json!(notes::note_hash(answer.as_bytes()));
            payload["truncated"] = json!(record.truncated);
        }
        if let Some(error) = &record.error {
            payload["error"] = json!(error);
        }
        if let Err(error) = self.ledger_record(&record.pane_id, "consult.finished", payload) {
            tracing::warn!(
                workspace_key = %self.workspace_key,
                pane_id = %record.pane_id,
                error = %error,
                "consult.finished could not be ledgered"
            );
        }
    }

    /// Bring one running consultation up to date: finished if its turn has
    /// ended, stopped if it has run past its limit. Returns the record as it
    /// now stands.
    fn settle_consult(&self, consult_id: &str) -> Result<ConsultRecord, String> {
        let record = self
            .lock_consults()?
            .records
            .get(consult_id)
            .cloned()
            .ok_or_else(|| format!("unknown consultation '{consult_id}'"))?;
        if record.state != ConsultState::Running {
            return Ok(record);
        }
        let handles = {
            let terminals = self.lock_terminals()?;
            terminals.agent_session_handles(&record.pane_id)
        };
        let persistent = handles
            .as_ref()
            .is_some_and(|handles| !handles.0.adapter().per_turn_process);
        let killer = handles.as_ref().map(|handles| Arc::clone(&handles.3));
        let shared = handles.map(|handles| handles.4);
        let (turn_running, pending) = match &shared {
            Some(shared) => shared
                .lock()
                .map(|guard| {
                    (
                        guard.turn_running,
                        guard.pending.keys().cloned().collect::<Vec<_>>(),
                    )
                })
                .unwrap_or((false, Vec::new())),
            None => (false, Vec::new()),
        };
        // Nobody sits at a reviewer to approve anything, and nothing it may
        // do needs approval: a request is answered "no" at once so the turn
        // goes on instead of waiting out the approval timeout.
        for request_id in pending {
            let _ = self.handle_agent_approval(
                &record.pane_id,
                &request_id,
                false,
                Some(CONSULT_DENY_MESSAGE.to_string()),
            );
        }
        // A reviewer whose CLI stays up between turns is ended once its one
        // turn is over, so finished consultations leave no idle processes. A
        // person's follow-up in the pane resumes the session, still read-only.
        let end_persistent_session = || {
            if !persistent {
                return;
            }
            if let Some(killer) = &killer {
                if let Ok(guard) = killer.lock() {
                    if let Some(killer) = guard.as_ref() {
                        killer.kill();
                    }
                }
            }
        };
        let elapsed = record.started.elapsed();
        let mut timed_out = false;
        if turn_running {
            if elapsed < record.timeout {
                return Ok(record);
            }
            // Past the limit: stop the reviewer's process tree. The reader
            // then closes the turn as interrupted.
            timed_out = true;
            let _ = self.handle_interrupt_agent(&record.pane_id);
            end_persistent_session();
        }
        let events = read_agent_log_tail(
            &self.agents_dir,
            &record.pane_id,
            CONSULT_LOG_TAIL_BYTES,
            CONSULT_LOG_TAIL_EVENTS,
        );
        let outcome = consult_outcome(&events);
        // The turn flag clears a moment before the reader logs the end of the
        // turn; until that line is there, the answer may not be either.
        if !timed_out && shared.is_some() && outcome.subtype.is_none() && elapsed < record.timeout {
            return Ok(record);
        }
        let mut finished = record;
        finished.elapsed_ms = Some(elapsed.as_millis() as u64);
        if timed_out || (outcome.subtype.is_none() && shared.is_some()) {
            finished.state = ConsultState::TimedOut;
            finished.error = Some(format!(
                "the reviewer was stopped after {} ms",
                finished.timeout.as_millis()
            ));
        } else {
            match outcome.subtype.as_deref() {
                Some("success") => match outcome.answer {
                    Some(answer) => {
                        let (answer, truncated) =
                            truncate_answer(&answer, CONSULT_ANSWER_MAX_BYTES);
                        finished.state = ConsultState::Done;
                        finished.answer = Some(answer);
                        finished.truncated = truncated;
                    }
                    None => {
                        finished.state = ConsultState::Failed;
                        finished.error =
                            Some("the reviewer finished without an answer".to_string());
                    }
                },
                Some("interrupted") => {
                    finished.state = ConsultState::Cancelled;
                    finished.error = Some("the reviewer was interrupted".to_string());
                }
                Some(_) => {
                    finished.state = ConsultState::Failed;
                    finished.error = Some(
                        outcome
                            .error
                            .unwrap_or_else(|| "the reviewer ended with an error".to_string()),
                    );
                }
                None => {
                    finished.state = ConsultState::Cancelled;
                    finished.error = Some("the reviewer pane was closed".to_string());
                }
            }
        }
        // Two callers can settle the same consultation; only the one that
        // moves it out of `running` writes the ledger.
        let won = {
            let mut store = self.lock_consults()?;
            match store.records.get_mut(consult_id) {
                Some(current) if current.state == ConsultState::Running => {
                    *current = finished.clone();
                    true
                }
                Some(current) => {
                    finished = current.clone();
                    false
                }
                None => false,
            }
        };
        if won {
            if !timed_out {
                end_persistent_session();
            }
            self.ledger_consult_finished(&finished);
        }
        Ok(finished)
    }

    /// Settle every running consultation. Called from the accept loop so a
    /// limit is enforced even when no one is waiting on the result.
    pub(crate) fn reap_consults(&self) {
        let running = match self.lock_consults() {
            Ok(store) => store.running(),
            Err(_) => return,
        };
        for id in running {
            let _ = self.settle_consult(&id);
        }
    }

    pub(crate) fn handle_consult_result(
        &self,
        consult_id: &str,
        wait_ms: Option<u64>,
    ) -> Result<Value, String> {
        let deadline =
            Instant::now() + Duration::from_millis(wait_ms.unwrap_or(0).min(CONSULT_WAIT_MAX_MS));
        if consult_id.starts_with(CONSULT_GROUP_PREFIX) {
            return self.consult_group_result(consult_id, deadline);
        }
        loop {
            let record = self.settle_consult(consult_id)?;
            if record.state != ConsultState::Running
                || Instant::now() >= deadline
                || self.should_shutdown()
            {
                return Ok(record.to_json());
            }
            thread::sleep(CONSULT_POLL);
        }
    }

    /// Every consultation of a group, waiting until all have finished or the
    /// deadline. Answers are returned side by side; comparing them is the
    /// asker's job.
    fn consult_group_result(&self, group: &str, deadline: Instant) -> Result<Value, String> {
        let members = self.lock_consults()?.group_members(group);
        if members.is_empty() {
            return Err(format!("unknown consultation group '{group}'"));
        }
        loop {
            let records = members
                .iter()
                .map(|id| self.settle_consult(id))
                .collect::<Result<Vec<_>, _>>()?;
            let running = records
                .iter()
                .filter(|record| record.state == ConsultState::Running)
                .count();
            if running == 0 || Instant::now() >= deadline || self.should_shutdown() {
                return Ok(json!({
                    "group_id": group,
                    "state": if running == 0 { "finished" } else { "running" },
                    "running": running,
                    "consults": records.iter().map(ConsultRecord::to_json).collect::<Vec<_>>(),
                }));
            }
            thread::sleep(CONSULT_POLL);
        }
    }
}
