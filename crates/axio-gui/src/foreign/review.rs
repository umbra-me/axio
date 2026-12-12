//! Cases from the review of the first foreign-session reader (PR #281), one
//! group per finding.

use super::{
    Limits, Message, Source, Temp, ToolCall, Transcript, discover, link_dir, markdown, read_claude,
    read_codex,
};
use serde_json::{Value, json};
use std::path::Path;

fn lines(values: &[Value]) -> String {
    values.iter().map(|value| format!("{value}\n")).collect()
}

fn claude(root: &Path, path: &Path) -> Transcript {
    read_claude(root, path, Limits::default()).unwrap()
}

fn codex(root: &Path, path: &Path) -> Transcript {
    read_codex(root, path, Limits::default()).unwrap()
}

fn bare() -> Transcript {
    Transcript::empty(Source::ClaudeCode, Path::new("s.jsonl"))
}

/// Every result in the order it appears: (position, call id, output, failed).
fn results(transcript: &Transcript) -> Vec<(usize, &str, &str, bool)> {
    let mut out = Vec::new();
    for (at, message) in transcript.messages.iter().enumerate() {
        match message {
            Message::Tool(call) => {
                if let Some(output) = &call.output {
                    out.push((at, call.id.as_str(), output.as_str(), call.is_error));
                }
            }
            Message::ToolResult(result) => out.push((
                at,
                result.id.as_str(),
                result.output.as_str(),
                result.is_error,
            )),
            _ => {}
        }
    }
    out
}

fn texts(transcript: &Transcript) -> Vec<(&'static str, &str)> {
    transcript
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User { text, .. } => Some(("user", text.as_str())),
            Message::Assistant { text, .. } => Some(("assistant", text.as_str())),
            Message::Thinking { text, .. } => Some(("thinking", text.as_str())),
            _ => None,
        })
        .collect()
}

fn users(transcript: &Transcript) -> Vec<&str> {
    texts(transcript)
        .into_iter()
        .filter(|(kind, _)| *kind == "user")
        .map(|(_, text)| text)
        .collect()
}

fn unsupported(transcript: &Transcript, kind: &str) -> u64 {
    transcript
        .unsupported
        .iter()
        .find(|note| note.kind == kind)
        .map_or(0, |note| note.count)
}

fn turn(ordinal: u64) -> Value {
    json!({"timestamp": "t", "ordinal": ordinal, "type": "turn_context",
        "payload": {"cwd": "/work", "model": "gpt-5.2"}})
}

fn event(ordinal: u64, payload: Value) -> Value {
    json!({"timestamp": "t", "ordinal": ordinal, "type": "event_msg", "payload": payload})
}

fn item(ordinal: u64, payload: Value) -> Value {
    json!({"timestamp": "t", "ordinal": ordinal, "type": "response_item", "payload": payload})
}

fn user_event(ordinal: u64, text: &str) -> Value {
    event(ordinal, json!({"type": "user_message", "message": text}))
}

fn user_item(ordinal: u64, text: &str) -> Value {
    item(
        ordinal,
        json!({"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": text}]}),
    )
}

fn call(ordinal: u64, id: &str) -> Value {
    item(
        ordinal,
        json!({"type": "function_call", "name": "shell",
            "arguments": "{\"cmd\":\"ls\"}", "call_id": id}),
    )
}

fn api_key() -> String {
    format!("sk-proj-{}", "Z9".repeat(15))
}

// P1: credentials leak through clipping, rendering and encoded fields.

#[test]
fn a_title_is_redacted_before_its_clip() {
    let tmp = Temp::new();
    let key = api_key();
    let text = format!("{} {key}", "x".repeat(70));
    let path = tmp.file(
        "s.jsonl",
        &lines(&[json!({"type": "user", "uuid": "u",
            "message": {"role": "user", "content": text}})]),
    );
    let transcript = claude(&tmp.path, &path);
    let title = transcript.title.clone().unwrap();
    assert!(!title.contains("sk-proj"), "{title}");
    let found = discover(&tmp.path).unwrap();
    assert!(!format!("{:?}", found[0].title).contains("sk-proj"));
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(!md.contains("sk-proj"), "{md}");
}

#[test]
fn a_tool_result_is_redacted_before_its_bound() {
    let key = api_key();
    let mut transcript = bare();
    transcript.messages = vec![Message::Tool(ToolCall {
        id: "1".into(),
        name: "Bash".into(),
        input: json!({}),
        output: Some(format!("token {key} end")),
        is_error: false,
        timestamp: None,
    })];
    let md = markdown(&transcript, Path::new("/Users/dev"), 14);
    assert!(!md.contains("sk-proj"), "{md}");
    assert!(md.contains("[truncated]"), "{md}");
}

#[test]
fn tool_input_strings_are_redacted_as_decoded_text() {
    let key = api_key();
    let mut transcript = bare();
    transcript.messages = vec![Message::Tool(ToolCall {
        id: "1".into(),
        name: "Bash".into(),
        // Serialized, the newline is `\n` and the key no longer starts a word.
        input: json!({"script": format!("export A=1\n{key}"), "args": [key.clone()]}),
        output: None,
        is_error: false,
        timestamp: None,
    })];
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(!md.contains("sk-proj"), "{md}");
}

/// The shapes from the review, through the whole export and the shared
/// matcher: JWTs, assignments, `.env` lines, Basic auth, URL userinfo, and
/// keys split by zero-width characters, a line break, or JSON escapes.
#[test]
fn credentials_in_every_field_are_redacted_by_the_shared_matcher() {
    let jwt = [
        "eyJhbGciOiJIUzI1NiJ9",
        "eyJzdWIiOiJmaXh0dXJlIn0",
        "ZmFrZS1zaWduYXR1cmU",
    ]
    .join(".");
    let key = format!("sk-{}", "Z9".repeat(15));
    let body = "Z9".repeat(15);
    let samples = [
        format!("token {jwt} end"),
        format!("Authorization: Bearer {jwt}"),
        "api_key=fake-example-value".to_string(),
        "OPENAI_API_KEY=fake-env-value".to_string(),
        "Authorization: Basic ZmFrZS11c2VyOmZha2UtcGFzcw==".to_string(),
        "https://user:fake-url-password@example.invalid/a".to_string(),
        format!("s\u{200b}k-\u{2060}{body}"),
        format!("s\n  k-{body}"),
        format!("s\\u200dk\\u002d{body}"),
    ];
    let leaks = [
        "ZmFrZS1zaWduYXR1cmU",
        "eyJzdWIiOiJmaXh0dXJlIn0",
        "fake-example-value",
        "fake-env-value",
        "ZmFrZS11c2VyOmZha2UtcGFzcw",
        "fake-url-password",
        &body,
    ];
    let mut transcript = bare();
    transcript.title = Some(format!("{} {jwt}", "x".repeat(70)));
    transcript.messages = samples
        .iter()
        .map(|text| Message::User {
            text: text.clone(),
            timestamp: None,
        })
        .collect();
    transcript.messages.push(Message::Tool(ToolCall {
        id: "1".into(),
        name: "Bash".into(),
        input: json!({"password": "fake passphrase", "env": {"api_key": "fake-example-value"}}),
        output: Some(format!("{} {key}", "y".repeat(10))),
        is_error: false,
        timestamp: None,
    }));
    let md = markdown(&transcript, Path::new("/Users/dev"), 14);
    for leak in leaks.iter().chain(&["fake passphrase", &key[..8]]) {
        assert!(!md.contains(leak), "{leak} leaked:\n{md}");
    }
}

#[test]
fn ordinary_words_are_not_redacted() {
    for plain in [
        "Bearer championship results",
        "the token economy and a password reset email",
        "sketch the sk-short plan",
    ] {
        let mut transcript = bare();
        transcript.messages = vec![Message::Assistant {
            text: plain.into(),
            timestamp: None,
        }];
        let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
        assert!(md.contains(plain), "{md}");
    }
}

// P1: a repeated message is not a duplicate projection.

#[test]
fn a_yes_in_a_later_turn_is_not_the_same_yes() {
    let tmp = Temp::new();
    let path = tmp.file(
        "yes.jsonl",
        &lines(&[
            turn(1),
            user_event(2, "yes"),
            event(3, json!({"type": "agent_message", "message": "on it"})),
            turn(4),
            user_item(5, "yes"),
        ]),
    );
    assert_eq!(users(&codex(&tmp.path, &path)), ["yes", "yes"]);
}

#[test]
fn the_model_yes_can_arrive_before_the_legacy_yes() {
    let tmp = Temp::new();
    let path = tmp.file(
        "yes-first.jsonl",
        &lines(&[
            turn(1),
            user_item(2, "yes"),
            call(3, "c"),
            turn(4),
            user_event(5, "yes"),
        ]),
    );
    assert_eq!(users(&codex(&tmp.path, &path)), ["yes", "yes"]);
}

#[test]
fn one_turn_pairs_each_copy_once_in_either_order() {
    let tmp = Temp::new();
    let agent_event = |n| event(n, json!({"type": "agent_message", "message": "ok"}));
    let agent_item = |n| {
        item(
            n,
            json!({"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": "ok"}]}),
        )
    };
    let path = tmp.file(
        "pairs.jsonl",
        &lines(&[
            turn(1),
            user_event(2, "yes"),
            call(3, "c1"),
            agent_item(4),
            user_item(5, "yes"),
            agent_event(6),
            turn(7),
            user_item(8, "yes"),
            agent_event(9),
            call(10, "c2"),
            user_event(11, "yes"),
            agent_item(12),
        ]),
    );
    let transcript = codex(&tmp.path, &path);
    assert_eq!(
        texts(&transcript),
        [
            ("user", "yes"),
            ("assistant", "ok"),
            ("user", "yes"),
            ("assistant", "ok"),
        ]
    );
    assert_eq!(transcript.skipped.duplicate, 4);
}

#[test]
fn an_ambiguous_pair_keeps_every_copy() {
    let tmp = Temp::new();
    let path = tmp.file(
        "ambiguous.jsonl",
        &lines(&[
            turn(1),
            user_item(2, "yes"),
            user_item(3, "yes"),
            user_event(4, "yes"),
        ]),
    );
    assert_eq!(users(&codex(&tmp.path, &path)), ["yes", "yes", "yes"]);
}

#[test]
fn the_ordinal_alone_identifies_a_paginated_record() {
    let tmp = Temp::new();
    let completed = |n, text: &str| {
        event(
            n,
            json!({"type": "item_completed", "item": {"type": "UserMessage", "id": "u",
                "content": [{"type": "text", "text": text}]}}),
        )
    };
    let mut repeat = completed(5, "again");
    repeat["timestamp"] = json!("t-later");
    let path = tmp.file(
        "paged.jsonl",
        &lines(&[
            turn(1),
            completed(2, "yes"),
            turn(3),
            completed(4, "yes"),
            completed(5, "again"),
            repeat,
        ]),
    );
    let transcript = codex(&tmp.path, &path);
    assert_eq!(users(&transcript), ["yes", "yes", "again"]);
    assert_eq!(transcript.skipped.duplicate, 1);
    assert_eq!(unsupported(&transcript, "item_completed/UserMessage"), 0);
}

// P2: tool results keep their failure and their place.

#[test]
fn a_failed_completion_wins_over_a_plain_output() {
    let tmp = Temp::new();
    let failed = event(
        3,
        json!({"type": "item_completed", "item": {"type": "CommandExecution",
            "id": "exec-1", "command": ["false"], "cwd": "/work", "status": "failed",
            "aggregated_output": "no", "exit_code": 1}}),
    );
    let plain = item(
        2,
        json!({"type": "function_call_output", "call_id": "exec-1", "output": "plain"}),
    );
    let path = tmp.file("exec.jsonl", &lines(&[call(1, "exec-1"), plain, failed]));
    let transcript = codex(&tmp.path, &path);
    assert_eq!(results(&transcript), [(0, "exec-1", "no", true)]);
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(md.contains("## shell (failed)"), "{md}");
}

#[test]
fn a_legacy_mcp_result_marked_is_error_fails() {
    let tmp = Temp::new();
    let end = event(
        2,
        json!({"type": "mcp_tool_call_end", "call_id": "m1",
            "invocation": {"server": "fs", "tool": "read", "arguments": {"path": "a"}},
            "result": {"Ok": {"content": [{"type": "text", "text": "denied"}],
                "isError": true}}}),
    );
    let begin = event(
        1,
        json!({"type": "mcp_tool_call_begin", "call_id": "m1",
            "invocation": {"server": "fs", "tool": "read", "arguments": {"path": "a"}}}),
    );
    let path = tmp.file("mcp.jsonl", &lines(&[begin, end]));
    assert_eq!(
        results(&codex(&tmp.path, &path)),
        [(0, "m1", "denied", true)]
    );
}

#[test]
fn a_paginated_mcp_error_fails_with_its_message() {
    let tmp = Temp::new();
    let path = tmp.file(
        "mcp-item.jsonl",
        &lines(&[event(
            1,
            json!({"type": "item_completed", "item": {"type": "McpToolCall", "id": "m2",
                "server": "fs", "tool": "read", "arguments": {}, "status": "failed",
                "error": {"message": "server gone"}}}),
        )]),
    );
    assert_eq!(
        results(&codex(&tmp.path, &path)),
        [(0, "m2", "server gone", true)]
    );
}

#[test]
fn a_result_stays_after_the_assistant_line_logged_before_it() {
    let tmp = Temp::new();
    let path = tmp.file(
        "order.jsonl",
        &lines(&[
            call(1, "c1"),
            event(2, json!({"type": "agent_message", "message": "looking"})),
            item(
                3,
                json!({"type": "function_call_output", "call_id": "c1", "output": "src"}),
            ),
        ]),
    );
    let transcript = codex(&tmp.path, &path);
    assert!(
        matches!(&transcript.messages[1], Message::Assistant { text, .. } if text == "looking")
    );
    assert_eq!(results(&transcript), [(2, "c1", "src", false)]);
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    let looking = md.find("looking").unwrap();
    let src = md.find("src").unwrap();
    assert!(looking < src, "{md}");
    assert!(!md.contains("No result"), "{md}");
}

#[test]
fn an_interrupted_call_shows_with_no_result() {
    let tmp = Temp::new();
    let path = tmp.file(
        "open.jsonl",
        &lines(&[event(
            1,
            json!({"type": "item_completed", "item": {"type": "CommandExecution",
                "id": "exec-open", "command": ["sleep"], "cwd": "/work",
                "status": "in_progress"}}),
        )]),
    );
    let transcript = codex(&tmp.path, &path);
    assert!(matches!(&transcript.messages[..], [Message::Tool(call)] if call.output.is_none()));
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(md.contains("_No result was logged._"), "{md}");
}

// P2: attachments become markers, and unknown content is counted.

#[test]
fn an_image_only_prompt_is_a_message_and_its_unknown_block_is_counted() {
    let tmp = Temp::new();
    let blob = "A".repeat(80);
    let path = tmp.file(
        "image.jsonl",
        &lines(&[item(
            1,
            json!({"type": "message", "role": "user", "content": [
                {"type": "input_image", "image_url": format!("data:image/png;base64,{blob}")},
                {"type": "mystery", "data": blob}
            ]}),
        )]),
    );
    let transcript = codex(&tmp.path, &path);
    assert_eq!(users(&transcript), ["[image]"]);
    assert_eq!(unsupported(&transcript, "content/mystery"), 1);
    assert!(!format!("{transcript:?}").contains(&blob));
}

#[test]
fn legacy_prompt_images_and_output_images_are_markers() {
    let tmp = Temp::new();
    let blob = "C".repeat(80);
    let data = format!("data:image/png;base64,{blob}");
    let path = tmp.file(
        "legacy-image.jsonl",
        &lines(&[
            event(
                1,
                json!({"type": "user_message", "message": "look", "images": [data]}),
            ),
            call(2, "v1"),
            item(
                3,
                json!({"type": "function_call_output", "call_id": "v1", "output": [
                    {"type": "input_text", "text": "seen"},
                    {"type": "input_image", "image_url": data}
                ]}),
            ),
        ]),
    );
    let transcript = codex(&tmp.path, &path);
    assert_eq!(users(&transcript), ["look\n[image]"]);
    assert_eq!(results(&transcript), [(1, "v1", "seen\n[image]", false)]);
    assert!(!format!("{transcript:?}").contains(&blob));
}

#[test]
fn a_nested_claude_image_is_a_marker_and_unknown_types_are_counted() {
    let tmp = Temp::new();
    let blob = "B".repeat(40);
    let path = tmp.file(
        "nested.jsonl",
        &lines(&[
            json!({"type": "assistant", "uuid": "a", "message": {"role": "assistant",
                "content": [{"type": "tool_use", "id": "t", "name": "Read",
                    "input": {"file": "a"}}]}}),
            json!({"type": "user", "uuid": "u", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": [
                    {"type": "image", "source": {"type": "base64", "data": blob}},
                    {"type": "widget", "nested": {"type": "mystery"}}
                ]}
            ]}}),
        ]),
    );
    let transcript = claude(&tmp.path, &path);
    assert!(!format!("{transcript:?}").contains(&blob));
    assert_eq!(results(&transcript), [(0, "t", "[image]", false)]);
    assert_eq!(unsupported(&transcript, "content/widget"), 1);
    assert_eq!(unsupported(&transcript, "content/mystery"), 1);
}

#[test]
fn a_known_record_missing_its_body_is_malformed() {
    let tmp = Temp::new();
    let path = tmp.file(
        "bare.jsonl",
        &lines(&[
            item(1, json!({"type": "function_call_output", "call_id": "c1"})),
            event(2, json!({"type": "mcp_tool_call_end", "call_id": "m"})),
            event(3, json!({"type": "item_completed"})),
        ]),
    );
    let transcript = codex(&tmp.path, &path);
    assert_eq!(transcript.skipped.malformed, 3);
    assert!(transcript.messages.is_empty());
}

// P2: side conversations keep their provenance.

#[test]
fn a_sidechain_does_not_name_the_session_or_its_listing() {
    let tmp = Temp::new();
    let path = tmp.file(
        "main.jsonl",
        &lines(&[
            json!({"type": "user", "uuid": "s", "isSidechain": true, "agentId": "agent-1",
                "gitBranch": "main", "cwd": "/elsewhere",
                "message": {"role": "user", "content": "branch task"}}),
            json!({"type": "user", "uuid": "m", "isSidechain": false, "gitBranch": "main",
                "cwd": "/work", "timestamp": "2026-01-02T00:00:00Z",
                "message": {"role": "user", "content": "main hello"}}),
        ]),
    );
    let transcript = claude(&tmp.path, &path);
    assert_eq!(transcript.title.as_deref(), Some("main hello"));
    assert_eq!(transcript.cwd.as_deref(), Some("/work"));
    assert_eq!(transcript.sidechains.len(), 1);
    assert_eq!(transcript.sidechains[0].message, 0);
    assert_eq!(transcript.sidechains[0].agent.as_deref(), Some("agent-1"));
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(md.contains("## You · side conversation `agent-1`"), "{md}");
    assert_eq!(md.matches("side conversation").count(), 1, "{md}");

    tmp.file(
        "subagents/agent-9.jsonl",
        &lines(&[json!({"type": "user", "message": {"role": "user", "content": "child"}})]),
    );
    let found = discover(&tmp.path).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].path, path);
    assert_eq!(found[0].title.as_deref(), Some("main hello"));
}

// P2: no link is followed anywhere below the chosen folder.

#[test]
fn a_log_under_a_linked_folder_is_not_read() {
    let tmp = Temp::new();
    let real = tmp.path.join("real");
    tmp.file(
        "real/sub/log.jsonl",
        &lines(&[json!({"type": "user", "message": {"role": "user", "content": "hi"}})]),
    );
    link_dir(&real.join("sub"), &real.join("linked"));
    let err = read_claude(&real, &real.join("linked/log.jsonl"), Limits::default()).unwrap_err();
    assert!(err.contains("not following a link"), "{err}");
    let err = read_codex(&real, &real.join("linked/log.jsonl"), Limits::default()).unwrap_err();
    assert!(err.contains("not following a link"), "{err}");
    let found = discover(&real).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].path.ends_with("sub/log.jsonl"));
}

// P2: Markdown from the log stays literal.

#[test]
fn headings_and_metadata_stay_literal() {
    let mut transcript = bare();
    transcript.title = Some("Status *draft* <b>x</b> ~~old~~".into());
    transcript.model = Some("gpt`5".into());
    transcript.messages = vec![Message::Tool(ToolCall {
        id: "1".into(),
        name: "# _tool_".into(),
        input: json!({}),
        output: Some("ok".into()),
        is_error: false,
        timestamp: Some("*now*".into()),
    })];
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(
        md.starts_with("# Status \\*draft\\* &lt;b&gt;x&lt;/b&gt; \\~\\~old\\~\\~\n"),
        "{md}"
    );
    assert!(md.contains("``gpt`5``"), "{md}");
    assert!(md.contains("## \\# \\_tool\\_\n"), "{md}");
    assert!(md.contains("_\\*now\\*_"), "{md}");
}

#[test]
fn prose_html_and_images_are_inert_and_code_stays_exact() {
    let mut transcript = bare();
    let text = concat!(
        "see <b>x</b> & ![cat](https://example.invalid/a.png) and `Vec<u8>`\n",
        "```rust\n",
        "let v: Vec<u8> = a && b;\n",
        "```\n",
        "then ![ref][img]\n",
        "\n",
        "[img]: https://example.invalid/b.png",
    );
    transcript.messages = vec![Message::Assistant {
        text: text.into(),
        timestamp: None,
    }];
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(
        md.contains("see &lt;b&gt;x&lt;/b&gt; &amp; \\![cat]("),
        "{md}"
    );
    assert!(md.contains("and `Vec<u8>`\n"), "{md}");
    assert!(
        md.contains("```rust\nlet v: Vec<u8> = a && b;\n```\n"),
        "{md}"
    );
    assert!(md.contains("then \\![ref][img]"), "{md}");
}

#[test]
fn an_unclosed_code_block_cannot_swallow_the_export() {
    let mut transcript = bare();
    transcript.messages = vec![
        Message::User {
            text: "````\nopen <b>".into(),
            timestamp: None,
        },
        Message::Assistant {
            text: "after".into(),
            timestamp: None,
        },
    ];
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(md.contains("````\nopen <b>\n````\n\n## Assistant"), "{md}");
}

#[test]
fn a_fence_outgrows_the_backticks_it_holds() {
    let mut transcript = bare();
    transcript.messages = vec![Message::Tool(ToolCall {
        id: "1".into(),
        name: "Bash".into(),
        input: json!({"note": "````"}),
        output: Some("```\n<b>raw</b>".into()),
        is_error: false,
        timestamp: None,
    })];
    let md = markdown(&transcript, Path::new("/Users/dev"), 1000);
    assert!(
        md.contains("`````json\n{\n  \"note\": \"````\"\n}\n`````"),
        "{md}"
    );
    assert!(md.contains("````text\n```\n<b>raw</b>\n````"), "{md}");
}

// P2: bounds keep a session listed and say when an export is partial.

#[test]
fn a_long_session_meta_stays_a_candidate() {
    let tmp = Temp::new();
    let mut line = String::from(
        r#"{"timestamp":"2026-01-02T00:00:00Z","type":"session_meta","payload":{"id":"x","note":"say \"cwd\": \"nope\"","cwd":"/work","instructions":""#,
    );
    line.push_str(&"x".repeat(20_000));
    line.push_str("\"}}\n");
    tmp.file("rollout-big.jsonl", &line);
    let found = discover(&tmp.path).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].source, Source::Codex);
    assert_eq!(found[0].cwd.as_deref(), Some("/work"));
    assert_eq!(found[0].started.as_deref(), Some("2026-01-02T00:00:00Z"));
}

#[test]
fn a_capped_read_says_so_in_the_export() {
    let tmp = Temp::new();
    let path = tmp.file(
        "two.jsonl",
        &lines(&[
            json!({"type": "user", "uuid": "a", "message": {"role": "user", "content": "one"}}),
            json!({"type": "user", "uuid": "b", "message": {"role": "user", "content": "two"}}),
        ]),
    );
    let by_records = Limits {
        max_bytes: 1_000_000,
        max_records: 1,
    };
    let transcript = read_claude(&tmp.path, &path, by_records).unwrap();
    let md = markdown(&transcript, Path::new("/Users/dev"), 100);
    assert!(
        md.contains("_Partial: the read stopped after 1 record;"),
        "{md}"
    );
    let by_bytes = Limits {
        max_bytes: 80,
        max_records: 100,
    };
    let transcript = read_claude(&tmp.path, &path, by_bytes).unwrap();
    let md = markdown(&transcript, Path::new("/Users/dev"), 100);
    assert!(
        md.contains("_Partial: the read stopped at the size limit;"),
        "{md}"
    );
}

#[test]
fn unsupported_types_are_counted_per_kind() {
    let tmp = Temp::new();
    let mut records = Vec::new();
    for n in 0..300u64 {
        records.push(event(n + 1, json!({"type": format!("kind_{}", n % 3)})));
    }
    let path = tmp.file("many.jsonl", &lines(&records));
    let transcript = codex(&tmp.path, &path);
    assert_eq!(transcript.unsupported.len(), 3);
    assert!(transcript.unsupported.iter().all(|note| note.count == 100));
}

// P2: the home folder folds in every form it is written in, and only there.

#[test]
fn home_folding_respects_siblings_and_punctuation() {
    let home = "/Users/dev";
    let sibling = format!("{home}2");
    let dotted = format!("{home}.old/a");
    let mut transcript = bare();
    transcript.messages = vec![Message::User {
        text: format!(
            "keep {sibling}, {dotted} and /mnt{home}; fold \"{home}\", ({home}), {home}. **{home}** `{home}`"
        ),
        timestamp: None,
    }];
    let md = markdown(&transcript, Path::new(home), 100);
    let expected =
        format!("keep {sibling}, {dotted} and /mnt{home}; fold \"~\", (~), ~. **~** `~`");
    assert!(md.contains(&expected), "{md}");
}

#[test]
fn a_windows_home_folds_in_any_case_and_inside_json() {
    let win = ["C:", "Users", "dev"].join("\\");
    let mut transcript = bare();
    transcript.cwd = Some(format!("{}\\work", win.to_uppercase()));
    transcript.messages = vec![
        Message::User {
            text: format!("see {}/work", win.replace('\\', "/").to_lowercase()),
            timestamp: None,
        },
        Message::Tool(ToolCall {
            id: "1".into(),
            name: "Read".into(),
            input: json!({"path": format!("{win}\\work\\a.txt"), "dirs": [win.clone()]}),
            output: Some(format!("{}\\work", win.to_lowercase())),
            is_error: false,
            timestamp: None,
        }),
    ];
    let md = markdown(&transcript, Path::new(&win), 100);
    assert!(!md.to_lowercase().contains("users"), "{md}");
    assert!(md.contains("\"~\\\\work\\\\a.txt\""), "{md}");
    assert!(md.contains("see ~/work"), "{md}");
}
