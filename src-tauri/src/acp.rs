//! The Agent Client Protocol (ACP, JSON-RPC over stdio, one message per
//! line): the messages Sgian writes as a client, and what the ones an agent
//! sends mean. Design: `docs/design/acp-client.md`. Shapes checked against
//! Antigravity (`agy acp`) 1.6.4.
//!
//! This module does no I/O. A [`Session`] holds the little state the
//! protocol needs (session id, running prompt, open approvals) and turns
//! each line the agent writes into an [`Incoming`]: events in Sgian's
//! vocabulary, messages to write back, and what changed.
//!
//! Everything an agent sends is untrusted provider output. Ids are checked
//! before they are stored or echoed, and an unknown request always gets an
//! answer so the agent is never left waiting.
//!
//! `agent_stream.rs` runs it for Antigravity panes when
//! `agent_antigravity_transport` is `acp`.

use crate::agent_stream::is_safe_cli_token;
use crate::codex_app_server::request_key;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const INIT_ID: &str = "sgian-init";
const SESSION_ID: &str = "sgian-session";
const MODE_ID: &str = "sgian-mode";
const MODEL_ID: &str = "sgian-model";
const PROMPT_PREFIX: &str = "sgian-prompt-";

const PROTOCOL_VERSION: u64 = 1;
const MAX_ID_BYTES: usize = 128;
/// Approvals an agent may have open at once; one more is denied unasked.
const MAX_OPEN_APPROVALS: usize = 16;
/// Tool calls remembered between their start and their result.
const MAX_OPEN_TOOLS: usize = 256;

/// True for the pane modes that remove the agent's permission questions.
/// Only a mode the person chose for the pane does that.
fn skips_permissions(permission_mode: &str) -> bool {
    matches!(
        permission_mode,
        "dontAsk" | "bypassPermissions" | "bypass" | "yolo"
    )
}

/// The argv after the Antigravity binary. Telemetry is always switched off,
/// and permissions are skipped only for a pane mode that says so.
pub(crate) fn antigravity_spawn_args(permission_mode: &str) -> Vec<String> {
    let mut args = vec!["acp".to_string(), "--disable-telemetry".to_string()];
    if skips_permissions(permission_mode) {
        args.push("--dangerously-skip-permissions".to_string());
    }
    args
}

/// The ACP session mode a pane mode asks for, or `None` for the agent's own
/// default (which is also what a permission-skipping pane runs in).
pub(crate) fn mode_id(permission_mode: &str) -> Option<&'static str> {
    match permission_mode {
        "auto" => Some("auto"),
        "acceptEdits" | "auto_edit" => Some("accept-edits"),
        "plan" => Some("plan"),
        _ => None,
    }
}

fn is_safe_id(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES && is_safe_cli_token(id)
}

/// What a new session needs to open or resume its conversation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SessionOptions<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) model: Option<&'a str>,
    pub(crate) permission_mode: &'a str,
    /// A saved session id to resume instead of starting a new session.
    pub(crate) resume_session_id: Option<&'a str>,
}

/// Which of Sgian's own requests a response answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestKind {
    Initialize,
    Session,
    Prompt,
}

/// The answer to one of Sgian's requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Response {
    pub(crate) kind: RequestKind,
    /// Why the request failed, when it did.
    pub(crate) error: Option<String>,
}

/// Tokens in the conversation against the model's context window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextUsage {
    pub(crate) used: u64,
    pub(crate) window: Option<u64>,
}

/// What one line from the agent means.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Incoming {
    /// Events in Sgian's vocabulary, in order.
    pub(crate) events: Vec<Value>,
    /// Messages to write back at once, in order.
    pub(crate) replies: Vec<Value>,
    /// The running prompt has ended.
    pub(crate) turn_ended: bool,
    pub(crate) usage: Option<ContextUsage>,
    pub(crate) response: Option<Response>,
    /// The agent's name and version, from the `initialize` result.
    pub(crate) agent: Option<String>,
    /// For a response to a prompt: the `seq` it was sent with.
    pub(crate) request_seq: Option<u64>,
}

/// How the session request now waiting for its answer was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opening {
    New,
    /// `session/resume`: the agent reopens the conversation without replay.
    Resume,
    /// `session/load`: the agent replays the conversation before answering.
    Load,
}

/// An approval the agent is waiting on.
#[derive(Debug)]
struct OpenApproval {
    id: Value,
    allow_option: String,
    reject_option: Option<String>,
}

/// One ACP connection's protocol state.
#[derive(Debug)]
pub(crate) struct Session {
    cwd: String,
    model: Option<String>,
    permission_mode: String,
    resume_session_id: Option<String>,
    opening: Option<Opening>,
    session_id: Option<String>,
    /// The `seq` of the prompt whose response has not arrived.
    prompt_seq: Option<u64>,
    /// The agent message being written: `Some(None)` when it has no id.
    open_message: Option<Option<String>>,
    open_tools: HashSet<String>,
    approvals: HashMap<String, OpenApproval>,
}

fn notice(message: impl Into<String>) -> Value {
    json!({"kind": "error", "message": message.into()})
}

fn request(id: &str, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn answer(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error_message(raw: &Value) -> Option<String> {
    let error = raw.get("error")?;
    Some(
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the agent refused the request")
            .to_string(),
    )
}

impl Session {
    pub(crate) fn new(options: SessionOptions<'_>) -> Self {
        Self {
            cwd: options.cwd.to_string_lossy().into_owned(),
            model: options
                .model
                .filter(|model| is_safe_cli_token(model))
                .map(str::to_string),
            permission_mode: options.permission_mode.to_string(),
            resume_session_id: options
                .resume_session_id
                .filter(|id| is_safe_id(id))
                .map(str::to_string),
            opening: None,
            session_id: None,
            prompt_seq: None,
            open_message: None,
            open_tools: HashSet::new(),
            approvals: HashMap::new(),
        }
    }

    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn turn_running(&self) -> bool {
        self.prompt_seq.is_some()
    }

    /// The line written when the process starts. The session request
    /// follows from [`Session::interpret`] once the agent has said what it
    /// can do. Sgian offers no client-side file or terminal methods: the
    /// agent's own tools, under its own permission settings, do that work.
    pub(crate) fn initialize_line(&self, client_version: &str) -> String {
        request(
            INIT_ID,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                },
                "clientInfo": {"name": "sgian", "title": "Sgian", "version": client_version},
            }),
        )
        .to_string()
    }

    fn session_request(&mut self, opening: Opening) -> Value {
        self.opening = Some(opening);
        let mut params = json!({"cwd": self.cwd, "mcpServers": []});
        let method = match (opening, self.resume_session_id.as_deref()) {
            (Opening::Resume, Some(id)) => {
                params["sessionId"] = json!(id);
                "session/resume"
            }
            (Opening::Load, Some(id)) => {
                params["sessionId"] = json!(id);
                "session/load"
            }
            _ => {
                self.opening = Some(Opening::New);
                "session/new"
            }
        };
        request(SESSION_ID, method, params)
    }

    /// `session/prompt` for a prompt, or `None` before the session exists
    /// or while another prompt is running: ACP cannot add to a running turn.
    pub(crate) fn prompt(&mut self, seq: u64, text: &str) -> Option<Value> {
        if self.prompt_seq.is_some() {
            return None;
        }
        let session_id = self.session_id.as_deref()?;
        let line = request(
            &format!("{PROMPT_PREFIX}{seq}"),
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type": "text", "text": text}]}),
        );
        self.prompt_seq = Some(seq);
        Some(line)
    }

    /// The prompt made with `seq` could not be written: it is not running.
    pub(crate) fn prompt_not_sent(&mut self, seq: u64) {
        if self.prompt_seq == Some(seq) {
            self.prompt_seq = None;
        }
    }

    /// What to write to stop the running prompt: a `cancelled` answer to
    /// every open approval, then `session/cancel`. Empty when no prompt is
    /// running. The prompt's own response ends the turn.
    pub(crate) fn cancel(&mut self) -> Vec<Value> {
        if self.prompt_seq.is_none() {
            return Vec::new();
        }
        let Some(session_id) = self.session_id.as_deref() else {
            return Vec::new();
        };
        let mut lines: Vec<Value> = self
            .approvals
            .drain()
            .map(|(_, approval)| answer(&approval.id, json!({"outcome": {"outcome": "cancelled"}})))
            .collect();
        lines.push(json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": session_id},
        }));
        lines
    }

    /// The reply to an open approval, for this one action. `None` when the
    /// key names no open approval (it was answered, or cancelled).
    pub(crate) fn approval_reply(&mut self, request_key: &str, allow: bool) -> Option<Value> {
        let approval = self.approvals.remove(request_key)?;
        let chosen = if allow {
            Some(approval.allow_option)
        } else {
            approval.reject_option
        };
        let outcome = match chosen {
            Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
            None => json!({"outcome": "cancelled"}),
        };
        Some(answer(&approval.id, json!({"outcome": outcome})))
    }

    /// Interpret one parsed line from the agent.
    pub(crate) fn interpret(&mut self, raw: &Value) -> Incoming {
        let method = raw.get("method").and_then(Value::as_str);
        match (method, raw.get("id")) {
            (Some(method), Some(id)) => self.agent_request(method, id, raw.get("params")),
            (Some("session/update"), None) => {
                self.session_update(raw.get("params").unwrap_or(&Value::Null))
            }
            (Some(_), None) => Incoming::default(),
            (None, Some(id)) => self.response(id, raw),
            (None, None) => Incoming::default(),
        }
    }

    fn response(&mut self, id: &Value, raw: &Value) -> Incoming {
        let result = raw.get("result").unwrap_or(&Value::Null);
        match id.as_str() {
            Some(INIT_ID) => self.initialize_response(raw, result),
            Some(SESSION_ID) => self.session_response(raw, result),
            Some(MODE_ID) => Incoming {
                events: error_message(raw)
                    .map(|error| notice(format!("The agent kept its own mode: {error}")))
                    .into_iter()
                    .collect(),
                ..Incoming::default()
            },
            Some(MODEL_ID) => Incoming {
                events: error_message(raw)
                    .map(|error| notice(format!("The agent kept its own model: {error}")))
                    .into_iter()
                    .collect(),
                ..Incoming::default()
            },
            Some(id) => match id
                .strip_prefix(PROMPT_PREFIX)
                .and_then(|seq| seq.parse::<u64>().ok())
            {
                Some(seq) => self.prompt_response(seq, raw, result),
                None => Incoming::default(),
            },
            None => Incoming::default(),
        }
    }

    fn initialize_response(&mut self, raw: &Value, result: &Value) -> Incoming {
        let mut incoming = Incoming::default();
        let failed = |error: String| Response {
            kind: RequestKind::Initialize,
            error: Some(error),
        };
        if let Some(error) = error_message(raw) {
            incoming.response = Some(failed(error));
            return incoming;
        }
        // Judge by shape: an agent that answers with a version number
        // speaks the protocol, whatever the number.
        if result
            .get("protocolVersion")
            .and_then(Value::as_u64)
            .is_none()
        {
            incoming.response = Some(failed("not an ACP initialize result".to_string()));
            return incoming;
        }
        incoming.agent = agent_label(result.get("agentInfo"));
        let capabilities = result.get("agentCapabilities").unwrap_or(&Value::Null);
        let opening = if self.resume_session_id.is_none() {
            Opening::New
        } else if capabilities
            .pointer("/sessionCapabilities/resume")
            .is_some_and(Value::is_object)
        {
            Opening::Resume
        } else if capabilities.get("loadSession").and_then(Value::as_bool) == Some(true) {
            Opening::Load
        } else {
            incoming.events.push(notice(
                "The agent cannot resume a conversation; a new one was started",
            ));
            Opening::New
        };
        incoming.replies.push(self.session_request(opening));
        incoming.response = Some(Response {
            kind: RequestKind::Initialize,
            error: None,
        });
        incoming
    }

    fn session_response(&mut self, raw: &Value, result: &Value) -> Incoming {
        let mut incoming = Incoming::default();
        let opening = self.opening.take();
        if let Some(error) = error_message(raw) {
            if matches!(opening, Some(Opening::Resume | Opening::Load)) {
                // The agent does not know the saved session. Not a failed
                // handshake: open a new one on the same connection.
                self.resume_session_id = None;
                incoming.events.push(notice(
                    "The agent could not resume the conversation; a new one was started",
                ));
                incoming.replies.push(self.session_request(Opening::New));
            } else {
                incoming.response = Some(Response {
                    kind: RequestKind::Session,
                    error: Some(error),
                });
            }
            return incoming;
        }
        // `session/resume` and `session/load` may answer without repeating
        // the id they were asked for.
        let session_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .or(match opening {
                Some(Opening::Resume | Opening::Load) => self.resume_session_id.as_deref(),
                _ => None,
            })
            .filter(|id| is_safe_id(id))
            .map(str::to_string);
        let Some(session_id) = session_id else {
            incoming.response = Some(Response {
                kind: RequestKind::Session,
                error: Some("the agent opened no session".to_string()),
            });
            return incoming;
        };
        let mut event = json!({"kind": "session", "session_id": session_id});
        let mut model = result
            .pointer("/models/currentModelId")
            .and_then(Value::as_str)
            .map(str::to_string);

        if let Some(mode) = mode_id(&self.permission_mode) {
            if lists(result.pointer("/modes/availableModes"), "id", mode) {
                incoming.replies.push(request(
                    MODE_ID,
                    "session/set_mode",
                    json!({"sessionId": session_id, "modeId": mode}),
                ));
            } else {
                incoming.events.push(notice(format!(
                    "The agent has no \"{mode}\" mode; it runs in its default mode"
                )));
            }
        }
        if let Some(wanted) = self.model.as_deref() {
            if lists(result.pointer("/models/availableModels"), "modelId", wanted) {
                incoming.replies.push(request(
                    MODEL_ID,
                    "session/set_model",
                    json!({"sessionId": session_id, "modelId": wanted}),
                ));
                model = Some(wanted.to_string());
            } else {
                incoming.events.push(notice(format!(
                    "The agent does not offer the model \"{wanted}\"; it keeps its own"
                )));
            }
        }
        if let Some(model) = model {
            event["model"] = json!(model);
        }
        incoming.events.insert(0, event);
        self.session_id = Some(session_id);
        incoming.response = Some(Response {
            kind: RequestKind::Session,
            error: None,
        });
        incoming
    }

    fn prompt_response(&mut self, seq: u64, raw: &Value, result: &Value) -> Incoming {
        let mut incoming = Incoming {
            request_seq: Some(seq),
            ..Incoming::default()
        };
        if self.prompt_seq != Some(seq) {
            return incoming;
        }
        self.prompt_seq = None;
        self.open_tools.clear();
        self.approvals.clear();
        incoming.turn_ended = true;
        self.close_message(&mut incoming.events);
        let failed = |events: &mut Vec<Value>, message: String| {
            events.push(notice(message));
            events.push(
                json!({"kind": "turn_complete", "subtype": "error_during_execution", "is_error": true}),
            );
        };
        if let Some(error) = error_message(raw) {
            failed(&mut incoming.events, error.clone());
            incoming.response = Some(Response {
                kind: RequestKind::Prompt,
                error: Some(error),
            });
            return incoming;
        }
        match result.get("stopReason").and_then(Value::as_str) {
            Some("cancelled") => incoming.events.push(
                json!({"kind": "turn_complete", "subtype": "interrupted", "is_error": false}),
            ),
            Some("max_tokens") => failed(
                &mut incoming.events,
                "The agent stopped: it reached its token limit".to_string(),
            ),
            Some("max_turn_requests") => failed(
                &mut incoming.events,
                "The agent stopped: it reached its limit of model requests in one turn".to_string(),
            ),
            Some("refusal") => failed(
                &mut incoming.events,
                "The agent refused to continue".to_string(),
            ),
            _ => incoming
                .events
                .push(json!({"kind": "turn_complete", "subtype": "success", "is_error": false})),
        }
        incoming.response = Some(Response {
            kind: RequestKind::Prompt,
            error: None,
        });
        incoming
    }

    fn close_message(&mut self, events: &mut Vec<Value>) {
        if self.open_message.take().is_some() {
            events.push(json!({"kind": "message_complete"}));
        }
    }

    fn session_update(&mut self, params: &Value) -> Incoming {
        let mut incoming = Incoming::default();
        // Until the session is open, anything that arrives is a replay of a
        // loaded conversation, which the pane already has.
        let Some(session_id) = self.session_id.as_deref() else {
            return incoming;
        };
        if params.get("sessionId").and_then(Value::as_str) != Some(session_id) {
            return incoming;
        }
        let update = params.get("update").unwrap_or(&Value::Null);
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                let Some(text) = update
                    .get("content")
                    .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
                    .and_then(|content| content.get("text"))
                    .and_then(Value::as_str)
                else {
                    return incoming;
                };
                let message_id = update
                    .get("messageId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let same_message = match (&self.open_message, &message_id) {
                    (Some(_), None) => true,
                    (Some(open), Some(id)) => open.as_ref() == Some(id),
                    (None, _) => false,
                };
                if !same_message {
                    self.close_message(&mut incoming.events);
                    incoming
                        .events
                        .push(json!({"kind": "message_start", "role": "assistant"}));
                    self.open_message = Some(message_id);
                }
                if !text.is_empty() {
                    incoming
                        .events
                        .push(json!({"kind": "text_delta", "text": text}));
                }
            }
            Some("tool_call") => {
                let Some(id) = tool_call_id(update) else {
                    return incoming;
                };
                if self.open_tools.contains(id) {
                    return incoming;
                }
                self.close_message(&mut incoming.events);
                incoming.events.push(json!({
                    "kind": "tool_use",
                    "id": id,
                    "name": tool_name(update),
                    "input": tool_input(update),
                }));
                match tool_result(id, update) {
                    Some(result) => incoming.events.push(result),
                    None => {
                        if self.open_tools.len() >= MAX_OPEN_TOOLS {
                            self.open_tools.clear();
                        }
                        self.open_tools.insert(id.to_string());
                    }
                }
            }
            Some("tool_call_update") => {
                let Some(id) = tool_call_id(update) else {
                    return incoming;
                };
                if !self.open_tools.contains(id) {
                    return incoming;
                }
                if let Some(result) = tool_result(id, update) {
                    self.open_tools.remove(id);
                    incoming.events.push(result);
                }
            }
            Some("usage_update") => {
                if let Some(used) = update.get("used").and_then(Value::as_u64) {
                    incoming.usage = Some(ContextUsage {
                        used,
                        window: update
                            .get("size")
                            .and_then(Value::as_u64)
                            .filter(|size| *size > 0),
                    });
                }
            }
            // The prompt is already in the log; thoughts and plans are not
            // shown yet; titles, commands, modes and options are not used.
            _ => {}
        }
        incoming
    }

    /// A request from the agent. A permission request becomes a
    /// `permission_request` event answered later with
    /// [`Session::approval_reply`]; everything else is answered here.
    fn agent_request(&mut self, method: &str, id: &Value, params: Option<&Value>) -> Incoming {
        let mut incoming = Incoming::default();
        if method != "session/request_permission" {
            // The file and terminal methods are switched off in
            // `initialize`, and an unknown request still gets an answer.
            incoming.replies.push(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": "not supported by this client"},
            }));
            return incoming;
        }
        let params = params.unwrap_or(&Value::Null);
        let option = |kind: &str| {
            params
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|option| option.get("kind").and_then(Value::as_str) == Some(kind))
                .and_then(|option| option.get("optionId"))
                .and_then(Value::as_str)
                .filter(|option_id| option_id.len() <= MAX_ID_BYTES)
                .map(str::to_string)
        };
        let reject_option = option("reject_once");
        let deny = |reject_option: Option<String>| {
            let outcome = match reject_option {
                Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
                None => json!({"outcome": "cancelled"}),
            };
            answer(id, json!({"outcome": outcome}))
        };
        let for_this_session = self.session_id.is_some()
            && params.get("sessionId").and_then(Value::as_str) == self.session_id.as_deref();
        let Some(key) = request_key(id).filter(|_| for_this_session) else {
            incoming.replies.push(deny(reject_option));
            return incoming;
        };
        let Some(allow_option) = option("allow_once") else {
            incoming.replies.push(deny(reject_option));
            incoming.events.push(notice(
                "The agent asked for an approval that cannot be given for one action; it was denied",
            ));
            return incoming;
        };
        if self.approvals.len() >= MAX_OPEN_APPROVALS || self.approvals.contains_key(&key) {
            incoming.replies.push(deny(reject_option));
            return incoming;
        }
        let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
        let mut input = tool_input(tool_call);
        if let Some(content) = tool_call
            .get("content")
            .filter(|content| !content.is_null())
        {
            input["content"] = content.clone();
        }
        incoming.events.push(json!({
            "kind": "permission_request",
            "request_id": key,
            "tool_name": tool_name(tool_call),
            "input": input,
        }));
        self.approvals.insert(
            key,
            OpenApproval {
                id: id.clone(),
                allow_option,
                reject_option,
            },
        );
        incoming
    }
}

/// `"Antigravity ACP Server 1.6.4"`, for the log.
fn agent_label(info: Option<&Value>) -> Option<String> {
    let info = info?;
    let name = info.get("name").and_then(Value::as_str)?;
    let label = match info.get("version").and_then(Value::as_str) {
        Some(version) => format!("{name} {version}"),
        None => name.to_string(),
    };
    (label.len() <= 96 && label.chars().all(|c| !c.is_control())).then_some(label)
}

/// True when `list` is an array holding an object whose `key` is `wanted`.
fn lists(list: Option<&Value>, key: &str, wanted: &str) -> bool {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|entry| entry.get(key).and_then(Value::as_str) == Some(wanted))
}

fn tool_call_id(update: &Value) -> Option<&str> {
    update
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= MAX_ID_BYTES)
}

/// The tool's kind (`edit`, `execute`, `read`, …) as its name.
fn tool_name(tool_call: &Value) -> &str {
    tool_call
        .get("kind")
        .and_then(Value::as_str)
        .filter(|kind| !kind.is_empty() && kind.len() <= 32)
        .unwrap_or("other")
}

fn tool_input(tool_call: &Value) -> Value {
    json!({
        "title": tool_call.get("title").cloned().unwrap_or(Value::Null),
        "locations": tool_call.get("locations").cloned().unwrap_or_else(|| json!([])),
        "raw_input": tool_call.get("rawInput").cloned().unwrap_or(Value::Null),
    })
}

/// The `tool_result` for a tool call that has finished, or `None` while it
/// is pending or running.
fn tool_result(id: &str, update: &Value) -> Option<Value> {
    let is_error = match update.get("status").and_then(Value::as_str) {
        Some("completed") => false,
        Some("failed") => true,
        _ => return None,
    };
    let content = update
        .get("rawOutput")
        .filter(|output| !output.is_null())
        .or_else(|| update.get("content"))
        .cloned()
        .unwrap_or(Value::Null);
    Some(json!({
        "kind": "tool_result",
        "tool_use_id": id,
        "content": content,
        "is_error": is_error,
    }))
}
