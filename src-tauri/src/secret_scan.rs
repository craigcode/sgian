// ---------------------------------------------------------------------------
// Secrets in text that is about to leave the machine.
//
// A person looking at a pane sees what is there. An agent reading the same
// pane through `sgian mcp` sends what it reads to its provider, so credentials
// that happen to be on screen (an `env` dump, a `cat .env`, a token printed by
// a login command) are replaced before the text is handed over. This matches
// credential formats that are recognisable by themselves; it cannot know that
// an arbitrary word is a password.
// ---------------------------------------------------------------------------

/// (what it is, the pattern). Each pattern is anchored on a prefix that the
/// issuer made distinctive, so ordinary text does not match.
const SECRET_PATTERNS: &[(&str, &str)] = &[
    (
        "private key",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
    ),
    ("AWS access key", r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b"),
    ("GitHub token", r"\bgh[pousr]_[A-Za-z0-9]{36,}\b"),
    ("GitHub token", r"\bgithub_pat_[A-Za-z0-9_]{22,}\b"),
    ("API key", r"\bsk-[A-Za-z0-9_-]{20,}"),
    ("Slack token", r"\bxox[abeprs]-[A-Za-z0-9-]{10,}"),
    ("Google API key", r"\bAIza[0-9A-Za-z_-]{35}\b"),
    ("Stripe key", r"\b[sr]k_live_[A-Za-z0-9]{16,}\b"),
    ("Sgian client token", r"sgc_[0-9a-f]{64}"),
    // The browser consumes the fragment, but the original link may still
    // be in a pane. Also cover older query links and copied HTTP headers.
    (
        "Sgian served key",
        r"(?i)(?:[?#&]key=|x-sgian-key:[ \t]*|sgian_serve=)[0-9a-f]{48}",
    ),
    (
        "JSON web token",
        r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
    ),
];

fn secret_regexes() -> &'static [(&'static str, regex::Regex)] {
    static COMPILED: std::sync::OnceLock<Vec<(&'static str, regex::Regex)>> =
        std::sync::OnceLock::new();
    COMPILED.get_or_init(|| {
        SECRET_PATTERNS
            .iter()
            .filter_map(|(name, pattern)| regex::Regex::new(pattern).ok().map(|re| (*name, re)))
            .collect()
    })
}

/// The row containing the link prefix can scroll out of view while the
/// complete bearer remains. Check only line starts and only after joining
/// wrapped rows, so a longer digest split at column 48 stays intact.
fn clipped_serve_keys(text: &str) -> impl Iterator<Item = (usize, usize, &'static str)> + '_ {
    static KEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = KEY.get_or_init(|| {
        regex::Regex::new(r"(?m)^[ \t]*([[:xdigit:]]{48})\b").expect("clipped serve key")
    });
    pattern.captures_iter(text).map(|captures| {
        let key = captures.get(1).unwrap();
        (key.start(), key.end(), "Sgian served key")
    })
}

/// Byte ranges of `text` that hold a secret, with what each is. Overlaps are
/// merged, keeping the name of the earliest.
fn secret_spans(text: &str) -> Vec<(usize, usize, &'static str)> {
    let mut spans: Vec<(usize, usize, &'static str)> = secret_regexes()
        .iter()
        .flat_map(|(name, re)| re.find_iter(text).map(|m| (m.start(), m.end(), *name)))
        .collect();
    // A screen or a rotated history can begin inside a key. Its closing
    // delimiter is evidence that the preceding prefix cannot be shared.
    static END_KEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let end_key = END_KEY.get_or_init(|| {
        regex::Regex::new(r"-----END [A-Z ]*PRIVATE KEY-----").expect("private key footer")
    });
    if let Some(end) = end_key.find(text) {
        if !spans
            .iter()
            .any(|(_, at, name)| *name == "private key" && *at == end.end())
        {
            spans.push((0, end.end(), "private key"));
        }
    }
    spans.sort_by_key(|span| (span.0, std::cmp::Reverse(span.1)));
    let mut merged: Vec<(usize, usize, &'static str)> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.0 < last.1 => last.1 = last.1.max(span.1),
            _ => merged.push(span),
        }
    }
    merged
}

/// A terminal breaks a long token across rows, which would hide it from a
/// scan of each row. Find those in a screen `width` columns wide: join every
/// full row to the one after it, scan the joined text, and keep the matches
/// that cross a join. A token that ends exactly at the right edge looks the
/// same as one that carries on, so the word after it is taken as its tail:
/// that hides a word too many, where the other guess would show part of a
/// key.
fn wrapped_secret_spans(text: &str, width: usize) -> Vec<(usize, usize, &'static str)> {
    // `joined` is `text` without the line breaks that follow a full row;
    // `origin[i]` is where byte `i` of `joined` sits in `text`.
    let mut joined = String::with_capacity(text.len());
    let mut origin: Vec<usize> = Vec::with_capacity(text.len());
    let mut joins: Vec<usize> = Vec::new();
    let mut offset = 0;
    for row in text.split('\n') {
        for (at, c) in row.char_indices() {
            for byte in 0..c.len_utf8() {
                origin.push(offset + at + byte);
            }
            joined.push(c);
        }
        offset += row.len();
        if offset < text.len() {
            // Match vt100's per-character cell widths, including combining
            // marks (0) and wide characters (2), not the scalar count.
            let cells: usize = row
                .chars()
                .map(|c| {
                    unicode_width::UnicodeWidthChar::width(c)
                        .unwrap_or(1)
                        .min(2)
                })
                .sum();
            if cells == width {
                joins.push(joined.len());
            } else {
                origin.push(offset);
                joined.push('\n');
            }
            offset += 1;
        }
    }
    secret_spans(&joined)
        .into_iter()
        .filter(|(start, end, _)| joins.iter().any(|join| start < join && join < end))
        .chain(clipped_serve_keys(&joined))
        .filter_map(|(start, end, name)| {
            Some((*origin.get(start)?, *origin.get(end - 1)? + 1, name))
        })
        .collect()
}

/// `text` with every recognised secret replaced by `[redacted: <what>]`, and
/// how many were replaced. Line breaks inside a replaced span are kept, so
/// line numbers still mean what they meant. `screen_width` is the column
/// count when `text` is a terminal screen, whose rows may cut a token in
/// two; `None` for text whose lines are whole.
pub(crate) fn redact_secrets(text: &str, screen_width: Option<usize>) -> (String, usize) {
    let mut spans = secret_spans(text);
    if let Some(width) = screen_width.filter(|width| *width > 0) {
        spans.extend(wrapped_secret_spans(text, width));
    } else {
        spans.extend(clipped_serve_keys(text));
    }
    if spans.is_empty() {
        return (text.to_string(), 0);
    }
    spans.sort_by_key(|span| (span.0, std::cmp::Reverse(span.1)));
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut count = 0;
    for (start, end, name) in spans {
        if start < cursor {
            // Inside a span already replaced; cover any part that sticks out.
            if end > cursor {
                out.extend(text[cursor..end].matches('\n'));
                cursor = end;
            }
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push_str("[redacted: ");
        out.push_str(name);
        out.push(']');
        out.extend(text[start..end].matches('\n'));
        cursor = end;
        count += 1;
    }
    out.push_str(&text[cursor..]);
    (out, count)
}
