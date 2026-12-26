//! `sgian mcp`: a Model Context Protocol server over stdio, as a third front
//! end beside the GUI clients and `ctl` (`docs/design/mcp-consult.md`).
//!
//! It keeps no state and decides nothing. A consultation is one daemon
//! request under this process's credential, so scopes, the ledger and the
//! limits apply exactly as they do to `ctl`. Listing the reviewers is the
//! one call answered without a daemon when none is running.

use super::*;

/// The revision answered when the client asks for one this server does not
/// know. The three tools use nothing newer than tools/list and tools/call.
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const MCP_KNOWN_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
/// One request line is bounded: a question is capped far below this.
const MCP_LINE_MAX_BYTES: usize = 1024 * 1024;

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;

/// What a tool call needs from its surroundings. The daemon in production;
/// a recorder in tests.
pub(crate) trait McpBackend {
    fn agents(&self) -> Result<Value, String>;
    fn consult(&self, args: ConsultArgs) -> Result<Value, String>;
    fn consult_result(&self, consult_id: String, wait_ms: Option<u64>) -> Result<Value, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConsultArgs {
    /// One reviewer, or empty when `reviewers` names several.
    pub(crate) reviewer: String,
    pub(crate) reviewers: Vec<String>,
    pub(crate) question: String,
    pub(crate) paths: Vec<String>,
    pub(crate) model: Option<String>,
}

/// Starts a daemon only for a consultation, never when the server starts
/// or when the reviewers are listed. An agent starts every registered MCP
/// server in every session, and some agents call a listing tool without
/// asking the person first, so either would start a daemon in a folder
/// where nobody has agreed to a consultation.
pub(crate) struct DaemonBackend<'a> {
    /// Reaches the daemon, starting one if none is running.
    connect: &'a dyn Fn() -> Result<DaemonClient, String>,
    /// Reaches a daemon only if one is already running.
    existing: &'a dyn Fn() -> Result<DaemonClient, String>,
    /// The reviewer listing when no daemon is running.
    listing: &'a dyn Fn() -> Result<Value, String>,
    client: std::cell::OnceCell<DaemonClient>,
}

impl<'a> DaemonBackend<'a> {
    pub(crate) fn new(
        connect: &'a dyn Fn() -> Result<DaemonClient, String>,
        existing: &'a dyn Fn() -> Result<DaemonClient, String>,
        listing: &'a dyn Fn() -> Result<Value, String>,
    ) -> Self {
        Self {
            connect,
            existing,
            listing,
            client: std::cell::OnceCell::new(),
        }
    }

    fn client(&self) -> Result<&DaemonClient, String> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = (self.connect)()?;
        Ok(self.client.get_or_init(|| client))
    }
}

impl McpBackend for DaemonBackend<'_> {
    fn agents(&self) -> Result<Value, String> {
        // A running daemon is the authority: it holds the configuration in
        // force. The client found here is not kept, since it would not
        // start a daemon for a later consultation.
        if let Some(client) = self.client.get() {
            return client.request(DaemonRequest::ConsultAgents);
        }
        match (self.existing)() {
            Ok(client) => client.request(DaemonRequest::ConsultAgents),
            Err(_) => (self.listing)(),
        }
    }

    fn consult(&self, args: ConsultArgs) -> Result<Value, String> {
        let client = self.client()?;
        client.request(DaemonRequest::ConsultStart {
            holder: effective_holder(client),
            reviewer: args.reviewer,
            reviewers: args.reviewers,
            question: args.question,
            paths: args.paths,
            model: args.model,
            pid: Some(std::process::id()),
        })
    }

    fn consult_result(&self, consult_id: String, wait_ms: Option<u64>) -> Result<Value, String> {
        let wait = wait_ms.unwrap_or(0).min(CONSULT_WAIT_MAX_MS);
        self.client()?.request_with_timeout(
            DaemonRequest::ConsultResult {
                consult_id,
                wait_ms: Some(wait),
            },
            Some(Duration::from_millis(wait) + CLIENT_READ_TIMEOUT),
        )
    }
}

pub(crate) fn mcp_tools() -> Value {
    json!([
        {
            "name": "sgian_agents",
            "description": "List the reviewers a consultation can use in this workspace, whether each is installed, and how read-only is enforced for it: 'sandboxed' is an operating-system sandbox, 'tool-restricted' is the reviewer's CLI declining to offer write tools, 'deny-rules' is its CLI refusing every write and command by permission rule. Also returns the time limit and how many consultations may run at once.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "sgian_consult",
            "description": "Ask a coding agent from another provider for an independent, read-only review of a question about this repository. It starts the reviewer in a visible Sgian pane and returns a consult_id immediately; read the answer with sgian_consult_result. The reviewer sees only the question and paths you pass, so state the question neutrally and leave out your own conclusion: an answer anchored on yours is worth less. It runs under the user's own plan with that provider.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reviewer": { "type": "string", "description": "One reviewer from sgian_agents, for example 'codex'. Pass this or 'reviewers'." },
                    "reviewers": { "type": "array", "items": { "type": "string" }, "minItems": 2, "uniqueItems": true, "description": "Two or more reviewers to ask the same question at once, each in its own pane and none shown another's answer. Returns a group_id to pass to sgian_consult_result. Not with 'model'." },
                    "question": { "type": "string", "description": "What to review or check, in full; the reviewer has none of your context." },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Files or directories to start from, relative to the workspace." },
                    "model": { "type": "string", "description": "A model name for the reviewer's CLI; its default when omitted." }
                },
                "required": ["question"],
                "additionalProperties": false
            }
        },
        {
            "name": "sgian_consult_result",
            "description": "Read a consultation's state (running, done, failed, cancelled, timed_out) and, once done, the reviewer's answer. Pass wait_ms to block until it finishes; one call waits at most 45000 ms, so call again while the state is 'running'. For a group_id it returns every reviewer's result under 'consults' and state 'finished' once none is running; the answers are not merged or ranked for you. Treat the answer as another agent's claim to check against the code and tests, not as a fact.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "consult_id": { "type": "string", "description": "A consult_id, or a group_id to read every reviewer of a group at once." },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": CONSULT_WAIT_MAX_MS }
                },
                "required": ["consult_id"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true }
        }
    ])
}

fn string_arg(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("'{key}' is required and must be a string"))
}

/// Run one tool. `Err` is the tool's own failure, reported to the model as
/// an error result; it is not a protocol error.
pub(crate) fn mcp_call_tool(
    backend: &dyn McpBackend,
    name: &str,
    args: &Value,
    inside_consultation: bool,
) -> Result<Value, String> {
    match name {
        "sgian_agents" => backend.agents(),
        "sgian_consult" => {
            if inside_consultation {
                return Err(
                    "this agent is itself a consultation reviewer; a reviewer cannot consult"
                        .to_string(),
                );
            }
            let paths = match args.get("paths") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(str::to_string)
                            .ok_or_else(|| "'paths' must be an array of strings".to_string())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                Some(_) => return Err("'paths' must be an array of strings".to_string()),
            };
            let model = match args.get("model") {
                None | Some(Value::Null) => None,
                Some(Value::String(model)) => Some(model.clone()),
                Some(_) => return Err("'model' must be a string".to_string()),
            };
            let reviewers = match args.get("reviewers") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(str::to_string)
                            .ok_or_else(|| "'reviewers' must be an array of strings".to_string())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                Some(_) => return Err("'reviewers' must be an array of strings".to_string()),
            };
            let reviewer = match (args.get("reviewer"), reviewers.is_empty()) {
                (None | Some(Value::Null), false) => String::new(),
                (Some(_), false) => {
                    return Err("pass either 'reviewer' or 'reviewers', not both".to_string())
                }
                (_, true) => string_arg(args, "reviewer")
                    .map_err(|_| "'reviewer' (a string) or 'reviewers' is required".to_string())?,
            };
            backend.consult(ConsultArgs {
                reviewer,
                reviewers,
                question: string_arg(args, "question")?,
                paths,
                model,
            })
        }
        "sgian_consult_result" => {
            let wait_ms = match args.get("wait_ms") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .ok_or_else(|| "'wait_ms' must be a non-negative integer".to_string())?,
                ),
            };
            backend.consult_result(string_arg(args, "consult_id")?, wait_ms)
        }
        other => Err(format!("unknown tool '{other}'")),
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// Answer one JSON-RPC line. `None` for a notification, which gets no reply.
pub(crate) fn mcp_handle_line(
    backend: &dyn McpBackend,
    line: &str,
    inside_consultation: bool,
) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(_) => return Some(rpc_error(Value::Null, JSONRPC_PARSE_ERROR, "parse error")),
    };
    let Some(object) = message.as_object() else {
        // Batches were dropped from the protocol; a lone value is not a request.
        return Some(rpc_error(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "expected a JSON-RPC request object",
        ));
    };
    let id = object.get("id").cloned();
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        // A response to a request this server never sends: nothing to do.
        return id
            .filter(|_| !object.contains_key("result") && !object.contains_key("error"))
            .map(|id| rpc_error(id, JSONRPC_INVALID_REQUEST, "missing method"));
    };
    let id = id.filter(|id| !id.is_null())?;
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|version| MCP_KNOWN_VERSIONS.contains(version))
                .unwrap_or(MCP_PROTOCOL_VERSION);
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "sgian", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Sgian runs coding agents in panes it records. sgian_consult asks an agent from another provider for a read-only second opinion; poll sgian_consult_result for the answer."
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": mcp_tools() })),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_error(id, JSONRPC_INVALID_PARAMS, "missing tool name"));
            };
            let empty = json!({});
            let args = match params.get("arguments") {
                None | Some(Value::Null) => &empty,
                Some(args) if args.is_object() => args,
                Some(_) => {
                    return Some(rpc_error(
                        id,
                        JSONRPC_INVALID_PARAMS,
                        "arguments must be an object",
                    ))
                }
            };
            let (text, is_error) = match mcp_call_tool(backend, name, args, inside_consultation) {
                Ok(value) => (
                    serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
                    false,
                ),
                Err(error) => (error, true),
            };
            rpc_result(
                id,
                json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }),
            )
        }
        _ => rpc_error(id, JSONRPC_METHOD_NOT_FOUND, "method not found"),
    })
}

/// Serve newline-delimited JSON-RPC until the input closes. Standard output
/// carries protocol messages only; anything else goes to standard error.
pub(crate) fn mcp_serve(
    backend: &dyn McpBackend,
    input: impl BufRead,
    mut output: impl Write,
    inside_consultation: bool,
) -> Result<(), String> {
    let mut input = input;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut input)
            .take(MCP_LINE_MAX_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("failed to read stdin: {error}"))?;
        if read == 0 {
            return Ok(());
        }
        let reply = if line.len() > MCP_LINE_MAX_BYTES && !line.ends_with(b"\n") {
            // Drop the rest of an oversized line, then say so once.
            let mut rest = Vec::new();
            loop {
                rest.clear();
                let more = (&mut input)
                    .take(MCP_LINE_MAX_BYTES as u64)
                    .read_until(b'\n', &mut rest)
                    .map_err(|error| format!("failed to read stdin: {error}"))?;
                if more == 0 || rest.ends_with(b"\n") {
                    break;
                }
            }
            Some(rpc_error(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "request too large",
            ))
        } else {
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            mcp_handle_line(backend, text, inside_consultation)
        };
        if let Some(reply) = reply {
            let mut bytes = serde_json::to_vec(&reply)
                .map_err(|error| format!("failed to encode reply: {error}"))?;
            bytes.push(b'\n');
            output
                .write_all(&bytes)
                .and_then(|_| output.flush())
                .map_err(|error| format!("failed to write stdout: {error}"))?;
        }
    }
}

pub(crate) fn control_mcp(
    connect: &dyn Fn() -> Result<DaemonClient, String>,
    existing: &dyn Fn() -> Result<DaemonClient, String>,
    listing: &dyn Fn() -> Result<Value, String>,
) -> Result<(), String> {
    let inside_consultation = std::env::var_os(CONSULT_DEPTH_ENV).is_some();
    let stdin = std::io::stdin();
    mcp_serve(
        &DaemonBackend::new(connect, existing, listing),
        stdin.lock(),
        std::io::stdout().lock(),
        inside_consultation,
    )
}
