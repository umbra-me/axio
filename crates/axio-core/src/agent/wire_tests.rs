//! The bytes a fixture session sends to each provider over HTTP: a turn
//! with the whole history, the compaction request and the turn after it.
//! They are checked against recordings in `wire/sorted/`, or in
//! `wire/inserted/` when serde_json keeps keys in insertion order (and
//! Axio's `ordered-json` feature is off). GOLDEN_UPDATE=1
//! records the set for the build's order again.

use super::*;
use crate::provider::Usage;
use crate::testserve::{Server, env_lock, serve};
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

struct Quiet;
impl FrontEnd for Quiet {
    fn event(&mut self, _: Event<'_>) {}
}

fn opaque(provider: &str, value: Value) -> Block {
    Block::Opaque {
        provider: provider.into(),
        value,
    }
}

fn text(t: &str) -> Block {
    Block::Text { text: t.into() }
}

/// Every kind of block, in both roles, with text that needs escaping.
fn history() -> Vec<Message> {
    vec![
        Message::User {
            content: vec![
                text(
                    "Fix the \"parser\" in src/a.rs\nand run tests ✓ — naïve 😀 \u{1} </tag> \\ /",
                ),
                Block::Image {
                    media_type: "image/png".into(),
                    data: "iVBORw0KGgo=".into(),
                },
                text(""),
                text("second paragraph\ttab"),
            ],
        },
        Message::Assistant {
            content: vec![
                opaque(
                    "anthropic",
                    json!({"type": "thinking", "thinking": "plan", "signature": "sig"}),
                ),
                opaque(
                    "chatgpt",
                    json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "enc", "summary": []}),
                ),
                text("I'll read it."),
                Block::ToolCall {
                    id: "call_1".into(),
                    name: "Read".into(),
                    input: json!({"path": "src/a.rs", "limit": 20, "z": null, "a": [1.5, true]}),
                },
                Block::ToolCall {
                    id: "call_2".into(),
                    name: "Bash".into(),
                    input: Value::String("{\"command\":\"cargo test\"".into()),
                },
            ],
        },
        Message::User {
            content: vec![
                Block::ToolResult {
                    id: "call_1".into(),
                    output: "fn main() {}\n// sixty lines\u{7f}\r\n".into(),
                    is_error: false,
                },
                Block::ToolResult {
                    id: "call_2".into(),
                    output: "error: test failed\n".into(),
                    is_error: true,
                },
            ],
        },
        Message::Assistant {
            content: vec![Block::ToolCall {
                id: "call_3".into(),
                name: "Odd".into(),
                input: json!([1, 2]),
            }],
        },
        Message::User {
            content: vec![
                Block::ToolResult {
                    id: "call_3".into(),
                    output: "é".repeat(2_100),
                    is_error: false,
                },
                text("and keep going"),
            ],
        },
        Message::Assistant {
            content: vec![
                opaque(
                    "anthropic",
                    json!({"type": "server_tool_use", "id": "srv_1", "name": "web_search", "input": {"query": "q"}}),
                ),
                opaque(
                    "anthropic",
                    json!({"type": "web_search_tool_result", "tool_use_id": "srv_1", "content": []}),
                ),
                text("It was "),
                text("1916"),
                opaque(
                    "anthropic",
                    json!({"type": "axio_citations", "citations": [{"type": "web_search_result_location", "url": "https://e.x", "title": "E", "cited_text": "1916"}]}),
                ),
                text(", in Petoskey."),
            ],
        },
    ]
}

fn tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "Read".into(),
            description: "Reads a file.".into(),
            schema: json!({"type": "object", "properties": {"path": {"type": "string"}, "limit": {"type": "integer"}}, "required": ["path"]}),
        },
        ToolSpec {
            name: "Bash".into(),
            description: "Runs a command.".into(),
            schema: json!({"type": "object", "properties": {"command": {"type": "string"}}}),
        },
    ]
}

const REPLIES: [&str; 3] = ["done", "<summary>the summary</summary>", "done again"];

fn fixture(model: &str) -> Agent {
    let mut a = Agent::new(
        Model::parse(model),
        std::env::temp_dir(),
        "You are \"axio\".\nBe brief ✓".into(),
    );
    a.tools = tools();
    a.messages = history();
    a
}

/// A turn, the compaction and the turn after it.
fn run(a: &mut Agent) {
    a.prompt("next", &mut Quiet).unwrap();
    assert!(a.compact("manual", "", &mut Quiet).unwrap());
    a.prompt("after", &mut Quiet).unwrap();
}

/// Where this build's recordings are: serde_json writes object keys sorted
/// unless only `preserve_order` is on. The GUI restores sorted wire order.
fn order() -> &'static str {
    let mut probe = Map::new();
    probe.insert("b".into(), Value::Null);
    probe.insert("a".into(), Value::Null);
    if cfg!(feature = "ordered-json") || probe.keys().next().is_some_and(|k| k == "a") {
        "sorted"
    } else {
        "inserted"
    }
}

fn check(name: &str, requests: &[Vec<u8>]) {
    let got = requests.join(&b"\n=====\n"[..]);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/agent/wire")
        .join(order())
        .join(name);
    if std::env::var("GOLDEN_UPDATE").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read(&path).unwrap();
    assert!(
        got == want,
        "{} changed:\n{}",
        path.display(),
        String::from_utf8_lossy(&got)
    );
}

fn http(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A server that gives each request the next of `replies`.
fn replying(replies: Vec<String>) -> Server {
    let n = AtomicUsize::new(0);
    serve(move |_| replies[n.fetch_add(1, Ordering::Relaxed)].clone())
}

/// What the server received, with what changes from run to run (its port,
/// OpenCode Go's per-process session id, axio's version) put in words.
fn received(server: &Server) -> Vec<Vec<u8>> {
    let port = server.base.rsplit(':').next().unwrap();
    let raw = server.raw.lock().unwrap();
    raw.iter()
        .map(|r| {
            String::from_utf8(r.clone())
                .unwrap()
                .split("\r\n")
                .map(|line| {
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("x-opencode-session:") {
                        "x-opencode-session: SESSION".to_string()
                    } else if lower.starts_with("user-agent: axio/") {
                        "user-agent: axio/VERSION".to_string()
                    } else {
                        line.replace(&format!("127.0.0.1:{port}"), "127.0.0.1:PORT")
                    }
                })
                .collect::<Vec<_>>()
                .join("\r\n")
                .into_bytes()
        })
        .collect()
}

fn chat_stream(text: &str) -> String {
    let event = json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]});
    http(
        "200 OK",
        "text/event-stream",
        &format!("data: {event}\n\ndata: [DONE]\n\n"),
    )
}

fn messages_stream(text: &str) -> String {
    let events = [
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 1, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ];
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    http("200 OK", "text/event-stream", &body)
}

fn responses_stream(text: &str) -> String {
    let events = [
        json!({"type": "response.output_text.delta", "delta": text}),
        json!({"type": "response.output_item.done", "item": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}}),
        json!({"type": "response.completed", "response": {"usage": {}}}),
    ];
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    http("200 OK", "text/event-stream", &body)
}

#[test]
fn chat_completions_requests_are_the_recorded_bytes() {
    let server = replying(REPLIES.map(chat_stream).to_vec());
    // SAFETY: names only this test reads.
    unsafe {
        std::env::set_var("WIRE_GOLDEN_BASE_URL", &server.base);
        std::env::set_var("WIRE_GOLDEN_API_KEY", "k-wire");
    }
    let mut a = fixture("wire-golden/model-1");
    a.effort = Some("high".into());
    run(&mut a);
    check("chat-completions.http", &received(&server));
}

#[test]
fn anthropic_requests_are_the_recorded_bytes() {
    let server = replying(REPLIES.map(messages_stream).to_vec());
    // SAFETY: names only this test reads.
    unsafe {
        std::env::set_var("ANTHROPIC_BASE_URL", &server.base);
        std::env::set_var("ANTHROPIC_API_KEY", "k-wire");
    }
    // Fast mode on a model where it is a preview adds a beta header. Web
    // search goes only to Anthropic's own API, so it stays out here.
    let mut a = fixture("anthropic/claude-opus-5");
    a.effort = Some("max".into());
    a.fast = true;
    a.modules.websearch = true;
    run(&mut a);
    check("anthropic.http", &received(&server));
}

/// The search tool, which only Anthropic's own address is offered: the
/// body as the provider module writes it.
#[test]
fn anthropic_search_bodies_are_the_recorded_bytes() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let mut a = fixture("anthropic/claude-opus-5-5");
    a.effort = Some("max".into());
    a.fast = true;
    a.modules.websearch = true;
    a.complete = Arc::new(move |req, _| {
        let mut log = log.lock().unwrap();
        log.push(provider::anthropic::wire_body(req));
        Ok(Reply {
            content: vec![text(REPLIES[log.len() - 1])],
            stop: Stop::EndTurn,
            usage: Usage::default(),
        })
    });
    run(&mut a);
    check("anthropic-search.json", &seen.lock().unwrap());
}

#[test]
fn responses_requests_are_the_recorded_bytes() {
    let server = replying(REPLIES.map(responses_stream).to_vec());
    let base = server.base.clone();
    let mut a = fixture("chatgpt/gpt-5.5");
    a.effort = Some("max".into());
    a.complete = Arc::new(move |req, on| {
        provider::responses::complete_at(
            &base,
            || Ok("t-wire".into()),
            |_| panic!("the token was not refused"),
            req,
            on,
        )
    });
    run(&mut a);
    check("responses.http", &received(&server));
}

/// A refused token: the request goes again, the same but for the token.
#[test]
fn a_responses_retry_sends_the_same_request() {
    let refused = http(
        "401 Unauthorized",
        "application/json",
        r#"{"error":{"code":"token_expired"}}"#,
    );
    let server = replying(vec![refused, responses_stream("done")]);
    let a = fixture("chatgpt/gpt-5.5");
    let cancel = AtomicBool::new(false);
    let reply = provider::responses::complete_at(
        &server.base,
        || Ok("t-old".into()),
        |rejected| {
            assert_eq!(rejected, "t-old");
            Ok("t-new".into())
        },
        &Request {
            model: &a.model,
            system: &a.system,
            messages: &a.messages,
            tools: &a.tools,
            effort: Some("high"),
            fast: false,
            web_search: false,
            cancel: &cancel,
        },
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(reply.content, [text("done")]);
    let sent = received(&server);
    assert_eq!(sent.len(), 2);
    let split = |r: &[u8]| {
        let at = r.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(r[..at].to_vec()).unwrap();
        (head.replace("t-old", "t-new"), r[at..].to_vec())
    };
    assert_eq!(split(&sent[0]), split(&sent[1]), "only the token changes");
    check("responses-retry.http", &sent);
}

#[test]
fn opencode_requests_are_the_recorded_bytes() {
    let server = replying(REPLIES.map(chat_stream).to_vec());
    let _env = env_lock();
    // SAFETY: names only these tests read, under the lock.
    unsafe {
        std::env::set_var("OPENCODE_GO_BASE_URL", &server.base);
        std::env::set_var("OPENCODE_GO_API_KEY", "k-wire");
    }
    let mut a = fixture("opencode-go/glm-5.3");
    a.effort = Some("low".into());
    run(&mut a);
    check("opencode-go.http", &received(&server));
}
