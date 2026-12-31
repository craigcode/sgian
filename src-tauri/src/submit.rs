use super::*;

// ---------------------------------------------------------------------------
// How typed text is delivered to whatever is running in a terminal pane.
//
// A shell takes a line and its Enter in one write. A terminal agent (Claude
// Code, Codex and the like) reads the same bytes as a paste: an Enter that
// arrives with the text is kept as a line break and the prompt is never sent.
// So for a pane with a known agent the text goes in as a bracketed paste, and
// Enter follows as a separate write after the agent has had time to take the
// paste in.
// ---------------------------------------------------------------------------

/// One write to the pane, after waiting `delay`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubmitWrite {
    pub(crate) delay: Duration,
    pub(crate) input: String,
}

const PASTE_START: &str = "\u{1b}[200~";
const PASTE_END: &str = "\u{1b}[201~";

/// How long each agent needs between a paste and the Enter that sends it.
/// The names are the ones the router detects or a hook reports. These are
/// starting values, not measurements of every version.
fn enter_delay(agent: &str) -> Duration {
    Duration::from_millis(match agent {
        "claude" => 150,
        "codex" => 300,
        _ => 250,
    })
}

/// Text made safe to sit inside a bracketed paste: no control characters but
/// tab and line breaks, so it cannot end the paste early or press a key, and
/// one kind of line break.
fn paste_body(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect()
}

/// The writes that deliver `text` to a terminal pane. `agent` is the agent
/// detected in the pane, if any; `submit` asks for Enter after the text.
pub(crate) fn submit_plan(agent: Option<&str>, text: &str, submit: bool) -> Vec<SubmitWrite> {
    let now = Duration::ZERO;
    let Some(agent) = agent.map(str::trim).filter(|agent| !agent.is_empty()) else {
        // A shell: exactly what was asked for, in one write.
        let mut input = text.to_string();
        if submit {
            input.push('\r');
        }
        return vec![SubmitWrite { delay: now, input }];
    };
    let body = paste_body(text);
    let mut writes = Vec::new();
    if !body.is_empty() {
        writes.push(SubmitWrite {
            delay: now,
            input: format!("{PASTE_START}{body}{PASTE_END}"),
        });
    }
    if submit {
        writes.push(SubmitWrite {
            delay: if writes.is_empty() {
                now
            } else {
                enter_delay(agent)
            },
            input: "\r".to_string(),
        });
    }
    writes
}
