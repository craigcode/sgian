use super::*;

pub(crate) const MACHINES_DIR: &str = "machines";
pub(crate) const TUNNEL_PID_FILE: &str = "tunnel.pid";
pub(crate) const TUNNEL_LOG_FILE: &str = "tunnel.log";
#[cfg(windows)]
pub(crate) mod windows_tunnel;
pub(crate) const GLOBAL_CONFIG_LOCK_FILE: &str = "config.lock";
pub(crate) const MAX_MACHINES: usize = 64;
const TUNNEL_LOCK_WAIT: Duration = Duration::from_secs(15);
// A stop can arrive inside an AWS start/resume call. Let the helper collect
// the returned session ID and finish its bounded cleanup before forcing exit.
const SSM_STOP_GRACE_MS: u32 =
    (SSM_SESSION_TIMEOUT.as_millis() + SSM_TERMINATE_TIMEOUT.as_millis() + 1500) as u32;
const TUNNEL_READY_TIMEOUT: Duration = Duration::from_secs(5);
const TUNNEL_READY_POLL: Duration = Duration::from_millis(50);

fn default_machine_transport() -> String {
    "ssh".to_string()
}

/// A saved remote workspace target stored in the user's global `config.json`
/// (`docs/design/agent-steering-and-machines.md` §3).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MachineEntry {
    pub(crate) name: String,
    #[serde(default = "default_machine_transport")]
    pub(crate) transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) port: Option<u16>,
    pub(crate) workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) token_file: Option<String>,
}

pub(crate) fn validate_machine_name(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("machine name must be non-empty".to_string());
    }
    if raw != raw.trim() {
        return Err(format!(
            "machine name '{raw}' must not have leading or trailing whitespace"
        ));
    }
    if raw.len() > 64 {
        return Err("machine name exceeds maximum length (64 characters)".to_string());
    }
    if raw.starts_with('-') || raw.starts_with('.') {
        return Err(format!(
            "machine name '{raw}' must not start with '-' or '.'"
        ));
    }
    if raw.eq_ignore_ascii_case("local") {
        return Err("machine name 'local' is reserved for the local workspace".to_string());
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "invalid machine name '{raw}': use only ASCII letters, digits, '.', '_', or '-'"
        ));
    }
    Ok(raw.to_string())
}

/// Escape and format the remote `ipc-endpoint` discovery command for a POSIX
/// double-quoted shell command line (`ssh` / SSM interactive shell). Escaping
/// `\` before `"` / `$` / `` ` `` ensures a trailing `\` or `\"` cannot escape
/// the closing quote (`foo\"` -> `"foo\\\""` rather than `"foo\\"` + `"`).
pub(crate) fn remote_discovery_command(workspace: &str) -> String {
    let mut escaped = String::with_capacity(workspace.len());
    for ch in workspace.chars() {
        match ch {
            '\\' | '"' | '$' | '`' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            c if c.is_control() => {}
            c => escaped.push(c),
        }
    }
    format!("sgian ctl --workspace \"{escaped}\" --json ipc-endpoint")
}

/// True when `value` contains characters that can alter command/argument
/// boundaries inside POSIX double quotes or control-character sequences.
/// Mid-path backslashes remain allowed so Windows remote workspace paths
/// (`C:\Users\dev\repo`) validate cleanly, and `remote_discovery_command`
/// escapes them before transmission.
fn has_shell_metachar(value: &str) -> bool {
    value.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '$' | '`' | '"' | '\'' | ';' | '&' | '|' | '<' | '>' | '(' | ')'
            )
    })
}

impl MachineEntry {
    /// Shared with the two native clients. Names are mutable aliases, so a
    /// credential, socket or port file must never be looked up by name alone.
    pub(crate) fn destination_id(&self) -> String {
        let port = self.port.map(|p| p.to_string()).unwrap_or_default();
        let fields = [
            self.name.as_str(),
            &self.transport,
            self.host.as_deref().unwrap_or_default(),
            &port,
            &self.workspace,
            self.target.as_deref().unwrap_or_default(),
        ];
        git::sha256_hex(fields.join("\0").as_bytes())
    }

    fn check_destination(&self, expected: &str) -> Result<(), String> {
        if expected != self.destination_id() {
            return Err(format!(
                "machine '{}' changed destination; select it again",
                self.name
            ));
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        let name = validate_machine_name(&self.name)?;
        match self.transport.as_str() {
            "ssh" => {
                let host = self.host.as_deref().ok_or_else(|| {
                    format!("machine '{name}' with transport 'ssh' requires host")
                })?;
                if host.is_empty() || host != host.trim() {
                    return Err(format!(
                        "machine '{name}' host must be non-empty without surrounding whitespace"
                    ));
                }
                if host.len() > 512 {
                    return Err(format!("machine '{name}' host exceeds maximum length"));
                }
                if host.starts_with('-') {
                    return Err(format!("machine '{name}' host must not start with '-'"));
                }
                if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(format!(
                        "machine '{name}' host must not contain whitespace or control characters"
                    ));
                }
                if self.port == Some(0) {
                    return Err(format!("machine '{name}' port must be between 1 and 65535"));
                }
                if self.target.is_some() {
                    return Err(format!(
                        "machine '{name}' sets 'target', which applies only to transport 'ssm'"
                    ));
                }
            }
            "ssm" => {
                let target = self.target.as_deref().ok_or_else(|| {
                    format!("machine '{name}' with transport 'ssm' requires target")
                })?;
                if target.is_empty() || target != target.trim() {
                    return Err(format!(
                        "machine '{name}' target must be non-empty without surrounding whitespace"
                    ));
                }
                if target.len() > 512 {
                    return Err(format!("machine '{name}' target exceeds maximum length"));
                }
                if target.starts_with('-') {
                    return Err(format!("machine '{name}' target must not start with '-'"));
                }
                if target.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(format!(
                        "machine '{name}' target must not contain whitespace or control characters"
                    ));
                }
                if self.port.is_some() {
                    return Err(format!(
                        "machine '{name}' sets 'port', which applies only to transport 'ssh'"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "invalid machine transport '{other}' for '{name}': must be 'ssh' or 'ssm'"
                ));
            }
        }

        let workspace = self.workspace.as_str();
        if workspace.is_empty() || workspace != workspace.trim() {
            return Err(format!(
                "machine '{name}' workspace must be non-empty without surrounding whitespace"
            ));
        }
        if workspace.len() > 4096 {
            return Err(format!(
                "machine '{name}' workspace exceeds maximum length (4096 bytes)"
            ));
        }
        if workspace.starts_with('-') {
            return Err(format!(
                "machine '{name}' workspace must not start with '-'"
            ));
        }
        if has_shell_metachar(workspace) {
            return Err(format!(
                "machine '{name}' workspace contains unsupported control or shell metacharacters"
            ));
        }

        if let Some(ref tf) = self.token_file {
            if tf.is_empty()
                || tf != tf.trim()
                || tf.len() > 4096
                || tf.chars().any(char::is_control)
            {
                return Err(format!("machine '{name}' has an invalid token_file path"));
            }
        }
        Ok(())
    }
}

pub(crate) fn validate_machines(entries: &[MachineEntry]) -> Result<(), String> {
    if entries.len() > MAX_MACHINES {
        return Err(format!(
            "machines list exceeds maximum of {MAX_MACHINES} entries"
        ));
    }
    let mut seen = HashSet::with_capacity(entries.len());
    for entry in entries {
        entry.validate()?;
        if !seen.insert(entry.name.as_str()) {
            return Err(format!("duplicate machine name '{}'", entry.name));
        }
    }
    Ok(())
}

/// Root directory holding the user's global `config.json`, `machines/` token
/// files, and per-destination `runtime/m-*/` tunnel state. Honors
/// `SGIAN_MACHINES_HOME` so CLI and GUI integration tests remain hermetic and
/// never touch the developer's real `~/Library/Application Support/Sgian`.
pub(crate) fn machines_support_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("SGIAN_MACHINES_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        return override_dir;
    }
    app_support_dir()
}

pub(crate) fn machine_default_token_path_in(app_dir: &Path, entry: &MachineEntry) -> PathBuf {
    app_dir
        .join(MACHINES_DIR)
        .join(format!("{}.token", entry.destination_id()))
}

pub(crate) fn machine_runtime_dir_in(app_dir: &Path, entry: &MachineEntry) -> PathBuf {
    let id = entry.destination_id();
    let dir = app_dir.join(RUNTIME_DIR).join(format!("m-{}", &id[..24]));
    // UnixSocket.swift includes the terminator in Darwin's 104-byte sun_path.
    // Use the OS-owned per-user temp base only when the regular path won't fit.
    #[cfg(target_os = "macos")]
    if dir.join(SOCKET_FILE).as_os_str().len() >= 104 {
        use std::os::unix::ffi::OsStrExt;
        let mut buf = [0u8; 1024];
        // SAFETY: confstr writes at most the supplied byte count, including NUL.
        let n = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n > 1 && n <= buf.len() {
            let base = Path::new(std::ffi::OsStr::from_bytes(&buf[..n - 1]));
            let scope = format!(
                "{}\0{id}",
                app_dir.display().to_string().trim_end_matches('/')
            );
            return base.join(format!(
                "sgian-{}",
                &git::sha256_hex(scope.as_bytes())[..24]
            ));
        }
        // Fail with a path length error rather than trust a shared temp root.
    }
    dir
}

// The lock is stable across destination changes, outside the directory
// removed on retirement. Take it before loading any saved credential.
fn lock_machine(app_dir: &Path, name: &str) -> Result<File, String> {
    let name = validate_machine_name(name)?;
    acquire_advisory_lock_bounded(
        &app_dir.join(MACHINES_DIR).join(format!("{name}.lock")),
        TUNNEL_LOCK_WAIT,
    )
}

fn saved_machine(app_dir: &Path, name: &str) -> Result<MachineEntry, String> {
    load_global_machines_in(app_dir)?
        .into_iter()
        .find(|m| m.name == name)
        .ok_or_else(|| {
            format!(
                "unknown machine '{name}' (run `sgian ctl machine list` to inspect saved machines)"
            )
        })
}

pub(crate) fn load_global_machines_in(app_dir: &Path) -> Result<Vec<MachineEntry>, String> {
    let config_path = app_dir.join(CONFIG_FILE);
    match read_config_file(&config_path)? {
        Some(config) => Ok(config.machines),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn load_global_machines() -> Result<Vec<MachineEntry>, String> {
    load_global_machines_in(&machines_support_dir())
}

fn acquire_advisory_lock_bounded(lock_path: &Path, wait: Duration) -> Result<File, String> {
    if let Some(parent) = lock_path.parent() {
        ensure_private_dir(parent)?;
    }
    let file = open_lock_file(lock_path)?;
    let deadline = Instant::now() + wait;
    loop {
        match fs4::FileExt::try_lock(&file) {
            Ok(()) => return Ok(file),
            Err(fs4::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for lock {}",
                        lock_path.display()
                    ));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(fs4::TryLockError::Error(error)) => {
                return Err(format!(
                    "failed to acquire lock {}: {error}",
                    lock_path.display()
                ));
            }
        }
    }
}

fn lock_global_machines(app_dir: &Path) -> Result<File, String> {
    acquire_advisory_lock_bounded(
        &app_dir.join(GLOBAL_CONFIG_LOCK_FILE),
        Duration::from_secs(5),
    )
}

// Caller holds the global lock across read, modification and replacement.
fn save_global_machines_in(app_dir: &Path, machines: Vec<MachineEntry>) -> Result<(), String> {
    validate_machines(&machines)?;
    let config_path = app_dir.join(CONFIG_FILE);
    let mut config = read_config_file(&config_path)?.unwrap_or_default();
    config.machines = machines;
    config.validate()?;
    let encoded = serde_json::to_vec_pretty(&config)
        .map_err(|error| format!("failed to serialize global config: {error}"))?;
    let temp_path = config_path.with_extension("json.tmp");
    write_file_atomic(&temp_path, &config_path, &encoded, true)
}

#[cfg(test)]
pub(crate) fn write_machine_token_in(
    app_dir: &Path,
    name: &str,
    raw_token: &str,
) -> Result<PathBuf, String> {
    let _lock = lock_machine(app_dir, name)?;
    write_destination_token(app_dir, &saved_machine(app_dir, name)?, raw_token)
}

fn write_destination_token(
    app_dir: &Path,
    entry: &MachineEntry,
    raw_token: &str,
) -> Result<PathBuf, String> {
    let token = raw_token.trim();
    if token.is_empty() {
        return Err("machine client token must be non-empty".to_string());
    }
    if token.len() > 4096 || token.chars().any(char::is_control) {
        return Err("machine client token contains invalid characters".to_string());
    }
    let dir = app_dir.join(MACHINES_DIR);
    ensure_private_dir(&dir)?;
    let final_path = machine_default_token_path_in(app_dir, entry);
    if let Ok(meta) = fs::symlink_metadata(&final_path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to overwrite symlinked token file {}",
                final_path.display()
            ));
        }
    }
    // A leftover predictable .tmp file could itself be a link or have broad
    // permissions. Create a fresh private file and check it before any write.
    write_private_atomic(&final_path, format!("{token}\n").as_bytes())
        .map_err(|error| format!("failed to write machine token: {error}"))?;
    Ok(final_path)
}

pub(crate) fn resolve_machine_client_token_in(
    app_dir: &Path,
    entry: &MachineEntry,
) -> Result<(Option<String>, PathBuf), String> {
    let default_path = machine_default_token_path_in(app_dir, entry);
    if let Some(env_token) = client_token_from_env()? {
        let env_path = std::env::var_os("SGIAN_CLIENT_TOKEN_FILE")
            .map(PathBuf::from)
            .unwrap_or(default_path);
        return Ok((Some(env_token), env_path));
    }
    if let Some(ref custom) = entry.token_file {
        let custom_path = PathBuf::from(custom);
        let token = read_token(&custom_path)?.ok_or_else(|| {
            format!(
                "configured token_file for machine '{}' is missing or empty: {}",
                entry.name,
                custom_path.display()
            )
        })?;
        return Ok((Some(token), custom_path));
    }
    if let Some(token) = read_token(&default_path)? {
        return Ok((Some(token), default_path));
    }
    Ok((None, default_path))
}

#[derive(Debug, Deserialize)]
pub(crate) struct RemoteEndpointDiscovery {
    pub(crate) transport: String,
    pub(crate) endpoint: String,
    pub(crate) protocol_version: u32,
    #[serde(default)]
    pub(crate) loopback_port: Option<u16>,
}

fn resolve_ssh_bin() -> String {
    std::env::var("SGIAN_SSH_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ssh".to_string())
}

pub(crate) fn extract_first_json_object(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    (end >= start).then_some(&raw[start..=end])
}

/// OpenSSH parses -L as a colon-delimited specification, even when it is
/// passed as one argv element. A remote socket must remain one absolute path.
pub(crate) fn valid_forward_socket(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains(':')
        && !path.split('/').any(|part| part == "..")
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn discover_remote_forward_target(entry: &MachineEntry, ssh_bin: &str) -> Result<String, String> {
    #[cfg(windows)]
    if !windows_native_cli(ssh_bin) {
        return Err("machine discovery requires a native SSH executable on Windows".into());
    }
    let host = entry
        .host
        .as_deref()
        .ok_or_else(|| format!("machine '{}' has no configured host", entry.name))?;
    let mut cmd = Command::new(ssh_bin);
    cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
    if let Some(port) = entry.port {
        cmd.arg("-p").arg(port.to_string());
    }
    let remote_command = remote_discovery_command(&entry.workspace);
    cmd.arg("--").arg(host).arg(remote_command);
    let output = run_subprocess_bounded(&mut cmd, Duration::from_secs(25)).map_err(|error| {
        format!(
            "failed to run '{ssh_bin}' for machine '{}' ({host}): {error}",
            entry.name
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        } else {
            stderr
        };
        return Err(format!(
            "remote endpoint discovery failed for machine '{}' ({host}, {}): {}",
            entry.name,
            output.status,
            if detail.is_empty() {
                "no diagnostic output"
            } else {
                detail.as_str()
            }
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json_slice = extract_first_json_object(&stdout).ok_or_else(|| {
        format!("remote `sgian ctl --json ipc-endpoint` on '{host}' returned non-JSON output")
    })?;
    let discovery: RemoteEndpointDiscovery = serde_json::from_str(json_slice).map_err(|error| {
        format!(
            "invalid ipc-endpoint JSON from machine '{}' ({host}): {error}",
            entry.name
        )
    })?;
    if discovery.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "protocol version mismatch on machine '{}': remote={}, local={PROTOCOL_VERSION}",
            entry.name, discovery.protocol_version
        ));
    }
    match discovery.transport.as_str() {
        "unix_socket" => {
            let remote_sock = &discovery.endpoint;
            if !valid_forward_socket(remote_sock) {
                return Err(format!(
                    "remote machine '{}' reported an invalid unix socket path",
                    entry.name
                ));
            }
            Ok(remote_sock.to_string())
        }
        "named_pipe" => match discovery.loopback_port.filter(|port| *port > 0) {
            Some(port) => Ok(format!("127.0.0.1:{port}")),
            None => Err(format!(
                "remote workspace '{}' on '{}' uses Windows named pipes and has not enabled \
                 remote loopback attach; set \"remote_loopback_port\": 0 in config.json on the \
                 Windows host and restart its daemon",
                entry.workspace, host
            )),
        },
        other => Err(format!(
            "remote machine '{}' reported unsupported IPC transport '{other}'",
            entry.name
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MachineReconnectSpec {
    pub(crate) app_dir: PathBuf,
    pub(crate) machine_name: String,
    pub(crate) destination_id: String,
    pub(crate) ssh_bin_override: Option<String>,
    pub(crate) aws_bin_override: Option<String>,
}

impl MachineReconnectSpec {
    pub(crate) fn reconnect(&self) -> Result<DaemonClient, String> {
        let (client, _) = ensure_machine_destination(
            &self.app_dir,
            &self.machine_name,
            Some(&self.destination_id),
            self.ssh_bin_override.as_deref(),
            self.aws_bin_override.as_deref(),
        )?;
        Ok(client)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedMachineStatus {
    pub name: String,
    pub destination_id: String,
    pub transport: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub workspace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    pub token_configured: bool,
    pub tunnel_present: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceTargetsSnapshot {
    pub local_workspace: String,
    pub active_machine: Option<String>,
    pub active_destination_id: Option<String>,
    pub credential_from_env: bool,
    pub machines: Vec<SavedMachineStatus>,
}

pub(crate) fn list_saved_machine_statuses_in(
    app_dir: &Path,
) -> Result<Vec<SavedMachineStatus>, String> {
    let entries = load_global_machines_in(app_dir)?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            let token_path = entry
                .token_file
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| machine_default_token_path_in(app_dir, &entry));
            let token_configured = read_token(&token_path).ok().flatten().is_some();
            let runtime_dir = machine_runtime_dir_in(app_dir, &entry);
            #[cfg(unix)]
            let tunnel_present = runtime_dir.join(SOCKET_FILE).exists();
            #[cfg(windows)]
            let tunnel_present = windows_tunnel::live_port(&runtime_dir).is_some();
            SavedMachineStatus {
                destination_id: entry.destination_id(),
                name: entry.name,
                transport: entry.transport,
                host: entry.host,
                port: entry.port,
                workspace: entry.workspace,
                target: entry.target,
                token_file: entry.token_file,
                token_configured,
                tunnel_present,
            }
        })
        .collect())
}

pub(crate) fn set_or_clear_machine_token_in(
    app_dir: &Path,
    machine_name: &str,
    destination_id: &str,
    token: Option<&str>,
) -> Result<(), String> {
    let name = validate_machine_name(machine_name)?;
    let _lock = lock_machine(app_dir, &name)?;
    let entry = saved_machine(app_dir, &name)?;
    // The settings dialog may predate an alias replacement. Check what the
    // user saw while holding the same lock used to replace the destination.
    entry.check_destination(destination_id)?;
    if entry.token_file.is_some() {
        return Err(format!(
            "machine '{name}' uses an external token_file; update that file directly or re-add without --token-file"
        ));
    }
    let trimmed = token.map(str::trim).filter(|t| !t.is_empty());
    if let Some(secret) = trimmed {
        write_destination_token(app_dir, &entry, secret).map(|_| ())
    } else {
        let path = machine_default_token_path_in(app_dir, &entry);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to remove directory at token path {}",
                    path.display()
                ));
            }
            if let Err(error) = fs::remove_file(&path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("failed to remove {}: {error}", path.display()));
                }
            }
        }
        Ok(())
    }
}

fn build_machine_client_and_endpoint(
    entry: &MachineEntry,
    runtime_dir: &Path,
    local_socket_path: PathBuf,
    tcp_endpoint: Option<std::net::SocketAddr>,
    client_token: Option<String>,
    token_path: PathBuf,
    reconnect: MachineReconnectSpec,
) -> (DaemonClient, NativeIpcEndpoint) {
    let (transport_name, endpoint_str) = match tcp_endpoint {
        Some(addr) => ("tcp_loopback".to_string(), addr.to_string()),
        None => (
            "unix_socket".to_string(),
            local_socket_path.display().to_string(),
        ),
    };
    let endpoint = NativeIpcEndpoint {
        #[cfg(windows)]
        tunnel_process: windows_tunnel::live_process(runtime_dir),
        transport: transport_name,
        endpoint: endpoint_str,
        token_path: token_path.display().to_string(),
        workspace: entry.workspace.clone(),
        workspace_key: format!("machine:{}", entry.name),
        protocol_version: PROTOCOL_VERSION,
        capabilities: vec!["subscribe-ack".to_string()],
        loopback_port: None,
    };
    let client = DaemonClient {
        cwd: PathBuf::from(&entry.workspace),
        socket_path: local_socket_path,
        data_dir: runtime_dir.to_path_buf(),
        token: String::new(),
        auto_spawn: false,
        client_token,
        tcp_endpoint,
        machine_reconnect: Some(reconnect),
    };
    (client, endpoint)
}

enum TunnelProbe {
    Ready,
    NotReady(String),
    AuthFailed(String),
}

fn probe_machine_client(client: &DaemonClient, machine_name: &str) -> TunnelProbe {
    match client.raw_request_with_timeout(DaemonRequest::Ping, Some(Duration::from_secs(3))) {
        Ok(resp) if resp.ok => TunnelProbe::Ready,
        Ok(resp) => TunnelProbe::AuthFailed(format!(
            "machine '{machine_name}' rejected authentication: {}",
            resp.error.unwrap_or_else(|| "rejected".to_string())
        )),
        Err(error)
            if error.contains("authentication")
                || error.contains("client_token")
                || error.contains("credential") =>
        {
            TunnelProbe::AuthFailed(format!(
                "machine '{machine_name}' authentication failed: {error} \
                 (issue a credential on the remote host with `sgian ctl identity issue --holder NAME` \
                 and configure it via `sgian ctl machine add {machine_name} ... --token-stdin`)"
            ))
        }
        Err(error) => TunnelProbe::NotReady(error),
    }
}

enum SpawnedTunnelChild {
    Process(std::process::Child),
    #[cfg(test)]
    InProcessThread(PathBuf),
}

impl SpawnedTunnelChild {
    fn record(
        &self,
        runtime_dir: &Path,
        _addr: Option<std::net::SocketAddr>,
    ) -> Result<(), String> {
        let child = match self {
            Self::Process(c) => c,
            #[cfg(test)]
            Self::InProcessThread(_) => return Ok(()),
        };
        #[cfg(unix)]
        let record = format!("{}\n", child.id()).into_bytes();
        #[cfg(windows)]
        let record = windows_tunnel::encode(
            child,
            _addr.expect("Windows tunnel requires loopback").port(),
        )
        .map_err(|e| format!("failed to identify the tunnel process: {e}"))?;
        let path = runtime_dir.join(TUNNEL_PID_FILE);
        write_file_atomic(&path.with_extension("pid.tmp"), &path, &record, false)
    }

    fn try_wait(&mut self) -> Result<Option<String>, String> {
        match self {
            Self::Process(c) => c
                .try_wait()
                .map(|opt| opt.map(|st| st.to_string()))
                .map_err(|e| e.to_string()),
            #[cfg(test)]
            Self::InProcessThread(runtime) => {
                Ok((!runtime.join("tunnel.test-running").exists()).then(|| "stopped".into()))
            }
        }
    }

    fn stop_and_wait(&mut self, runtime: &Path, ssm: bool) {
        match self {
            Self::Process(c) => {
                if ssm && fs::write(runtime.join("tunnel.stop"), b"1").is_ok() {
                    let deadline = Instant::now() + Duration::from_millis(SSM_STOP_GRACE_MS.into());
                    while Instant::now() < deadline {
                        match c.try_wait() {
                            Ok(Some(_)) => return,
                            Err(_) => break,
                            Ok(None) => thread::sleep(TUNNEL_READY_POLL),
                        }
                    }
                }
                let _ = c.kill();
                let _ = c.wait();
            }
            #[cfg(test)]
            Self::InProcessThread(runtime_dir) => stop_test_tunnel(runtime_dir),
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn stopping_a_starting_ssm_child_allows_cleanup_before_reaping() {
    let runtime = tempfile::tempdir().unwrap();
    let process = Command::new("/bin/sh")
        .current_dir(runtime.path())
        .args([
            "-c",
            "while [ ! -f tunnel.stop ]; do sleep 0.02; done; sleep 0.05; touch cleanup.finished",
        ])
        .spawn()
        .unwrap();
    let mut child = SpawnedTunnelChild::Process(process);
    child.stop_and_wait(runtime.path(), true);
    assert!(runtime.path().join("cleanup.finished").is_file());
    assert!(child.try_wait().unwrap().is_some());
}

/// Ensure a live, authenticated client-owned SSH or SSM tunnel exists for
/// `machine_name` and return both a ready `DaemonClient` and the local `NativeIpcEndpoint`.
pub(crate) fn ensure_machine_client_in(
    app_dir: &Path,
    machine_name: &str,
) -> Result<(DaemonClient, NativeIpcEndpoint), String> {
    ensure_machine_client_with_bins_in(app_dir, machine_name, None, None)
}

#[cfg(test)]
pub(crate) fn ensure_machine_client_with_ssh_in(
    app_dir: &Path,
    machine_name: &str,
    ssh_bin_override: Option<&str>,
) -> Result<(DaemonClient, NativeIpcEndpoint), String> {
    ensure_machine_client_with_bins_in(app_dir, machine_name, ssh_bin_override, None)
}

pub(crate) fn ensure_machine_client_with_bins_in(
    app_dir: &Path,
    machine_name: &str,
    ssh_bin_override: Option<&str>,
    aws_bin_override: Option<&str>,
) -> Result<(DaemonClient, NativeIpcEndpoint), String> {
    ensure_machine_destination(
        app_dir,
        machine_name,
        None,
        ssh_bin_override,
        aws_bin_override,
    )
}

pub(crate) fn ensure_machine_destination(
    app_dir: &Path,
    machine_name: &str,
    expected: Option<&str>,
    ssh_bin_override: Option<&str>,
    aws_bin_override: Option<&str>,
) -> Result<(DaemonClient, NativeIpcEndpoint), String> {
    let name = validate_machine_name(machine_name)?;
    let _lock = lock_machine(app_dir, &name)?;
    let entry = saved_machine(app_dir, &name)?;
    if let Some(expected) = expected {
        entry.check_destination(expected)?;
    }
    if let Ok(expected) = std::env::var("SGIAN_MACHINE_DESTINATION") {
        entry.check_destination(&expected)?;
    }
    let (client_token, token_path) = resolve_machine_client_token_in(app_dir, &entry)?;
    if client_token.is_none() {
        return Err(format!("machine '{name}' needs a credential for this destination (use `sgian ctl identity issue` on the remote and save with --token-stdin or --token-file)"));
    }
    let runtime_dir = machine_runtime_dir_in(app_dir, &entry);
    ensure_private_dir(&runtime_dir)?;

    let reconnect_spec = MachineReconnectSpec {
        app_dir: app_dir.to_path_buf(),
        machine_name: name.clone(),
        destination_id: entry.destination_id(),
        ssh_bin_override: ssh_bin_override.map(str::to_string),
        aws_bin_override: aws_bin_override.map(str::to_string),
    };

    let local_sock = runtime_dir.join(SOCKET_FILE);

    // 1. Reuse an already-live tunnel if it responds to an authenticated Ping.
    #[cfg(unix)]
    if local_sock.exists() {
        let (candidate, endpoint) = build_machine_client_and_endpoint(
            &entry,
            &runtime_dir,
            local_sock.clone(),
            None,
            client_token.clone(),
            token_path.clone(),
            reconnect_spec.clone(),
        );
        match probe_machine_client(&candidate, &name) {
            TunnelProbe::Ready => return Ok((candidate, endpoint)),
            TunnelProbe::AuthFailed(err) => return Err(err),
            TunnelProbe::NotReady(_) => {}
        }
    }

    #[cfg(windows)]
    if let Some(port) = windows_tunnel::live_port(&runtime_dir) {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let (candidate, endpoint) = build_machine_client_and_endpoint(
            &entry,
            &runtime_dir,
            local_sock.clone(),
            Some(addr),
            client_token.clone(),
            token_path.clone(),
            reconnect_spec.clone(),
        );
        match probe_machine_client(&candidate, &name) {
            TunnelProbe::Ready => return Ok((candidate, endpoint)),
            TunnelProbe::AuthFailed(err) => return Err(err),
            TunnelProbe::NotReady(_) => {}
        }
    }

    let previous_ssm = has_ssm_runtime(&runtime_dir, &entry);
    #[cfg(unix)]
    let (local_bind, tcp_endpoint): (String, Option<std::net::SocketAddr>) = {
        terminate_previous_tunnel(&runtime_dir, &local_sock, entry.transport == "ssm");
        remove_stale_socket(&local_sock)?;
        (local_sock.display().to_string(), None)
    };

    #[cfg(windows)]
    let (local_bind, tcp_endpoint, reservation) = {
        windows_tunnel::stop(&runtime_dir, entry.transport == "ssm")
            .map_err(|e| format!("failed to stop previous tunnel: {e}"))?;
        let reservation = std::net::TcpListener::bind(("127.0.0.1", 0))
            .map_err(|error| format!("failed to allocate local tunnel port: {error}"))?;
        let local_port = reservation
            .local_addr()
            .map_err(|error| format!("failed to read local tunnel port: {error}"))?
            .port();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], local_port));
        (addr.to_string(), Some(addr), reservation)
    };

    if previous_ssm {
        if let Some(warning) = SsmShutdown::read(&runtime_dir).warning() {
            eprintln!("warning: {warning}");
        }
        // Never associate an old success with a helper that is subsequently
        // killed or cannot write its receipt.
        match fs::remove_file(runtime_dir.join(SSM_SHUTDOWN_FILE)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("failed to reset SSM shutdown status: {error}")),
        }
    }
    let log_path = runtime_dir.join(TUNNEL_LOG_FILE);
    let log_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .private_mode()
        .open(&log_path)
        .map_err(|error| format!("failed to open tunnel log {}: {error}", log_path.display()))?;
    let _ = set_private_file_permissions(&log_path);

    let transport_label = if entry.transport == "ssm" {
        "SSM"
    } else {
        "SSH"
    };
    let mut child: SpawnedTunnelChild = if entry.transport == "ssm" {
        let aws_bin = aws_bin_override
            .map(str::to_string)
            .unwrap_or_else(resolve_aws_bin);
        let remote_port = discover_ssm_remote_loopback_port(&entry, &runtime_dir, &aws_bin)?;
        let target = entry
            .target
            .as_deref()
            .ok_or_else(|| format!("SSM machine '{name}' has no target"))?;
        let mut tunnel_args = vec![
            "sgian".to_string(),
            SSM_TUNNEL_ARG.to_string(),
            "--target".to_string(),
            target.to_string(),
            "--remote-port".to_string(),
            remote_port.to_string(),
            "--runtime-dir".to_string(),
            runtime_dir.display().to_string(),
            "--aws-bin".to_string(),
            aws_bin,
        ];
        if let Some(addr) = tcp_endpoint {
            tunnel_args.push("--local-port".to_string());
            tunnel_args.push(addr.port().to_string());
        } else {
            tunnel_args.push("--local-sock".to_string());
            tunnel_args.push(local_sock.display().to_string());
        }
        if token_path.exists() {
            tunnel_args.push("--token-file".to_string());
            tunnel_args.push(token_path.display().to_string());
        }

        let current_exe = std::env::current_exe()
            .map_err(|e| format!("failed to resolve current executable for SSM tunnel: {e}"))?;
        let is_libtest = current_exe
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("sgian_lib-"));

        // Clear stale shutdown requests before spawn so a stop requested during
        // startup is always visible to the new child.
        match fs::remove_file(runtime_dir.join("tunnel.stop")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("failed to prepare the SSM tunnel: {error}")),
        }
        #[cfg(windows)]
        drop(reservation);
        #[cfg(test)]
        if is_libtest {
            let log_clone = log_path.clone();
            let rt_clone = runtime_dir.clone();
            let running = runtime_dir.join("tunnel.test-running");
            fs::write(&running, b"1").map_err(|e| e.to_string())?;
            thread::spawn(move || {
                if let Err(err) = run_ssm_tunnel_from_args(&tunnel_args) {
                    let _ = fs::write(&log_clone, format!("{err}\n"));
                }
                let _ = fs::remove_file(&running);
            });
            SpawnedTunnelChild::InProcessThread(rt_clone)
        } else {
            spawn_ssm_tunnel_process(&current_exe, &tunnel_args[1..], log_file, &name)?
        }
        #[cfg(not(test))]
        {
            let _ = is_libtest;
            spawn_ssm_tunnel_process(&current_exe, &tunnel_args[1..], log_file, &name)?
        }
    } else {
        // 2. Discover remote daemon endpoint via SSH (`sgian ctl --json ipc-endpoint`).
        let ssh_bin = ssh_bin_override
            .map(str::to_string)
            .unwrap_or_else(resolve_ssh_bin);
        let remote_target = discover_remote_forward_target(&entry, &ssh_bin)?;
        let host = entry
            .host
            .as_deref()
            .ok_or_else(|| format!("machine '{name}' has no host"))?;

        let mut ssh_cmd = Command::new(&ssh_bin);
        ssh_cmd.args([
            "-N",
            "-o",
            "BatchMode=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "StreamLocalBindUnlink=yes",
        ]);
        if let Some(port) = entry.port {
            ssh_cmd.arg("-p").arg(port.to_string());
        }
        ssh_cmd
            .arg("-L")
            .arg(format!("{local_bind}:{remote_target}"))
            .arg("--")
            .arg(host)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file));
        configure_daemon_process(&mut ssh_cmd);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: async-signal-safe calls in child before exec: tighten umask so
            // the forwarded Unix domain socket is created 0600, and detach session so
            // terminal signals on a single ctl invocation do not kill the shared tunnel.
            unsafe {
                ssh_cmd.pre_exec(|| {
                    libc::umask(0o077);
                    let _ = libc::setsid();
                    Ok(())
                });
            }
        }

        #[cfg(windows)]
        drop(reservation);
        let proc = ssh_cmd.spawn().map_err(|error| {
            format!("failed to spawn SSH tunnel ('{ssh_bin}') for machine '{name}': {error}")
        })?;
        SpawnedTunnelChild::Process(proc)
    };

    let startup_error = |message: String, ssh_log: Option<&Path>| {
        if entry.transport == "ssm" {
            if let Some(warning) = SsmShutdown::read(&runtime_dir).warning() {
                return format!("{message}. {warning}");
            }
        } else if let Some(text) = ssh_log.and_then(daemon_startup_log_excerpt) {
            return format!("{message}: {text}");
        }
        message
    };
    if let Err(error) = child.record(&runtime_dir, tcp_endpoint) {
        child.stop_and_wait(&runtime_dir, entry.transport == "ssm");
        return Err(startup_error(error, None));
    }

    let (candidate, endpoint) = build_machine_client_and_endpoint(
        &entry,
        &runtime_dir,
        local_sock.clone(),
        tcp_endpoint,
        client_token,
        token_path,
        reconnect_spec,
    );

    let mut last_error = "tunnel socket not yet ready".to_string();
    let readiness = if entry.transport == "ssm" {
        SSM_SESSION_TIMEOUT + SSM_CHANNEL_TIMEOUT + TUNNEL_READY_TIMEOUT
    } else {
        TUNNEL_READY_TIMEOUT
    };
    let deadline = Instant::now() + readiness;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                let error = format!(
                    "{transport_label} tunnel for machine '{name}' exited prematurely ({status})"
                );
                return Err(startup_error(error, Some(&log_path)));
            }
            Ok(None) => {}
            Err(error) => {
                child.stop_and_wait(&runtime_dir, entry.transport == "ssm");
                return Err(startup_error(
                    format!("could not verify tunnel child: {error}"),
                    None,
                ));
            }
        }
        match probe_machine_client(&candidate, &name) {
            TunnelProbe::Ready => {
                #[cfg(unix)]
                if local_sock.exists() {
                    let _ = set_private_file_permissions(&local_sock);
                }
                return Ok((candidate, endpoint));
            }
            TunnelProbe::NotReady(err) => {
                last_error = err;
            }
            TunnelProbe::AuthFailed(auth_error) => {
                child.stop_and_wait(&runtime_dir, entry.transport == "ssm");
                #[cfg(unix)]
                let _ = remove_stale_socket(&local_sock);
                return Err(startup_error(auth_error, None));
            }
        }
        thread::sleep(TUNNEL_READY_POLL);
    }

    child.stop_and_wait(&runtime_dir, entry.transport == "ssm");
    Err(startup_error(
        format!(
            "{transport_label} tunnel for machine '{name}' did not become ready ({last_error})"
        ),
        Some(&log_path),
    ))
}

fn spawn_ssm_tunnel_process(
    exe: &Path,
    args: &[String],
    log_file: File,
    name: &str,
) -> Result<SpawnedTunnelChild, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));
    configure_daemon_process(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: async-signal-safe umask + setsid in child before exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::umask(0o077);
                let _ = libc::setsid();
                Ok(())
            });
        }
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn SSM tunnel for machine '{name}': {e}"))?;
    Ok(SpawnedTunnelChild::Process(child))
}

pub(crate) fn ensure_machine_client(
    machine_name: &str,
) -> Result<(DaemonClient, NativeIpcEndpoint), String> {
    ensure_machine_client_in(&machines_support_dir(), machine_name)
}

#[cfg(test)]
fn stop_test_tunnel(runtime: &Path) {
    let _ = fs::write(runtime.join("tunnel.stop"), b"1");
    let deadline = Instant::now() + Duration::from_millis(SSM_STOP_GRACE_MS.into());
    while runtime.join("tunnel.test-running").exists() && Instant::now() < deadline {
        thread::sleep(TUNNEL_READY_POLL);
    }
}

#[cfg(unix)]
fn terminate_previous_tunnel(runtime_dir: &Path, expected_sock: &Path, ssm: bool) {
    #[cfg(test)]
    if runtime_dir.join("tunnel.test-running").exists() {
        stop_test_tunnel(runtime_dir);
        return;
    }
    let graceful = ssm && fs::write(runtime_dir.join("tunnel.stop"), b"1").is_ok();
    let pid_path = runtime_dir.join(TUNNEL_PID_FILE);
    let Ok(pid_text) = fs::read_to_string(&pid_path) else {
        return;
    };
    let Ok(pid) = pid_text.trim().parse::<u32>() else {
        return;
    };
    if pid <= 1 || pid > i32::MAX as u32 || pid == std::process::id() {
        return;
    }
    // Guard against PID reuse: only signal a process whose argv still names our
    // exact per-machine tunnel socket path.
    let matches_helper = || {
        let mut ps = Command::new("ps");
        ps.args(["-ww", "-p", &pid.to_string(), "-o", "args="]);
        let needle = expected_sock.display().to_string();
        run_subprocess_bounded(&mut ps, Duration::from_secs(2)).is_ok_and(|output| {
            !needle.is_empty() && String::from_utf8_lossy(&output.stdout).contains(&needle)
        })
    };
    if graceful && matches_helper() {
        let deadline = Instant::now() + Duration::from_millis(SSM_STOP_GRACE_MS.into());
        while Instant::now() < deadline {
            // A previous invocation may own this child. Probe its existence
            // without sending a signal, then verify its identity again below.
            if !runtime_dir.join("tunnel.stop").exists()
                || unsafe { libc::kill(pid as libc::pid_t, 0) } != 0
            {
                break;
            }
            thread::sleep(TUNNEL_READY_POLL);
        }
    }
    if matches_helper() {
        unsafe {
            let _ = libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    let _ = fs::remove_file(&pid_path);
}

fn has_ssm_runtime(runtime: &Path, entry: &MachineEntry) -> bool {
    entry.transport == "ssm"
        && [
            TUNNEL_LOG_FILE,
            TUNNEL_PID_FILE,
            SSM_SHUTDOWN_FILE,
            SOCKET_FILE,
        ]
        .iter()
        .any(|file| runtime.join(file).try_exists().unwrap_or(true))
}

fn cleanup_machine_state_in(
    app_dir: &Path,
    entry: &MachineEntry,
    response: &mut Value,
) -> Result<(), String> {
    let runtime_dir = machine_runtime_dir_in(app_dir, entry);
    let report_ssm = has_ssm_runtime(&runtime_dir, entry);
    #[cfg(unix)]
    {
        let sock = runtime_dir.join(SOCKET_FILE);
        terminate_previous_tunnel(&runtime_dir, &sock, entry.transport == "ssm");
        let _ = remove_stale_socket(&sock);
    }
    #[cfg(windows)]
    windows_tunnel::stop(&runtime_dir, entry.transport == "ssm").map_err(|error| {
        format!("machine configuration saved but the old tunnel could not be stopped: {error}")
    })?;
    // Capture the helper's final status before deleting its private files.
    // Missing or invalid receipts (including older helpers) are unconfirmed.
    if report_ssm {
        let shutdown = SsmShutdown::read(&runtime_dir);
        if let Some(warning) = shutdown.warning() {
            response["warning"] = json!(warning);
        }
        response["ssm_cleanup"] = json!(shutdown);
    }
    // The closing session event needs the scoped token until the helper exits.
    let _ = fs::remove_file(machine_default_token_path_in(app_dir, entry));
    let _ = fs::remove_dir_all(&runtime_dir);
    Ok(())
}

// ----- `sgian ctl machine ...` CLI parsing & execution -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MachineCommand {
    List,
    Add {
        entry: MachineEntry,
        token_stdin: bool,
    },
    Remove {
        name: String,
    },
}

pub(crate) fn parse_machine_args(args: &[String]) -> Result<MachineCommand, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err("machine requires a subcommand: add, list, or remove".to_string());
    };
    match sub {
        "list" | "ls" => {
            ensure_no_extra_args("machine list", &args[1..])?;
            Ok(MachineCommand::List)
        }
        "remove" | "rm" => {
            if args.len() != 2 {
                return Err("machine remove requires exactly one machine NAME".to_string());
            }
            let name = validate_machine_name(&args[1])?;
            Ok(MachineCommand::Remove { name })
        }
        "add" => {
            let mut name: Option<String> = None;
            let mut transport = "ssh".to_string();
            let mut host: Option<String> = None;
            let mut port: Option<u16> = None;
            let mut workspace: Option<String> = None;
            let mut target: Option<String> = None;
            let mut token_file: Option<String> = None;
            let mut token_stdin = false;

            let mut idx = 1;
            while idx < args.len() {
                let arg = args[idx].as_str();
                let next_val = |idx: usize, flag: &str| -> Result<String, String> {
                    args.get(idx + 1)
                        .cloned()
                        .ok_or_else(|| format!("{flag} requires a value"))
                };
                match arg {
                    "--transport" => {
                        transport = next_val(idx, "--transport")?;
                        idx += 2;
                    }
                    "--host" => {
                        if host.is_some() {
                            return Err("--host given more than once".to_string());
                        }
                        host = Some(next_val(idx, "--host")?);
                        idx += 2;
                    }
                    "--port" | "-p" => {
                        if port.is_some() {
                            return Err("--port given more than once".to_string());
                        }
                        let raw = next_val(idx, "--port")?;
                        let parsed = raw
                            .parse::<u16>()
                            .ok()
                            .filter(|p| *p > 0)
                            .ok_or_else(|| format!("invalid --port '{raw}'"))?;
                        port = Some(parsed);
                        idx += 2;
                    }
                    "--workspace" | "-w" => {
                        if workspace.is_some() {
                            return Err("--workspace given more than once".to_string());
                        }
                        workspace = Some(next_val(idx, "--workspace")?);
                        idx += 2;
                    }
                    "--target" => {
                        if target.is_some() {
                            return Err("--target given more than once".to_string());
                        }
                        target = Some(next_val(idx, "--target")?);
                        idx += 2;
                    }
                    "--token-file" => {
                        if token_file.is_some() {
                            return Err("--token-file given more than once".to_string());
                        }
                        token_file = Some(next_val(idx, "--token-file")?);
                        idx += 2;
                    }
                    "--token-stdin" => {
                        token_stdin = true;
                        idx += 1;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unexpected option for machine add: {other}"));
                    }
                    positional => {
                        if name.is_some() {
                            return Err(format!(
                                "unexpected positional argument for machine add: {positional}"
                            ));
                        }
                        name = Some(positional.to_string());
                        idx += 1;
                    }
                }
            }
            if token_stdin && token_file.is_some() {
                return Err("--token-stdin and --token-file cannot be used together".to_string());
            }
            let name = name.ok_or_else(|| "machine add requires a NAME".to_string())?;
            let workspace =
                workspace.ok_or_else(|| "machine add requires --workspace <PATH>".to_string())?;
            let entry = MachineEntry {
                name,
                transport,
                host,
                port,
                workspace,
                target,
                token_file,
            };
            entry.validate()?;
            Ok(MachineCommand::Add { entry, token_stdin })
        }
        other => Err(format!(
            "unknown machine subcommand '{other}': expected add, list, or remove"
        )),
    }
}

pub(crate) fn control_machine_in<R: Read>(
    app_dir: &Path,
    command: MachineCommand,
    stdin: R,
    json_output: bool,
) -> Result<Value, String> {
    match command {
        MachineCommand::List => {
            let entries = load_global_machines_in(app_dir)?;
            let rows: Vec<Value> = entries
                .iter()
                .map(|entry| {
                    let has_token = entry
                        .token_file
                        .as_deref()
                        .map(|p| Path::new(p).exists())
                        .unwrap_or_else(|| machine_default_token_path_in(app_dir, entry).exists());
                    let runtime_dir = machine_runtime_dir_in(app_dir, entry);
                    #[cfg(unix)]
                    let tunnel_present = runtime_dir.join(SOCKET_FILE).exists();
                    #[cfg(windows)]
                    let tunnel_present = windows_tunnel::live_port(&runtime_dir).is_some();
                    json!({
                        "name": entry.name,
                        "transport": entry.transport,
                        "host": entry.host,
                        "port": entry.port,
                        "workspace": entry.workspace,
                        "target": entry.target,
                        "token_file": entry.token_file,
                        "token_configured": has_token,
                        "tunnel_present": tunnel_present,
                    })
                })
                .collect();
            let _ = json_output;
            Ok(Value::Array(rows))
        }
        MachineCommand::Add { entry, token_stdin } => {
            entry.validate()?;
            let mut buf = String::new();
            if token_stdin {
                stdin
                    .take(4099)
                    .read_to_string(&mut buf)
                    .map_err(|error| format!("failed to read token from stdin: {error}"))?;
                if buf.lines().next().unwrap_or("").trim().is_empty() {
                    return Err("--token-stdin received an empty token on stdin".to_string());
                }
            }
            let _tunnel = lock_machine(app_dir, &entry.name)?;
            let _global = lock_global_machines(app_dir)?;
            let mut machines = load_global_machines_in(app_dir)?;
            let previous = machines.iter().find(|m| m.name == entry.name).cloned();
            let retired = previous.filter(|old| old.destination_id() != entry.destination_id());
            if retired.is_some() && !token_stdin && entry.token_file.is_none() {
                return Err(
                    "changing a machine destination requires --token-stdin or --token-file".into(),
                );
            }
            if let Some(existing) = machines.iter_mut().find(|m| m.name == entry.name) {
                *existing = entry.clone();
            } else {
                machines.push(entry.clone());
            }
            validate_machines(&machines)?;
            if token_stdin {
                write_destination_token(app_dir, &entry, buf.lines().next().unwrap_or(""))?;
            }
            save_global_machines_in(app_dir, machines)?;
            let mut response = json!({
                "ok": true,
                "machine": entry,
            });
            if let Some(old) = retired {
                cleanup_machine_state_in(app_dir, &old, &mut response)?;
            }
            Ok(response)
        }
        MachineCommand::Remove { name } => {
            let _tunnel = lock_machine(app_dir, &name)?;
            let _global = lock_global_machines(app_dir)?;
            let mut machines = load_global_machines_in(app_dir)?;
            let index = machines
                .iter()
                .position(|m| m.name == name)
                .ok_or_else(|| format!("unknown machine '{name}'"))?;
            let removed = machines.remove(index);
            save_global_machines_in(app_dir, machines)?;
            let mut response = json!({
                "ok": true,
                "removed": name,
            });
            cleanup_machine_state_in(app_dir, &removed, &mut response)?;
            Ok(response)
        }
    }
}

pub(crate) fn control_machine(args: &[String], json_output: bool) -> Result<(), String> {
    if has_help_flag(args) {
        return print_control_help();
    }
    let parsed = parse_machine_args(args)?;
    let is_list = matches!(parsed, MachineCommand::List);
    let value = control_machine_in(
        &machines_support_dir(),
        parsed,
        std::io::stdin(),
        json_output,
    )?;
    if json_output {
        return write_json_stdout(&value);
    }
    let mut stdout = std::io::stdout();
    if is_list {
        for row in value.as_array().into_iter().flatten() {
            let endpoint = row["host"]
                .as_str()
                .or_else(|| row["target"].as_str())
                .unwrap_or("-");
            let endpoint = match row["port"].as_u64() {
                Some(port) => format!("{endpoint}:{port}"),
                None => endpoint.to_string(),
            };
            let auth = if row["token_configured"].as_bool().unwrap_or(false) {
                "token"
            } else {
                "no-token"
            };
            let tunnel = if row["tunnel_present"].as_bool().unwrap_or(false) {
                "tunnel"
            } else {
                "idle"
            };
            writeln!(
                stdout,
                "{}\t{}\t{}\t{}\t{}\t{}",
                row["name"].as_str().unwrap_or(""),
                row["transport"].as_str().unwrap_or("ssh"),
                endpoint,
                row["workspace"].as_str().unwrap_or(""),
                auth,
                tunnel,
            )
            .map_err(|error| format!("failed to write stdout: {error}"))?;
        }
        return Ok(());
    }
    if let Some(warning) = value["warning"].as_str() {
        eprintln!("warning: {warning}");
    }
    if let Some(removed) = value["removed"].as_str() {
        writeln!(stdout, "removed\t{removed}")
            .map_err(|error| format!("failed to write stdout: {error}"))
    } else {
        writeln!(
            stdout,
            "saved\t{}\t{}",
            value["machine"]["name"].as_str().unwrap_or(""),
            value["machine"]["workspace"].as_str().unwrap_or("")
        )
        .map_err(|error| format!("failed to write stdout: {error}"))
    }
}

/// Split `<machine>/<pane>` when `<machine>` matches a saved machine name in
/// `known_machines`. Enforces conflict checks against `--machine` and
/// `--workspace` so ambiguous target routing fails closed.
pub(crate) fn split_qualified_pane_ref(
    pane_ref: &str,
    current_machine: Option<&str>,
    explicit_workspace: bool,
    known_machines: &HashSet<String>,
) -> Result<(Option<String>, String), String> {
    let Some((prefix, rest)) = pane_ref.split_once('/') else {
        return Ok((current_machine.map(str::to_string), pane_ref.to_string()));
    };
    if prefix.is_empty() || rest.is_empty() || !known_machines.contains(prefix) {
        return Ok((current_machine.map(str::to_string), pane_ref.to_string()));
    }
    if explicit_workspace {
        return Err(format!(
            "cannot combine --workspace with machine-qualified pane '{pane_ref}'"
        ));
    }
    if let Some(existing) = current_machine {
        if existing != prefix {
            return Err(format!(
                "--machine '{existing}' conflicts with machine-qualified pane '{pane_ref}'"
            ));
        }
    }
    Ok((Some(prefix.to_string()), rest.to_string()))
}

pub(crate) fn known_machine_names() -> HashSet<String> {
    load_global_machines()
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

/// Inspect a subcommand's arguments for a `<machine>/<pane>` reference,
/// resolving the target machine and rewriting the pane slot to its bare pane
/// reference on the remote workspace.
pub(crate) fn rewrite_qualified_subcommand_args(
    command: &str,
    sub_args: &[String],
    current_machine: Option<&str>,
    explicit_workspace: bool,
    known_machines: &HashSet<String>,
) -> Result<(Option<String>, Vec<String>), String> {
    if known_machines.is_empty() {
        return Ok((current_machine.map(str::to_string), sub_args.to_vec()));
    }
    if sub_args
        .first()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        return Ok((current_machine.map(str::to_string), sub_args.to_vec()));
    }

    let mut out = sub_args.to_vec();
    let candidate_idx: Option<usize> = match command {
        "status" => {
            if sub_args.iter().any(|a| a == "--verbose" || a == "-v") {
                None
            } else {
                sub_args
                    .iter()
                    .position(|a| !a.starts_with('-') && !a.is_empty())
            }
        }
        "restart" | "interrupt" | "attach" | "snapshot" => sub_args
            .iter()
            .position(|a| !a.starts_with('-') && !a.is_empty()),
        "agent" => {
            let mut idx = 0;
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                if a == "--watch" || a == "-w" {
                    idx += 1;
                } else if !a.starts_with('-') && a != "on" && a != "off" {
                    found = Some(idx);
                    break;
                } else {
                    idx += 1;
                }
            }
            found
        }
        "send" => {
            let mut idx = 0;
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                match a {
                    "--lf" | "--raw" => idx += 1,
                    "--as" | "--generation" => idx += 2,
                    "--" => break,
                    _ if a.starts_with('-') => idx += 1,
                    _ => {
                        found = Some(idx);
                        break;
                    }
                }
            }
            found
        }
        "lease" => {
            let mut idx = if matches!(
                sub_args.first().map(String::as_str),
                Some("status" | "take" | "release")
            ) {
                1
            } else {
                0
            };
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                match a {
                    "--as" | "--why" | "-m" | "--message" | "--generation" => idx += 2,
                    "--force" => idx += 1,
                    "--" => break,
                    _ if a.starts_with('-') => idx += 1,
                    _ => {
                        found = Some(idx);
                        break;
                    }
                }
            }
            found
        }
        "wait" => {
            let mut idx = 0;
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                match a {
                    "--text" | "--regex" | "--idle" | "--attention" | "--timeout" => idx += 2,
                    "--exit" => idx += 1,
                    "--" => break,
                    _ if a.starts_with('-') => idx += 1,
                    _ => {
                        found = Some(idx);
                        break;
                    }
                }
            }
            found
        }
        "search" => {
            let mut idx = 0;
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                match a {
                    "-i" | "--ignore-case" => idx += 1,
                    "-n" | "--limit" => idx += 2,
                    "--" => break,
                    _ if a.starts_with('-') => idx += 1,
                    _ => {
                        found = Some(idx);
                        break;
                    }
                }
            }
            found
        }
        "lines" => {
            let mut idx = 0;
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                match a {
                    "-n" | "--last" => idx += 2,
                    "--" => break,
                    _ if a.starts_with('-') => idx += 1,
                    _ => {
                        found = Some(idx);
                        break;
                    }
                }
            }
            found
        }
        "ledger" => {
            let mut idx = 0;
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                match a {
                    "-n" | "--lines" => idx += 2,
                    "--verify" => idx += 1,
                    "--" => break,
                    _ if a.starts_with('-') => idx += 1,
                    _ => {
                        found = Some(idx);
                        break;
                    }
                }
            }
            found
        }
        "exec" | "run" => {
            let mut idx = 0;
            let mut found = None;
            while idx < sub_args.len() {
                let a = sub_args[idx].as_str();
                if a == "--" {
                    break;
                }
                if a == "--pane" {
                    if idx + 1 < sub_args.len() {
                        found = Some(idx + 1);
                    }
                    break;
                }
                idx += 1;
            }
            found
        }
        _ => None,
    };

    if let Some(idx) = candidate_idx {
        let (machine, bare_pane) = split_qualified_pane_ref(
            &out[idx],
            current_machine,
            explicit_workspace,
            known_machines,
        )?;
        out[idx] = bare_pane;
        return Ok((machine, out));
    }

    Ok((current_machine.map(str::to_string), out))
}
