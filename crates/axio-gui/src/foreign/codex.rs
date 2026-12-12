//! Codex session logs are JSONL rollout files: each line has `type`,
//! `timestamp`, `payload` and, in paginated rollouts, an `ordinal` that is
//! unique in the file. The shapes this reader accepts were checked against
//! Codex `eddf6d5` (`session_meta`, `turn_context`, `event_msg`,
//! `response_item`, and `item_completed` events). One turn is often stored
//! twice, once as UI events and once as model items; within a turn each text
//! pairs with one copy from the other side, and that copy is a duplicate.

use super::{
    Builder, Done, Limits, Projection, Source, TextKind, Transcript, fill_started, json_str,
    render_content, set_title, timestamp, tool_output,
};
use serde_json::{Map, Value};
use std::path::Path;

/// Reads `path`, a rollout inside `root`, the folder the caller chose.
pub fn read(root: &Path, path: &Path, limits: Limits) -> Result<Transcript, String> {
    let loaded = super::io::load(root, path, limits)?;
    let mut builder = Builder::new(Source::Codex, path, &loaded);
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
        if let Some(ordinal) = ordinal(&value)
            && !builder.observe_id(&ordinal)
        {
            builder.duplicate();
            continue;
        }
        peek(&value, &mut builder.transcript);
        match json_str(&value, "type") {
            Some("turn_context") => builder.next_turn(),
            Some("session_meta") => {}
            Some("event_msg") => take_event(&mut builder, &value),
            Some("response_item") => take_item(&mut builder, &value),
            Some(kind) => builder.note(kind),
            None => builder.malformed(),
        }
    }
    Ok(builder.finish())
}

pub(crate) fn peek(value: &Value, transcript: &mut Transcript) {
    fill_started(&mut transcript.started, value);
    let Some(payload) = value.get("payload") else {
        return;
    };
    if transcript.cwd.is_none()
        && let Some(cwd) = json_str(payload, "cwd")
    {
        transcript.cwd = Some(cwd.to_string());
    }
    match json_str(value, "type") {
        Some("turn_context") => {
            if transcript.model.is_none()
                && let Some(model) = json_str(payload, "model")
            {
                transcript.model = Some(model.to_string());
            }
        }
        Some("event_msg") => {
            if json_str(payload, "type") == Some("user_message")
                && let Some(text) = json_str(payload, "message")
            {
                set_title(transcript, text, false);
            }
        }
        Some("response_item") => {
            if json_str(payload, "type") == Some("message")
                && json_str(payload, "role") == Some("user")
                && let Some(content) = payload.get("content")
            {
                set_title(transcript, &render_content(content, &mut Vec::new()), false);
            }
        }
        _ => {}
    }
}

/// A paginated rollout numbers every record once, so the ordinal alone is
/// the record's identity. Legacy rollouts have none.
fn ordinal(value: &Value) -> Option<String> {
    match value.get("ordinal")? {
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn take_event(builder: &mut Builder, value: &Value) {
    let stamp = timestamp(value);
    let Some(payload) = value.get("payload").filter(|payload| payload.is_object()) else {
        builder.malformed();
        return;
    };
    match json_str(payload, "type").unwrap_or("") {
        "task_started" | "turn_started" | "task_complete" | "turn_complete" => {
            builder.next_turn();
        }
        "user_message" => {
            let mut parts = vec![json_str(payload, "message").unwrap_or("").to_string()];
            let listed = |key: &str| {
                payload
                    .get(key)
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            };
            for _ in 0..listed("images") + listed("local_images") {
                parts.push("[image]".into());
            }
            for _ in 0..listed("file_ids") {
                parts.push("[attachment]".into());
            }
            let text = parts
                .iter()
                .filter(|part| !part.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            builder.add_text(Projection::Event, TextKind::User, &text, stamp);
        }
        "agent_message" => {
            let text = json_str(payload, "message").unwrap_or("");
            builder.add_text(Projection::Event, TextKind::Assistant, text, stamp);
        }
        "agent_reasoning" | "agent_reasoning_raw_content" => {
            let text = json_str(payload, "text").unwrap_or("");
            builder.add_text(Projection::Event, TextKind::Thinking, text, stamp);
        }
        "exec_command_begin" => {
            builder.begin_tool(
                call_id(payload),
                "shell".into(),
                command_input(payload),
                stamp,
            );
        }
        "exec_command_end" => {
            let output = json_str(payload, "aggregated_output").unwrap_or("");
            builder.finish_tool(Done {
                id: call_id(payload).unwrap_or_default(),
                name: Some("shell".into()),
                input: Some(command_input(payload)),
                output: output.to_string(),
                is_error: exec_failed(payload),
                timestamp: stamp,
            });
        }
        "mcp_tool_call_begin" => {
            let (name, input) = mcp_call(payload);
            builder.begin_tool(call_id(payload), name, input, stamp);
        }
        "mcp_tool_call_end" => {
            let (name, input) = mcp_call(payload);
            let Some(result) = payload.get("result") else {
                builder.malformed();
                return;
            };
            let mut notes = Vec::new();
            let (output, is_error) = tool_output(result, &mut notes);
            builder.notes_from(notes);
            builder.finish_tool(Done {
                id: call_id(payload).unwrap_or_default(),
                name: Some(name),
                input: Some(input),
                output,
                is_error,
                timestamp: stamp,
            });
        }
        "item_completed" => take_completed(builder, payload, stamp),
        "" => builder.malformed(),
        other => builder.note(&format!("event_msg/{other}")),
    }
}

/// Paginated rollouts store the UI side of a turn as completed items.
fn take_completed(builder: &mut Builder, payload: &Value, stamp: Option<String>) {
    let Some(item) = payload.get("item").filter(|item| item.is_object()) else {
        builder.malformed();
        return;
    };
    let status = json_str(item, "status").unwrap_or("");
    match json_str(item, "type").unwrap_or("") {
        "UserMessage" | "AgentMessage" => {
            let kind = if json_str(item, "type") == Some("UserMessage") {
                TextKind::User
            } else {
                TextKind::Assistant
            };
            let mut notes = Vec::new();
            let text = item
                .get("content")
                .map(|content| render_content(content, &mut notes))
                .unwrap_or_default();
            builder.notes_from(notes);
            builder.add_text(Projection::Event, kind, &text, stamp);
        }
        "Reasoning" => {
            let lines = |key: &str| {
                item.get(key)
                    .and_then(Value::as_array)
                    .map(|lines| {
                        lines
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            };
            let mut text = lines("summary_text");
            if text.trim().is_empty() {
                text = lines("raw_content");
            }
            builder.add_text(Projection::Event, TextKind::Thinking, &text, stamp);
        }
        "CommandExecution" => {
            let input = command_input(item);
            if status == "in_progress" {
                builder.begin_tool(call_id(item), "shell".into(), input, stamp);
                return;
            }
            let output = json_str(item, "aggregated_output").unwrap_or("");
            builder.finish_tool(Done {
                id: call_id(item).unwrap_or_default(),
                name: Some("shell".into()),
                input: Some(input),
                output: output.to_string(),
                is_error: matches!(status, "failed" | "declined") || exec_failed(item),
                timestamp: stamp,
            });
        }
        "McpToolCall" => {
            let server = json_str(item, "server").unwrap_or("mcp");
            let tool = json_str(item, "tool").unwrap_or("tool");
            let name = format!("{server}/{tool}");
            let input = item
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            if status == "inProgress" {
                builder.begin_tool(call_id(item), name, input, stamp);
                return;
            }
            let mut notes = Vec::new();
            let (mut output, mut is_error) = item
                .get("result")
                .filter(|result| !result.is_null())
                .map(|result| tool_output(result, &mut notes))
                .unwrap_or_default();
            builder.notes_from(notes);
            if let Some(message) = item
                .get("error")
                .and_then(|error| json_str(error, "message"))
            {
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(message);
                is_error = true;
            }
            builder.finish_tool(Done {
                id: call_id(item).unwrap_or_default(),
                name: Some(name),
                input: Some(input),
                output,
                is_error: is_error || status == "failed",
                timestamp: stamp,
            });
        }
        "" => builder.malformed(),
        other => builder.note(&format!("item_completed/{other}")),
    }
}

fn take_item(builder: &mut Builder, value: &Value) {
    let stamp = timestamp(value);
    let Some(payload) = value.get("payload").filter(|payload| payload.is_object()) else {
        builder.malformed();
        return;
    };
    match json_str(payload, "type").unwrap_or("") {
        "message" => take_model_message(builder, payload, stamp),
        "reasoning" => {
            let text = reasoning_text(payload);
            builder.add_text(Projection::Item, TextKind::Thinking, &text, stamp);
        }
        "function_call" => {
            let name = json_str(payload, "name").unwrap_or("tool");
            builder.begin_tool(
                call_id(payload),
                name.to_string(),
                payload_input(payload, "arguments"),
                stamp,
            );
        }
        "custom_tool_call" => {
            let name = json_str(payload, "name").unwrap_or("tool");
            builder.begin_tool(
                call_id(payload),
                name.to_string(),
                payload_input(payload, "input"),
                stamp,
            );
        }
        "function_call_output" | "custom_tool_call_output" => {
            finish_output(builder, payload, stamp)
        }
        "local_shell_call" => {
            let input = payload.get("action").cloned().unwrap_or(Value::Null);
            builder.begin_tool(call_id(payload), "shell".into(), input, stamp);
        }
        "" => builder.malformed(),
        other => builder.note(&format!("response_item/{other}")),
    }
}

fn take_model_message(builder: &mut Builder, payload: &Value, stamp: Option<String>) {
    let kind = match json_str(payload, "role") {
        Some("user") => TextKind::User,
        Some("assistant") => TextKind::Assistant,
        Some(role) => {
            builder.note(&format!("response_item/{role}"));
            return;
        }
        None => {
            builder.malformed();
            return;
        }
    };
    let mut notes = Vec::new();
    let text = payload
        .get("content")
        .map(|content| render_content(content, &mut notes))
        .unwrap_or_default();
    builder.notes_from(notes);
    builder.add_text(Projection::Item, kind, &text, stamp);
}

fn finish_output(builder: &mut Builder, payload: &Value, stamp: Option<String>) {
    let (Some(id), Some(output)) = (call_id(payload), payload.get("output")) else {
        builder.malformed();
        return;
    };
    let mut notes = Vec::new();
    let (output, is_error) = tool_output(output, &mut notes);
    builder.notes_from(notes);
    builder.finish_tool(Done {
        id,
        name: json_str(payload, "name").map(str::to_string),
        input: None,
        output,
        is_error,
        timestamp: stamp,
    });
}

fn reasoning_text(payload: &Value) -> String {
    let summary = join_text(payload.get("summary"));
    if !summary.is_empty() {
        return summary;
    }
    join_text(payload.get("content"))
}

fn join_text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| json_str(item, "text"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn payload_input(payload: &Value, key: &str) -> Value {
    match payload.get(key) {
        Some(Value::String(text)) => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()))
        }
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

fn command_input(payload: &Value) -> Value {
    let mut map = Map::new();
    map.insert(
        "command".into(),
        payload
            .get("command")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new())),
    );
    if let Some(cwd) = payload.get("cwd").filter(|cwd| !cwd.is_null()) {
        map.insert("cwd".into(), cwd.clone());
    }
    Value::Object(map)
}

fn exec_failed(payload: &Value) -> bool {
    let status = json_str(payload, "status").unwrap_or("completed");
    let code = payload
        .get("exit_code")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    status != "completed" || code != 0
}

fn mcp_call(payload: &Value) -> (String, Value) {
    let invocation = payload.get("invocation");
    let server = invocation
        .and_then(|value| json_str(value, "server"))
        .unwrap_or("mcp");
    let tool = invocation
        .and_then(|value| json_str(value, "tool"))
        .unwrap_or("tool");
    let input = invocation
        .and_then(|value| value.get("arguments"))
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    (format!("{server}/{tool}"), input)
}

fn call_id(payload: &Value) -> Option<String> {
    json_str(payload, "call_id")
        .or_else(|| json_str(payload, "id"))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foreign::{Message, Skipped, Temp, Unsupported, link_file};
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
    fn reads_a_rollout_without_doubling_the_user_text() {
        let tmp = Temp::new();
        let token = json!({
            "timestamp": "2026-04-03T10:30:11Z",
            "ordinal": 11,
            "type": "event_msg",
            "payload": {"type": "token_count"}
        });
        let mut values = vec![
            json!({
                "timestamp": "2026-04-03T10:30:00Z",
                "ordinal": 1,
                "type": "session_meta",
                "payload": {
                    "timestamp": "2026-04-03T10:30:00Z",
                    "cwd": "/repo",
                    "id": "abc",
                    "session_id": "abc"
                }
            }),
            json!({
                "timestamp": "2026-04-03T10:30:01Z",
                "ordinal": 2,
                "type": "turn_context",
                "payload": {"cwd": "/repo", "model": "gpt-5.2"}
            }),
            json!({
                "timestamp": "2026-04-03T10:30:02Z",
                "ordinal": 3,
                "type": "event_msg",
                "payload": {"type": "user_message", "message": "Ship it"}
            }),
            json!({
                "timestamp": "2026-04-03T10:30:03Z",
                "ordinal": 4,
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Ship it"}]
                }
            }),
            json!({
                "timestamp": "2026-04-03T10:30:04Z",
                "ordinal": 5,
                "type": "event_msg",
                "payload": {"type": "agent_reasoning", "text": "checking"}
            }),
            json!({
                "timestamp": "2026-04-03T10:30:05Z",
                "ordinal": 6,
                "type": "event_msg",
                "payload": {"type": "agent_reasoning_raw_content", "text": "raw thought"}
            }),
            json!({
                "timestamp": "2026-04-03T10:30:06Z",
                "ordinal": 7,
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "shell",
                    "arguments": "{\"cmd\":\"ls\"}",
                    "call_id": "call-1"
                }
            }),
            json!({
                "timestamp": "2026-04-03T10:30:07Z",
                "ordinal": 8,
                "type": "event_msg",
                "payload": {
                    "type": "exec_command_begin",
                    "call_id": "call-1",
                    "command": ["ls"],
                    "cwd": "/repo",
                    "turn_id": "t"
                }
            }),
            json!({
                "timestamp": "2026-04-03T10:30:08Z",
                "ordinal": 9,
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call-1",
                    "output": "src"
                }
            }),
            json!({
                "timestamp": "2026-04-03T10:30:09Z",
                "ordinal": 10,
                "type": "event_msg",
                "payload": {"type": "agent_message", "message": "Done"}
            }),
            token.clone(),
        ];
        values.push(token);
        let path = tmp.file("rollout-test.jsonl", &body(&values));
        let transcript = read(&tmp.path, &path, Limits::default()).unwrap();
        assert_eq!(transcript.source, Source::Codex);
        assert_eq!(transcript.title.as_deref(), Some("Ship it"));
        assert_eq!(transcript.cwd.as_deref(), Some("/repo"));
        assert_eq!(transcript.model.as_deref(), Some("gpt-5.2"));
        assert_eq!(transcript.started.as_deref(), Some("2026-04-03T10:30:00Z"));
        assert!(!transcript.capped);
        assert_eq!(
            transcript.skipped,
            Skipped {
                malformed: 0,
                truncated: 0,
                duplicate: 3
            }
        );
        assert_eq!(
            transcript.unsupported,
            vec![Unsupported {
                kind: "event_msg/token_count".into(),
                count: 1
            }]
        );
        assert_eq!(transcript.messages.len(), 5);
        match &transcript.messages[0] {
            Message::User { text, .. } => assert_eq!(text, "Ship it"),
            other => panic!("{other:?}"),
        }
        match &transcript.messages[1] {
            Message::Thinking { text, .. } => assert_eq!(text, "checking"),
            other => panic!("{other:?}"),
        }
        match &transcript.messages[2] {
            Message::Thinking { text, .. } => assert_eq!(text, "raw thought"),
            other => panic!("{other:?}"),
        }
        match &transcript.messages[3] {
            Message::Tool(call) => {
                assert_eq!(call.name, "shell");
                assert_eq!(call.input["cmd"], "ls");
                assert_eq!(call.output.as_deref(), Some("src"));
                assert!(!call.is_error);
            }
            other => panic!("{other:?}"),
        }
        match &transcript.messages[4] {
            Message::Assistant { text, .. } => assert_eq!(text, "Done"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reads_shell_patch_and_mcp_calls() {
        let tmp = Temp::new();
        let path = tmp.file(
            "tools.jsonl",
            &body(&[
                json!({
                    "timestamp": "t1",
                    "ordinal": 1,
                    "type": "response_item",
                    "payload": {
                        "type": "local_shell_call",
                        "call_id": "l1",
                        "status": "completed",
                        "action": {"type": "exec", "command": ["pwd"]}
                    }
                }),
                json!({
                    "timestamp": "t2",
                    "ordinal": 2,
                    "type": "response_item",
                    "payload": {
                        "type": "custom_tool_call",
                        "call_id": "p1",
                        "name": "apply_patch",
                        "input": "diff"
                    }
                }),
                json!({
                    "timestamp": "t3",
                    "ordinal": 3,
                    "type": "response_item",
                    "payload": {
                        "type": "custom_tool_call_output",
                        "call_id": "p1",
                        "output": "ok"
                    }
                }),
                json!({
                    "timestamp": "t4",
                    "ordinal": 4,
                    "type": "event_msg",
                    "payload": {
                        "type": "mcp_tool_call_begin",
                        "call_id": "m1",
                        "invocation": {
                            "server": "fs",
                            "tool": "read",
                            "arguments": {"path": "a"}
                        }
                    }
                }),
                json!({
                    "timestamp": "t5",
                    "ordinal": 5,
                    "type": "event_msg",
                    "payload": {
                        "type": "mcp_tool_call_end",
                        "call_id": "m1",
                        "invocation": {"server": "fs", "tool": "read"},
                        "result": {"Ok": "data"}
                    }
                }),
                json!({
                    "timestamp": "t6",
                    "ordinal": 6,
                    "type": "response_item",
                    "payload": {"type": "message", "role": "developer", "content": "hidden"}
                }),
                json!("not-an-object"),
            ]),
        );
        let transcript = read(&tmp.path, &path, Limits::default()).unwrap();
        assert_eq!(transcript.messages.len(), 3);
        match &transcript.messages[0] {
            Message::Tool(call) => {
                assert_eq!(call.name, "shell");
                assert_eq!(call.input["command"], json!(["pwd"]));
            }
            other => panic!("{other:?}"),
        }
        match &transcript.messages[1] {
            Message::Tool(call) => {
                assert_eq!(call.name, "apply_patch");
                assert_eq!(call.input, json!("diff"));
                assert_eq!(call.output.as_deref(), Some("ok"));
            }
            other => panic!("{other:?}"),
        }
        match &transcript.messages[2] {
            Message::Tool(call) => {
                assert_eq!(call.name, "fs/read");
                assert_eq!(call.input["path"], "a");
                assert_eq!(call.output.as_deref(), Some("data"));
                assert!(!call.is_error);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(transcript.skipped.malformed, 1);
        assert_eq!(
            transcript.unsupported,
            vec![Unsupported {
                kind: "response_item/developer".into(),
                count: 1
            }]
        );
    }

    #[test]
    fn a_failed_command_is_marked_and_a_link_is_refused() {
        let tmp = Temp::new();
        let path = tmp.file(
            "fail.jsonl",
            &body(&[json!({
                "timestamp": "t",
                "ordinal": 1,
                "type": "event_msg",
                "payload": {
                    "type": "exec_command_end",
                    "call_id": "c",
                    "command": ["false"],
                    "aggregated_output": "no",
                    "exit_code": 1,
                    "status": "failed"
                }
            })]),
        );
        let transcript = read(&tmp.path, &path, Limits::default()).unwrap();
        match &transcript.messages[0] {
            Message::Tool(call) => {
                assert!(call.is_error);
                assert_eq!(call.output.as_deref(), Some("no"));
            }
            other => panic!("{other:?}"),
        }
        let link = tmp.path.join("link.jsonl");
        link_file(&path, &link);
        let err = read(&tmp.path, &link, Limits::default()).unwrap_err();
        assert!(err.contains("not following a link"), "{err}");
    }
}
