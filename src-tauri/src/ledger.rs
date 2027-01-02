use super::*;

// ---------------------------------------------------------------------------
// Keyboard lease and session ledger (docs/design/keyboard-lease-and-ledger.md)
//
// Pure state, predicates, and the hash-chained ledger writer/verifier. The
// DaemonServer handlers call these; clients never re-derive the rules.
// ---------------------------------------------------------------------------

/// Per-pane hash-chained ledgers live here beside `agents/` and `scrollback/`.
/// Unlike those two, a ledger survives pane close: it is the audit record.
pub(crate) const LEDGER_DIR: &str = "ledger";
/// Inside the hash input so a record cannot be re-hashed under another
/// version (the same reasoning as Kranz's `kranz.event-log.v2\n`).
pub(crate) const LEDGER_HASH_PREFIX: &str = "sgian.ledger.v1\n";
pub(crate) const HOLDER_MAX_LEN: usize = 64;
pub(crate) const LEASE_NOTE_MAX_BYTES: usize = 4096;
pub(crate) const LEASE_WHY_MAX_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeasePolicy {
    /// An unheld pane accepts input from anyone; a held pane only from its holder.
    Open,
    /// Every write needs the lease.
    Required,
}

impl LeasePolicy {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "required" => Some(Self::Required),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Required => "required",
        }
    }
}

/// The held half of a pane's lease. Persisted verbatim in workspace.json.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct HeldLease {
    pub(crate) holder: String,
    pub(crate) since_ms: u64,
    #[serde(default)]
    pub(crate) writes: u64,
    #[serde(default)]
    pub(crate) bytes_typed: u64,
    #[serde(default)]
    pub(crate) refused_writes: u64,
    #[serde(default)]
    pub(crate) last_input_ms: Option<u64>,
    /// Monotonic per-workspace lease number. A command that names a
    /// generation is refused when the lease has changed hands since, so a
    /// previous holder's late write, answer or release cannot land on the
    /// current holder's session. 0 for leases persisted before generations.
    #[serde(default)]
    pub(crate) generation: u64,
    /// The reason given when the keyboard was taken, shown to everyone
    /// watching the pane while it is held. Absent for a take with no reason
    /// and for leases persisted before this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) why: Option<String>,
}

impl HeldLease {
    pub(crate) fn new(holder: &str, since_ms: u64, generation: u64) -> Self {
        Self {
            holder: holder.to_string(),
            since_ms,
            writes: 0,
            bytes_typed: 0,
            refused_writes: 0,
            last_input_ms: None,
            generation,
            why: None,
        }
    }
}

/// Wire shape of a pane's lease (snapshot `leases`, lease responses).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseInfo {
    pub pane_id: String,
    pub policy: String,
    pub holder: Option<String>,
    pub since_ms: Option<u64>,
    pub held_ms: Option<u64>,
    #[serde(default)]
    pub writes: u64,
    #[serde(default)]
    pub bytes_typed: u64,
    #[serde(default)]
    pub refused_writes: u64,
    #[serde(default)]
    pub last_input_ms: Option<u64>,
    /// The lease's generation (see `HeldLease::generation`); present while held.
    #[serde(default)]
    pub generation: Option<u64>,
    /// Why the holder took the keyboard, when it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

impl LeaseInfo {
    pub(crate) fn from_lease(
        pane_id: &str,
        policy: LeasePolicy,
        lease: Option<&HeldLease>,
        now_ms: u64,
    ) -> Self {
        Self {
            pane_id: pane_id.to_string(),
            policy: policy.as_str().to_string(),
            holder: lease.map(|held| held.holder.clone()),
            since_ms: lease.map(|held| held.since_ms),
            held_ms: lease.map(|held| now_ms.saturating_sub(held.since_ms)),
            writes: lease.map(|held| held.writes).unwrap_or(0),
            bytes_typed: lease.map(|held| held.bytes_typed).unwrap_or(0),
            refused_writes: lease.map(|held| held.refused_writes).unwrap_or(0),
            last_input_ms: lease.and_then(|held| held.last_input_ms),
            generation: lease.map(|held| held.generation),
            why: lease.and_then(|held| held.why.clone()),
        }
    }
}

/// Refuse a command that names a lease generation which is no longer the
/// pane's current one (or names one while the pane is unheld).
pub(crate) fn check_generation(
    lease: Option<&HeldLease>,
    generation: Option<u64>,
) -> Result<(), String> {
    match (generation, lease) {
        (None, _) => Ok(()),
        (Some(wanted), Some(held)) if held.generation == wanted => Ok(()),
        (Some(wanted), Some(held)) => Err(format!(
            "stale lease: generation {wanted} is no longer current (now {} held by {})",
            held.generation, held.holder
        )),
        (Some(wanted), None) => Err(format!(
            "stale lease: generation {wanted} is no longer current (pane is unheld)"
        )),
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LeaseTransition {
    Taken,
    Released,
    Revoked,
}

/// Holder labels are operator text that ends up in ledgers, status lines and
/// error messages: short, printable ASCII, no whitespace.
pub(crate) fn validate_holder(raw: &str) -> Result<String, String> {
    let holder = raw.trim();
    if holder.is_empty() {
        return Err("holder must not be blank".to_string());
    }
    if holder.len() > HOLDER_MAX_LEN {
        return Err(format!("holder is longer than {HOLDER_MAX_LEN} bytes"));
    }
    if !holder.chars().all(|c| c.is_ascii_graphic()) {
        return Err("holder must be printable ASCII with no whitespace".to_string());
    }
    Ok(holder.to_string())
}

/// Notes and reasons: trimmed, bounded, free text (newlines and tabs allowed,
/// other control characters are not).
pub(crate) fn validate_bounded_text(raw: &str, what: &str, max: usize) -> Result<String, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(format!("{what} must not be empty"));
    }
    if text.len() > max {
        return Err(format!("{what} is longer than {max} bytes"));
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(format!("{what} must not contain control characters"));
    }
    Ok(text.to_string())
}

/// What a permitted `take` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TakeOutcome {
    Fresh,
    AlreadyHeld,
    Revoking { previous: String },
}

pub(crate) fn can_take(
    lease: Option<&HeldLease>,
    holder: &str,
    force: bool,
    why: Option<&str>,
) -> Result<TakeOutcome, String> {
    match lease {
        None => Ok(TakeOutcome::Fresh),
        Some(held) if held.holder == holder => Ok(TakeOutcome::AlreadyHeld),
        Some(held) => {
            if !force {
                return Err(format!(
                    "pane keyboard is held by {}; use --force --why REASON to revoke it",
                    held.holder
                ));
            }
            if why.map(str::trim).unwrap_or("").is_empty() {
                return Err("--force requires --why REASON".to_string());
            }
            Ok(TakeOutcome::Revoking {
                previous: held.holder.clone(),
            })
        }
    }
}

pub(crate) fn can_release(lease: Option<&HeldLease>, holder: &str) -> Result<(), String> {
    match lease {
        None => Err("pane keyboard is not held".to_string()),
        Some(held) if held.holder == holder => Ok(()),
        Some(held) => Err(format!(
            "pane keyboard is held by {}, not {holder}",
            held.holder
        )),
    }
}

pub(crate) fn can_write(
    policy: LeasePolicy,
    lease: Option<&HeldLease>,
    holder: Option<&str>,
) -> Result<(), String> {
    match (policy, lease) {
        (_, Some(held)) => {
            if holder == Some(held.holder.as_str()) {
                Ok(())
            } else {
                Err(format!("pane keyboard is held by {}", held.holder))
            }
        }
        (LeasePolicy::Open, None) => Ok(()),
        (LeasePolicy::Required, None) => {
            Err("pane keyboard is unheld and lease_policy is required; take it first".to_string())
        }
    }
}

/// One ledger line. `h` chains over everything else in the record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct LedgerRecord {
    pub(crate) seq: u64,
    pub(crate) ts_ms: u64,
    pub(crate) pane_id: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) payload: Value,
    pub(crate) prev: String,
    pub(crate) h: String,
}

pub(crate) fn ledger_path(dir: &Path, pane_id: &str) -> PathBuf {
    dir.join(format!("{pane_id}.jsonl"))
}

/// Sorted-key, whitespace-free JSON: the same bytes regardless of the
/// serializer's map ordering feature or the caller's field order.
pub(crate) fn canonical_json(value: &Value) -> String {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    sorted.to_string()
}

pub(crate) fn ledger_hash(prev: &str, body: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(LEDGER_HASH_PREFIX.as_bytes());
    hasher.update(prev.as_bytes());
    hasher.update(b"\n");
    hasher.update(body.as_bytes());
    hex_encode(&hasher.finalize())
}

/// The hashed body: the record without `h`, canonicalized.
pub(crate) fn ledger_body(record: &LedgerRecord) -> String {
    let mut value = serde_json::to_value(record).unwrap_or(Value::Null);
    if let Value::Object(ref mut map) = value {
        map.remove("h");
    }
    canonical_json(&value)
}

/// The chain head `(seq, h)` from a ledger's last non-blank line;
/// `(0, "")` for a missing or empty ledger.
pub(crate) fn ledger_head(path: &Path) -> Result<(u64, String), String> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((0, String::new()))
        }
        Err(error) => return Err(format!("failed to read ledger {}: {error}", path.display())),
    };
    // A failed write can leave valid JSON without its final delimiter.
    // Appending a new line to that prefix would concatenate two records.
    if !data.is_empty() && !data.ends_with('\n') {
        return Err(format!("ledger {} has an incomplete tail", path.display()));
    }
    match data.lines().rev().find(|line| !line.trim().is_empty()) {
        None => Ok((0, String::new())),
        Some(line) => {
            let record: LedgerRecord = serde_json::from_str(line).map_err(|error| {
                format!("ledger {} tail is unreadable: {error}", path.display())
            })?;
            Ok((record.seq, record.h))
        }
    }
}

/// One workspace's ledger writer: the directory plus cached chain heads,
/// shared by the daemon handlers (lease events, durable) and the output
/// router (attention transitions and pane ends, best-effort). A LEAF lock:
/// it never acquires any other lock. Lease transitions hold the persistence
/// and lease guards while committing a group of ledger entries.
pub(crate) struct LedgerSink {
    pub(crate) dir: PathBuf,
    pub(crate) heads: HashMap<String, (u64, String)>,
    #[cfg(test)]
    pub(crate) fail_sync_kind: Option<&'static str>,
}

impl LedgerSink {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            heads: HashMap::new(),
            #[cfg(test)]
            fail_sync_kind: None,
        }
    }

    pub(crate) fn record(
        &mut self,
        pane_id: &str,
        kind: &str,
        payload: Value,
        durable: bool,
    ) -> Result<LedgerRecord, String> {
        self.commit_records(pane_id, [(kind, payload)], durable, || Ok(()))
    }

    /// Force-take appends two lines. Keep them in one transaction so neither
    /// can be interleaved with output, or left committed on its own. A failed
    /// append, sync or workspace replacement rolls back only this new suffix.
    pub(crate) fn commit_lease(
        &mut self,
        pane_id: &str,
        records: Vec<(&str, Value)>,
        save_workspace: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        self.commit_records(pane_id, records, true, save_workspace)
            .map(|_| ())
    }

    /// Even a failed write or sync may leave bytes in the file. Every
    /// producer must roll those bytes back before reusing the cached head.
    fn commit_records<'a>(
        &mut self,
        pane_id: &str,
        records: impl IntoIterator<Item = (&'a str, Value)>,
        durable: bool,
        save_workspace: impl FnOnce() -> Result<(), String>,
    ) -> Result<LedgerRecord, String> {
        let path = ledger_path(&self.dir, pane_id);
        let mut head = match self.heads.get(pane_id) {
            Some(head) => head.clone(),
            None => ledger_head(&path)?,
        };
        let new_chain = head.0 == 0;
        #[cfg(test)]
        let mut fail_sync = false;
        let mut bytes = Vec::new();
        let mut last = None;
        for (kind, payload) in records {
            #[cfg(test)]
            {
                fail_sync |= self.fail_sync_kind == Some(kind);
            }
            let record = next_record(pane_id, kind, payload, head);
            serde_json::to_writer(&mut bytes, &record)
                .map_err(|error| format!("failed to encode ledger record: {error}"))?;
            bytes.push(b'\n');
            head = (record.seq, record.h.clone());
            last = Some(record);
        }
        let last = last.ok_or("empty ledger transaction")?;
        // The ledger lock excludes concurrent appends. Use a writable
        // handle so Windows can truncate an uncommitted suffix on error.
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(false)
            .create(new_chain)
            .private_mode()
            .open(&path)
            .map_err(|error| format!("failed to open ledger {}: {error}", path.display()))?;
        let offset = file
            .seek(SeekFrom::End(0))
            .map_err(|error| format!("failed to read ledger length: {error}"))?;
        if offset == 0 && !new_chain {
            return Err("ledger was truncated before append".into());
        }
        let result = file
            .write_all(&bytes)
            .and_then(|_| {
                if !durable {
                    return Ok(());
                }
                #[cfg(test)]
                if fail_sync {
                    return Err(std::io::Error::other("test sync failure"));
                }
                file.sync_all()
            })
            .map_err(|error| format!("failed to append ledger {}: {error}", path.display()))
            .and_then(|_| save_workspace());
        if let Err(error) = result {
            if let Err(rollback) = file.set_len(offset).and_then(|_| file.sync_all()) {
                self.heads.remove(pane_id);
                return Err(format!("{error}, ledger rollback failed: {rollback}"));
            }
            return Err(error);
        }
        self.heads.insert(pane_id.to_string(), head);
        Ok(last)
    }
}

fn next_record(
    pane_id: &str,
    kind: &str,
    payload: Value,
    (seq, prev): (u64, String),
) -> LedgerRecord {
    let mut record = LedgerRecord {
        seq: seq.saturating_add(1),
        ts_ms: now_millis(),
        pane_id: pane_id.to_string(),
        kind: kind.to_string(),
        payload,
        prev,
        h: String::new(),
    };
    record.h = ledger_hash(&record.prev, &ledger_body(&record));
    record
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct LedgerSummary {
    pub(crate) records: u64,
    pub(crate) head: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct LedgerBreak {
    pub(crate) line: usize,
    pub(crate) seq: Option<u64>,
    pub(crate) reason: String,
}

impl LedgerBreak {
    pub(crate) fn describe(&self, pane_id: &str) -> String {
        let seq = self.seq.map(|n| format!(" (seq {n})")).unwrap_or_default();
        format!(
            "ledger break in {pane_id} at line {}{seq}: {}",
            self.line, self.reason
        )
    }
}

impl LedgerSummary {
    /// Both the file reader and the remote client advance their own chain.
    fn accept(&mut self, record: &LedgerRecord, line: usize) -> Result<(), LedgerBreak> {
        let expected_seq = self.records.saturating_add(1);
        let broken = |reason| LedgerBreak {
            line,
            seq: Some(record.seq),
            reason,
        };
        if record.seq != expected_seq {
            return Err(broken(format!(
                "sequence {} where {expected_seq} was expected",
                record.seq
            )));
        }
        if record.prev != self.head {
            return Err(broken(
                "prev hash does not match the previous record".into(),
            ));
        }
        let expected_hash = ledger_hash(&record.prev, &ledger_body(record));
        if !constant_time_eq(&expected_hash, &record.h) {
            return Err(broken("record hash mismatch (content altered)".into()));
        }
        self.head.clone_from(&record.h);
        self.records = expected_seq;
        Ok(())
    }

    pub(crate) fn verify_items(
        &mut self,
        items: &[Value],
        pane_id: Option<&str>,
    ) -> Result<(), LedgerBreak> {
        for item in items {
            let line = self.records as usize + 1;
            let record: LedgerRecord =
                serde_json::from_value(item.clone()).map_err(|error| LedgerBreak {
                    line,
                    seq: None,
                    reason: format!("unparseable record: {error}"),
                })?;
            if pane_id.is_some_and(|pane| record.pane_id != pane) {
                return Err(LedgerBreak {
                    line,
                    seq: Some(record.seq),
                    reason: "unexpected pane id".into(),
                });
            }
            self.accept(&record, line)?;
        }
        Ok(())
    }
}

/// Byte offsets into one append-only snapshot. Concurrent appends are ignored.
/// Continuation pages carry records only, never an unverified chain summary.
#[derive(Debug, Clone, Default, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct LedgerCursor {
    pub(crate) offset: u64,
    pub(crate) end: u64,
}

pub(crate) struct LedgerPage {
    pub(crate) summary: LedgerSummary,
    pub(crate) items: Vec<Value>,
    pub(crate) next: Option<LedgerCursor>,
}

pub(crate) const LEDGER_PAGE_BYTES: usize = 512 * 1024;
pub(crate) const LEDGER_FRAME_BUDGET: usize = MAX_FRAME_BYTES as usize - 4096;

/// With a zero budget this runs as a streaming local verification only.
/// The first IPC call verifies the whole chain while keeping just one page.
/// Later calls seek directly to the next record in the captured byte range.
pub(crate) fn scan_ledger(
    path: &Path,
    cursor: LedgerCursor,
    budget: usize,
) -> Result<LedgerPage, LedgerBreak> {
    let invalid = |reason: &str| LedgerBreak {
        line: 0,
        seq: None,
        reason: reason.into(),
    };
    let io_error = |error| invalid(&format!("cannot read ledger: {error}"));
    let mut file = File::open(path).map_err(io_error)?;
    let length = file.metadata().map_err(io_error)?.len();
    let first = cursor == LedgerCursor::default();
    let end = if first { length } else { cursor.end };
    if !first {
        if cursor.offset == 0 || cursor.offset >= end || end > length {
            return Err(invalid("invalid ledger cursor or truncated file"));
        }
        file.seek(SeekFrom::Start(cursor.offset - 1))
            .map_err(io_error)?;
        let mut boundary = [0u8; 1];
        file.read_exact(&mut boundary).map_err(io_error)?;
        if boundary[0] != b'\n' {
            return Err(invalid("ledger cursor is not at a record boundary"));
        }
    }
    let mut reader = BufReader::new(file.take(end - cursor.offset));
    let mut page = LedgerPage {
        summary: LedgerSummary::default(),
        items: Vec::new(),
        next: None,
    };
    let mut offset = cursor.offset;
    let mut used = 0;
    let mut line = String::new();
    let mut line_no = 0;
    while offset < end {
        line.clear();
        line_no += 1;
        let bytes = (&mut reader)
            .take(MAX_FRAME_BYTES + 1)
            .read_line(&mut line)
            .map_err(io_error)?;
        if bytes == 0 || bytes as u64 > MAX_FRAME_BYTES {
            return Err(LedgerBreak {
                line: line_no,
                seq: None,
                reason: "truncated or oversized ledger line".into(),
            });
        }
        let start = offset;
        offset += bytes as u64;
        if line.trim().is_empty() {
            continue;
        }
        let record: LedgerRecord = serde_json::from_str(&line).map_err(|error| LedgerBreak {
            line: line_no,
            seq: None,
            reason: format!("unparseable record: {error}"),
        })?;
        if first {
            page.summary.accept(&record, line_no)?;
        }
        if budget > 0 && page.next.is_none() {
            let encoded =
                serde_json::to_vec(&record).map_err(|_| invalid("cannot encode ledger record"))?;
            let size = encoded.len() + 1;
            if size > LEDGER_FRAME_BUDGET {
                return Err(invalid("single ledger record exceeds the IPC frame budget"));
            }
            if !page.items.is_empty() && used + size > budget {
                page.next = Some(LedgerCursor { offset: start, end });
                if !first {
                    break;
                }
            } else {
                used += size;
                page.items.push(json!(record));
            }
        }
    }
    Ok(page)
}

/// Walk a ledger and report its first break. To detect tail truncation, pin
/// the head from a prior run.
pub(crate) fn ledger_verify(path: &Path) -> Result<LedgerSummary, LedgerBreak> {
    Ok(scan_ledger(path, LedgerCursor::default(), 0)?.summary)
}

#[cfg(all(test, unix))]
pub(crate) fn ledger_verify_records(items: &[Value]) -> Result<LedgerSummary, LedgerBreak> {
    let mut summary = LedgerSummary::default();
    summary.verify_items(items, None)?;
    Ok(summary)
}

fn read_ledger_row(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
) -> Result<(u64, Option<Value>), String> {
    line.clear();
    let n = reader
        .take(MAX_FRAME_BYTES + 1)
        .read_until(b'\n', line)
        .map_err(|e| format!("cannot read ledger: {e}"))?;
    if n == 0 || n as u64 > MAX_FRAME_BYTES {
        return Err("truncated or oversized ledger line".into());
    }
    Ok((n as u64, serde_json::from_slice(line).ok()))
}

/// Ordinary listing tolerates torn records, unlike verification. Pin the
/// first call's byte range and keep at most one response page in memory.
/// A tail limit is applied once. Cache offsets for small tails and count
/// the records to skip for large tails so a caller cannot size allocations.
pub(crate) fn list_ledger_page(
    path: &Path,
    pane_id: &str,
    cursor: LedgerCursor,
    limit: usize,
    budget: usize,
) -> Result<Value, String> {
    let first = cursor == LedgerCursor::default();
    let io_error = |e| format!("cannot read ledger: {e}");
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if first && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"pane_id": pane_id, "records": []}));
        }
        Err(e) => return Err(io_error(e)),
    };
    let len = file.metadata().map_err(io_error)?.len();
    let end = if first { len } else { cursor.end };
    let mut start = cursor.offset;
    if !first {
        if start == 0 || start >= end || end > len {
            return Err("invalid ledger cursor or truncated file".into());
        }
        file.seek(SeekFrom::Start(start - 1)).map_err(io_error)?;
        let mut boundary = [0u8; 1];
        file.read_exact(&mut boundary).map_err(io_error)?;
        if boundary[0] != b'\n' {
            return Err("ledger cursor is not at a record boundary".into());
        }
    }
    let mut line = Vec::new();
    let mut skip = 0;
    if first && limit > 0 {
        const MAX_OFFSETS: usize = 1024;
        let mut starts = std::collections::VecDeque::new();
        let mut valid = 0usize;
        let mut reader = BufReader::new(file.take(end));
        let mut at = 0;
        while at < end {
            let (n, record) = read_ledger_row(&mut reader, &mut line)?;
            if record.is_some() && limit <= MAX_OFFSETS {
                if starts.len() == limit {
                    starts.pop_front();
                }
                starts.push_back(at);
            } else if record.is_some() {
                valid += 1;
            }
            at += n;
        }
        if limit <= MAX_OFFSETS {
            start = starts.front().copied().unwrap_or(end);
        } else {
            skip = valid.saturating_sub(limit);
        }
        file = reader.into_inner().into_inner();
        file.seek(SeekFrom::Start(start)).map_err(io_error)?;
    }

    let mut reader = BufReader::new(file.take(end - start));
    let mut records = Vec::new();
    let mut used = 0;
    let mut response = json!({"pane_id":pane_id});
    while start < end {
        let (n, record) = read_ledger_row(&mut reader, &mut line)?;
        if let Some(record) = record {
            if skip > 0 {
                skip -= 1;
                start += n;
                continue;
            }
            let size = encoded_size(&record)? + 1;
            if size > LEDGER_FRAME_BUDGET {
                return Err("single ledger record exceeds the IPC frame budget".into());
            }
            if !records.is_empty() && used + size > budget {
                response["next"] = json!(LedgerCursor { offset: start, end });
                response["truncated"] = json!(true);
                break;
            }
            used += size;
            records.push(record);
        }
        start += n;
    }
    response["records"] = Value::Array(records);
    Ok(response)
}

/// The unsent part of a project's chronological tail. Offsets point to
/// lines in append-only files. No payloads or client-selected paths are
/// stored by the daemon between requests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ProjectLedgerCursor {
    pub(crate) total: usize,
    pub(crate) remaining: Vec<(String, u64)>,
}

pub(crate) fn project_ledger_limit(limit: usize) -> usize {
    match limit {
        0 => PROJECT_LEDGER_DEFAULT_LIMIT,
        n => n.min(PROJECT_LEDGER_MAX_LIMIT),
    }
}

/// Capture all lengths under the writer lock, then scan without blocking
/// appends. Keep the newest `limit` positions, never whole member ledgers.
/// Timestamps can move backwards, so a per-file tail is insufficient.
fn project_ledger_tail(
    sink: &Mutex<LedgerSink>,
    keys: &[String],
    limit: usize,
) -> Result<ProjectLedgerCursor, String> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    let io_error = |e| format!("cannot read project ledger: {e}");
    let mut files = Vec::new();
    {
        let writer = sink.lock().map_err(|_| "ledger lock poisoned")?;
        for key in keys {
            let path = ledger_path(&writer.dir, key);
            match fs::metadata(&path) {
                Ok(info) => files.push((key, path, info.len())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io_error(e)),
            }
        }
    }
    let mut total = 0;
    let mut tail = BinaryHeap::new();
    let mut line = Vec::new();
    for (key, path, end) in files {
        let mut input = BufReader::new(File::open(path).map_err(io_error)?.take(end));
        let mut offset = 0;
        while offset < end {
            let (size, row) = read_ledger_row(&mut input, &mut line)?;
            if let Some(row) = row {
                total += 1;
                tail.push(Reverse((
                    row["ts_ms"].as_u64().unwrap_or_default(),
                    key,
                    row["seq"].as_u64().unwrap_or_default(),
                    offset,
                )));
                if tail.len() > limit {
                    tail.pop();
                }
            }
            offset += size;
        }
    }
    let remaining = tail
        .into_sorted_vec()
        .into_iter()
        .rev()
        .map(|Reverse((_, key, _, offset))| (key.clone(), offset))
        .collect();
    Ok(ProjectLedgerCursor { total, remaining })
}

pub(crate) fn project_ledger_page(
    sink: &Mutex<LedgerSink>,
    name: &str,
    keys: &[String],
    limit: usize,
    page: Option<ProjectLedgerCursor>,
) -> Result<Value, String> {
    let limit = project_ledger_limit(limit);
    let mut cursor = match page {
        None => project_ledger_tail(sink, keys, limit)?,
        Some(cursor) => {
            // Untrusted cursors cannot select another project's files.
            if cursor.remaining.is_empty()
                || cursor.remaining.len() >= cursor.total.min(limit)
                || cursor.remaining.iter().any(|(key, _)| !keys.contains(key))
            {
                return Err("invalid project ledger cursor or changed membership".into());
            }
            cursor
        }
    };

    let dir = sink.lock().map_err(|_| "ledger lock poisoned")?.dir.clone();
    let io_error = |e| format!("cannot read project ledger: {e}");
    let mut records = Vec::new();
    let mut line = Vec::new();
    // Reserve room for the entire cursor. It only shrinks as we read.
    let mut available = LEDGER_FRAME_BUDGET.saturating_sub(encoded_size(&cursor)?);
    for (key, offset) in &cursor.remaining {
        let mut file = File::open(ledger_path(&dir, key)).map_err(io_error)?;
        if *offset > 0 {
            file.seek(SeekFrom::Start(offset - 1)).map_err(io_error)?;
            let mut boundary = [0u8; 1];
            file.read_exact(&mut boundary).map_err(io_error)?;
            if boundary[0] != b'\n' {
                return Err("project ledger cursor is not at a record boundary".into());
            }
        }
        let (_, row) = read_ledger_row(&mut BufReader::new(file), &mut line)?;
        let row = row.ok_or("invalid record in project ledger snapshot")?;
        let size = encoded_size(&row)? + 1;
        if size > available {
            if records.is_empty() {
                return Err("single project ledger record exceeds the IPC frame budget".into());
            }
            break;
        }
        available -= size;
        records.push(row);
    }
    let mut result = json!({"project": name, "total": cursor.total});
    if records.len() < cursor.remaining.len() {
        cursor.remaining.drain(..records.len());
        result["next"] = json!(cursor);
        result["truncated"] = json!(true);
    }
    result["records"] = Value::Array(records);
    Ok(result)
}

/// The last `limit` records (0 = all) as raw JSON values; unparseable lines
/// are skipped so a torn tail still lists what came before it.
pub(crate) fn read_ledger_tail(path: &Path, limit: usize) -> Vec<Value> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut records = std::collections::VecDeque::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if let Ok(record) = serde_json::from_str::<Value>(&line) {
            if limit != 0 && records.len() == limit {
                records.pop_front();
            }
            records.push_back(record);
        }
    }
    records.into()
}
