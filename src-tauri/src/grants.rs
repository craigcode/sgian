//! Execution grants (docs/design/execution-grants.md): Kranz mints an
//! HMAC-SHA256-signed capability per ACP `terminal/*` request; Sgian verifies
//! the signature, expiry, workspace/cwd containment, single-use grant id, and
//! `env_allow` filter, runs `argv` verbatim in a PTY pane whose keyboard lease
//! is held by `kranz:<run>` (read-only to humans unless force-taken with a
//! ledgered `--why`), and records `grant.exec` / `grant.refused` receipts.

use std::ffi::{OsStr, OsString};

use super::*;

/// Sibling of `.kranz/serve.read.token` (0600) written and rotated by Kranz.
pub(crate) const KRANZ_GRANT_KEY_DIR: &str = ".kranz";
pub(crate) const KRANZ_GRANT_KEY_FILE: &str = "serve.grant.key";
pub(crate) const KRANZ_GRANT_KEY_MIN_BYTES: usize = 16;
pub(crate) const KRANZ_GRANT_KEY_MAX_BYTES: usize = 4096;

/// Bounded raw PTY output returned by `grant_output` (control sequences intact).
pub(crate) const GRANT_OUTPUT_MAX_BYTES: usize = 512 * 1024;
/// Upper bound on live replay entries after pruning expired grants.
pub(crate) const MAX_GRANT_REPLAY_ENTRIES: usize = 16_384;
pub(crate) const MAX_GRANT_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
pub(crate) const MAX_GRANT_CLOCK_SKEW_MS: u64 = 60_000;
pub(crate) const GRANT_REPLAY_FILE: &str = "grant-replay.json";
// 128 ASCII graphic bytes per id (at most 256 escaped), plus a u64 and delimiters.
const MAX_REPLAY_BYTES: usize = 300 * MAX_GRANT_REPLAY_ENTRIES;

/// Upper bound on unreleased `GrantTerminal` handles per daemon.
pub(crate) const MAX_ACTIVE_GRANT_TERMINALS: usize = 256;
/// Ledger key (`ledger/grants.jsonl`) used for `grant.refused` when the request
/// did not target an existing pane.
pub(crate) const GRANT_LEDGER_FALLBACK_KEY: &str = "grants";
/// Slice duration for `grant_wait` condition-variable waits so client
/// disconnect and daemon shutdown are observed promptly without holding locks.
pub(crate) const GRANT_WAIT_SLICE: Duration = Duration::from_millis(50);
/// Grace window between `SIGTERM` and `SIGKILL` on `grant_kill` / `grant_release`.
#[cfg(unix)]
pub(crate) const GRANT_KILL_GRACE: Duration = Duration::from_millis(500);
/// Bounded wait on `grant_kill` / `grant_release` for the PTY reader thread to
/// flush final scrollback bytes and reap the child's exit status.
pub(crate) const GRANT_REAP_WAIT_MAX: Duration = Duration::from_millis(2_000);

/// Pure-Rust RFC 2104 HMAC-SHA256 over `sha2::Sha256`, encoded as lowercase hex.
pub(crate) fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    const BLOCK_LEN: usize = 64;
    let mut key_block = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        let digest = Sha256::digest(key);
        key_block[..digest.len()].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_LEN];
    let mut opad = [0x5cu8; BLOCK_LEN];
    for i in 0..BLOCK_LEN {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    hex_encode(&outer.finalize())
}

/// Normalize a caller-supplied hex signature (optional `sha256=` prefix,
/// surrounding whitespace, ASCII case). Returns `None` if not 64 hex digits.
pub(crate) fn normalize_hmac_signature(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix("sha256=")
        .or_else(|| trimmed.strip_prefix("SHA256="))
        .unwrap_or(trimmed);
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex_part.to_ascii_lowercase())
}

/// Read and validate `<repo_canon>/.kranz/serve.grant.key`: refuses symlinks on
/// `.kranz` and the key file, refuses group/world permissions on Unix (must be
/// owner-only like `0600`), and enforces `[16, 4096]` trimmed key bytes.
pub(crate) fn load_kranz_grant_key(repo_canon: &Path) -> Result<Vec<u8>, String> {
    let kranz_dir = repo_canon.join(KRANZ_GRANT_KEY_DIR);
    let dir_meta = fs::symlink_metadata(&kranz_dir)
        .map_err(|error| format!("grant key unavailable ({}): {error}", kranz_dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(format!(
            "grant key directory {} must be a real directory",
            kranz_dir.display()
        ));
    }

    let key_path = kranz_dir.join(KRANZ_GRANT_KEY_FILE);
    let meta = fs::symlink_metadata(&key_path)
        .map_err(|error| format!("grant key unavailable ({}): {error}", key_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "grant key {} must be a regular file (not a symlink)",
            key_path.display()
        ));
    }
    #[cfg(unix)]
    {
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "grant key {} has insecure permissions {:04o}; expected owner-only (0600)",
                key_path.display(),
                mode
            ));
        }
    }
    if meta.len() > KRANZ_GRANT_KEY_MAX_BYTES as u64 {
        return Err(format!(
            "grant key {} exceeds {} bytes",
            key_path.display(),
            KRANZ_GRANT_KEY_MAX_BYTES
        ));
    }

    let mut raw = Vec::new();
    File::open(&key_path)
        .and_then(|file| {
            file.take(KRANZ_GRANT_KEY_MAX_BYTES as u64 + 1)
                .read_to_end(&mut raw)
        })
        .map_err(|error| format!("failed to read grant key {}: {error}", key_path.display()))?;
    if raw.len() > KRANZ_GRANT_KEY_MAX_BYTES {
        return Err(format!(
            "grant key {} exceeds {} bytes",
            key_path.display(),
            KRANZ_GRANT_KEY_MAX_BYTES
        ));
    }
    let trimmed = trim_ascii_whitespace(&raw);
    if trimmed.len() < KRANZ_GRANT_KEY_MIN_BYTES {
        return Err(format!(
            "grant key {} is shorter than {} bytes",
            key_path.display(),
            KRANZ_GRANT_KEY_MIN_BYTES
        ));
    }
    Ok(trimmed.to_vec())
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|idx| idx + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

/// Canonical capability minted by Kranz (`docs/design/execution-grants.md` §2).
/// `deny_unknown_fields` fails closed if a newer Kranz attaches an unfamiliar
/// restriction field that this daemon version does not know how to enforce.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionGrant {
    pub(crate) grant: String,
    pub(crate) mission: String,
    pub(crate) run: String,
    pub(crate) repo: String,
    pub(crate) cwd: String,
    pub(crate) argv: Vec<String>,
    #[serde(default)]
    pub(crate) env_allow: Vec<String>,
    pub(crate) expires_ms: u64,
    pub(crate) issued_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GrantExitState {
    pub(crate) exited: bool,
    pub(crate) exit_code: Option<i32>,
    pub(crate) signal: Option<String>,
}

impl GrantExitState {
    pub(crate) fn to_exit_json(&self) -> Value {
        json!({
            "exit_code": self.exit_code,
            "signal": self.signal,
        })
    }
}

pub(crate) struct GrantTerminal {
    pub(crate) terminal_id: String,
    pub(crate) pane_id: String,
    pub(crate) grant_id: String,
    pub(crate) generation: u64,
    /// Distinct from PTY generation. Only leases acquired by a grant are
    /// returned at release. A caller's preexisting lease stays theirs.
    owned_lease: Option<(String, u64)>,
    pub(crate) scrollback_start_offset: u64,
    pub(crate) exit_state: Mutex<GrantExitState>,
    pub(crate) exit_cvar: Condvar,
}

impl GrantTerminal {
    /// Record exit once while enforcing `kranz_acp::terminal::ExitStatus`'s
    /// strict XOR invariant (`exit_code.is_some() != signal.is_some()`).
    fn mark_exited(&self, exit_code: Option<i32>, signal: Option<String>) {
        let (norm_code, norm_sig) = match exit_code {
            Some(code) => (Some(code), None),
            None => (
                None,
                Some(
                    signal
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "terminated".to_string()),
                ),
            ),
        };
        if let Ok(mut state) = self.exit_state.lock() {
            if !state.exited {
                state.exited = true;
                state.exit_code = norm_code;
                state.signal = norm_sig;
            }
        }
        self.exit_cvar.notify_all();
    }

    fn snapshot_exit(&self) -> Option<Value> {
        self.exit_state
            .lock()
            .ok()
            .and_then(|state| state.exited.then(|| state.to_exit_json()))
    }
}

struct GrantStoreInner {
    served_repos: HashSet<PathBuf>,
    cached_keys: HashMap<PathBuf, Vec<u8>>,
    replay: Result<HashMap<String, u64>, String>,
    terminals: HashMap<String, Arc<GrantTerminal>>,
}

struct GrantReceipt {
    pane_id: String,
    kind: &'static str,
    payload: Value,
    bytes: usize,
}

pub(crate) struct GrantStore {
    // Keep failed receipts separate from the terminal lock. A stalled disk
    // must not prevent PTY exit notification or grant cleanup.
    pending_receipts: Mutex<VecDeque<GrantReceipt>>,
    // Serialize exec/release ownership transfers without holding inner
    // while waiting for a child to report its exit through notify_pane_exit.
    lifecycle: Mutex<()>,
    replay_path: PathBuf,
    inner: Mutex<GrantStoreInner>,
    next_terminal_seq: AtomicU64,
}

impl GrantStore {
    fn load_replay(path: &Path) -> Result<HashMap<String, u64>, String> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
            Ok(meta) if meta.is_file() && meta.len() <= MAX_REPLAY_BYTES as u64 => {}
            _ => return Err("grant replay file is unavailable or invalid".into()),
        }
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|f| f.take(MAX_REPLAY_BYTES as u64 + 1).read_to_end(&mut bytes))
            .map_err(|error| format!("cannot read grant replay file: {error}"))?;
        if bytes.len() > MAX_REPLAY_BYTES {
            return Err("grant replay file exceeds size limit".into());
        }
        let mut replay: HashMap<String, u64> =
            serde_json::from_slice(&bytes).map_err(|_| "grant replay file is malformed")?;
        let now = now_millis();
        replay.retain(|_, exp| *exp > now);
        if replay.len() > MAX_GRANT_REPLAY_ENTRIES
            || replay.keys().any(|id| {
                id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_graphic())
            })
        {
            return Err("grant replay file has invalid entries".into());
        }
        Ok(replay)
    }

    pub(crate) fn new(workspace_cwd: &Path, data_dir: &Path) -> Self {
        let mut served_repos = HashSet::new();
        let canon = workspace_cwd
            .canonicalize()
            .unwrap_or_else(|_| workspace_cwd.to_path_buf());
        let mut cached_keys = HashMap::new();
        if let Ok(key) = load_kranz_grant_key(&canon) {
            cached_keys.insert(canon.clone(), key);
        }
        served_repos.insert(canon);
        let replay_path = data_dir.join(GRANT_REPLAY_FILE);
        Self {
            lifecycle: Mutex::new(()),
            pending_receipts: Mutex::new(VecDeque::new()),
            inner: Mutex::new(GrantStoreInner {
                served_repos,
                cached_keys,
                // A damaged store disables grants, never turns into an empty
                // replay history. Other daemon functions remain available.
                replay: Self::load_replay(&replay_path),
                terminals: HashMap::new(),
            }),
            replay_path,
            next_terminal_seq: AtomicU64::new(1),
        }
    }

    /// Register a bound Kranz repository (`ctl kranz bind` or auto-bind) as a
    /// repo this daemon serves for execution grants, reading and caching its
    /// `.kranz/serve.grant.key` if present. Returns `true` when a valid grant
    /// key was loaded at bind time.
    pub(crate) fn register_repo_path(&self, workspace_cwd: &Path, raw_repo: &str) -> bool {
        let candidate = if Path::new(raw_repo).is_absolute() {
            PathBuf::from(raw_repo)
        } else {
            workspace_cwd.join(raw_repo)
        };
        let Ok(canon) = candidate.canonicalize() else {
            return false;
        };
        if !canon.is_dir() {
            return false;
        }
        let loaded_key = load_kranz_grant_key(&canon).ok();
        let has_key = loaded_key.is_some();
        if let Ok(mut inner) = self.inner.lock() {
            inner.served_repos.insert(canon.clone());
            if let Some(key) = loaded_key {
                inner.cached_keys.insert(canon, key);
            }
        }
        has_key
    }

    /// Return the active HMAC key for `repo_canon` if `repo_canon` is served by
    /// this daemon. Re-reads `.kranz/serve.grant.key` from disk so key rotation
    /// (or revocation by deleting the file) takes effect immediately.
    pub(crate) fn key_for_served_repo(&self, repo_canon: &Path) -> Result<Vec<u8>, String> {
        let served = self
            .inner
            .lock()
            .map_err(|_| "grant store lock poisoned".to_string())?
            .served_repos
            .contains(repo_canon);
        if !served {
            return Err(format!(
                "grant repo {} is not served by this daemon",
                repo_canon.display()
            ));
        }
        let key = load_kranz_grant_key(repo_canon)?;
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .cached_keys
                .insert(repo_canon.to_path_buf(), key.clone());
        }
        Ok(key)
    }

    /// Prune expired replay entries, verify `grant_id` has not been used and
    /// active terminal handles are within cap, and atomically reserve `grant_id`.
    pub(crate) fn reserve_grant_id(
        &self,
        grant_id: &str,
        expires_ms: u64,
        now_ms: u64,
    ) -> Result<String, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "grant store lock poisoned".to_string())?;
        if expires_ms <= now_ms {
            return Err("grant has expired".into());
        }
        let replay = inner.replay.as_mut().map_err(|e| e.clone())?;
        replay.retain(|_, exp| *exp > now_ms);
        if replay.contains_key(grant_id) {
            return Err(format!("grant '{grant_id}' has already been used"));
        }
        if replay.len() >= MAX_GRANT_REPLAY_ENTRIES {
            return Err(format!(
                "grant replay table limit reached ({MAX_GRANT_REPLAY_ENTRIES})"
            ));
        }
        if inner.terminals.len() >= MAX_ACTIVE_GRANT_TERMINALS {
            return Err(format!(
                "active grant terminal limit reached ({MAX_ACTIVE_GRANT_TERMINALS}); release finished handles"
            ));
        }
        // Nothing can spawn until the full table has been durably replaced.
        // A failed save leaves the previous reservation set authoritative.
        let mut next = inner.replay.as_ref().map_err(Clone::clone)?.clone();
        next.insert(grant_id.to_string(), expires_ms);
        let encoded = serde_json::to_vec(&next)
            .map_err(|e| format!("cannot encode grant replay file: {e}"))?;
        write_private_atomic(&self.replay_path, &encoded)?;
        inner.replay = Ok(next);
        let seq = self.next_terminal_seq.fetch_add(1, Ordering::SeqCst);
        let mut rand_bytes = [0u8; 6];
        let suffix = if fill_secure_random(&mut rand_bytes).is_ok() {
            hex_encode(&rand_bytes)
        } else {
            format!("{seq:012x}")
        };
        Ok(format!("gt-{seq}-{suffix}"))
    }

    fn other_handle_owns(
        &self,
        pane_id: &str,
        terminal_id: &str,
        generation: u64,
    ) -> Result<bool, String> {
        let inner = self.inner.lock().map_err(|_| "grant store lock poisoned")?;
        Ok(inner.terminals.values().any(|term| {
            term.pane_id == pane_id
                && term.terminal_id != terminal_id
                && term
                    .owned_lease
                    .as_ref()
                    .is_some_and(|(_, g)| *g == generation)
        }))
    }

    pub(crate) fn insert_terminal(&self, terminal: Arc<GrantTerminal>) {
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .terminals
                .insert(terminal.terminal_id.clone(), terminal);
        }
    }

    pub(crate) fn get_terminal(&self, terminal_id: &str) -> Result<Arc<GrantTerminal>, String> {
        self.inner
            .lock()
            .map_err(|_| "grant store lock poisoned".to_string())?
            .terminals
            .get(terminal_id)
            .cloned()
            .ok_or_else(|| format!("unknown grant terminal: {terminal_id}"))
    }

    pub(crate) fn remove_terminal(&self, terminal_id: &str) -> Result<Arc<GrantTerminal>, String> {
        self.inner
            .lock()
            .map_err(|_| "grant store lock poisoned".to_string())?
            .terminals
            .remove(terminal_id)
            .ok_or_else(|| format!("unknown grant terminal: {terminal_id}"))
    }

    /// Called by the PTY reader thread when `(pane_id, generation)` finishes.
    pub(crate) fn notify_pane_exit(
        &self,
        pane_id: &str,
        generation: u64,
        exit_code: Option<i32>,
        signal: Option<String>,
    ) {
        let matching: Vec<Arc<GrantTerminal>> = self
            .inner
            .lock()
            .map(|inner| {
                inner
                    .terminals
                    .values()
                    .filter(|term| term.pane_id == pane_id && term.generation == generation)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for term in matching {
            term.mark_exited(exit_code, signal.clone());
        }
    }

    /// Called when `close_pane` drops or supersedes a pane's PTY session.
    pub(crate) fn notify_pane_superseded(&self, pane_id: &str) {
        let matching: Vec<Arc<GrantTerminal>> = self
            .inner
            .lock()
            .map(|inner| {
                inner
                    .terminals
                    .values()
                    .filter(|term| term.pane_id == pane_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for term in matching {
            term.mark_exited(None, Some("superseded".to_string()));
        }
    }
}

fn env_key_matches(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Build the child environment for a grant from Sgian's configured spawn
/// environment (`std::env::vars()` minus session markers minus `scrub_env`,
/// plus `TERM`/`COLORTERM` and `config.env`), filtered strictly to keys named
/// in `env_allow`. Returns `(allowed_env, daemon_path_for_lookup)` so Sgian can
/// resolve bare `argv[0]` binaries even when `PATH` is not in `env_allow`.
pub(crate) fn build_grant_spawn_env(
    config: &Config,
    env_allow: &[String],
) -> (Vec<(String, String)>, Option<OsString>) {
    let mut base: Vec<(String, String)> = std::env::vars().collect();
    base.retain(|(k, _)| {
        !INHERITED_SESSION_MARKERS
            .iter()
            .any(|marker| env_key_matches(k, marker))
            && !config
                .scrub_env
                .iter()
                .any(|scrub| env_key_matches(k, scrub))
    });
    let upsert = |entries: &mut Vec<(String, String)>, key: &str, value: &str| {
        if let Some(existing) = entries.iter_mut().find(|(k, _)| env_key_matches(k, key)) {
            existing.0 = key.to_string();
            existing.1 = value.to_string();
        } else {
            entries.push((key.to_string(), value.to_string()));
        }
    };
    upsert(&mut base, "TERM", "xterm-256color");
    upsert(&mut base, "COLORTERM", "truecolor");
    for (k, v) in &config.env {
        upsert(&mut base, k, v);
    }

    let daemon_path = base
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| OsString::from(v));

    let mut allowed: Vec<(String, String)> = Vec::new();
    for allow_key in env_allow {
        if allow_key.is_empty() || allow_key.contains('=') || allow_key.contains('\0') {
            continue;
        }
        if allowed.iter().any(|(k, _)| env_key_matches(k, allow_key)) {
            continue;
        }
        if let Some((k, v)) = base.iter().find(|(k, _)| env_key_matches(k, allow_key)) {
            allowed.push((k.clone(), v.clone()));
        }
    }
    (allowed, daemon_path)
}

/// Resolve `argv[0]` to an explicit executable path without ever searching
/// `cwd` for bare command names (avoiding `portable-pty`'s `cwd`-first hazard).
pub(crate) fn resolve_grant_program(
    arg0: &str,
    cwd_canon: &Path,
    daemon_path: Option<&OsStr>,
) -> Result<PathBuf, String> {
    if arg0.is_empty() || arg0.contains('\0') {
        return Err("grant argv[0] must be a non-empty program name".to_string());
    }
    let has_sep =
        arg0.contains('/') || (cfg!(windows) && (arg0.contains('\\') || arg0.contains(':')));
    if has_sep {
        let candidate = if Path::new(arg0).is_absolute() {
            PathBuf::from(arg0)
        } else {
            cwd_canon.join(arg0)
        };
        if is_executable_file(&candidate) {
            return Ok(candidate);
        }
        return Err(format!(
            "grant program '{}' does not exist or is not executable",
            candidate.display()
        ));
    }

    let Some(path_var) = daemon_path else {
        return Err(format!("grant program '{arg0}' not found (PATH is unset)"));
    };
    #[cfg(windows)]
    let pathext: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(|ext| ext.trim_start_matches('.').to_string())
        .collect();

    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || dir == Path::new(".") {
            // Never implicitly resolve a bare command from relative `.` in PATH.
            continue;
        }
        let candidate = dir.join(arg0);
        if is_executable_file(&candidate) {
            return Ok(candidate);
        }
        #[cfg(windows)]
        for ext in &pathext {
            let with_ext = dir.join(format!("{arg0}.{ext}"));
            if is_executable_file(&with_ext) {
                return Ok(with_ext);
            }
        }
    }
    Err(format!("grant program '{arg0}' not found in PATH"))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Spawn `argv` directly in a fresh PTY (never through a shell), with a cleared
/// environment populated strictly from `allowed_env`.
pub(crate) fn execute_grant_spawn(
    size: PtySize,
    resolved_program: &Path,
    argv: &[String],
    cwd_canon: &Path,
    allowed_env: &[(String, String)],
) -> Result<PreparedSpawn, String> {
    let pty_system = native_pty_system();
    let pair = open_pty_with_retry(pty_system.as_ref(), size)?;

    let mut command = CommandBuilder::new(resolved_program);
    for arg in argv.iter().skip(1) {
        command.arg(arg);
    }
    command.cwd(cwd_canon);
    command.env_clear();
    for (key, value) in allowed_env {
        command.env(key, value);
    }

    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| format!("failed to spawn grant command: {error}"))?;
    let killer = child.clone_killer();
    let writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(error) => {
            kill_and_reap_child(child);
            return Err(format!("failed to open pty writer: {error}"));
        }
    };
    let reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(error) => {
            kill_and_reap_child(child);
            return Err(format!("failed to open pty reader: {error}"));
        }
    };

    let slave_hold = SlaveHold::new(pair.slave);
    Ok(PreparedSpawn {
        master: pair.master,
        child,
        killer,
        writer,
        reader,
        slave_hold,
        command_str: argv.join(" "),
        cwd_str: cwd_canon.to_string_lossy().to_string(),
    })
}

/// Read bounded raw PTY bytes (control sequences intact) written to `pane_id`
/// at or after `start_offset`.
pub(crate) fn read_grant_scrollback(
    scrollback_dir: &Path,
    pane_id: &str,
    start_offset: u64,
    max_bytes: usize,
) -> (String, bool) {
    let path = scrollback_path(scrollback_dir, pane_id);
    let Ok(mut file) = File::open(&path) else {
        return (String::new(), false);
    };
    let Ok(meta) = file.metadata() else {
        return (String::new(), false);
    };
    let len = meta.len();
    let (seek_to, truncated) = if len < start_offset {
        // The 16 MiB scrollback cap rotated the file after the grant started.
        let cap_offset = len.saturating_sub(max_bytes as u64);
        (cap_offset, true)
    } else {
        let available = len - start_offset;
        if available > max_bytes as u64 {
            (len - max_bytes as u64, true)
        } else {
            (start_offset, false)
        }
    };
    if file.seek(SeekFrom::Start(seek_to)).is_err() {
        return (String::new(), truncated);
    }
    let mut data = Vec::new();
    if (&mut file)
        .take(max_bytes as u64)
        .read_to_end(&mut data)
        .is_err()
    {
        return (String::new(), truncated);
    }
    let start = utf8_boundary_at_or_after(&data, 0);
    (
        String::from_utf8_lossy(&data[start..]).to_string(),
        truncated,
    )
}

fn preview_grant_id(grant_raw: &Value) -> Option<String> {
    grant_raw
        .get("grant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| {
            id.chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect::<String>()
        })
}

struct VerifiedGrant {
    parsed: ExecutionGrant,
    cwd_canon: PathBuf,
    holder: String,
}

impl DaemonServer {
    fn commit_grant_receipt(
        &self,
        pane_id: &str,
        kind: &str,
        payload: &Value,
    ) -> Result<(), String> {
        // Roll back a partial append or failed sync before attempting a retry.
        self.ledger
            .lock()
            .map_err(|_| "ledger lock poisoned")?
            .commit_lease(pane_id, vec![(kind, payload.clone())], || Ok(()))
    }

    /// Never retry the command. Bound both the number of failed writes and
    /// the size of their payloads while storage is unavailable.
    fn grant_receipt(
        &self,
        pane_id: &str,
        kind: &'static str,
        payload: Value,
    ) -> Result<(), String> {
        if self.commit_grant_receipt(pane_id, kind, &payload).is_ok() {
            return Ok(());
        }
        let bytes = encoded_size(&payload)?;
        let mut pending = self
            .grants
            .pending_receipts
            .lock()
            .map_err(|_| "grant receipt lock poisoned")?;
        let queued = pending.len() < 128
            && pending
                .iter()
                .map(|r| r.bytes)
                .sum::<usize>()
                .saturating_add(bytes)
                <= MAX_FRAME_BYTES as usize;
        tracing::warn!(
            event = "grant_receipt_failed",
            kind,
            queued,
            "grant receipt persistence failed"
        );
        if queued {
            pending.push_back(GrantReceipt {
                pane_id: pane_id.to_string(),
                kind,
                payload,
                bytes,
            });
            Err(format!(
                "{kind} receipt pending, will retry while daemon runs"
            ))
        } else {
            Err(format!("{kind} receipt not saved, retry queue full"))
        }
    }

    pub(crate) fn retry_grant_receipts(&self) {
        if let Ok(mut pending) = self.grants.pending_receipts.lock() {
            pending.retain(|receipt| {
                self.commit_grant_receipt(&receipt.pane_id, receipt.kind, &receipt.payload)
                    .is_err()
            });
            if !pending.is_empty() {
                tracing::warn!(
                    event = "grant_receipt_pending",
                    count = pending.len(),
                    "unsaved grant receipts remain"
                );
            }
        }
    }

    fn ledger_grant_refused(
        &self,
        requested_pane: Option<&str>,
        grant_id: Option<&str>,
        reason: String,
    ) -> String {
        let target_key = requested_pane
            .filter(|pane_id| {
                self.lock_registry()
                    .map(|reg| reg.contains_pane(pane_id))
                    .unwrap_or(false)
            })
            .unwrap_or(GRANT_LEDGER_FALLBACK_KEY);
        let clip_reason: String = reason.chars().take(512).collect();
        match self.grant_receipt(
            target_key,
            "grant.refused",
            json!({
                "grant": grant_id,
                "reason": clip_reason,
            }),
        ) {
            Ok(()) => reason,
            Err(warning) => format!("{reason} ({warning})"),
        }
    }

    fn verify_grant_capability(
        &self,
        grant_raw: &Value,
        signature: &str,
    ) -> Result<VerifiedGrant, String> {
        if !grant_raw.is_object() {
            return Err("grant must be a JSON object".to_string());
        }
        let provided_sig = normalize_hmac_signature(signature)
            .ok_or_else(|| "grant signature must be a 64-character hex HMAC-SHA256".to_string())?;
        let canonical = canonical_json(grant_raw);
        let parsed: ExecutionGrant = serde_json::from_value(grant_raw.clone())
            .map_err(|error| format!("invalid grant payload: {error}"))?;

        let grant_id = validate_bounded_text(&parsed.grant, "grant", 128)?;
        if grant_id != parsed.grant || !grant_id.chars().all(|c| c.is_ascii_graphic()) {
            return Err("grant id must be printable ASCII with no whitespace".to_string());
        }
        let _ = validate_bounded_text(&parsed.mission, "mission", 128)?;
        let run_clean = validate_bounded_text(&parsed.run, "run", 48)?;
        if run_clean != parsed.run || !run_clean.chars().all(|c| c.is_ascii_graphic()) {
            return Err("grant run must be printable ASCII with no whitespace".to_string());
        }
        let holder = validate_holder(&format!("kranz:{run_clean}"))?;

        if parsed.argv.is_empty() || parsed.argv[0].is_empty() {
            return Err("grant argv must contain at least one non-empty element".to_string());
        }
        if parsed.argv.len() > 1024 || parsed.argv.iter().any(|a| a.contains('\0')) {
            return Err("grant argv exceeds bounds or contains NUL".to_string());
        }
        if parsed.env_allow.len() > 256
            || parsed
                .env_allow
                .iter()
                .any(|k| k.is_empty() || k.contains('=') || k.contains('\0'))
        {
            return Err("grant env_allow contains an invalid variable name".to_string());
        }

        let repo_path = Path::new(&parsed.repo);
        if !repo_path.is_absolute() {
            return Err("grant repo must be an absolute path".to_string());
        }
        let cwd_path = Path::new(&parsed.cwd);
        if !cwd_path.is_absolute() {
            return Err("grant cwd must be an absolute path".to_string());
        }
        let repo_canon = repo_path
            .canonicalize()
            .map_err(|error| format!("grant repo {}: {error}", repo_path.display()))?;
        if !repo_canon.is_dir() {
            return Err(format!(
                "grant repo {} is not a directory",
                repo_canon.display()
            ));
        }

        // Verify repo membership + HMAC signature BEFORE probing arbitrary cwd
        // paths or mutating the replay set.
        let key = self.grants.key_for_served_repo(&repo_canon)?;
        let expected_sig = hmac_sha256_hex(&key, canonical.as_bytes());
        if !constant_time_eq(&provided_sig, &expected_sig) {
            return Err("grant signature verification failed".to_string());
        }

        let now = now_millis();
        if parsed.issued_ms > parsed.expires_ms {
            return Err("grant issued_ms exceeds expires_ms".to_string());
        }
        if parsed.issued_ms > now.saturating_add(MAX_GRANT_CLOCK_SKEW_MS) {
            return Err("grant issued_ms is too far in the future".into());
        }
        if parsed.expires_ms - parsed.issued_ms > MAX_GRANT_TTL_MS {
            return Err("grant lifetime exceeds 24 hours".into());
        }
        if parsed.expires_ms <= now {
            return Err("grant has expired".to_string());
        }

        let cwd_canon = cwd_path
            .canonicalize()
            .map_err(|error| format!("grant cwd {}: {error}", cwd_path.display()))?;
        if !cwd_canon.is_dir() {
            return Err(format!(
                "grant cwd {} is not a directory",
                cwd_canon.display()
            ));
        }
        if !cwd_canon.starts_with(&repo_canon) {
            return Err(format!(
                "grant cwd {} escapes repo {}",
                cwd_canon.display(),
                repo_canon.display()
            ));
        }

        Ok(VerifiedGrant {
            parsed,
            cwd_canon,
            holder,
        })
    }

    pub(crate) fn handle_grant_exec(
        &self,
        grant_raw: Value,
        signature: &str,
        requested_pane: Option<&str>,
    ) -> Result<Value, String> {
        let grant_preview = preview_grant_id(&grant_raw);
        let verified = match self.verify_grant_capability(&grant_raw, signature) {
            Ok(v) => v,
            Err(error) => {
                return Err(self.ledger_grant_refused(
                    requested_pane,
                    grant_preview.as_deref(),
                    error,
                ));
            }
        };
        let grant_id = verified.parsed.grant.clone();
        self.execute_verified_grant(verified, requested_pane)
            .map_err(|error| self.ledger_grant_refused(requested_pane, Some(&grant_id), error))
    }

    fn execute_verified_grant(
        &self,
        verified: VerifiedGrant,
        requested_pane: Option<&str>,
    ) -> Result<Value, String> {
        let _lifecycle = self
            .grants
            .lifecycle
            .lock()
            .map_err(|_| "grant lifecycle lock poisoned")?;
        let VerifiedGrant {
            parsed,
            cwd_canon,
            holder,
        } = verified;

        // Pre-resolve the binary + filtered environment before burning the
        // single-use grant id or creating a pane.
        let config = self.effective_config();
        let (allowed_env, daemon_path) = build_grant_spawn_env(&config, &parsed.env_allow);
        let resolved_program =
            resolve_grant_program(&parsed.argv[0], &cwd_canon, daemon_path.as_deref())?;

        // Validate target pane preconditions before reserving the grant id.
        if let Some(target_id) = requested_pane {
            let kind = self
                .lock_registry()?
                .pane_kind(target_id)
                .ok_or_else(|| format!("pane not found: {target_id}"))?;
            if kind != PaneKind::Shell {
                return Err(format!("grant target pane {target_id} is not a shell pane"));
            }
            if self.lock_terminals()?.is_live_or_spawning(target_id) {
                return Err(format!(
                    "grant target pane {target_id} already has a live process"
                ));
            }
            let leases = self.lock_leases()?;
            if let Some(held) = leases.get(target_id) {
                if held.holder != holder {
                    return Err(format!(
                        "grant target pane {target_id} keyboard is held by {}",
                        held.holder
                    ));
                }
            }
        } else if self.lock_registry()?.panes.len() >= MAX_PANES {
            return Err(format!(
                "pane limit reached ({MAX_PANES}); close a pane before creating another"
            ));
        }

        // Single-use replay reservation (atomic after expiry prune).
        let now = now_millis();
        let terminal_id = self
            .grants
            .reserve_grant_id(&parsed.grant, parsed.expires_ms, now)?;

        let (created_pane, previous_active, pane_id, scrollback_start_offset) =
            if let Some(target_id) = requested_pane {
                let start_offset = fs::metadata(scrollback_path(&self.scrollback_dir, target_id))
                    .map(|m| m.len())
                    .unwrap_or(0);
                (None, None, target_id.to_owned(), start_offset)
            } else {
                let mut registry = self.lock_registry()?;
                if registry.panes.len() >= MAX_PANES {
                    return Err(format!(
                        "pane limit reached ({MAX_PANES}); close a pane before creating another"
                    ));
                }
                let previous = registry.active_pane_id.clone();
                let pane = registry.create_pane(Some(format!("grant:{}", parsed.grant)));
                let id = pane.id.clone();
                (Some(pane), previous, id, 0)
            };

        let mut newly_leased = None;
        let launch = (|| -> Result<_, String> {
            let size = {
                let mut terminals = self.lock_terminals()?;
                if terminals.is_live_or_spawning(&pane_id) {
                    return Err(format!(
                        "grant target pane {pane_id} already has a live process"
                    ));
                }
                terminals.spawning.insert(pane_id.clone());
                terminals
                    .sizes
                    .get(&pane_id)
                    .copied()
                    .unwrap_or_else(default_pty_size)
            };
            let in_flight = SpawnInFlight {
                server: self,
                pane_id: pane_id.clone(),
            };

            // Fail closed before starting any process. Persist lease ownership
            // and launch authorization together. The final receipt is separate
            // because an authorized command can still fail to spawn.
            let mut pending = self.prepare_workspace()?;
            let mut records = Vec::new();
            let existing = pending.leases.get(&pane_id);
            let (lease, owned, fresh) = if let Some(held) = existing {
                if held.holder != holder {
                    return Err(format!(
                        "grant target pane {pane_id} keyboard is held by {}",
                        held.holder
                    ));
                }
                let owned =
                    self.grants
                        .other_handle_owns(&pane_id, &terminal_id, held.generation)?;
                (held.clone(), owned.then_some(held.generation), None)
            } else {
                let generation = pending.next_lease_generation()?;
                records.push((
                    "lease.taken",
                    json!({
                        "holder": holder,
                        "force": false,
                        "generation": generation,
                        "grant": parsed.grant,
                    }),
                ));
                (
                    HeldLease::new(&holder, now, generation),
                    Some(generation),
                    Some(generation),
                )
            };
            records.push((
                "grant.authorized",
                json!({
                    "grant": parsed.grant,
                    "terminal_id": terminal_id,
                    "mission": parsed.mission,
                    "run": parsed.run,
                }),
            ));
            self.commit_lease(&mut pending, &pane_id, Some(lease), records)?;
            newly_leased = fresh;
            let control = self.pin_lease(&pane_id, &pending.leases)?;
            drop(pending);
            if parsed.expires_ms <= now_millis() {
                return Err("grant has expired before spawn".into());
            }
            let prepared = execute_grant_spawn(
                size,
                &resolved_program,
                &parsed.argv,
                &cwd_canon,
                &allowed_env,
            )?;
            let mut terminals = match self.lock_terminals() {
                Ok(t) => t,
                Err(error) => {
                    kill_and_reap_child(prepared.child);
                    return Err(error);
                }
            };
            if self.router.is_closed(&pane_id) || self.should_shutdown() {
                drop(terminals);
                kill_and_reap_child(prepared.child);
                return Err("grant spawn aborted: pane closed or daemon shutting down".to_string());
            }
            let pty_generation = terminals.commit_spawn(&pane_id, size, prepared);
            let term = Arc::new(GrantTerminal {
                terminal_id: terminal_id.clone(),
                pane_id: pane_id.clone(),
                grant_id: parsed.grant.clone(),
                generation: pty_generation,
                owned_lease: owned.map(|generation| (holder.clone(), generation)),
                scrollback_start_offset,
                exit_state: Mutex::new(GrantExitState::default()),
                exit_cvar: Condvar::new(),
            });
            self.grants.insert_terminal(Arc::clone(&term));
            // Close the fast-exit race if the child exited before insert_terminal.
            let (already_ended, exit_code, exit_signal) =
                terminals.generation_exit_snapshot(&pane_id, pty_generation);
            if already_ended {
                term.mark_exited(exit_code, exit_signal);
            }
            Ok((in_flight, control))
        })();
        let (_in_flight, _control) = match launch {
            Ok(guards) => guards,
            Err(mut error) => {
                if let Some(generation) = newly_leased {
                    if let Err(failure) = self.handle_release_lease(
                        &pane_id,
                        &holder,
                        "grant launch failed",
                        Some(generation),
                        None,
                    ) {
                        return Err(format!("{error} (failed to release {pane_id}: {failure})"));
                    }
                }
                if created_pane.is_some() {
                    self.rollback_created_pane(&pane_id, previous_active);
                    if self.persist().is_err() {
                        self.mark_dirty();
                        error.push_str(" (pane rollback persistence pending)");
                    }
                }
                return Err(error);
            }
        };

        // From here on the command has started. Never turn a persistence
        // failure into a refusal or withhold the live terminal handle.
        let mut warnings = Vec::new();
        if let Err(warning) = self.grant_receipt(
            &pane_id,
            "grant.exec",
            json!({
                "grant": parsed.grant,
                "mission": parsed.mission,
                "run": parsed.run,
                "terminal_id": terminal_id,
                "argv": parsed.argv,
                "cwd": cwd_canon.to_string_lossy(),
            }),
        ) {
            warnings.push(warning);
        }
        if self.persist().is_err() {
            self.mark_dirty();
            warnings.push("workspace save pending, will retry".to_string());
            tracing::warn!(
                event = "grant_workspace_pending",
                "grant started, workspace save pending"
            );
        }

        if let Some(pane) = created_pane {
            if self
                .lock_registry()
                .map(|r| r.contains_pane(&pane.id))
                .unwrap_or(false)
            {
                self.router.broadcast(&DaemonEvent::PaneCreated { pane });
            }
        }
        if newly_leased.is_some() {
            self.router.broadcast(&DaemonEvent::LeaseState {
                pane_id: pane_id.clone(),
                transition: LeaseTransition::Taken,
                generation: newly_leased,
                holder: Some(holder),
                since_ms: Some(now),
                note: None,
                why: None,
            });
        }

        let mut response = json!({
            "terminal_id": terminal_id,
            "pane_id": pane_id,
        });
        if !warnings.is_empty() {
            response["persistence_warning"] = json!(warnings.join(". "));
        }
        Ok(response)
    }

    pub(crate) fn handle_grant_output(&self, terminal_id: &str) -> Result<Value, String> {
        let term = self.grants.get_terminal(terminal_id)?;
        // Snapshot exit BEFORE reading scrollback so when `exit` is non-null,
        // every byte flushed before `emit_pane_ended` is already on disk.
        let exit = term.snapshot_exit();
        let (output, truncated) = read_grant_scrollback(
            &self.scrollback_dir,
            &term.pane_id,
            term.scrollback_start_offset,
            GRANT_OUTPUT_MAX_BYTES,
        );
        Ok(json!({
            "terminal_id": term.terminal_id,
            "pane_id": term.pane_id,
            "grant": term.grant_id,
            "output": output,
            "truncated": truncated,
            "exit": exit.clone(),
            "exit_status": exit,
        }))
    }

    pub(crate) fn handle_grant_wait(
        &self,
        terminal_id: &str,
        timeout_ms: Option<u64>,
        peer: Option<&TransportStream>,
    ) -> Result<Value, String> {
        let term = self.grants.get_terminal(terminal_id)?;
        let started = Instant::now();
        let deadline = timeout_ms.map(|ms| started + Duration::from_millis(ms));

        let mut state = term
            .exit_state
            .lock()
            .map_err(|_| "grant terminal lock poisoned".to_string())?;
        while !state.exited {
            if self.should_shutdown() {
                return Err("grant wait aborted: daemon shutting down".to_string());
            }
            if let Some(stream) = peer {
                if wait_peer_disconnected(stream) {
                    return Err(format!(
                        "grant wait aborted: client disconnected: {terminal_id}"
                    ));
                }
            }
            let slice = match deadline {
                Some(limit) => {
                    let now = Instant::now();
                    if now >= limit {
                        return Ok(json!({
                            "terminal_id": term.terminal_id,
                            "pane_id": term.pane_id,
                            "exited": false,
                            "timed_out": true,
                            "exit": Value::Null,
                            "exit_status": Value::Null,
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                        }));
                    }
                    (limit - now).min(GRANT_WAIT_SLICE)
                }
                None => GRANT_WAIT_SLICE,
            };
            let (guard, _) = term
                .exit_cvar
                .wait_timeout(state, slice)
                .map_err(|_| "grant terminal lock poisoned".to_string())?;
            state = guard;
        }
        let exit_val = state.to_exit_json();
        drop(state);

        Ok(json!({
            "terminal_id": term.terminal_id,
            "pane_id": term.pane_id,
            "exited": true,
            "timed_out": false,
            "exit": exit_val.clone(),
            "exit_status": exit_val,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        }))
    }

    /// Signal the grant's PTY generation (if still live) and wait up to
    /// `GRANT_REAP_WAIT_MAX` for the PTY reader thread to drain final output
    /// into scrollback and reap the child's exit status.
    fn kill_and_reap_grant_terminal(
        &self,
        term: &GrantTerminal,
    ) -> Result<(bool, bool, bool, Value), String> {
        let signalled = self
            .lock_terminals()?
            .kill_session_generation(&term.pane_id, term.generation);
        let deadline = Instant::now() + GRANT_REAP_WAIT_MAX;
        let mut state = term
            .exit_state
            .lock()
            .map_err(|_| "grant terminal lock poisoned".to_string())?;
        while !state.exited {
            if self.should_shutdown() {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let slice = (deadline - now).min(GRANT_WAIT_SLICE);
            let (guard, _) = term
                .exit_cvar
                .wait_timeout(state, slice)
                .map_err(|_| "grant terminal lock poisoned".to_string())?;
            state = guard;
        }
        if state.exited {
            Ok((true, true, signalled, state.to_exit_json()))
        } else {
            Ok((false, false, signalled, Value::Null))
        }
    }

    pub(crate) fn handle_grant_kill(&self, terminal_id: &str) -> Result<Value, String> {
        let term = self.grants.get_terminal(terminal_id)?;
        let (descendants_reaped, output_drained, signalled, exit_val) =
            self.kill_and_reap_grant_terminal(&term)?;
        Ok(json!({
            "terminal_id": term.terminal_id,
            "pane_id": term.pane_id,
            "killed": signalled,
            "already_exited": !signalled,
            "descendants_reaped": descendants_reaped,
            "output_drained": output_drained,
            "released": false,
            "exit": exit_val.clone(),
            "exit_status": exit_val,
        }))
    }

    pub(crate) fn handle_grant_release(&self, terminal_id: &str) -> Result<Value, String> {
        let _lifecycle = self
            .grants
            .lifecycle
            .lock()
            .map_err(|_| "grant lifecycle lock poisoned")?;
        // Keep `term` registered in `self.grants` while terminating and waiting
        // for the PTY reader thread's `notify_pane_exit`, then remove once.
        let term = self.grants.get_terminal(terminal_id)?;
        let (descendants_reaped, output_drained, _signalled, exit_val) =
            self.kill_and_reap_grant_terminal(&term)?;
        if !descendants_reaped {
            return Err("grant terminal is still exiting; retry release".into());
        }
        if let Some((holder, generation)) = &term.owned_lease {
            // A reused pane can have several unreleased handles. Only the
            // final one may hand back the original grant's keyboard.
            if !self
                .grants
                .other_handle_owns(&term.pane_id, terminal_id, *generation)?
                && self
                    .lock_leases()?
                    .get(&term.pane_id)
                    .is_some_and(|held| held.generation == *generation && held.holder == *holder)
            {
                // Recheck under the lease commit lock, protecting a takeover
                // between this snapshot and the durable release. Keep the
                // handle on failure so the caller can retry.
                self.handle_release_lease(
                    &term.pane_id,
                    holder,
                    "grant released",
                    Some(*generation),
                    None,
                )?;
            }
        }
        let _ = self.grants.remove_terminal(terminal_id)?;
        Ok(json!({
            "terminal_id": term.terminal_id,
            "pane_id": term.pane_id,
            "released": true,
            "descendants_reaped": descendants_reaped,
            "output_drained": output_drained,
            "exit": exit_val.clone(),
            "exit_status": exit_val,
        }))
    }
}
