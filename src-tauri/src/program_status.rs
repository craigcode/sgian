//! The Program Status Protocol (OSC 7501): a program in a pane reports what it
//! is doing (idle, working, blocked on the user, done, failed) instead of the
//! daemon guessing from the screen. Spec, revision 0.4:
//! <https://www.superlogical.com/rex/docs/build/program-status>. Rex, Herdr and
//! Orca read the same sequence.
//!
//! Everything in a report is untrusted pane output. Parsing applies the spec's
//! limits and refuses the whole report on any breach, before any record is
//! touched.

use crate::ssm::base64_decode;
use crate::{AgentAttention, AgentStatusNote};
use std::collections::HashMap;

/// The reply to a feature-detection query (`OSC 7501 ; ? ST`). It lists only
/// what the spec fixes, and contains nothing from any report.
pub(crate) const PROBE_REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

const MAX_SEQUENCE_BYTES: usize = 4096;
const MAX_KEY_BYTES: usize = 16;
const MAX_MSG_ENCODED: usize = 2732;
const MAX_MSG_DECODED: usize = 2048;
const MAX_TITLE_ENCODED: usize = 256;
const MAX_TITLE_DECODED: usize = 192;
const MAX_APP_BYTES: usize = 32;
const MAX_ID_BYTES: usize = 128;
const MAX_ID_SEGMENT: usize = 32;
const MAX_ID_DEPTH: usize = 8;
/// The spec allows 256 records per terminal and requires at least 64.
const MAX_RECORDS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl ProgramState {
    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "idle" => Self::Idle,
            "working" => Self::Working,
            "done" => Self::Done,
            "blocked" => Self::Blocked,
            "error" => Self::Error,
            _ => return None,
        })
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
        }
    }

    /// Which record speaks for the pane: blocked, then working, then the rest.
    fn rank(self) -> u8 {
        match self {
            Self::Blocked => 2,
            Self::Working => 1,
            _ => 0,
        }
    }

    /// `working` and `blocked` end with the process or the next shell prompt;
    /// the rest survive both.
    fn is_transient(self) -> bool {
        matches!(self, Self::Working | Self::Blocked)
    }
}

/// One stored record: exactly the keys of the last report for its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramRecord {
    pub(crate) state: ProgramState,
    /// `permission`, `question` or `auth`; only kept with `blocked`.
    pub(crate) kind: Option<String>,
    pub(crate) app: Option<String>,
    pub(crate) msg: Option<String>,
    pub(crate) title: Option<String>,
    /// 0 to 100; only kept with `working` or `blocked`. Absent means the
    /// program is busy with no percentage to report.
    pub(crate) progress: Option<u8>,
    touched: u64,
}

/// A parsed sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProgramReport {
    /// `OSC 7501 ; ? ST`.
    Probe,
    /// A state report for `id` (`None` is the root record).
    Set {
        id: Option<String>,
        record: ProgramRecord,
    },
    /// `state=clear`: the record and everything beneath it, or every record.
    Clear { id: Option<String> },
}

/// What the pane model's callback saw, in order, for the router to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProgramEvent {
    Report(ProgramReport),
    /// OSC 133 `A`: a new shell prompt began.
    Prompt,
    /// `ESC c` (RIS): a full reset removes every record. A soft reset
    /// (`DECSTR`) does not.
    FullReset,
}

/// Turn one OSC's parameters (split on `;` by the terminal parser) into an
/// event, or `None` when it is not ours or the report must be ignored.
pub(crate) fn event_from_osc(params: &[&[u8]]) -> Option<ProgramEvent> {
    match params {
        [b"7501", rest @ ..] => parse_report(rest).map(ProgramEvent::Report),
        [b"133", mark, ..] if mark.first() == Some(&b'A') => Some(ProgramEvent::Prompt),
        _ => None,
    }
}

/// Parse the body of an OSC 7501 sequence (everything after `7501;`). The
/// value grammar has no `;`, so a body the parser split further is malformed.
pub(crate) fn parse_report(body: &[&[u8]]) -> Option<ProgramReport> {
    let [body] = body else {
        return None;
    };
    // `OSC 7501 ;` plus the body plus `ST` must fit the sequence cap.
    if body.len() + 9 > MAX_SEQUENCE_BYTES {
        return None;
    }
    let body = std::str::from_utf8(body).ok()?;
    if body.trim() == "?" {
        return Some(ProgramReport::Probe);
    }
    let mut pairs: HashMap<&str, &str> = HashMap::new();
    for pair in body.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase()) {
            continue;
        }
        if key.len() > MAX_KEY_BYTES {
            return None;
        }
        if !value.bytes().all(is_value_byte) {
            continue;
        }
        pairs.insert(key, value);
    }

    let id = match pairs.get("id") {
        Some(id) => Some(valid_id(id)?.to_string()),
        None => None,
    };
    let state = *pairs.get("state")?;
    if state == "clear" {
        return Some(ProgramReport::Clear { id });
    }
    let state = ProgramState::parse(state)?;
    let msg = decode_text(pairs.get("msg"), MAX_MSG_ENCODED, MAX_MSG_DECODED)?;
    let title = decode_text(pairs.get("title"), MAX_TITLE_ENCODED, MAX_TITLE_DECODED)?;
    let app = pairs
        .get("app")
        .filter(|app| (1..=MAX_APP_BYTES).contains(&app.len()) && app.bytes().all(is_name_byte))
        .map(|app| app.to_string());
    let kind = pairs
        .get("kind")
        .filter(|_| state == ProgramState::Blocked)
        .filter(|kind| matches!(**kind, "permission" | "question" | "auth"))
        .map(|kind| kind.to_string());
    // Anything but an integer from 0 to 100 is treated as absent, and the rest
    // of the report still stands.
    let progress = pairs
        .get("progress")
        .filter(|_| state.is_transient())
        .filter(|raw| (1..=3).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|raw| raw.parse::<u8>().ok())
        .filter(|value| *value <= 100);
    Some(ProgramReport::Set {
        id,
        record: ProgramRecord {
            state,
            kind,
            app,
            msg,
            title,
            progress,
            touched: 0,
        },
    })
}

fn is_value_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-')
}

fn valid_id(id: &str) -> Option<&str> {
    let segments: Vec<&str> = id.split('/').collect();
    let ok = id.len() <= MAX_ID_BYTES
        && segments.len() <= MAX_ID_DEPTH
        && segments.iter().all(|segment| {
            (1..=MAX_ID_SEGMENT).contains(&segment.len()) && segment.bytes().all(is_name_byte)
        });
    ok.then_some(id)
}

/// Decode a base64 free-text value. `Some(None)` when absent; `None` refuses
/// the whole report (too long, bad base64, not UTF-8, or a control character).
fn decode_text(
    raw: Option<&&str>,
    max_encoded: usize,
    max_decoded: usize,
) -> Option<Option<String>> {
    let Some(raw) = raw else {
        return Some(None);
    };
    if raw.len() > max_encoded {
        return None;
    }
    let mut padded = raw.trim_end_matches('=').to_string();
    if padded.len() % 4 == 1 {
        return None;
    }
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    let bytes = base64_decode(&padded).ok()?;
    if bytes.len() > max_decoded {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(Some(text))
}

/// The records one pane holds. The root record has the empty id.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProgramRecords {
    records: HashMap<String, ProgramRecord>,
    clock: u64,
}

/// What the records say about the pane as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramSummary {
    pub(crate) attention: AgentAttention,
    pub(crate) app: Option<String>,
}

impl ProgramRecords {
    pub(crate) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub(crate) fn apply(&mut self, report: ProgramReport) {
        match report {
            ProgramReport::Probe => {}
            ProgramReport::Clear { id: None } => self.records.clear(),
            ProgramReport::Clear { id: Some(id) } => {
                let below = format!("{id}/");
                self.records
                    .retain(|key, _| key != &id && !key.starts_with(&below));
            }
            ProgramReport::Set { id, mut record } => {
                let id = id.unwrap_or_default();
                self.clock += 1;
                record.touched = self.clock;
                if !self.records.contains_key(&id) && self.records.len() >= MAX_RECORDS {
                    if let Some(oldest) = self
                        .records
                        .iter()
                        .min_by_key(|(_, record)| record.touched)
                        .map(|(key, _)| key.clone())
                    {
                        self.records.remove(&oldest);
                    }
                }
                self.records.insert(id, record);
            }
        }
    }

    /// The process ended or a new shell prompt began: `working` and `blocked`
    /// records go, `done`, `error` and `idle` stay.
    pub(crate) fn drop_transient(&mut self) {
        self.records
            .retain(|_, record| !record.state.is_transient());
    }

    pub(crate) fn clear(&mut self) {
        self.records.clear();
    }

    /// The record that decides the pane's attention, as clients show it: the
    /// newest blocked record, else the newest working one, else the newest.
    pub(crate) fn note(&self) -> Option<AgentStatusNote> {
        self.records
            .values()
            .max_by_key(|record| (record.state.rank(), record.touched))
            .map(|record| AgentStatusNote {
                state: record.state.as_str().to_string(),
                kind: record.kind.clone(),
                msg: record.msg.clone(),
                title: record.title.clone(),
                progress: record.progress,
            })
    }

    /// Blocked anywhere means the pane needs a person; otherwise working
    /// anywhere means it is busy; any other record means it is at rest. The
    /// app is the root record's, else the most recently reported one.
    pub(crate) fn summary(&self) -> Option<ProgramSummary> {
        if self.records.is_empty() {
            return None;
        }
        let any = |state| self.records.values().any(|record| record.state == state);
        let attention = if any(ProgramState::Blocked) {
            AgentAttention::NeedsInput
        } else if any(ProgramState::Working) {
            AgentAttention::Working
        } else {
            AgentAttention::Idle
        };
        let app = self
            .records
            .get("")
            .and_then(|root| root.app.clone())
            .or_else(|| {
                self.records
                    .values()
                    .filter(|record| record.app.is_some())
                    .max_by_key(|record| record.touched)
                    .and_then(|record| record.app.clone())
            });
        Some(ProgramSummary { attention, app })
    }

    /// The blocked record's `kind`, if one is blocked (for the ledger).
    pub(crate) fn blocked_kind(&self) -> Option<String> {
        self.records
            .values()
            .filter(|record| record.state == ProgramState::Blocked)
            .max_by_key(|record| record.touched)
            .and_then(|record| record.kind.clone())
    }
}

/// Stands in for OSC 133 `A` on shells that never send it: the pane's shell
/// taking the terminal back from a job it ran means that job is over, so its
/// working and blocked records are stale. Only the hand-back counts: a report
/// read while the shell is already in front may come from the shell itself
/// (a builtin `printf`, a prompt hook), and that must survive.
#[derive(Debug, Default)]
pub(crate) struct ForegroundWatch {
    away: bool,
}

impl ForegroundWatch {
    /// Feed the terminal's foreground process group after a chunk of output.
    /// Returns true when the shell has just taken the terminal back.
    pub(crate) fn observe(&mut self, shell: i32, foreground: Option<i32>) -> bool {
        match foreground {
            Some(group) if group == shell => std::mem::take(&mut self.away),
            Some(_) => {
                self.away = true;
                false
            }
            None => false,
        }
    }
}
