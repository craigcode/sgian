use super::*;

// ---------------------------------------------------------------------------
// `sgian serve` (docs/design/served-view.md): host the web client over HTTP
// on a loopback port for a device that reaches this machine through an SSH
// tunnel. The page speaks the same frontend contract as the Tauri host
// (`frontend_command` in, `frontend_event` out); the daemon does the rest.
// ---------------------------------------------------------------------------

/// The built web client, embedded at compile time. Empty when the frontend
/// was not built before the daemon; `serve` reports that instead of a blank
/// page.
static WEB_ASSETS: include_dir::Dir<'_> = include_dir::include_dir!("$CARGO_MANIFEST_DIR/../dist");

pub(crate) const SERVE_DEFAULT_PORT: u16 = 8321;
/// The most `/api/invoke` will read: a frontend call is small (a layout is
/// the largest, a few KiB).
const SERVE_BODY_MAX: usize = 1024 * 1024;
const SERVE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServeOptions {
    pub(crate) workspace: PathBuf,
    pub(crate) port: u16,
    pub(crate) access: ServeAccess,
}

/// The HTTP bridge has its own ceiling even if the desk uses a root token.
/// A new daemon write must be explicitly classified here before serving it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ServeAccess {
    ReadOnly,
    Input,
    Manage,
}

impl ServeAccess {
    pub(crate) fn effective(self, identity: &Value) -> Self {
        if identity["scopes"]
            .as_array()
            .is_some_and(|scopes| scopes.iter().any(|v| v == "write"))
        {
            self
        } else {
            Self::ReadOnly
        }
    }

    pub(crate) fn permits(self, request: &DaemonRequest) -> bool {
        use DaemonRequest::*;
        match request_scope(request) {
            ClientScope::Read => true,
            ClientScope::Admin => false,
            ClientScope::Write => match request {
                SendInputAs { .. }
                | TakeLease { .. }
                | ReleaseLease { .. }
                | SendAgentMessage { .. }
                | AgentApproval { .. }
                | InterruptAgent { .. }
                | RemoveQueuedAgentMessage { .. } => self != Self::ReadOnly,
                CreatePane { .. }
                | CreateAgentPaneWithSpec { .. }
                | ClosePane { .. }
                | RenamePane { .. }
                | RestartPaneTerminal { .. }
                | EnsurePaneTerminal { .. }
                | ResizePaneTerminal { .. }
                | SetActivePane { .. }
                | UpdateWorkspaceLayout { .. }
                | WorktreeCreate { .. }
                | WorktreeRemove { .. }
                | CheckpointCreate { .. }
                | CheckpointRestore { .. }
                | GitCommit { .. }
                | GitPush { .. }
                | PrCreate { .. }
                | PrCheckLog { .. } => self == Self::Manage,
                _ => false,
            },
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Input => "terminal input, agent controls and leases",
            Self::Manage => {
                "input, leases, pane management and repository writes including push and removal"
            }
        }
    }
}

pub(crate) fn parse_serve_args(
    workspace: PathBuf,
    args: &[String],
) -> Result<ServeOptions, String> {
    let mut options = ServeOptions {
        workspace,
        port: SERVE_DEFAULT_PORT,
        access: ServeAccess::ReadOnly,
    };
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--port" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--port requires a number".to_string())?;
                options.port = value
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port '{value}'"))?;
                index += 1;
            }
            "--allow-write" | "--allow-management" => {
                if options.access != ServeAccess::ReadOnly {
                    return Err("choose either --allow-write or --allow-management".to_string());
                }
                options.access = if args[index] == "--allow-write" {
                    ServeAccess::Input
                } else {
                    ServeAccess::Manage
                };
            }
            other => return Err(format!("unexpected argument for serve: {other}")),
        }
        index += 1;
    }
    Ok(options)
}

/// Commands a read-only view answers locally with success instead of
/// forwarding: they shape the desk's workspace (spawn a shell, resize the
/// shared PTY, move the active pane, rewrite the layout) and a viewer must
/// neither do that nor see a refusal for it in every pane on boot.
pub(crate) fn is_view_local_write(command: &str) -> bool {
    matches!(
        command,
        "ensure_pane_terminal"
            | "resize_pane_terminal"
            | "set_active_pane"
            | "update_workspace_layout"
    )
}

/// What a frontend `invoke` turns into. The names and camelCase argument
/// keys are the Tauri command contract (`generate_handler!` in lib.rs and
/// `ui/src/app-controller.js`), so the served page needs no changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FrontendCall {
    Request(DaemonRequest),
    /// `client_holder`: answered locally.
    Holder,
    /// `ui_smoke_enabled`: always false when served.
    SmokeDisabled,
    /// `list_saved_machines`: empty list when served over HTTP so host SSH
    /// machine topology is never exposed to served viewers.
    SavedMachinesEmpty,
    /// Desktop-only commands (`install_update`, `complete_ui_smoke`, workspace switching).
    Unsupported(&'static str),
}

pub(crate) fn frontend_command(
    command: &str,
    args: &Value,
    holder: &str,
) -> Result<FrontendCall, String> {
    fn text(args: &Value, key: &str) -> Result<String, String> {
        args[key]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("{key} must be a string"))
    }
    fn opt_text(args: &Value, key: &str) -> Option<String> {
        args[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
    let agent_lease = || -> Result<AgentLease, String> {
        let generation = match &args["generation"] {
            Value::Null => None,
            value => Some(
                value
                    .as_u64()
                    .ok_or("generation must be an unsigned integer")?,
            ),
        };
        Ok(AgentLease {
            holder: Some(holder.to_owned()),
            generation,
        })
    };
    /// The working tree a review command acts on: a pane's, or a managed
    /// worktree of the workspace's repository by name. `repo` is refused
    /// rather than passed on: `git_diff` is a read, so a read-only view could
    /// otherwise name any repository on the desk machine.
    fn git_target(args: &Value) -> Result<GitTarget, String> {
        if !args["repo"].is_null() {
            return Err("repo is not available from a served view".to_string());
        }
        Ok(GitTarget {
            pane_id: opt_text(args, "paneId"),
            worktree: opt_text(args, "worktree"),
            repo: None,
        })
    }
    let request = match command {
        "bootstrap_workspace" => DaemonRequest::BootstrapWorkspace,
        "agent_history" => DaemonRequest::AgentHistory {
            pane_id: text(args, "paneId")?,
            before_seq: match &args["beforeSeq"] {
                Value::Null => None,
                seq => Some(seq.as_u64().ok_or("expected an unsigned history cursor")?),
            },
        },
        "create_pane" => DaemonRequest::CreatePane {
            cwd: opt_text(args, "cwd"),
            title: opt_text(args, "title"),
            profile: opt_text(args, "profile"),
        },
        "close_pane" => DaemonRequest::ClosePane {
            pane_id: text(args, "paneId")?,
        },
        "rename_pane" => DaemonRequest::RenamePane {
            pane_id: text(args, "paneId")?,
            title: text(args, "title")?,
        },
        "ensure_pane_terminal" => DaemonRequest::EnsurePaneTerminal {
            pane_id: text(args, "paneId")?,
        },
        "restart_pane_terminal" => DaemonRequest::RestartPaneTerminal {
            pane_id: text(args, "paneId")?,
        },
        "write_to_pane" => DaemonRequest::SendInputAs {
            pane_id: text(args, "paneId")?,
            input: text(args, "data")?,
            holder: holder.to_string(),
            generation: None,
        },
        "resize_pane_terminal" => DaemonRequest::ResizePaneTerminal {
            pane_id: text(args, "paneId")?,
            cols: args["cols"]
                .as_u64()
                .unwrap_or(80)
                .clamp(1, u16::MAX as u64) as u16,
            rows: args["rows"]
                .as_u64()
                .unwrap_or(24)
                .clamp(1, u16::MAX as u64) as u16,
        },
        "set_active_pane" => DaemonRequest::SetActivePane {
            pane_id: text(args, "paneId")?,
        },
        "update_workspace_layout" => DaemonRequest::UpdateWorkspaceLayout {
            layout: args["layout"].clone(),
        },
        "get_config" => DaemonRequest::GetConfig,
        "write_config" => DaemonRequest::WriteConfig {
            config: args["config"].clone(),
        },
        "create_agent_pane" => DaemonRequest::CreateAgentPaneWithSpec {
            cwd: opt_text(args, "cwd"),
            title: opt_text(args, "title"),
            backend: args["backend"]
                .as_str()
                .map(|value| serde_json::from_value(Value::String(value.to_string())))
                .transpose()
                .map_err(|_| "backend must be claude, droid, codex, or gemini".to_string())?,
            model: opt_text(args, "model"),
        },
        "send_agent_message" => DaemonRequest::SendAgentMessage {
            lease: agent_lease()?,
            pane_id: text(args, "paneId")?,
            text: text(args, "text")?,
            message_id: opt_text(args, "messageId"),
        },
        "agent_approval" => DaemonRequest::AgentApproval {
            lease: agent_lease()?,
            pane_id: text(args, "paneId")?,
            request_id: text(args, "requestId")?,
            allow: args["allow"].as_bool().unwrap_or(false),
            message: opt_text(args, "message"),
        },
        "interrupt_agent" => DaemonRequest::InterruptAgent {
            lease: agent_lease()?,
            pane_id: text(args, "paneId")?,
        },
        "remove_queued_agent_message" => DaemonRequest::RemoveQueuedAgentMessage {
            lease: agent_lease()?,
            pane_id: text(args, "paneId")?,
            id: text(args, "id")?,
        },
        "take_lease" => DaemonRequest::TakeLease {
            pane_id: text(args, "paneId")?,
            holder: holder.to_string(),
            force: args["force"].as_bool().unwrap_or(false),
            why: opt_text(args, "why"),
        },
        "release_lease" => DaemonRequest::ReleaseLease {
            pane_id: text(args, "paneId")?,
            holder: holder.to_string(),
            note: text(args, "note")?,
            generation: None,
        },
        "lease_status" => DaemonRequest::LeaseStatus {
            pane_id: text(args, "paneId")?,
        },
        "project_notes" => DaemonRequest::ProjectNotes {
            name: text(args, "name")?,
        },
        "worktree_list" => DaemonRequest::WorktreeList { repo: None },
        "worktree_create" => DaemonRequest::WorktreeCreate {
            repo: None,
            name: text(args, "name")?,
            branch: opt_text(args, "branch"),
            base: opt_text(args, "base"),
            skip_setup: args["skipSetup"].as_bool().unwrap_or(false),
        },
        "worktree_remove" => DaemonRequest::WorktreeRemove {
            repo: None,
            name: text(args, "name")?,
            force: args["force"].as_bool().unwrap_or(false),
            delete_branch: args["deleteBranch"].as_bool().unwrap_or(false),
        },
        "git_diff" => DaemonRequest::GitDiff {
            target: git_target(args)?,
            scope: match opt_text(args, "scope") {
                Some(scope) => serde_json::from_value(Value::String(scope)).map_err(|_| {
                    "scope must be uncommitted, staged, unstaged, or branch".to_string()
                })?,
                None => Default::default(),
            },
            base: opt_text(args, "base"),
            path: opt_text(args, "path"),
            stat_only: args["statOnly"].as_bool().unwrap_or(false),
            from_checkpoint: opt_text(args, "fromCheckpoint"),
            to_checkpoint: opt_text(args, "toCheckpoint"),
        },
        "checkpoint_list" => DaemonRequest::CheckpointList {
            target: git_target(args)?,
        },
        "checkpoint_create" => DaemonRequest::CheckpointCreate {
            target: git_target(args)?,
            label: opt_text(args, "label"),
        },
        "checkpoint_restore" => DaemonRequest::CheckpointRestore {
            target: git_target(args)?,
            id: text(args, "id")?,
        },
        "git_branch_status" => DaemonRequest::GitBranchStatus {
            target: git_target(args)?,
        },
        "git_commit" => DaemonRequest::GitCommit {
            target: git_target(args)?,
            message: text(args, "message")?,
            staged_only: args["stagedOnly"].as_bool().unwrap_or(false),
        },
        "git_push" => DaemonRequest::GitPush {
            target: git_target(args)?,
        },
        "pr_status" => DaemonRequest::PrStatus {
            target: git_target(args)?,
        },
        "pr_create" => DaemonRequest::PrCreate {
            target: git_target(args)?,
            title: text(args, "title")?,
            body: opt_text(args, "body").unwrap_or_default(),
            base: opt_text(args, "base"),
            draft: args["draft"].as_bool().unwrap_or(false),
        },
        "pr_check_log" => DaemonRequest::PrCheckLog {
            target: git_target(args)?,
            job_id: args["jobId"]
                .as_u64()
                .ok_or_else(|| "jobId must be a job number".to_string())?,
        },
        "client_holder" => return Ok(FrontendCall::Holder),
        "ui_smoke_enabled" => return Ok(FrontendCall::SmokeDisabled),
        "list_saved_machines" => return Ok(FrontendCall::SavedMachinesEmpty),
        "connect_machine" | "connect_local_workspace" | "set_machine_client_token" => {
            return Ok(FrontendCall::Unsupported(
                "workspace switching is only available in the desktop app",
            ))
        }
        "install_update" => {
            return Ok(FrontendCall::Unsupported(
                "updates are installed on the desk machine",
            ))
        }
        "complete_ui_smoke" => return Ok(FrontendCall::Unsupported("not a packaged UI")),
        other => return Err(format!("unknown frontend command: {other}")),
    };
    Ok(FrontendCall::Request(request))
}

/// One server-sent event: `event: <name>` + one `data:` line.
pub(crate) fn sse_frame(name: &str, payload: &Value) -> String {
    format!("event: {name}\ndata: {payload}\n\n")
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Resolve a request path to an embedded asset. `/` is `index.html`;
/// anything with `..` or a leading absolute component is refused.
pub(crate) fn embedded_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    let trimmed = path.split('?').next().unwrap_or("").trim_start_matches('/');
    let name = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };
    if name.split('/').any(|part| part == ".." || part.is_empty()) {
        return None;
    }
    let file = WEB_ASSETS.get_file(name)?;
    Some((content_type(name), file.contents()))
}

pub(crate) fn assets_present() -> bool {
    WEB_ASSETS.get_file("index.html").is_some()
}

/// The fragment in the printed URL never reaches HTTP. Only an explicit
/// request header authenticates an API call, including the event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HttpRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) host: Option<String>,
    pub(crate) content_length: usize,
    pub(crate) presented_key: Option<String>,
}

const HEAD_MAX: usize = 64 * 1024;

/// Parse a request head (everything before the blank line). Returns `None`
/// for anything that is not a plausible HTTP/1.x request line.
pub(crate) fn parse_request_head(head: &str) -> Option<HttpRequest> {
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") || parts.next().is_some() || method.is_empty() {
        return None;
    }
    let mut host = None;
    let mut content_length = 0;
    let mut presented_key = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            host = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse().ok()?;
        } else if name.eq_ignore_ascii_case("x-sgian-key") {
            presented_key = Some(value.to_string());
        }
    }
    let path = target.split('?').next()?;
    Some(HttpRequest {
        method,
        path: path.to_string(),
        host,
        content_length,
        presented_key,
    })
}

/// Only loopback hosts: a page on another origin (DNS rebinding) must not
/// be able to reach the API through the tunnel's local port.
pub(crate) fn host_is_loopback(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    let bare = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => name,
        _ => host,
    };
    matches!(bare, "localhost" | "127.0.0.1" | "[::1]")
}

/// In addition to the key, require exact browser origins including host and
/// port. Non-browser clients can omit the browser metadata.
pub(crate) fn origin_and_fetch_site_allowed(head: &str, host: Option<&str>) -> bool {
    let is_post_invoke =
        head.starts_with("POST /api/invoke ") || head.starts_with("POST /api/invoke?");
    let mut has_custom_header = false;
    let mut has_simple_content_type = false;
    for line in head.split("\r\n").skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("x-sgian-invoke") || name.eq_ignore_ascii_case("x-sgian-key") {
            has_custom_header = true;
        }
        if name.eq_ignore_ascii_case("content-type") {
            let media = value.split(';').next().unwrap_or(value).trim();
            if media.eq_ignore_ascii_case("text/plain")
                || media.eq_ignore_ascii_case("application/x-www-form-urlencoded")
                || media.eq_ignore_ascii_case("multipart/form-data")
            {
                has_simple_content_type = true;
            }
        }
        if name.eq_ignore_ascii_case("sec-fetch-site")
            && !value.eq_ignore_ascii_case("same-origin")
            && !value.eq_ignore_ascii_case("none")
        {
            return false;
        }
        if name.eq_ignore_ascii_case("origin")
            && (host.is_none() || value.strip_prefix("http://") != host)
        {
            return false;
        }
    }
    !(is_post_invoke && has_simple_content_type && !has_custom_header)
}

/// Redact secret `env` values from `get_config` before returning over HTTP so
/// a served browser view never receives plaintext environment secrets (H-01).
fn redact_served_config(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        if obj.contains_key("env") {
            obj.insert("env".to_string(), json!({}));
        }
        if let Some(profiles) = obj.get_mut("profiles").and_then(Value::as_array_mut) {
            for profile in profiles {
                if let Some(p_obj) = profile.as_object_mut() {
                    if p_obj.contains_key("env") {
                        p_obj.insert("env".to_string(), json!({}));
                    }
                }
            }
        }
    }
}

fn check_served_agent_lease(
    client: &DaemonClient,
    lease: &mut AgentLease,
    pane_id: &str,
    holder: &str,
) -> Result<(), String> {
    let info: LeaseInfo = client.request(DaemonRequest::LeaseStatus {
        pane_id: pane_id.to_string(),
    })?;
    if let Some(current_holder) = info.holder.as_deref() {
        if current_holder != holder {
            return Err(format!(
                "pane keyboard is leased by {current_holder} ({pane_id})"
            ));
        }
    } else if info.policy == LeasePolicy::Required.as_str() {
        return Err(format!(
            "lease policy is 'required': take a lease before writing ({pane_id})"
        ));
    }
    // Keep a caller's stale generation intact. When absent, pin the
    // preflight result so a release before dispatch also fails closed.
    lease.generation = lease.generation.or(info.generation);
    Ok(())
}

fn write_response(
    stream: &mut std::net::TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut out = format!("HTTP/1.1 {status} {reason}\r\n");
    for (name, value) in headers {
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    stream.write_all(out.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_json(stream: &mut std::net::TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    write_response(
        stream,
        status,
        reason,
        &[
            ("Content-Type", "application/json"),
            ("Cache-Control", "no-store"),
        ],
        body.to_string().as_bytes(),
    )
}

/// A running server: the bound address, the per-run session key and the
/// accept thread. `ctl serve` runs until its process ends; `stop` exists for
/// embedders and tests.
pub(crate) struct ServeHandle {
    pub(crate) addr: std::net::SocketAddr,
    pub(crate) access: ServeAccess,
    /// The key is held in the page's memory, never a host-wide cookie.
    pub(crate) key: String,
    #[allow(dead_code)]
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ServeHandle {
    /// The page removes the fragment from its history before bootstrapping.
    pub(crate) fn url(&self) -> String {
        format!("http://127.0.0.1:{}/#key={}", self.addr.port(), self.key)
    }
}

/// What every connection thread shares.
struct ServeSession {
    client: DaemonClient,
    holder: String,
    access: ServeAccess,
    key: String,
}

/// One viewer needs a handful; a tunnel from a phone will not open sixty.
const SERVE_MAX_CONNECTIONS: usize = 64;

const SERVE_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Owned by the pending closure, then by its worker. A failed spawn drops
/// the closure and returns its slot without needing a second error path.
struct ConnectionSlot(Arc<AtomicUsize>);

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn admit_connection(
    stream: &mut std::net::TcpStream,
    active: &Arc<AtomicUsize>,
) -> Option<ConnectionSlot> {
    let prior = active.fetch_add(1, Ordering::AcqRel);
    let slot = ConnectionSlot(Arc::clone(active));
    if prior >= SERVE_MAX_CONNECTIONS {
        // The accept loop must never block behind a rejected client.
        if stream.set_nonblocking(true).is_ok() {
            let _ = write_response(
                stream,
                503,
                "Service Unavailable",
                &[("Content-Type", "text/plain; charset=utf-8")],
                b"too many connections",
            );
        }
        return None;
    }
    // Applies to every response including SSE headers and event writes.
    stream.set_write_timeout(Some(SERVE_WRITE_TIMEOUT)).ok()?;
    Some(slot)
}

impl ServeHandle {
    #[allow(dead_code)]
    pub(crate) fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it notices the flag.
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Bind and start serving on a background thread. `port` 0 picks a free one.
pub(crate) fn start_serve(options: ServeOptions) -> Result<ServeHandle, String> {
    let client = DaemonClient::connect_existing(options.workspace.clone())?;
    start_serve_with(client, options.port, options.access)
}

/// `start_serve` over an already-connected client (tests use a daemon whose
/// data dir is not where the workspace lookup expects it).
pub(crate) fn start_serve_with(
    client: DaemonClient,
    port: u16,
    access: ServeAccess,
) -> Result<ServeHandle, String> {
    let identity: Value = client.request(DaemonRequest::Whoami)?;
    let access = access.effective(&identity);
    let holder = identity["holder"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(default_holder);
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))
        .map_err(|error| format!("cannot listen on 127.0.0.1:{port}: {error}"))?;
    let addr = listener
        .local_addr()
        .map_err(|error| format!("cannot read the listen address: {error}"))?;
    let mut raw_key = [0u8; 24];
    fill_secure_random(&mut raw_key)?;
    let key = hex_encode(&raw_key);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let session = Arc::new(ServeSession {
        client,
        holder,
        access,
        key: key.clone(),
    });
    let active = Arc::new(AtomicUsize::new(0));
    let thread = thread::Builder::new()
        .name("serve-accept".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = incoming else {
                    continue;
                };
                let Some(slot) = admit_connection(&mut stream, &active) else {
                    continue;
                };
                let session = Arc::clone(&session);
                if thread::Builder::new()
                    .name("serve-client".into())
                    .spawn(move || {
                        let _slot = slot;
                        handle_connection(stream, &session);
                    })
                    .is_err()
                {
                    tracing::warn!(
                        event = "serve_worker_unavailable",
                        "HTTP worker unavailable"
                    );
                }
            }
        })
        .map_err(|e| format!("cannot start HTTP listener: {e}"))?;
    Ok(ServeHandle {
        access,
        addr,
        key,
        stop,
        thread: Some(thread),
    })
}

fn read_with_deadline(
    stream: &mut std::net::TcpStream,
    buf: &mut [u8],
    deadline: std::time::Instant,
) -> std::io::Result<usize> {
    let remaining = deadline
        .checked_duration_since(std::time::Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "request read deadline exceeded",
            )
        })?;
    stream.set_read_timeout(Some(remaining))?;
    stream.read(buf)
}

fn handle_connection(mut stream: std::net::TcpStream, session: &ServeSession) {
    let client = &session.client;
    let holder = session.holder.as_str();
    let access = session.access;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    // Read the head, then exactly Content-Length bytes of body within a fixed
    // overall deadline so trickle writes cannot reset the socket timeout.
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if raw.len() > HEAD_MAX {
            let _ = write_json(
                &mut stream,
                400,
                &json!({ "ok": false, "error": "request head too large" }),
            );
            return;
        }
        match read_with_deadline(&mut stream, &mut buf, deadline) {
            Ok(0) => return,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => return,
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
    let Some(request) = parse_request_head(&head) else {
        let _ = write_json(
            &mut stream,
            400,
            &json!({ "ok": false, "error": "malformed request" }),
        );
        return;
    };
    if !host_is_loopback(request.host.as_deref()) {
        let _ = write_json(
            &mut stream,
            403,
            &json!({ "ok": false, "error": "loopback hosts only" }),
        );
        return;
    }
    if !origin_and_fetch_site_allowed(&head, request.host.as_deref()) {
        let _ = write_json(
            &mut stream,
            403,
            &json!({ "ok": false, "error": "cross-origin requests are not allowed" }),
        );
        return;
    }
    if request.content_length > SERVE_BODY_MAX {
        let _ = write_json(
            &mut stream,
            400,
            &json!({ "ok": false, "error": "body too large" }),
        );
        return;
    }
    // Only the static app shell is public. Never serve a private response
    // on a route that can be fetched without the session header.
    let asset = matches!(request.method.as_str(), "GET" | "HEAD")
        && (matches!(
            request.path.as_str(),
            "/" | "/index.html" | "/licenses/xterm.txt"
        ) || request.path.starts_with("/assets/"));
    if !asset
        && !request
            .presented_key
            .as_deref()
            .is_some_and(|key| constant_time_eq(key, &session.key))
    {
        let _ = write_json(
            &mut stream,
            401,
            &json!({ "ok": false, "error": "missing or wrong session key" }),
        );
        return;
    }
    let mut body = raw[head_end + 4..].to_vec();
    while body.len() < request.content_length {
        match read_with_deadline(&mut stream, &mut buf, deadline) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&buf[..n]),
            Err(_) => return,
        }
    }
    body.truncate(request.content_length);

    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/api/invoke") => {
            let call: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let command = call["command"].as_str().unwrap_or("");
            let args = call.get("args").cloned().unwrap_or(Value::Null);
            let outcome = match frontend_command(command, &args, holder) {
                Err(error) => Err(error),
                Ok(FrontendCall::Holder) => Ok(json!(holder)),
                Ok(FrontendCall::SmokeDisabled) => Ok(json!(false)),
                Ok(FrontendCall::SavedMachinesEmpty) => Ok(json!({
                    "local_workspace": client.cwd.display().to_string(),
                    "active_machine": null,
                    "credential_from_env": false,
                    "machines": [],
                })),
                Ok(FrontendCall::Unsupported(why)) => Err(format!(
                    "{command} is not available in a served view: {why}"
                )),
                Ok(FrontendCall::Request(mut daemon_request)) => {
                    if access != ServeAccess::Manage && is_view_local_write(command) {
                        Ok(json!({ "ok": true }))
                    } else if !access.permits(&daemon_request) {
                        if access == ServeAccess::ReadOnly {
                            Err(format!("read-only view: {command} is unavailable"))
                        } else {
                            Err(format!(
                                "{command} is not available from a served view with this access"
                            ))
                        }
                    } else {
                        if let Some((pane_id, lease)) = daemon_request.agent_control() {
                            if let Err(err) =
                                check_served_agent_lease(client, lease, pane_id, holder)
                            {
                                let _ = write_json(
                                    &mut stream,
                                    200,
                                    &json!({ "ok": false, "error": err }),
                                );
                                return;
                            }
                        }
                        let timeout = crate::client_timeout(&daemon_request);
                        client
                            .request_with_timeout::<Value>(daemon_request, Some(timeout))
                            .map(|mut value| {
                                if command == "get_config" {
                                    redact_served_config(&mut value);
                                } else if command == "bootstrap_workspace" {
                                    // A live policy reload can reduce workspace-token authority.
                                    let current = if access == ServeAccess::ReadOnly {
                                        access
                                    } else {
                                        client
                                            .request::<Value>(DaemonRequest::Whoami)
                                            .map(|identity| access.effective(&identity))
                                            .unwrap_or(ServeAccess::ReadOnly)
                                    };
                                    value["served_access"] = json!(current);
                                }
                                value
                            })
                    }
                }
            };
            let answer = match outcome {
                Ok(result) => json!({ "ok": true, "result": result }),
                Err(error) => json!({ "ok": false, "error": error }),
            };
            let _ = write_json(&mut stream, 200, &answer);
        }
        ("GET", "/api/events") => stream_events(stream, client),
        ("GET", path) | ("HEAD", path) => match embedded_asset(path) {
            Some((kind, bytes)) => {
                let cache = if path == "/" || path.ends_with(".html") {
                    "no-store"
                } else {
                    "public, max-age=3600"
                };
                let headers = [
                    ("Content-Type", kind),
                    ("Cache-Control", cache),
                    ("Content-Security-Policy", SERVE_CSP),
                    ("X-Content-Type-Options", "nosniff"),
                    ("Referrer-Policy", "no-referrer"),
                ];
                let _ = write_response(
                    &mut stream,
                    200,
                    "OK",
                    &headers,
                    if request.method == "HEAD" { b"" } else { bytes },
                );
            }
            None => {
                let message = if assets_present() {
                    "not found"
                } else {
                    "the web client was not built into this binary (run `npm run frontend:build` before `cargo build`)"
                };
                let _ = write_response(
                    &mut stream,
                    404,
                    "Not Found",
                    &[("Content-Type", "text/plain; charset=utf-8")],
                    message.as_bytes(),
                );
            }
        },
        _ => {
            let _ = write_json(
                &mut stream,
                405,
                &json!({ "ok": false, "error": "method not allowed" }),
            );
        }
    }
}

/// Subscribe to the daemon and forward every frontend event as SSE, one
/// flush per event, until the page goes away (a write fails).
fn stream_events(mut stream: std::net::TcpStream, client: &DaemonClient) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n";
    if stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.flush())
        .is_err()
    {
        return;
    }
    let _ = stream.set_read_timeout(None);
    let mut conn = match client.connect() {
        Ok(conn) => conn,
        Err(error) => {
            let _ =
                stream.write_all(sse_frame("serve-error", &json!({ "error": error })).as_bytes());
            return;
        }
    };
    if conn.write_request(&DaemonRequest::Subscribe).is_err() || conn.await_subscribe_ack().is_err()
    {
        let _ = stream.write_all(
            sse_frame("serve-error", &json!({ "error": "subscribe failed" })).as_bytes(),
        );
        return;
    }
    if stream
        .write_all(b": connected\n\n")
        .and_then(|_| stream.flush())
        .is_err()
    {
        return;
    }
    conn.set_read_timeout(None);
    while let Ok(Some(event)) = conn.read_event() {
        if let Some((name, payload)) = frontend_event(event) {
            if stream
                .write_all(sse_frame(name, &payload).as_bytes())
                .and_then(|_| stream.flush())
                .is_err()
            {
                return;
            }
        }
    }
}

/// `sgian ctl serve`: serve in the foreground until interrupted.
pub(crate) fn control_serve(options: ServeOptions) -> Result<(), String> {
    if !assets_present() {
        return Err(
            "the web client was not built into this binary: run `npm run frontend:build`, then rebuild"
                .to_string(),
        );
    }
    let mut handle = start_serve(options)?;
    let port = handle.addr.port();
    let mut stdout = std::io::stdout();
    let _ = writeln!(
        stdout,
        "Serving Sgian ({}). Open this private link again after refreshing.\n  {}\nOn another machine, forward the port with ssh -N -L {port}:127.0.0.1:{port} <this-host> and open the same link.",
        handle.access.label(),
        handle.url()
    );
    let _ = stdout.flush();
    if let Some(thread) = handle.thread.take() {
        let _ = thread.join();
    }
    Ok(())
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn served_view_bounds_workers_before_spawn_and_sets_the_write_timeout() {
        use std::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (mut stream, _) = listener.accept().unwrap();

        let active = Arc::new(AtomicUsize::new(SERVE_MAX_CONNECTIONS - 1));
        let slot = admit_connection(&mut stream, &active).unwrap();
        assert_eq!(active.load(Ordering::Acquire), SERVE_MAX_CONNECTIONS);
        assert_eq!(stream.write_timeout().unwrap(), Some(SERVE_WRITE_TIMEOUT));

        // Dropping a worker before it starts (e.g. a spawn error) frees capacity.
        let unstarted = move || drop(slot);
        assert!(admit_connection(&mut stream, &active).is_none());
        assert_eq!(active.load(Ordering::Acquire), SERVE_MAX_CONNECTIONS);
        let mut status = [0; 12];
        peer.read_exact(&mut status).unwrap();
        assert_eq!(&status, b"HTTP/1.1 503");
        drop(unstarted);
        assert_eq!(active.load(Ordering::Acquire), SERVE_MAX_CONNECTIONS - 1);
        assert!(admit_connection(&mut stream, &active).is_some());
    }
}
