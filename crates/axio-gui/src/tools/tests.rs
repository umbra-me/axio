use super::*;
use axio_core::{
    message::{Block, Message},
    session::Entry,
};
use serde_json::json;
use std::{path::Path, time::Duration};

pub(super) fn recorded(name: &str) -> Vec<Entry> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/sessions")
        .join(name);
    axio_core::session::history(&path).unwrap()
}

#[test]
fn a_recorded_call_and_result_make_one_row() {
    let rows = tool_rows(&recorded("small.jsonl"), Path::new("/work"), false);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].at, (1, 1));
    let bash = &rows[0].cards()[0];
    assert_eq!(bash.kind, ToolKind::Bash);
    assert_eq!(bash.target, "cargo test -p parser");
    assert_eq!(bash.status, ToolStatus::Failed);
    assert_eq!(bash.duration, None);
    let result = bash.result.as_ref().unwrap();
    assert_eq!(result.summary, "line 1");
    assert_eq!(
        result.preview(),
        (
            "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8",
            2
        )
    );

    let edit = &rows[1].cards()[0];
    assert_eq!(edit.target, "src/parse.rs");
    assert_eq!(edit.status, ToolStatus::Done);
    let change = edit.change.as_ref().unwrap();
    assert_eq!(change.before.as_deref(), Some("a"));
    assert_eq!(change.after, "b");
}

#[test]
fn recorded_read_groups_stop_at_failure_text_and_mutation() {
    let rows = tool_rows(&recorded("tool-cards.jsonl"), Path::new("/work"), false);
    assert_eq!(rows[0].at, (1, 0));
    assert_eq!(
        rows[0].read_summary().as_deref(),
        Some("Read 1 file, searched 2 times")
    );
    let grouped: Vec<_> = rows[0]
        .cards()
        .iter()
        .map(|card| card.id.as_str())
        .collect();
    assert_eq!(grouped, ["one", "two", "three"]);
    assert_eq!(
        rows[0].cards()[0].result.as_ref().unwrap().output(),
        "[image, 1 KB: shown to you after the tool results]"
    );
    assert_eq!(rows[1].cards()[0].status, ToolStatus::Failed);
    for (index, id) in [(1, "four"), (2, "five"), (3, "six"), (4, "seven")] {
        assert_eq!(rows[index].read_summary(), None);
        assert_eq!(rows[index].cards()[0].id, id);
    }
}

#[test]
fn recorded_cards_keep_request_text_and_distinguish_outcomes() {
    let rows = tool_rows(&recorded("tool-cards.jsonl"), Path::new("/work"), false);
    let cards: Vec<_> = rows.iter().flat_map(ToolRow::cards).collect();
    let write = cards.iter().find(|card| card.id == "seven").unwrap();
    assert_eq!(write.kind, ToolKind::Write);
    let change = write.change.as_ref().unwrap();
    assert_eq!(change.before, None);
    assert_eq!(change.after, "sample\r\n");

    let denied = cards.iter().find(|card| card.id == "eight").unwrap();
    assert_eq!(denied.status, ToolStatus::Denied);
    let change = denied.change.as_ref().unwrap();
    assert_eq!(change.before.as_deref(), Some("sample\r\n"));
    assert_eq!(change.after, "");

    let agent = cards.iter().find(|card| card.id == "nine").unwrap();
    assert_eq!(agent.kind, ToolKind::Agent);
    assert_eq!(agent.title, "Agent explore");
    assert_eq!(agent.target, "Find parser tests");
    let mcp = cards.iter().find(|card| card.id == "ten").unwrap();
    assert_eq!(mcp.kind, ToolKind::Mcp);
    assert_eq!(mcp.target, "docs · lookup");
    assert_eq!(mcp.result.as_ref().unwrap().output(), "Parser guide");
    let unknown = cards.iter().find(|card| card.id == "eleven").unwrap();
    assert_eq!(unknown.kind, ToolKind::Other);
    assert_eq!(unknown.title, "Inspect");
    assert!(unknown.target.starts_with("src/some/"));
    assert!(unknown.accessible_label().contains("Inspect src/some/"));

    for id in ["twelve", "thirteen", "fourteen"] {
        let stopped = cards.iter().find(|card| card.id == id).unwrap();
        assert_eq!(stopped.status, ToolStatus::Cancelled);
    }
    let reused_id = cards.iter().rev().find(|card| card.id == "one").unwrap();
    assert_eq!(reused_id.kind, ToolKind::Bash);
    assert_eq!(reused_id.status, ToolStatus::Failed);
    assert_eq!(reused_id.result.as_ref().unwrap().exit_code, Some(1));
}

#[test]
fn a_live_call_can_finish_with_measured_duration() {
    let call = Block::ToolCall {
        id: "live".into(),
        name: "Bash".into(),
        input: json!({"command": format!("echo {}\necho end", "é".repeat(180))}),
    };
    let mut card = ToolCard::from_call(&call, Path::new("/work")).unwrap();
    assert_eq!(card.status, ToolStatus::Running);
    assert!(card.result.is_none());
    assert!(card.target.chars().count() < 100);
    assert!(card.target.ends_with("… (+1 line)"));
    assert!(card.accessible_label().contains(&card.target));
    assert!(!card.accessible_label().contains("echo end"));
    let duration = Duration::from_millis(280);
    card.finish("", false, Some(duration));
    assert_eq!(card.status, ToolStatus::Done);
    assert_eq!(card.duration, Some(duration));
    assert_eq!(card.result.as_ref().unwrap().summary, "No output");
}

#[test]
fn only_the_latest_assistant_batch_can_keep_unanswered_calls_running() {
    let mut entries = recorded("tool-cards.jsonl");
    let orphan = Entry::Said(Message::Assistant {
        content: vec![Block::ToolCall {
            id: "old".into(),
            name: "Read".into(),
            input: json!({"file_path": "old.txt"}),
        }],
    });
    entries.insert(0, orphan);
    let Entry::Said(Message::Assistant { content }) = entries.last_mut().unwrap() else {
        panic!("last assistant batch")
    };
    content.push(Block::ToolCall {
        id: "answered".into(),
        name: "Read".into(),
        input: json!({"file_path":"example.txt"}),
    });
    entries.push(Entry::Said(Message::User {
        content: vec![Block::ToolResult {
            id: "answered".into(),
            output: "example".into(),
            is_error: false,
        }],
    }));
    for live in [false, true] {
        let rows = tool_rows(&entries, Path::new("/work"), live);
        assert_eq!(rows[0].cards()[0].status, ToolStatus::Cancelled);
        let tail = &rows[rows.len() - 2..];
        assert_eq!(tail[0].cards()[0].id, "fourteen");
        assert_eq!(
            tail[0].cards()[0].status,
            if live {
                ToolStatus::Running
            } else {
                ToolStatus::Cancelled
            }
        );
        assert_eq!(tail[0].cards()[0].result.is_none(), live);
        assert_eq!(tail[1].cards()[0].status, ToolStatus::Done);
    }
}

#[test]
fn core_refusals_and_interruptions_have_distinct_statuses() {
    use ToolStatus::{Cancelled, Denied, Failed};
    // Keep the recorded wording literal to check that old transcripts still classify.
    // crates/axio-core/src/permissions.rs:854,866: deny rule and plan mode.
    // crates/axio-core/src/agent.rs:537-542,601,1694,1711: absent prompt, refusal and hook overrides.
    // crates/axio-core/src/scope.rs:126-163: scoped work refuses a path or search.
    // crates/axio-core/src/agent.rs:1235,1283-1286,1367-1372,1682,1824: skipped or cancelled.
    // crates/axio-core/src/subagent.rs:350,363 and mcp.rs:1162: stopped children and MCP.
    // crates/axio-core/src/tool_status.rs:66, tools.rs:436 and agent.rs:1741: stop and hook notes.
    // crates/axio-core/src/session.rs:159: repaired interrupted request.
    let cases = [
        ("denied by the rule Bash(cargo)", Denied),
        (
            "plan mode: files and commands are read-only; propose a plan instead, and the user will switch modes to carry it out",
            Denied,
        ),
        (
            "not run: Edit needs permission and there is no one to ask; the user can allow it with --permission-mode acceptEdits or bypassPermissions, or an allow rule in settings",
            Denied,
        ),
        (
            "not run: Bash needs permission and there is no one to ask; the user can allow it with --permission-mode bypassPermissions, or an allow rule such as \"Bash(cargo)\" in settings",
            Denied,
        ),
        ("the user declined this call", Denied),
        ("the user declined this call (approval required)", Denied),
        ("blocked by a hook: read-only day", Denied),
        (
            "Refused by axio work's scope: source.txt: outside --read and --write.",
            Denied,
        ),
        (
            "Refused by axio work's scope: source.txt: outside --write.",
            Denied,
        ),
        (
            "Refused by axio work's scope: source.txt: cannot tell where this path leads.",
            Denied,
        ),
        (
            "Refused by axio work's scope: source.txt: the file has other hard links, which may lead outside --write.",
            Denied,
        ),
        (
            "Refused by axio work's scope: src: searches outside --read and --write.",
            Denied,
        ),
        ("not run: the turn limit was reached", Cancelled),
        ("not run: the user stopped the turn", Cancelled),
        ("not run: a hook ended the turn (read-only day)", Cancelled),
        ("[stopped by the user]", Cancelled),
        ("not run: [stopped by the user]", Cancelled),
        ("not finished: [stopped by the user]", Cancelled),
        (
            "step one\n\nstep two\n[stopped by the user]\n\n[PostToolUse hook] log retained",
            Cancelled,
        ),
        ("interrupted before the tool ran", Cancelled),
        ("not run: there is no tool here", Failed),
        ("Permission denied (os error 13)", Failed),
    ];
    let mut failures = Vec::new();
    for (output, expected) in cases {
        let mut card = call("Bash", json!({"command": "cargo test"}));
        card.finish(output, true, None);
        if card.status != expected {
            failures.push((output, card.status, expected));
        }
        card.finish(output, false, None);
        assert_eq!(card.status, ToolStatus::Done, "{output}");
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

fn call(name: &str, input: serde_json::Value) -> ToolCard {
    ToolCard::from_call(
        &Block::ToolCall {
            id: "sample".into(),
            name: name.into(),
            input,
        },
        Path::new("/work"),
    )
    .unwrap()
}

#[test]
fn a_100k_character_output_line_is_clipped_without_splitting_a_combining_mark() {
    let mut card = call("Bash", json!({"command": "echo result"}));
    let long = format!("{}e\u{301}{}", "x".repeat(1998), "y".repeat(98000));
    card.finish(&format!("{long}\nlast\n\n "), false, None);
    let result = card.result.as_ref().unwrap();
    let (preview, more) = result.preview();
    assert_eq!(more, 0);
    let (first, last) = preview.split_once('\n').unwrap();
    assert_eq!(first, format!("{}…", "x".repeat(1998)));
    assert_eq!(last, "last");
    assert_eq!(result.output(), preview);

    card.finish("retained\n\n  \n", false, None);
    assert_eq!(card.result.as_ref().unwrap().output(), "retained");
}

#[test]
fn a_20k_line_write_keeps_its_lines_and_original_diff_text() {
    let content: String = (1..=20_000).map(|n| format!("write line {n}\n")).collect();
    let card = call(
        "Write",
        json!({"file_path": "sample.txt", "content": content}),
    );
    let input = card.display_input();
    let (visible, remaining) = super::model::preview_lines(&input, 8);
    assert_eq!(visible.lines().count(), 8);
    assert_eq!(remaining, 19_995);
    assert!(!visible.contains("write line 20000"));
    assert!(input.lines().any(|line| line == "write line 20000"));
    assert_eq!(card.change.as_ref().unwrap().after, content);
}

#[test]
fn a_shell_exit_code_before_hook_notes_appears_once_in_the_label() {
    let mut card = call("Bash", json!({"command":"false"}));
    card.finish(
        "\n[exit code 7]\n\n[PostToolUse hook] recorded by the hook\n\n[exit code 99]",
        true,
        None,
    );
    assert_eq!(card.result.as_ref().unwrap().exit_code, Some(7));
    assert_eq!(card.accessible_label(), "Bash false, failed, exit 7");
}
