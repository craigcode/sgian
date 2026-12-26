//! The Codex app-server protocol (`codex app-server`, JSON-RPC over stdio):
//! the messages Sgian writes, and what the ones Codex sends mean. Design:
//! `docs/design/codex-app-server.md`. Shapes checked against Codex 0.179.0.
//!
//! This module does no I/O. A [`Session`] holds the little state the
//! protocol needs (thread id, running turn id) and turns each line Codex
//! writes into an [`Incoming`]: events in Sgian's vocabulary, a reply to
//! write back, and what changed.
//!
//! Everything Codex sends is untrusted provider output. Ids are checked
//! before they are stored or echoed, and an unknown request always gets an
//! answer so Codex is never left waiting.

use crate::agent_stream::is_safe_cli_token;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

/// The argv after the Codex binary. Stdio is the default transport, and
/// analytics stay off unless a client passes `--analytics-default-enabled`,
/// which Sgian never does.
pub(crate) fn spawn_args() -> Vec<String> {
    vec!["app-server".to_string()]
}

const INIT_ID: &str = "sgian-init";
const THREAD_ID: &str = "sgian-thread";
const TURN_PREFIX: &str = "sgian-turn-";
const STEER_PREFIX: &str = "sgian-steer-";
const INTERRUPT_PREFIX: &str = "sgian-interrupt-";

/// File changes remembered between an item's start and its approval request.
const MAX_REMEMBERED_FILE_CHANGES: usize = 32;
const MAX_ID_BYTES: usize = 128;

/// How a pane's permission mode maps onto Codex's sandbox and approval
/// policy. The default asks before anything that writes; only a mode the
/// person chose removes the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) sandbox: &'static str,
    pub(crate) approval: &'static str,
}

pub(crate) fn policy(permission_mode: &str) -> Policy {
    let (sandbox, approval) = match permission_mode {
        "bypassPermissions" | "bypass" | "yolo" | "danger-full-access" => {
            ("danger-full-access", "never")
        }
        "auto" | "dontAsk" | "workspace-write" => ("workspace-write", "never"),
        "acceptEdits" => ("workspace-write", "on-request"),
        "plan" => ("read-only", "never"),
        _ => ("read-only", "on-request"),
    };
    Policy { sandbox, approval }
}

/// What a new session needs to open or resume its thread.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ThreadOptions<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) model: Option<&'a str>,
    pub(crate) permission_mode: &'a str,
    /// A saved thread id to resume instead of starting a new thread.
    pub(crate) resume_thread_id: Option<&'a str>,
}

/// The `thread/start` or `thread/resume` request for a session.
fn thread_request(options: ThreadOptions<'_>) -> Value {
    let policy = policy(options.permission_mode);
    let mut params = json!({
        "cwd": options.cwd.to_string_lossy(),
        "approvalPolicy": policy.approval,
        "sandbox": policy.sandbox,
    });
    if let Some(model) = options.model.filter(|model| is_safe_cli_token(model)) {
        params["model"] = json!(model);
    }
    match options.resume_thread_id.filter(|id| is_safe_id(id)) {
        Some(thread_id) => {
            params["threadId"] = json!(thread_id);
            json!({"id": THREAD_ID, "method": "thread/resume", "params": params})
        }
        None => json!({"id": THREAD_ID, "method": "thread/start", "params": params}),
    }
}

/// The three lines written when the process starts: `initialize`, the
/// `initialized` notification, and `thread/start` or `thread/resume`. Codex
/// accepts them written together.
pub(crate) fn handshake(client_version: &str, options: ThreadOptions<'_>) -> String {
    let lines = [
        json!({
            "id": INIT_ID,
            "method": "initialize",
            "params": {"clientInfo": {"name": "sgian", "title": "Sgian", "version": client_version}},
        }),
        json!({"method": "initialized"}),
        thread_request(options),
    ];
    lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// A `thread/start` line on its own, ignoring any saved thread: what to send
/// when Codex refuses to resume one.
pub(crate) fn fresh_thread_line(options: ThreadOptions<'_>) -> String {
    thread_request(ThreadOptions {
        resume_thread_id: None,
        ..options
    })
    .to_string()
}

/// The Codex version inside an `initialize` result's `userAgent`
/// (`"sgian/0.179.0 (Mac OS …) …"`).
pub(crate) fn codex_version(user_agent: &str) -> Option<&str> {
    let (_, rest) = user_agent.split_once('/')?;
    let version = rest.split_whitespace().next()?;
    (version.len() <= 32
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')))
    .then_some(version)
}

fn is_safe_id(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES && is_safe_cli_token(id)
}

/// Which of Sgian's own requests a response answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestKind {
    Initialize,
    Thread,
    Turn,
    Steer,
    Interrupt,
}

impl RequestKind {
    fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            INIT_ID => Self::Initialize,
            THREAD_ID => Self::Thread,
            _ if id.starts_with(TURN_PREFIX) => Self::Turn,
            _ if id.starts_with(STEER_PREFIX) => Self::Steer,
            _ if id.starts_with(INTERRUPT_PREFIX) => Self::Interrupt,
            _ => return None,
        })
    }
}

/// The answer to one of Sgian's requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Response {
    pub(crate) kind: RequestKind,
    /// The JSON-RPC error message, when Codex refused.
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnChange {
    Started(String),
    Ended,
}

/// Usage Codex reports after a model call. The credit balance in the same
/// notification is deliberately not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Usage {
    /// Tokens in the last request against the model's context window.
    Context { used: u64, window: Option<u64> },
    /// One of the account's rate-limit windows. Codex sends up to two, a
    /// primary and a secondary; `secondary` says which this was.
    RateLimit {
        used_percent: u8,
        window_minutes: Option<u64>,
        resets_at: Option<i64>,
        secondary: bool,
    },
}

/// What one line from Codex means.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Incoming {
    /// Events in Sgian's vocabulary, in order.
    pub(crate) events: Vec<Value>,
    /// A message to write back at once.
    pub(crate) reply: Option<Value>,
    pub(crate) turn: Option<TurnChange>,
    /// Usage readings in this message: at most one context reading, or
    /// one per rate-limit window.
    pub(crate) usage: Vec<Usage>,
    pub(crate) response: Option<Response>,
    /// The Codex version, from the `initialize` result.
    pub(crate) codex_version: Option<String>,
    /// For a response to a turn, steer or interrupt request: the `seq` the
    /// request was sent with, so the caller can tell which one was answered.
    pub(crate) request_seq: Option<u64>,
}

/// One app-server connection's protocol state.
#[derive(Debug, Default)]
pub(crate) struct Session {
    thread_id: Option<String>,
    turn_id: Option<String>,
    /// The agent message whose text has arrived as deltas, so its
    /// completion does not repeat the text.
    streamed_item: Option<String>,
    /// `fileChange` items seen at `item/started`, for the approval request
    /// that names only the item id.
    file_changes: HashMap<String, Value>,
}

impl Session {
    pub(crate) fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn turn_id(&self) -> Option<&str> {
        self.turn_id.as_deref()
    }

    /// `turn/start` for a prompt, or `None` before the thread exists.
    pub(crate) fn turn_start(
        &self,
        seq: u64,
        text: &str,
        message_id: Option<&str>,
    ) -> Option<Value> {
        let thread_id = self.thread_id.as_deref()?;
        let mut params = json!({
            "threadId": thread_id,
            "input": [{"type": "text", "text": text}],
        });
        if let Some(message_id) = message_id {
            params["clientUserMessageId"] = json!(message_id);
        }
        Some(json!({"id": format!("{TURN_PREFIX}{seq}"), "method": "turn/start", "params": params}))
    }

    /// `turn/steer` to add a prompt to the running turn, or `None` when no
    /// turn is running.
    pub(crate) fn turn_steer(
        &self,
        seq: u64,
        text: &str,
        message_id: Option<&str>,
    ) -> Option<Value> {
        let (thread_id, turn_id) = (self.thread_id.as_deref()?, self.turn_id.as_deref()?);
        let mut params = json!({
            "threadId": thread_id,
            "expectedTurnId": turn_id,
            "input": [{"type": "text", "text": text}],
        });
        if let Some(message_id) = message_id {
            params["clientUserMessageId"] = json!(message_id);
        }
        Some(
            json!({"id": format!("{STEER_PREFIX}{seq}"), "method": "turn/steer", "params": params}),
        )
    }

    /// `turn/interrupt` for the running turn, or `None` when none is.
    pub(crate) fn turn_interrupt(&self, seq: u64) -> Option<Value> {
        let (thread_id, turn_id) = (self.thread_id.as_deref()?, self.turn_id.as_deref()?);
        Some(json!({
            "id": format!("{INTERRUPT_PREFIX}{seq}"),
            "method": "turn/interrupt",
            "params": {"threadId": thread_id, "turnId": turn_id},
        }))
    }

    /// Interpret one parsed line from Codex.
    pub(crate) fn interpret(&mut self, raw: &Value) -> Incoming {
        let method = raw.get("method").and_then(Value::as_str);
        match (method, raw.get("id")) {
            (Some(method), Some(id)) => self.server_request(method, id, raw.get("params")),
            (Some(method), None) => {
                self.notification(method, raw.get("params").unwrap_or(&Value::Null))
            }
            (None, Some(id)) => self.response(id, raw),
            (None, None) => Incoming::default(),
        }
    }

    fn response(&mut self, id: &Value, raw: &Value) -> Incoming {
        let Some(kind) = id.as_str().and_then(RequestKind::from_id) else {
            return Incoming::default();
        };
        let mut incoming = Incoming {
            request_seq: id
                .as_str()
                .and_then(|id| id.rsplit('-').next())
                .and_then(|seq| seq.parse().ok()),
            ..Incoming::default()
        };
        if let Some(error) = raw.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Codex refused the request");
            incoming.response = Some(Response {
                kind,
                error: Some(message.to_string()),
            });
            return incoming;
        }
        let result = raw.get("result").unwrap_or(&Value::Null);
        match kind {
            RequestKind::Initialize => {
                incoming.codex_version = result
                    .get("userAgent")
                    .and_then(Value::as_str)
                    .and_then(codex_version)
                    .map(str::to_string);
            }
            RequestKind::Thread => {
                let Some(thread_id) = result
                    .pointer("/thread/id")
                    .and_then(Value::as_str)
                    .filter(|id| is_safe_id(id))
                else {
                    incoming.response = Some(Response {
                        kind,
                        error: Some("Codex returned no usable thread id".to_string()),
                    });
                    return incoming;
                };
                self.thread_id = Some(thread_id.to_string());
                let mut event = json!({"kind": "session", "session_id": thread_id});
                if let Some(model) = result.get("model").and_then(Value::as_str) {
                    event["model"] = json!(model);
                }
                incoming.events.push(event);
            }
            RequestKind::Turn => {
                if let Some(turn_id) = result.pointer("/turn/id").and_then(Value::as_str) {
                    incoming.turn = self.turn_started(turn_id);
                }
            }
            RequestKind::Steer | RequestKind::Interrupt => {}
        }
        incoming.response = Some(Response { kind, error: None });
        incoming
    }

    fn turn_started(&mut self, turn_id: &str) -> Option<TurnChange> {
        if !is_safe_id(turn_id) || self.turn_id.as_deref() == Some(turn_id) {
            return None;
        }
        self.turn_id = Some(turn_id.to_string());
        Some(TurnChange::Started(turn_id.to_string()))
    }

    fn notification(&mut self, method: &str, params: &Value) -> Incoming {
        let mut incoming = Incoming::default();
        match method {
            "turn/started" => {
                if let Some(turn_id) = params.pointer("/turn/id").and_then(Value::as_str) {
                    incoming.turn = self.turn_started(turn_id);
                }
            }
            "turn/completed" => {
                self.turn_id = None;
                self.streamed_item = None;
                self.file_changes.clear();
                incoming.turn = Some(TurnChange::Ended);
                incoming.events = turn_completed_events(params.get("turn").unwrap_or(&Value::Null));
            }
            "item/started" => {
                if let Some(item) = params.get("item") {
                    incoming.events = self.item_started(item);
                }
            }
            "item/agentMessage/delta" => {
                let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
                if !delta.is_empty() {
                    self.streamed_item = params
                        .get("itemId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    incoming
                        .events
                        .push(json!({"kind": "text_delta", "text": delta}));
                }
            }
            "item/completed" => {
                if let Some(item) = params.get("item") {
                    incoming.events = self.item_completed(item);
                }
            }
            "error" => {
                let message = params
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Codex error");
                let will_retry = params
                    .get("willRetry")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                incoming
                    .events
                    .push(json!({"kind": "error", "message": message, "will_retry": will_retry}));
            }
            "thread/tokenUsage/updated" => {
                if let Some(used) = params
                    .pointer("/tokenUsage/last/inputTokens")
                    .and_then(Value::as_u64)
                {
                    incoming.usage.push(Usage::Context {
                        used,
                        window: params
                            .pointer("/tokenUsage/modelContextWindow")
                            .and_then(Value::as_u64),
                    });
                }
            }
            "account/rateLimits/updated" => {
                // Codex can report more than one quota (a `limitId` each).
                // Only the account's own Codex quota is read: another one
                // would overwrite it with numbers that mean something else.
                let limit_id = params
                    .pointer("/rateLimits/limitId")
                    .and_then(Value::as_str);
                if limit_id.is_none_or(|id| id == "codex") {
                    for (name, secondary) in [("primary", false), ("secondary", true)] {
                        let window = params.pointer(&format!("/rateLimits/{name}"));
                        let Some(used) = window
                            .and_then(|window| window.get("usedPercent"))
                            .and_then(Value::as_f64)
                            .filter(|used| used.is_finite())
                        else {
                            continue;
                        };
                        incoming.usage.push(Usage::RateLimit {
                            used_percent: used.clamp(0.0, 100.0).round() as u8,
                            window_minutes: window
                                .and_then(|window| window.get("windowDurationMins"))
                                .and_then(Value::as_u64),
                            resets_at: window
                                .and_then(|window| window.get("resetsAt"))
                                .and_then(Value::as_i64),
                            secondary,
                        });
                    }
                }
            }
            // MCP startup, skills, hooks, account, remote control, realtime
            // and the rest carry nothing a pane shows.
            _ => {}
        }
        incoming
    }

    fn item_started(&mut self, item: &Value) -> Vec<Value> {
        let id = item.get("id").cloned().unwrap_or(Value::Null);
        match item.get("type").and_then(Value::as_str) {
            Some("agentMessage") => vec![json!({"kind": "message_start", "role": "assistant"})],
            Some("commandExecution") => vec![json!({
                "kind": "tool_use",
                "id": id,
                "name": "command_execution",
                "input": {"command": item.get("command").cloned().unwrap_or_else(|| json!(""))},
            })],
            Some("fileChange") => {
                let changes = item.get("changes").cloned().unwrap_or_else(|| json!([]));
                if let Some(item_id) = id.as_str() {
                    if self.file_changes.len() < MAX_REMEMBERED_FILE_CHANGES {
                        self.file_changes
                            .insert(item_id.to_string(), changes.clone());
                    }
                }
                vec![json!({
                    "kind": "tool_use",
                    "id": id,
                    "name": "file_change",
                    "input": {"changes": changes},
                })]
            }
            Some("mcpToolCall") => {
                let server = item.get("server").and_then(Value::as_str).unwrap_or("");
                let tool = item
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or("mcp_tool");
                let name = if server.is_empty() {
                    tool.to_string()
                } else {
                    format!("{server}:{tool}")
                };
                vec![json!({
                    "kind": "tool_use",
                    "id": id,
                    "name": name,
                    "input": item.get("arguments").cloned().unwrap_or(Value::Null),
                })]
            }
            Some("webSearch") => vec![json!({
                "kind": "tool_use",
                "id": id,
                "name": "web_search",
                "input": {"query": item.get("query").cloned().unwrap_or_else(|| json!(""))},
            })],
            Some("collabAgentToolCall") => vec![json!({
                "kind": "tool_use",
                "id": id,
                "name": item.get("tool").cloned().unwrap_or_else(|| json!("collab_tool")),
                "input": {"prompt": item.get("prompt").cloned().unwrap_or(Value::Null)},
            })],
            // The prompt is already in the log; reasoning is not shown yet.
            _ => Vec::new(),
        }
    }

    fn item_completed(&mut self, item: &Value) -> Vec<Value> {
        let id = item.get("id").cloned().unwrap_or(Value::Null);
        let status = item.get("status").and_then(Value::as_str).unwrap_or("");
        match item.get("type").and_then(Value::as_str) {
            Some("agentMessage") => {
                let streamed = self.streamed_item.take();
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                let mut events = Vec::new();
                // Text that never arrived as deltas is sent whole.
                if streamed.as_deref() != id.as_str() && !text.is_empty() {
                    events.push(json!({"kind": "text_delta", "text": text}));
                }
                events.push(json!({"kind": "message_complete"}));
                events
            }
            Some("commandExecution") => {
                let exit_code = item.get("exitCode").and_then(Value::as_i64);
                let is_error = matches!(status, "failed" | "declined")
                    || exit_code.is_some_and(|code| code != 0);
                vec![json!({
                    "kind": "tool_result",
                    "tool_use_id": id,
                    "content": item.get("aggregatedOutput").cloned().unwrap_or(Value::Null),
                    "is_error": is_error,
                })]
            }
            Some("fileChange") => {
                if let Some(item_id) = id.as_str() {
                    self.file_changes.remove(item_id);
                }
                vec![json!({
                    "kind": "tool_result",
                    "tool_use_id": id,
                    "content": item.get("changes").cloned().unwrap_or_else(|| json!([])),
                    "is_error": matches!(status, "failed" | "declined"),
                })]
            }
            Some("mcpToolCall") => {
                let is_error =
                    status == "failed" || item.get("error").is_some_and(|error| !error.is_null());
                let content = item
                    .pointer("/error/message")
                    .or_else(|| item.pointer("/result/content"))
                    .or_else(|| item.get("result"))
                    .cloned()
                    .unwrap_or(Value::Null);
                vec![json!({
                    "kind": "tool_result",
                    "tool_use_id": id,
                    "content": content,
                    "is_error": is_error,
                })]
            }
            Some("webSearch") => vec![json!({
                "kind": "tool_result",
                "tool_use_id": id,
                "content": item.get("query").cloned().unwrap_or(Value::Null),
                "is_error": false,
            })],
            Some("collabAgentToolCall") => vec![json!({
                "kind": "tool_result",
                "tool_use_id": id,
                "content": item.get("agentsStates").cloned().unwrap_or(Value::Null),
                "is_error": status == "failed",
            })],
            _ => Vec::new(),
        }
    }

    /// A request from Codex. Approvals become `permission_request` events
    /// answered later with [`approval_reply`]; everything else is answered
    /// here, so Codex never waits on a request Sgian does not handle.
    fn server_request(&mut self, method: &str, id: &Value, params: Option<&Value>) -> Incoming {
        let params = params.unwrap_or(&Value::Null);
        let mut incoming = Incoming::default();
        let answer = |result: Value| Some(json!({"id": id, "result": result}));
        let notice = |what: &str| json!({"kind": "error", "message": what});
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let Some(request_id) = request_key(id) else {
                    incoming.reply = answer(json!({"decision": "decline"}));
                    return incoming;
                };
                let reason = params.get("reason").cloned().unwrap_or(Value::Null);
                let event = if method == "item/commandExecution/requestApproval" {
                    json!({
                        "kind": "permission_request",
                        "request_id": request_id,
                        "tool_name": "command_execution",
                        "input": {
                            "command": params.get("command").cloned().unwrap_or(Value::Null),
                            "cwd": params.get("cwd").cloned().unwrap_or(Value::Null),
                            "reason": reason,
                        },
                    })
                } else {
                    let changes = params
                        .get("itemId")
                        .and_then(Value::as_str)
                        .and_then(|item_id| self.file_changes.get(item_id))
                        .cloned()
                        .unwrap_or_else(|| json!([]));
                    json!({
                        "kind": "permission_request",
                        "request_id": request_id,
                        "tool_name": "file_change",
                        "input": {
                            "changes": changes,
                            "grant_root": params.get("grantRoot").cloned().unwrap_or(Value::Null),
                            "reason": reason,
                        },
                    })
                };
                incoming.events.push(event);
            }
            "item/permissions/requestApproval" => {
                // An empty grant: nothing beyond what the sandbox allows.
                incoming.reply = answer(json!({"permissions": {}, "scope": "turn"}));
                incoming.events.push(notice(
                    "Codex asked for wider permissions; this Sgian build declines them",
                ));
            }
            "item/tool/requestUserInput" => {
                incoming.reply = answer(json!({"answers": {}}));
                incoming.events.push(notice(
                    "Codex asked a structured question; this Sgian build supports approvals only",
                ));
            }
            "mcpServer/elicitation/request" => {
                incoming.reply = answer(json!({"action": "decline"}));
            }
            // The older approval shapes.
            "applyPatchApproval" | "execCommandApproval" => {
                incoming.reply = answer(json!({"decision": "denied"}));
            }
            // Token refresh, attestation and anything newer: Sgian never
            // handles tokens, and an unknown request still gets an answer.
            _ => {
                incoming.reply = Some(json!({
                    "id": id,
                    "error": {"code": -32601, "message": "not supported by this client"},
                }));
            }
        }
        incoming
    }
}

fn turn_completed_events(turn: &Value) -> Vec<Value> {
    match turn.get("status").and_then(Value::as_str) {
        Some("interrupted") => {
            vec![json!({"kind": "turn_complete", "subtype": "interrupted", "is_error": false})]
        }
        Some("failed") => {
            let message = turn
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("Codex turn failed");
            vec![
                json!({"kind": "error", "message": message}),
                json!({"kind": "turn_complete", "subtype": "error_during_execution", "is_error": true}),
            ]
        }
        _ => vec![json!({"kind": "turn_complete", "subtype": "success", "is_error": false})],
    }
}

/// A server request's id as the string Sgian's approval flow keys on. Codex
/// sends numbers; the key keeps the type so the reply can send the same
/// value back.
pub(crate) fn request_key(id: &Value) -> Option<String> {
    match id {
        Value::Number(number) if number.is_i64() || number.is_u64() => Some(format!("n:{number}")),
        Value::String(text) if is_safe_id(text) => Some(format!("s:{text}")),
        _ => None,
    }
}

fn request_id_from_key(key: &str) -> Option<Value> {
    match key.split_once(':')? {
        ("n", number) => number
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| number.parse::<u64>().map(Value::from))
            .ok(),
        ("s", text) if is_safe_id(text) => Some(Value::from(text)),
        _ => None,
    }
}

/// The reply to an approval request: `accept` or `decline`, for this one
/// action. `None` when the key is not one [`request_key`] made.
pub(crate) fn approval_reply(request_key: &str, allow: bool) -> Option<Value> {
    let id = request_id_from_key(request_key)?;
    Some(json!({
        "id": id,
        "result": {"decision": if allow { "accept" } else { "decline" }},
    }))
}
