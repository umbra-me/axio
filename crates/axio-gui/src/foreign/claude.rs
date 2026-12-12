//! Claude Code project transcripts are JSONL. A line is a record with
//! `type` (`user`, `assistant`, `summary`, and others), a `message` whose
//! `content` is text or a list of blocks (`text`, `thinking`, `tool_use`,
//! `tool_result`), plus `cwd`, `timestamp`, and `uuid`.

use super::{
    Builder, Done, Limits, Projection, Source, TextKind, Transcript, fill_started, json_str,
    render_content, set_title, timestamp,
};
use serde_json::{Value, json};
use std::path::Path;

/// Reads `path`, a log inside `root`, the folder the caller chose.
pub fn read(root: &Path, path: &Path, limits: Limits) -> Result<Transcript, String> {
    let loaded = super::io::load(root, path, limits)?;
    let mut builder = Builder::new(Source::ClaudeCode, path, &loaded);
    for line in loaded.lines {
        if !builder.observe_line(&line) {
            builder.duplicate();
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            builder.malformed();
            continue;
        };
        if !value.is_object() {
            builder.malformed();
            continue;
        }
        if let Some(id) = json_str(&value, "uuid")
            && !builder.observe_id(id)
        {
            builder.duplicate();
            continue;
        }
        builder
            .set_side(sidechain(&value).then(|| json_str(&value, "agentId").map(str::to_string)));
        peek(&value, &mut builder.transcript);
        match json_str(&value, "type") {
            Some("user") => take_message(&mut builder, &value, TextKind::User),
            Some("assistant") => take_message(&mut builder, &value, TextKind::Assistant),
            Some("summary") => {}
            Some(kind) => builder.note(kind),
            None => builder.malformed(),
        }
    }
    Ok(builder.finish())
}

/// A sub-agent's side conversation, logged in the main file.
fn sidechain(value: &Value) -> bool {
    value.get("isSidechain").and_then(Value::as_bool) == Some(true)
}

/// Title, folder, model and start come from the main conversation only.
pub(crate) fn peek(value: &Value, transcript: &mut Transcript) {
    if sidechain(value) {
        return;
    }
    fill_started(&mut transcript.started, value);
    if transcript.cwd.is_none()
        && let Some(cwd) = json_str(value, "cwd")
    {
        transcript.cwd = Some(cwd.to_string());
    }
    match json_str(value, "type") {
        Some("summary") => {
            if let Some(summary) = json_str(value, "summary") {
                set_title(transcript, summary, true);
            }
        }
        Some("user") => {
            if let Some(text) = preview_text(value) {
                set_title(transcript, &text, false);
            }
        }
        Some("assistant") => {
            if transcript.model.is_none()
                && let Some(model) = value.get("message").and_then(|m| json_str(m, "model"))
            {
                transcript.model = Some(model.to_string());
            }
        }
        _ => {}
    }
}

fn preview_text(value: &Value) -> Option<String> {
    let message = value.get("message")?;
    if let Some(text) = message.as_str() {
        return Some(text.to_string());
    }
    let content = message.get("content").unwrap_or(message);
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let blocks = content.as_array()?;
    let mut parts = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") | None => {
                if let Some(text) = json_str(block, "text") {
                    parts.push(text);
                }
            }
            Some("image") => parts.push("[image]"),
            _ => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn take_message(builder: &mut Builder, value: &Value, side: TextKind) {
    let timestamp = timestamp(value);
    let Some(message) = value.get("message") else {
        builder.malformed();
        return;
    };
    let content = message.get("content").unwrap_or(message);
    walk(builder, content, side, timestamp);
}

fn walk(builder: &mut Builder, content: &Value, side: TextKind, timestamp: Option<String>) {
    if let Some(text) = content.as_str() {
        builder.add_text(Projection::Event, side, text, timestamp);
        return;
    }
    let Some(blocks) = content.as_array() else {
        builder.malformed();
        return;
    };
    let mut buf = String::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("thinking") => {
                flush(builder, &mut buf, side, timestamp.clone());
                if let Some(text) = json_str(block, "thinking") {
                    builder.add_text(
                        Projection::Event,
                        TextKind::Thinking,
                        text,
                        timestamp.clone(),
                    );
                }
            }
            Some("redacted_thinking") => builder.note("redacted_thinking"),
            Some("tool_use") => {
                flush(builder, &mut buf, side, timestamp.clone());
                let name = json_str(block, "name").unwrap_or("tool");
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                builder.begin_tool(
                    json_str(block, "id").map(str::to_string),
                    name.to_string(),
                    input,
                    timestamp.clone(),
                );
            }
            Some("tool_result") => {
                flush(builder, &mut buf, side, timestamp.clone());
                let mut notes = Vec::new();
                let output = block
                    .get("content")
                    .map(|content| render_content(content, &mut notes))
                    .unwrap_or_default();
                builder.notes_from(notes);
                builder.finish_tool(Done {
                    id: json_str(block, "tool_use_id").unwrap_or("").to_string(),
                    name: None,
                    input: None,
                    output,
                    is_error: block.get("is_error").and_then(Value::as_bool) == Some(true),
                    timestamp: timestamp.clone(),
                });
            }
            _ => {
                let mut notes = Vec::new();
                append(&mut buf, &render_content(block, &mut notes));
                builder.notes_from(notes);
            }
        }
    }
    flush(builder, &mut buf, side, timestamp);
}

fn flush(builder: &mut Builder, buf: &mut String, side: TextKind, timestamp: Option<String>) {
    if buf.is_empty() {
        return;
    }
    let text = std::mem::take(buf);
    builder.add_text(Projection::Event, side, &text, timestamp);
}

fn append(buf: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    if !buf.is_empty() {
        buf.push('\n');
    }
    buf.push_str(text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foreign::{Message, Skipped, Temp, ToolCall, Unsupported, link_file};
    use serde_json::json;

    fn body(values: &[Value]) -> String {
        let mut out = String::new();
        for value in values {
            out.push_str(&value.to_string());
            out.push('\n');
        }
        out
    }

    #[test]
    fn reads_a_session_and_keeps_unknown_types() {
        let tmp = Temp::new();
        let path = tmp.file(
            "session.jsonl",
            &body(&[
                json!({"type": "summary", "summary": "Greeting", "uuid": "s"}),
                json!({"type": "user", "uuid": "u", "timestamp": "2026-01-02T03:04:05Z", "cwd": "/work",
                    "message": {"role": "user", "content": "hello"}}),
                json!({"type": "assistant", "uuid": "a", "timestamp": "2026-01-02T03:04:06Z",
                    "message": {"role": "assistant", "model": "claude-sonnet", "content": [
                        {"type": "thinking", "thinking": "ponder"},
                        {"type": "text", "text": "world"},
                        {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}
                    ]}}),
                json!({"type": "user", "uuid": "r", "timestamp": "2026-01-02T03:04:07Z",
                    "message": {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "t1", "content": "src", "is_error": false}
                    ]}}),
                json!({"type": "queue-operation", "uuid": "q1"}),
                json!({"type": "queue-operation", "uuid": "q2"}),
                json!({"type": "system", "uuid": "sys"}),
            ]),
        );
        let transcript = read(&tmp.path, &path, Limits::default()).unwrap();
        assert_eq!(transcript.title.as_deref(), Some("Greeting"));
        assert_eq!(transcript.cwd.as_deref(), Some("/work"));
        assert_eq!(transcript.model.as_deref(), Some("claude-sonnet"));
        assert_eq!(transcript.started.as_deref(), Some("2026-01-02T03:04:05Z"));
        assert!(!transcript.capped);
        assert_eq!(transcript.skipped, Skipped::default());
        assert_eq!(
            transcript.unsupported,
            vec![
                Unsupported {
                    kind: "queue-operation".into(),
                    count: 2
                },
                Unsupported {
                    kind: "system".into(),
                    count: 1
                },
            ]
        );
        assert_eq!(
            transcript.messages,
            vec![
                Message::User {
                    text: "hello".into(),
                    timestamp: Some("2026-01-02T03:04:05Z".into()),
                },
                Message::Thinking {
                    text: "ponder".into(),
                    timestamp: Some("2026-01-02T03:04:06Z".into()),
                },
                Message::Assistant {
                    text: "world".into(),
                    timestamp: Some("2026-01-02T03:04:06Z".into()),
                },
                Message::Tool(ToolCall {
                    id: "t1".into(),
                    name: "Bash".into(),
                    input: json!({"command": "ls"}),
                    output: Some("src".into()),
                    is_error: false,
                    timestamp: Some("2026-01-02T03:04:06Z".into()),
                }),
            ]
        );
    }

    #[test]
    fn skips_bad_lines_counts_duplicates_and_stops_at_the_cap() {
        let tmp = Temp::new();
        let first =
            json!({"type": "user", "uuid": "same", "message": {"role": "user", "content": "one"}});
        let second =
            json!({"type": "user", "uuid": "same", "message": {"role": "user", "content": "two"}});
        let third = json!({"type": "assistant", "uuid": "a", "message": {"role": "assistant", "content": "three"}});
        let path = tmp.file(
            "mix.jsonl",
            &format!("{}\n{{not json\n{}\n{}\n", first, second, third),
        );
        let transcript = read(&tmp.path, &path, Limits::default()).unwrap();
        assert_eq!(transcript.messages.len(), 2);
        match &transcript.messages[0] {
            Message::User { text, .. } => assert_eq!(text, "one"),
            other => panic!("{other:?}"),
        }
        match &transcript.messages[1] {
            Message::Assistant { text, .. } => assert_eq!(text, "three"),
            other => panic!("{other:?}"),
        }
        assert_eq!(transcript.skipped.malformed, 1);
        assert_eq!(transcript.skipped.duplicate, 1);

        let again = tmp.file("dup.jsonl", &format!("{first}\n{first}\n"));
        let transcript = read(&tmp.path, &again, Limits::default()).unwrap();
        assert_eq!(transcript.messages.len(), 1);
        assert_eq!(transcript.skipped.duplicate, 1);

        let capped = tmp.file("capped.jsonl", &format!("{first}\n{third}\n"));
        let transcript = read(
            &tmp.path,
            &capped,
            Limits {
                max_bytes: 10_000,
                max_records: 1,
            },
        )
        .unwrap();
        assert_eq!(transcript.messages.len(), 1);
        assert!(transcript.capped);
    }

    #[test]
    fn does_not_keep_image_bytes_and_notes_unknown_blocks() {
        let tmp = Temp::new();
        let path = tmp.file(
            "blocks.jsonl",
            &body(&[json!({
                "type": "assistant",
                "uuid": "a",
                "message": {"role": "assistant", "content": [
                    {"type": "image", "source": {"data": "AAAA"}},
                    {"type": "redacted_thinking"},
                    {"type": "widget"},
                    {"type": "text", "text": "seen"}
                ]}
            })]),
        );
        let transcript = read(&tmp.path, &path, Limits::default()).unwrap();
        let dumped = format!("{transcript:?}");
        assert!(!dumped.contains("AAAA"));
        match &transcript.messages[0] {
            Message::Assistant { text, .. } => assert_eq!(text, "[image]\nseen"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            transcript.unsupported,
            vec![
                Unsupported {
                    kind: "content/widget".into(),
                    count: 1
                },
                Unsupported {
                    kind: "redacted_thinking".into(),
                    count: 1
                },
            ]
        );
    }

    #[test]
    fn does_not_open_a_link() {
        let tmp = Temp::new();
        let real = tmp.file(
            "real.jsonl",
            &body(&[json!({"type": "user", "message": {"content": "hi"}})]),
        );
        let link = tmp.path.join("link.jsonl");
        link_file(&real, &link);
        let err = read(&tmp.path, &link, Limits::default()).unwrap_err();
        assert!(err.contains("not following a link"), "{err}");
        let hard = tmp.path.join("hard.jsonl");
        std::fs::hard_link(&real, &hard).unwrap();
        assert_eq!(
            read(&tmp.path, &hard, Limits::default())
                .unwrap()
                .messages
                .len(),
            1
        );
    }
}
