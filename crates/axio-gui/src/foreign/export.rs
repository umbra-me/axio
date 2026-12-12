//! A foreign transcript as Markdown. Every field is redacted, then the home
//! folder is written as `~`, and only then clipped or rendered, so a cut or a
//! fence never keeps part of a secret. Markup from the log stays literal:
//! headings and metadata are escaped, raw HTML and images in prose are
//! inert, and code is fenced with a fence longer than any it contains.

use super::{Message, Transcript};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// `output_bound` is how many characters of a tool result are kept.
pub fn markdown(transcript: &Transcript, home: &Path, output_bound: usize) -> String {
    let clean = |text: &str| fold_home(&redact(text), home);
    let mut out = String::new();
    let title = transcript
        .title
        .as_deref()
        .filter(|title| !title.is_empty());
    out.push_str(&format!(
        "# {}\n\n",
        escape_meta(&clean(title.unwrap_or("Session")))
    ));
    let mut facts = vec![transcript.source.as_str().to_string()];
    facts.push(code(&clean(&transcript.path.display().to_string())));
    for value in [&transcript.cwd, &transcript.model].into_iter().flatten() {
        facts.push(code(&clean(value)));
    }
    if let Some(started) = &transcript.started {
        facts.push(escape_meta(&clean(started)));
    }
    out.push_str(&facts.join(" · "));
    out.push_str("\n\n");

    let side: HashMap<usize, &Option<String>> = transcript
        .sidechains
        .iter()
        .map(|mark| (mark.message, &mark.agent))
        .collect();
    let answered: HashSet<&str> = transcript
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) if !result.id.is_empty() => Some(result.id.as_str()),
            _ => None,
        })
        .collect();
    for (at, message) in transcript.messages.iter().enumerate() {
        let (heading, timestamp) = match message {
            Message::User { timestamp, .. } => ("You".to_string(), timestamp),
            Message::Assistant { timestamp, .. } => ("Assistant".to_string(), timestamp),
            Message::Thinking { timestamp, .. } => ("Thinking".to_string(), timestamp),
            Message::Tool(call) => (escape_meta(&clean(&call.name)), &call.timestamp),
            Message::ToolResult(result) => (
                format!("{} result", escape_meta(&clean(&result.name))),
                &result.timestamp,
            ),
        };
        out.push_str("## ");
        out.push_str(&heading);
        let failed = match message {
            Message::Tool(call) => call.is_error,
            Message::ToolResult(result) => result.is_error,
            _ => false,
        };
        if failed {
            out.push_str(" (failed)");
        }
        if let Some(agent) = side.get(&at) {
            out.push_str(" · side conversation");
            if let Some(agent) = agent {
                out.push_str(&format!(" {}", code(&clean(agent))));
            }
        }
        out.push_str("\n\n");
        if let Some(timestamp) = timestamp {
            out.push_str(&format!("_{}_\n\n", escape_meta(&clean(timestamp))));
        }
        match message {
            Message::User { text, .. }
            | Message::Assistant { text, .. }
            | Message::Thinking { text, .. } => {
                out.push_str(prose(&clean(text)).trim_end());
                out.push_str("\n\n");
            }
            Message::Tool(call) => {
                out.push_str(&fence("json", &input_json(&call.input, home)));
                match &call.output {
                    Some(output) => {
                        out.push('\n');
                        out.push_str(&fence("text", &bound(&clean(output), output_bound)));
                    }
                    None if !answered.contains(call.id.as_str()) => {
                        out.push_str("\n_No result was logged._\n");
                    }
                    None => {}
                }
                out.push('\n');
            }
            Message::ToolResult(result) => {
                out.push_str(&fence("text", &bound(&clean(&result.output), output_bound)));
                out.push('\n');
            }
        }
    }
    if !transcript.unsupported.is_empty() {
        let parts = transcript
            .unsupported
            .iter()
            .map(|note| format!("{} ({})", escape_meta(&clean(&note.kind)), note.count))
            .collect::<Vec<_>>();
        out.push_str(&format!("_Unsupported: {}._\n", parts.join(", ")));
    }
    let skipped = &transcript.skipped;
    let parts = [
        (skipped.malformed, "malformed"),
        (skipped.truncated, "truncated"),
        (skipped.duplicate, "duplicate"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, word)| format!("{count} {word}"))
    .collect::<Vec<_>>();
    if !parts.is_empty() {
        out.push_str(&format!("_Skipped: {}._\n", parts.join(", ")));
    }
    if transcript.capped {
        let limit = match transcript.records {
            Some(1) => "after 1 record".to_string(),
            Some(records) => format!("after {records} records"),
            None => "at the size limit".to_string(),
        };
        out.push_str(&format!(
            "_Partial: the read stopped {limit}; the rest of the log is not shown._\n"
        ));
    }
    format!("{}\n", out.trim_end())
}

/// Strings are redacted and folded as decoded values, before serialization
/// can split a key from its value or double a Windows separator. The
/// serialized text is redacted again for credentials spread over a key and
/// its value.
fn input_json(value: &Value, home: &Path) -> String {
    fn prepare(value: &Value, home: &Path) -> Value {
        let clean = |text: &str| fold_home(&redact(text), home);
        match value {
            Value::String(text) => Value::String(clean(text)),
            Value::Array(items) => Value::Array(items.iter().map(|v| prepare(v, home)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, item)| (clean(key), prepare(item, home)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    let prepared = prepare(value, home);
    let text = serde_json::to_string_pretty(&prepared).unwrap_or_else(|_| prepared.to_string());
    redact(&text)
}

/// Metadata and headings are one line of literal text.
fn escape_meta(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\\' | '*' | '_' | '`' | '[' | ']' | '#' | '~' | '|' | '!' => {
                out.push('\\');
                out.push(c);
            }
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// An inline code span that no backtick in `text` can close early.
fn code(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let ticks = "`".repeat(longest_run(&text, '`') + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{text}{pad}{ticks}")
}

/// Markdown prose with raw HTML and images turned off. Code blocks and code
/// spans are left as they are, since markup inside them is already literal;
/// a code block the text leaves open is closed so it cannot swallow the rest
/// of the export.
fn prose(text: &str) -> String {
    let mut out = String::new();
    let mut open: Option<(char, usize)> = None;
    let mut indented = false;
    let mut blank = true;
    for line in text.split('\n') {
        let mark = fence_mark(line);
        if let Some((c, len)) = open {
            out.push_str(line);
            if mark.is_some_and(|(mc, mlen, rest)| mc == c && mlen >= len && rest.trim().is_empty())
            {
                open = None;
            }
        } else if let Some((c, len, _)) = mark {
            out.push_str(line);
            open = Some((c, len));
        } else if (blank || indented) && (line.starts_with("    ") || line.starts_with('\t')) {
            out.push_str(line);
            indented = true;
        } else {
            out.push_str(&inline(line));
            indented = false;
        }
        blank = line.trim().is_empty();
        out.push('\n');
    }
    out.pop();
    if let Some((c, len)) = open {
        out.push('\n');
        out.push_str(&c.to_string().repeat(len));
    }
    out
}

/// A fence line: its character, length, and what follows the fence.
fn fence_mark(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let c = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = rest.len() - rest.trim_start_matches(c).len();
    let after = &rest[len..];
    (len >= 3 && !(c == '`' && after.contains('`'))).then_some((c, len, after))
}

fn inline(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if c == '`' {
            let run = rest.len() - rest.trim_start_matches('`').len();
            let after = &rest[run..];
            let span_end = find_run(after, run).map(|at| run + at + run);
            let take = span_end.unwrap_or(run);
            out.push_str(&rest[..take]);
            rest = &rest[take..];
            continue;
        }
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '!' if rest[1..].starts_with('[') => out.push_str("\\!"),
            c => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Where a run of exactly `len` backticks starts in `text`.
fn find_run(text: &str, len: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(found) = text[at..].find('`') {
        let start = at + found;
        let run = text[start..].len() - text[start..].trim_start_matches('`').len();
        if run == len {
            return Some(start);
        }
        at = start + run;
    }
    None
}

fn longest_run(text: &str, c: char) -> usize {
    text.split(|other| other != c)
        .map(str::len)
        .max()
        .unwrap_or(0)
}

/// A fenced block with a fence longer than any backtick run inside it, so
/// the content cannot close it. The content is shown exactly.
fn fence(kind: &str, text: &str) -> String {
    let ticks = "`".repeat((longest_run(text, '`') + 1).max(3));
    format!("{ticks}{kind}\n{}\n{ticks}\n", text.trim_end_matches('\n'))
}

/// Clips already redacted text to `bound` characters.
fn bound(text: &str, bound: usize) -> String {
    if text.chars().count() <= bound {
        return text.to_string();
    }
    let kept: String = text.chars().take(bound).collect();
    if kept.is_empty() || kept.ends_with('\n') {
        format!("{kept}[truncated]")
    } else {
        format!("{kept}\n[truncated]")
    }
}

/// The one place text from a log is redacted, for the export and for the
/// clipped titles and type names the readers keep. Each span the shared
/// matcher finds becomes `[redacted <kind>]`.
pub(crate) fn redact(text: &str) -> String {
    axio_core::secrets::redact(text)
}

fn fold_home(text: &str, home: &Path) -> String {
    let raw = home.to_string_lossy();
    let key = raw.trim_end_matches(['/', '\\']);
    if key.len() < 3 || !key.contains(['/', '\\']) {
        return text.to_string();
    }
    // A Windows home matches in any case and with either separator.
    let windows = key.contains('\\') || key.as_bytes().get(1) == Some(&b':');
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if let Some(len) = home_at(text, i, key, windows) {
            out.push('~');
            i += len;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The length of the home folder at `index`, when the whole folder name is
/// there: not a longer sibling (`dev2`, `dev.old`), and not the end of
/// another path (`/mnt/Users/dev`).
fn home_at(text: &str, index: usize, key: &str, windows: bool) -> Option<usize> {
    let before = &text[..index];
    let joined = before.ends_with(['/', '\\'])
        && !before.ends_with("file://")
        && !before.ends_with("file:///");
    let mid_name = before
        .chars()
        .next_back()
        .is_some_and(|c| name_char(c) || c == '.' || c == '~');
    if joined || mid_name {
        return None;
    }
    let mut len = 0;
    let mut rest = text[index..].chars();
    for want in key.chars() {
        let got = rest.next()?;
        let same = if windows {
            got.eq_ignore_ascii_case(&want) || (is_sep(got) && is_sep(want))
        } else {
            got == want
        };
        if !same {
            return None;
        }
        len += got.len_utf8();
    }
    let after = &text[index + len..];
    let mut next = after.chars();
    let ends = match next.next() {
        None => true,
        Some(c) if is_sep(c) => true,
        Some(c) if name_char(c) => false,
        // A dot ends a sentence unless a name goes on after it.
        Some('.') => !next.next().is_some_and(name_char),
        Some(_) => true,
    };
    ends.then_some(len)
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foreign::{Skipped, Source, ToolCall, Unsupported};
    use serde_json::json;
    use std::path::PathBuf;

    fn bare() -> Transcript {
        Transcript::empty(Source::ClaudeCode, Path::new("s.jsonl"))
    }

    #[test]
    fn export_matches_exactly() {
        let mut transcript = bare();
        transcript.path = PathBuf::from("/Users/dev/proj/s.jsonl");
        transcript.title = Some("Greeting".into());
        transcript.cwd = Some("/Users/dev/proj".into());
        transcript.model = Some("claude-sonnet".into());
        transcript.started = Some("2026-01-02T03:04:05Z".into());
        transcript.messages = vec![
            Message::User {
                text: "look at /Users/dev/proj".into(),
                timestamp: Some("2026-01-02T03:04:05Z".into()),
            },
            Message::Thinking {
                text: "ponder".into(),
                timestamp: None,
            },
            Message::Assistant {
                text: "done".into(),
                timestamp: None,
            },
            Message::Tool(ToolCall {
                id: "1".into(),
                name: "Bash".into(),
                input: json!({"command": "ls"}),
                output: Some("abcdefghij".into()),
                is_error: false,
                timestamp: None,
            }),
        ];
        let expected = concat!(
            "# Greeting\n\n",
            "claude-code · `~/proj/s.jsonl` · `~/proj` · `claude-sonnet` · 2026-01-02T03:04:05Z\n\n",
            "## You\n\n",
            "_2026-01-02T03:04:05Z_\n\n",
            "look at ~/proj\n\n",
            "## Thinking\n\n",
            "ponder\n\n",
            "## Assistant\n\n",
            "done\n\n",
            "## Bash\n\n",
            "```json\n",
            "{\n",
            "  \"command\": \"ls\"\n",
            "}\n",
            "```\n\n",
            "```text\n",
            "abcd\n",
            "[truncated]\n",
            "```\n",
        );
        assert_eq!(markdown(&transcript, Path::new("/Users/dev"), 4), expected);
    }

    #[test]
    fn redacts_each_secret_shape() {
        let keys = [
            format!("sk-proj-{}", "Z9".repeat(15)),
            format!("ghp_{}", "Zq9".repeat(12)),
            format!("xoxb-{}-{}", "1234567890", "Zq9Zq9Zq9Zq9"),
            format!("AKIA{}", "Z9QX".repeat(4)),
        ];
        let mut transcript = bare();
        transcript.messages = vec![Message::Assistant {
            text: keys.join(" and "),
            timestamp: None,
        }];
        let md = markdown(&transcript, Path::new(""), 1000);
        for key in &keys {
            assert!(!md.contains(&key[..key.len() - 4]), "{key}: {md}");
        }
        assert_eq!(md.matches("[redacted").count(), keys.len(), "{md}");
        assert_eq!(
            redact("sketch the sk-short plan"),
            "sketch the sk-short plan"
        );
    }

    #[test]
    fn redacts_a_private_key_and_leaves_a_public_key() {
        let mut transcript = bare();
        transcript.messages = vec![Message::Assistant {
            text: "-----BEGIN RSA PRIVATE KEY-----\nFAKEBODY\n-----END RSA PRIVATE KEY-----\nkeep\n-----BEGIN PUBLIC KEY-----\nAAA\n-----END PUBLIC KEY-----".into(),
            timestamp: None,
        }];
        let md = markdown(&transcript, Path::new(""), 1000);
        assert!(!md.contains("FAKEBODY"), "{md}");
        assert!(md.contains("[redacted"), "{md}");
        assert!(
            md.contains("keep\n-----BEGIN PUBLIC KEY-----\nAAA\n-----END PUBLIC KEY-----"),
            "{md}"
        );
    }

    #[test]
    fn folds_a_windows_home_and_marks_a_failed_tool() {
        let win = ["C:", "Users", "dev"].join("\\");
        let mut transcript = bare();
        transcript.path = PathBuf::from(format!("{win}\\note.jsonl"));
        transcript.cwd = Some(format!("{win}\\work"));
        transcript.messages = vec![
            Message::User {
                text: format!("see {}/work", win.replace('\\', "/")),
                timestamp: None,
            },
            Message::Tool(ToolCall {
                id: "1".into(),
                name: "Bash".into(),
                input: json!({}),
                output: Some("no".into()),
                is_error: true,
                timestamp: None,
            }),
        ];
        transcript.unsupported = vec![Unsupported {
            kind: "system".into(),
            count: 1,
        }];
        transcript.skipped = Skipped {
            malformed: 1,
            truncated: 0,
            duplicate: 2,
        };
        let expected = concat!(
            "# Session\n\n",
            "claude-code · `~\\note.jsonl` · `~\\work`\n\n",
            "## You\n\n",
            "see ~/work\n\n",
            "## Bash (failed)\n\n",
            "```json\n",
            "{}\n",
            "```\n\n",
            "```text\n",
            "no\n",
            "```\n\n",
            "_Unsupported: system (1)._\n",
            "_Skipped: 1 malformed, 2 duplicate._\n",
        );
        assert_eq!(markdown(&transcript, Path::new(&win), 100), expected);
    }
}
