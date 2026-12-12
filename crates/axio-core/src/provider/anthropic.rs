use super::{Delta, Reply, Request, Stop, Usage, post_stream, request_object};
use crate::message::{Block, Message};
use crate::sse;
use serde_json::{Value, json};
use std::io::BufRead;

const PROVIDER: &str = "anthropic";

/// The API base, without a trailing slash, and the headers every request needs.
fn connection() -> Result<super::Connection, String> {
    let base = crate::auth::get("ANTHROPIC_BASE_URL", PROVIDER, "baseUrl")?
        .unwrap_or_else(|| "https://api.anthropic.com".into());
    let mut headers = vec![("anthropic-version", "2023-06-01".to_string())];
    if let Some(key) = crate::auth::get("ANTHROPIC_API_KEY", PROVIDER, "apiKey")? {
        headers.push(("x-api-key", key));
    } else if let Some(token) = crate::auth::get("ANTHROPIC_AUTH_TOKEN", PROVIDER, "authToken")? {
        headers.push(("authorization", format!("Bearer {token}")));
    } else {
        return Err("set ANTHROPIC_API_KEY, or run /login".into());
    }
    Ok((base.trim_end_matches('/').to_string(), headers))
}

/// Fast mode on a model: its price per million tokens (input / output) and
/// whether it is a research preview, which needs a beta header.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fast {
    pub price: (u32, u32),
    pub preview: bool,
}

const FAST_BETA: &str = "fast-mode-2026-02-01";

/// The models with fast mode (`speed: "fast"`), as of 2026-11.
pub fn fast_mode(id: &str) -> Option<Fast> {
    let (price, preview) = match id {
        "claude-opus-5-5" => ((8, 40), false),
        "claude-fable-5-2" | "claude-mythos-5-2" => ((16, 80), false),
        "claude-opus-5" | "claude-opus-4-8" => ((10, 50), true),
        _ => return None,
    };
    Some(Fast { price, preview })
}

/// Anthropic's own web search. It runs inside a reply, on their servers:
/// axio offers it and never runs it. This version calls the search
/// directly; the later ones filter results through code execution, whose
/// blocks axio does not read.
const SEARCH_TOOL: &str = "web_search_20250305";
/// Searches in one turn. Each is billed, and its results are read as input.
const SEARCH_USES: u64 = 5;
/// The type of the block that keeps what a text block cites (see
/// `parse_stream`). It is axio's own and never reaches the API.
const CITED: &str = "axio_citations";

/// Whether `base` is Anthropic's own API. Another host of this API (a
/// gateway, another vendor's endpoint) may not know the search tool, or may
/// bill it another way.
fn first_party(base: &str) -> bool {
    base == "https://api.anthropic.com"
}

fn beta_headers(req: &Request) -> Vec<String> {
    match fast_mode(&req.model.id) {
        Some(f) if req.fast && f.preview => vec![FAST_BETA.to_string()],
        _ => Vec::new(),
    }
}

pub fn complete(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
    let (base, mut headers) = connection()?;
    for beta in beta_headers(req) {
        headers.push(("anthropic-beta", beta));
    }
    let req = &Request {
        web_search: req.web_search && first_party(&base),
        ..*req
    };
    let reader = post_stream(
        &format!("{base}/v1/messages"),
        &headers,
        &wire_body(req),
        super::ErrorDetails::Provider,
    )?;
    parse_stream(reader, req, on)
}

/// The model ids the account can use.
pub fn models() -> Result<Vec<String>, String> {
    let (base, headers) = connection()?;
    let list = super::get_json(
        &format!("{base}/v1/models?limit=1000"),
        &headers,
        super::ErrorDetails::Provider,
    )?;
    for m in list["data"].as_array().into_iter().flatten() {
        if let (Some(id), Some(name)) = (m["id"].as_str(), m["display_name"].as_str()) {
            super::learn(
                &format!("{PROVIDER}/{id}"),
                super::Info {
                    about: Some(name.to_string()),
                    ..super::Info::default()
                },
            );
        }
    }
    super::model_ids(&list)
}

/// The request body, its messages written one at a time.
pub(crate) fn wire_body(req: &Request) -> Vec<u8> {
    let each = |m: &Message, out: &mut Vec<Value>| out.push(message(m));
    super::Lazy {
        head: body(req),
        key: "messages",
        messages: req.messages,
        each: &each,
    }
    .into_bytes()
}

fn body(req: &Request) -> Value {
    let mut tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            request_object! {
                "name": t.name.as_str(),
                "description": t.description.as_str(),
                "input_schema": t.schema.clone(),
                "eager_input_streaming": true,
            }
        })
        .collect();
    if req.web_search {
        tools.push(request_object! {
            "type": SEARCH_TOOL, "name": "web_search", "max_uses": SEARCH_USES,
        });
    }
    let mut body = request_object! {
        "model": req.model.id.as_str(),
        "max_tokens": 64000,
        "stream": true,
        // Automatic caching moves the breakpoint to the end of the conversation
        // each turn, so every request reads the previous one's prefix.
        "cache_control": request_object! { "type": "ephemeral" },
        "system": req.system,
        "tools": tools,
        // Its place; `wire_body` writes the messages there.
        "messages": Value::Null,
    };
    if let Some(effort) = supported_effort(&req.model.id, req.effort) {
        body["output_config"] = request_object! { "effort": effort };
    }
    if req.fast && fast_mode(&req.model.id).is_some() {
        body["speed"] = Value::from("fast");
    }
    if summarizes_thinking(&req.model.id) {
        // Summaries cost nothing extra and let the interface show progress;
        // without them current models stream thinking as empty text.
        body["thinking"] = request_object! { "type": "adaptive", "display": "summarized" };
    }
    body
}

/// Claude models from before adaptive thinking (Claude 3 and 4 up to 4.5).
/// Anything newer, including models released after this list, counts as
/// current.
fn before_adaptive(id: &str) -> bool {
    let current_4 = ["opus-4-6", "opus-4-7", "opus-4-8", "sonnet-4-6"];
    !id.starts_with("claude-")
        || id.starts_with("claude-3")
        || (id.contains("-4") && !current_4.iter().any(|m| id.contains(m)))
}

/// Models that take adaptive thinking with a display setting.
fn summarizes_thinking(id: &str) -> bool {
    !before_adaptive(id)
}

/// The effort levels a model takes; none for those that reject effort.
pub fn effort_levels(id: &str) -> &'static [&'static str] {
    if id.contains("opus-4-5") {
        &["low", "medium", "high"]
    } else if before_adaptive(id) && id.starts_with("claude-") {
        &[]
    } else if id.contains("-4-6") {
        &["low", "medium", "high", "max"]
    } else {
        &["low", "medium", "high", "xhigh", "max"]
    }
}

/// The effort to send, if any: earlier models reject it or some levels.
pub(crate) fn supported_effort<'a>(id: &str, effort: Option<&'a str>) -> Option<&'a str> {
    let effort = effort?;
    if id.contains("opus-4-5") {
        return Some(if matches!(effort, "xhigh" | "max") {
            "high"
        } else {
            effort
        });
    }
    if before_adaptive(id) && id.starts_with("claude-") {
        return None;
    }
    if id.contains("-4-6") && effort == "xhigh" {
        return Some("high");
    }
    Some(effort)
}

fn message(m: &Message) -> Value {
    let (role, content) = match m {
        Message::User { content } => ("user", content),
        Message::Assistant { content } => ("assistant", content),
    };
    let mut blocks: Vec<Value> = Vec::new();
    // Whether the block before this one was text that was sent.
    let mut after_text = false;
    for b in content {
        let sent = match b {
            Block::Text { text } if text.is_empty() => None,
            Block::Text { text } => Some(request_object! { "type": "text", "text": text.as_str() }),
            Block::ToolCall { id, name, input } => {
                let input = if input.is_object() {
                    input.clone()
                } else {
                    json!({})
                };
                Some(request_object! {
                    "type": "tool_use", "id": id.as_str(), "name": name.as_str(), "input": input,
                })
            }
            Block::ToolResult {
                id,
                output,
                is_error,
            } => Some(request_object! {
                "type": "tool_result",
                "tool_use_id": id.as_str(),
                "content": output.as_str(),
                "is_error": *is_error,
            }),
            Block::Image { media_type, data } => Some(request_object! {
                "type": "image",
                "source": request_object! {
                    "type": "base64", "media_type": media_type.as_str(), "data": data.as_str(),
                },
            }),
            Block::Opaque { provider, value } if provider == PROVIDER => Some(value.clone()),
            Block::Opaque { .. } => None,
        };
        match sent {
            // What the text before it cites goes back inside that text.
            Some(cited) if cited["type"] == CITED => {
                if let (true, Some(text)) = (after_text, blocks.last_mut()) {
                    text["citations"] = cited["citations"].clone();
                }
            }
            Some(block) => blocks.push(block),
            None => {}
        }
        after_text = matches!(b, Block::Text { text } if !text.is_empty());
    }
    request_object! { "role": role, "content": blocks }
}

enum Building {
    Text {
        text: String,
        citations: Vec<Value>,
    },
    Tool {
        id: String,
        name: String,
        json: String,
    },
    /// A tool the provider runs itself: its block as it started, and its
    /// input as it streams.
    Server {
        block: Value,
        json: String,
    },
    Opaque(Value),
}

fn opaque(value: Value) -> Block {
    Block::Opaque {
        provider: PROVIDER.into(),
        value,
    }
}

/// A server tool's block with the input that streamed after it started.
fn served(mut block: Value, json: &str) -> Value {
    if !json.trim().is_empty() {
        block["input"] = parse_input(json);
    }
    block
}

/// What a finished search says of itself: a line for each result, or the
/// provider's word for why it failed.
fn found(block: &Value) -> Result<String, String> {
    let content = &block["content"];
    let Some(results) = content.as_array() else {
        return Err(format!(
            "the search failed: {}",
            content["error_code"].as_str().unwrap_or("no reason given")
        ));
    };
    let mut out = match results.len() {
        0 => "no results".to_string(),
        1 => "1 result".to_string(),
        n => format!("{n} results"),
    };
    for r in results {
        let s = |k: &str| r[k].as_str().unwrap_or("");
        out.push_str(&format!("\n{} — {}", s("title"), s("url")));
    }
    Ok(out)
}

pub(crate) fn parse_stream<R: BufRead>(
    reader: R,
    req: &Request,
    on: &mut dyn FnMut(Delta),
) -> Result<Reply, String> {
    let mut blocks: Vec<Option<Building>> = Vec::new();
    let mut stop = None;
    let mut usage = Usage::default();
    // The prompt's size when the reply began.
    let mut prompt = None;

    sse::read(reader, |data| {
        req.check()?;
        let ev: Value =
            serde_json::from_str(data).map_err(|e| format!("bad stream event: {e}: {data}"))?;
        let index = ev["index"].as_u64().unwrap_or(0) as usize;
        match ev["type"].as_str().unwrap_or("") {
            "message_start" => {
                let u = &ev["message"]["usage"];
                usage.input = u["input_tokens"].as_u64().unwrap_or(0);
                usage.cache_read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                usage.cache_write = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                prompt = Some(usage.input + usage.cache_read + usage.cache_write);
            }
            "content_block_start" => {
                let cb = &ev["content_block"];
                if blocks.len() <= index {
                    blocks.resize_with(index + 1, || None);
                }
                // A string or array is not a block. Storing it and then
                // appending a delta indexes that value, which aborts.
                if !cb.is_object() {
                    blocks[index] = None;
                    return Ok(true);
                }
                let b = match cb["type"].as_str().unwrap_or("") {
                    "text" => Building::Text {
                        text: cb["text"].as_str().unwrap_or("").to_string(),
                        citations: Vec::new(),
                    },
                    "server_tool_use" => Building::Server {
                        block: cb.clone(),
                        json: String::new(),
                    },
                    "tool_use" => {
                        let name = cb["name"].as_str().unwrap_or("").to_string();
                        on(Delta::ToolCall(&name));
                        Building::Tool {
                            id: cb["id"].as_str().unwrap_or("").to_string(),
                            name,
                            json: String::new(),
                        }
                    }
                    kind => {
                        if kind == "thinking" || kind == "redacted_thinking" {
                            on(Delta::Thinking);
                        }
                        // A search's results arrive whole.
                        if kind == "web_search_tool_result" {
                            let found = found(cb);
                            on(Delta::Found(found.as_deref().map_err(String::as_str)));
                        }
                        Building::Opaque(cb.clone())
                    }
                };
                blocks[index] = Some(b);
            }
            "content_block_delta" => {
                let d = &ev["delta"];
                match blocks.get_mut(index).and_then(Option::as_mut) {
                    Some(Building::Text { text, citations }) => {
                        if d["type"] == "citations_delta" {
                            citations.push(d["citation"].clone());
                        } else {
                            let s = d["text"].as_str().unwrap_or("");
                            text.push_str(s);
                            on(Delta::Text(s));
                        }
                    }
                    Some(Building::Server { json, .. }) => {
                        json.push_str(d["partial_json"].as_str().unwrap_or(""));
                    }
                    Some(Building::Tool { json, .. }) => {
                        let part = d["partial_json"].as_str().unwrap_or("");
                        json.push_str(part);
                        on(Delta::ToolInput(part));
                    }
                    Some(Building::Opaque(v)) => match d["type"].as_str() {
                        Some("thinking_delta") => {
                            on(Delta::ThinkingText(d["thinking"].as_str().unwrap_or("")));
                            append(v, "thinking", &d["thinking"])
                        }
                        Some("signature_delta") => append(v, "signature", &d["signature"]),
                        _ => {}
                    },
                    None => {}
                }
            }
            "content_block_stop" => {
                if let Some(slot) = blocks.get_mut(index)
                    && let Some(Building::Server { block, json }) =
                        slot.take_if(|b| matches!(b, Building::Server { .. }))
                {
                    let block = served(block, &json);
                    if block["name"] == "web_search" {
                        on(Delta::Search(
                            block["input"]["query"].as_str().unwrap_or(""),
                        ));
                    }
                    *slot = Some(Building::Opaque(block));
                }
            }
            "message_delta" => {
                if let Some(r) = ev["delta"]["stop_reason"].as_str() {
                    stop = Some(match r {
                        "end_turn" | "stop_sequence" => Stop::EndTurn,
                        "tool_use" => Stop::ToolUse,
                        "max_tokens" => Stop::MaxTokens,
                        "refusal" => Stop::Refusal,
                        "pause_turn" => Stop::Pause,
                        other => Stop::Other(other.to_string()),
                    });
                }
                // These counts are the whole reply's so far: after a search
                // the provider has read the prompt again, with the results.
                let u = &ev["usage"];
                let take = |count: &mut u64, n: &Value| {
                    if let Some(n) = n.as_u64() {
                        *count = n;
                    }
                };
                take(&mut usage.output, &u["output_tokens"]);
                take(&mut usage.input, &u["input_tokens"]);
                take(&mut usage.cache_read, &u["cache_read_input_tokens"]);
                take(&mut usage.cache_write, &u["cache_creation_input_tokens"]);
                take(
                    &mut usage.searches,
                    &u["server_tool_use"]["web_search_requests"],
                );
            }
            "message_stop" => return Ok(false),
            "error" => {
                return Err(format!(
                    "{}: {}",
                    ev["error"]["type"].as_str().unwrap_or("error"),
                    ev["error"]["message"].as_str().unwrap_or(data)
                ));
            }
            _ => {}
        }
        Ok(true)
    })?;

    let stop = stop.ok_or("stream ended before the model finished")?;
    let sent = usage.input + usage.cache_read + usage.cache_write;
    usage.resent = prompt.map_or(0, |p| sent.saturating_sub(p));
    let mut content = Vec::new();
    for b in blocks.into_iter().flatten() {
        match b {
            Building::Text { text, citations } => {
                content.push(Block::Text { text });
                // What the text cites is kept beside it: the API wants the
                // sources back inside that text block, and every other
                // reader of a reply wants plain text.
                if !citations.is_empty() {
                    content.push(opaque(json!({"type": CITED, "citations": citations})));
                }
            }
            Building::Tool { id, name, json } => content.push(Block::ToolCall {
                id,
                name,
                input: parse_input(&json),
            }),
            Building::Server { block, json } => content.push(opaque(served(block, &json))),
            Building::Opaque(value) => content.push(opaque(value)),
        }
    }
    Ok(Reply {
        content,
        stop,
        usage,
    })
}

fn append(v: &mut Value, key: &str, piece: &Value) {
    let s = piece.as_str().unwrap_or("");
    let cur = v[key].as_str().unwrap_or("").to_string();
    v[key] = Value::String(cur + s);
}

/// Eager input streaming skips server-side validation, so a truncated or
/// malformed input arrives as a string that the tool layer reports back.
pub(crate) fn parse_input(json: &str) -> Value {
    if json.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(json).unwrap_or_else(|_| Value::String(json.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_request_wire_bytes() {
        let body = super::super::with_model("anthropic/claude-3", wire_body);
        let expected: Value = serde_json::from_str(
            r#"{"model":"claude-3","max_tokens":64000,"stream":true,"cache_control":{"type":"ephemeral"},"system":"","tools":[],"messages":[]}"#,
        )
        .unwrap();
        assert_eq!(body, serde_json::to_vec_pretty(&expected).unwrap());
    }

    const STREAM: &str = r#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":4,"cache_creation_input_tokens":3}}}

data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}

data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}

data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hi"}}

data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"bash","input":{}}}

data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"command\":"}}

data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"ls\"}"}}

data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}

data: {"type":"message_stop"}

"#;

    #[test]
    fn assembles_thinking_text_and_tool_calls() {
        let mut text = String::new();
        let reply = super::super::with_request(false, |r| {
            parse_stream(STREAM.as_bytes(), r, &mut |d| {
                if let Delta::Text(t) = d {
                    text.push_str(t)
                }
            })
        })
        .unwrap();
        assert_eq!(text, "Hi");
        assert_eq!(reply.stop, Stop::ToolUse);
        assert_eq!(
            reply.usage,
            Usage {
                input: 10,
                output: 7,
                cache_read: 4,
                cache_write: 3,
                ..Usage::default()
            }
        );
        assert_eq!(
            reply.content[0],
            Block::Opaque {
                provider: "anthropic".into(),
                value: json!({"type":"thinking","thinking":"hm","signature":"sig"})
            }
        );
        assert_eq!(
            reply.content[2],
            Block::ToolCall {
                id: "t1".into(),
                name: "bash".into(),
                input: json!({"command":"ls"})
            }
        );
    }

    #[test]
    fn a_content_block_that_is_not_an_object_does_not_abort_the_stream() {
        // A block that is a string used to abort in serde_json while a
        // thinking delta was appended: `cannot access key "thinking" in
        // JSON string`. The rest of the reply is still the model's text.
        let stream = concat!(
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":\"nope\"}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hm\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let reply =
            super::super::with_request(false, |r| parse_stream(stream.as_bytes(), r, &mut |_| {}))
                .expect("a block that is not an object is skipped");
        assert_eq!(reply.stop, Stop::EndTurn);
        assert_eq!(reply.content, vec![Block::Text { text: "Hi".into() }]);
    }

    #[test]
    fn effort_and_thinking_follow_the_model() {
        let sent = |id: &str, effort: &'static str| {
            let model = crate::provider::Model::parse(&format!("anthropic/{id}"));
            super::super::with_request(false, |r| {
                let b = body(&Request {
                    model: &model,
                    effort: Some(effort),
                    ..*r
                });
                (
                    b["output_config"]["effort"].as_str().map(str::to_string),
                    b["thinking"]["type"].as_str().map(str::to_string),
                )
            })
        };
        let s = |v: &str| Some(v.to_string());
        assert_eq!(sent("claude-haiku-4-5", "high"), (None, None));
        assert_eq!(sent("claude-sonnet-4-5", "low"), (None, None));
        assert_eq!(sent("claude-3-7-sonnet-latest", "low"), (None, None));
        assert_eq!(sent("claude-opus-4-5", "max"), (s("high"), None));
        assert_eq!(sent("claude-opus-4-5", "low"), (s("low"), None));
        assert_eq!(sent("claude-opus-4-6", "xhigh"), (s("high"), s("adaptive")));
        assert_eq!(sent("claude-sonnet-4-6", "max"), (s("max"), s("adaptive")));
        assert_eq!(
            sent("claude-opus-5-5", "xhigh"),
            (s("xhigh"), s("adaptive"))
        );
        assert_eq!(sent("claude-haiku-5-5", "low"), (s("low"), s("adaptive")));
        // A model newer than this list is treated as current.
        assert_eq!(sent("claude-opus-6", "xhigh"), (s("xhigh"), s("adaptive")));
    }

    #[test]
    fn fast_mode_only_where_the_model_has_it() {
        let sent = |id: &str, fast: bool| {
            let model = crate::provider::Model::parse(&format!("anthropic/{id}"));
            super::super::with_request(false, |r| {
                let req = Request {
                    model: &model,
                    fast,
                    ..*r
                };
                (
                    body(&req)["speed"].as_str().map(str::to_string),
                    beta_headers(&req),
                )
            })
        };
        let fast = Some("fast".to_string());
        let preview = vec!["fast-mode-2026-02-01".to_string()];
        assert_eq!(sent("claude-opus-5-5", true), (fast.clone(), vec![]));
        assert_eq!(sent("claude-fable-5-2", true), (fast.clone(), vec![]));
        assert_eq!(sent("claude-mythos-5-2", true), (fast.clone(), vec![]));
        assert_eq!(sent("claude-opus-5", true), (fast.clone(), preview.clone()));
        assert_eq!(sent("claude-opus-4-8", true), (fast, preview));
        assert_eq!(sent("claude-sonnet-5-5", true), (None, vec![]));
        assert_eq!(sent("claude-opus-4-7", true), (None, vec![]));
        assert_eq!(sent("claude-opus-5-5", false), (None, vec![]));
    }

    #[test]
    fn effort_reaches_the_body() {
        assert!(summarizes_thinking("claude-opus-5-5"));
        assert!(!summarizes_thinking("claude-haiku-4-5"));
        super::super::with_request(false, |r| {
            assert!(body(r).get("output_config").is_none());
            let b = body(&Request {
                effort: Some("medium"),
                ..*r
            });
            assert_eq!(b["output_config"]["effort"], "medium");
        });
    }

    #[test]
    fn replays_own_thinking_and_drops_foreign_blocks() {
        let m = Message::Assistant {
            content: vec![
                Block::Opaque {
                    provider: "anthropic".into(),
                    value: json!({"type":"thinking"}),
                },
                Block::Opaque {
                    provider: "other".into(),
                    value: json!({}),
                },
                Block::Text { text: "".into() },
            ],
        };
        assert_eq!(message(&m)["content"], json!([{"type":"thinking"}]));
    }

    #[test]
    fn reports_stream_errors_and_truncation() {
        let err = super::super::with_request(false, |r| parse_stream(
            "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n\n"
                .as_bytes(),
            r,
            &mut |_| {},
        ))
        .unwrap_err();
        assert_eq!(err, "overloaded_error: busy");
        assert!(
            super::super::with_request(false, |r| parse_stream("".as_bytes(), r, &mut |_| {}))
                .is_err()
        );
        let stopped =
            super::super::with_request(true, |r| parse_stream(STREAM.as_bytes(), r, &mut |_| {}));
        assert_eq!(stopped.unwrap_err(), crate::provider::ABORTED);
    }

    /// A reply with one search, as the API's streaming guide records it, cut
    /// to one result. The guide leaves the cited sentence out of its
    /// recording: block 3 is written after its citations guide.
    const SEARCHED: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_01G","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":2679,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":3}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"I'll check the current weather in New York City for you."}}

event: ping
data: {"type": "ping"}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"server_tool_use","id":"srvtoolu_014hJH82Qum7Td6UV8gDXThB","name":"web_search","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query"}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\": \"weather NYC today\"}"}}

event: content_block_stop
data: {"type":"content_block_stop","index":1 }

event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_014hJH82Qum7Td6UV8gDXThB","content":[{"type":"web_search_result","title":"Weather in New York City in May 2025 (New York) - detailed Weather Forecast for a month","url":"https://world-weather.info/forecast/usa/new_york/may-2025/","encrypted_content":"Ev0DCioIAxgCIiQ3NmU4ZmI4OC1k","page_age":null}]}}

event: content_block_stop
data: {"type":"content_block_stop","index":2}

event: content_block_start
data: {"type":"content_block_start","index":3,"content_block":{"type":"text","text":"","citations":[]}}

event: content_block_delta
data: {"type":"content_block_delta","index":3,"delta":{"type":"citations_delta","citation":{"type":"web_search_result_location","cited_text":"Sunny, with a high of 68.","url":"https://world-weather.info/forecast/usa/new_york/may-2025/","title":"Weather in New York City in May 2025 (New York) - detailed Weather Forecast for a month","encrypted_index":"Eo8BCioIAhgBIiQyYjQ0OWJmZi1lNm"}}}

event: content_block_delta
data: {"type":"content_block_delta","index":3,"delta":{"type":"text_delta","text":"It is sunny, with a high of 68."}}

event: content_block_stop
data: {"type":"content_block_stop","index":3}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"input_tokens":10682,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":510,"server_tool_use":{"web_search_requests":1}}}

event: message_stop
data: {"type":"message_stop"}

"#;

    const PAGE: &str =
        "Weather in New York City in May 2025 (New York) - detailed Weather Forecast for a month";
    const ADDRESS: &str = "https://world-weather.info/forecast/usa/new_york/may-2025/";

    fn searched() -> (Vec<String>, Reply) {
        let mut seen = Vec::new();
        let reply = super::super::with_request(false, |r| {
            parse_stream(SEARCHED.as_bytes(), r, &mut |d| match d {
                Delta::Text(t) => seen.push(format!("text {t}")),
                Delta::Search(q) => seen.push(format!("search {q}")),
                Delta::Found(r) => seen.push(format!("found {r:?}")),
                _ => {}
            })
        })
        .unwrap();
        (seen, reply)
    }

    #[test]
    fn a_search_is_shown_as_it_runs_and_counted() {
        let (seen, reply) = searched();
        assert_eq!(
            seen,
            [
                "text I'll check the current weather in New York City for you.".to_string(),
                "search weather NYC today".to_string(),
                format!(
                    "found {:?}",
                    Ok::<_, &str>(format!("1 result\n{PAGE} — {ADDRESS}"))
                ),
                "text It is sunny, with a high of 68.".to_string(),
            ]
        );
        assert_eq!(reply.stop, Stop::EndTurn);
        // The counts at the end are the whole reply's: after the search the
        // prompt was read again, with the results.
        assert_eq!(
            reply.usage,
            Usage {
                input: 10682,
                output: 510,
                searches: 1,
                resent: 10682 - 2679,
                ..Usage::default()
            }
        );
        assert_eq!(reply.usage.context(), 2679 + 510);
    }

    #[test]
    fn a_search_goes_back_to_the_api_as_it_came() {
        let (_, reply) = searched();
        let said = Message::Assistant {
            content: reply.content,
        };
        // To every other reader the reply is its text, in two paragraphs
        // around the search.
        assert_eq!(
            said.text(),
            "I'll check the current weather in New York City for you.\n\nIt is sunny, with a high of 68."
        );
        let id = "srvtoolu_014hJH82Qum7Td6UV8gDXThB";
        assert_eq!(
            message(&said)["content"],
            json!([
                {"type": "text", "text": "I'll check the current weather in New York City for you."},
                {"type": "server_tool_use", "id": id, "name": "web_search",
                 "input": {"query": "weather NYC today"}},
                {"type": "web_search_tool_result", "tool_use_id": id, "content": [
                    {"type": "web_search_result", "title": PAGE, "url": ADDRESS,
                     "encrypted_content": "Ev0DCioIAxgCIiQ3NmU4ZmI4OC1k", "page_age": null}]},
                {"type": "text", "text": "It is sunny, with a high of 68.", "citations": [
                    {"type": "web_search_result_location", "cited_text": "Sunny, with a high of 68.",
                     "url": ADDRESS, "title": PAGE,
                     "encrypted_index": "Eo8BCioIAhgBIiQyYjQ0OWJmZi1lNm"}]},
            ])
        );
    }

    #[test]
    fn a_failed_search_and_a_paused_turn_are_told_apart() {
        // The error block and the stop reason are the web search guide's.
        let stream = r#"data: {"type":"message_start","message":{"usage":{"input_tokens":5}}}

data: {"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srvtoolu_a93jad","name":"web_search","input":{}}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"x\"}"}}

data: {"type":"content_block_stop","index":0}

data: {"type":"content_block_start","index":1,"content_block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_a93jad","content":{"type":"web_search_tool_result_error","error_code":"max_uses_exceeded"}}}

data: {"type":"message_delta","delta":{"stop_reason":"pause_turn"},"usage":{"output_tokens":2}}

data: {"type":"message_stop"}

"#;
        let mut found = Vec::new();
        let reply = super::super::with_request(false, |r| {
            parse_stream(stream.as_bytes(), r, &mut |d| {
                if let Delta::Found(r) = d {
                    found.push(r.map(str::to_string).map_err(str::to_string));
                }
            })
        })
        .unwrap();
        assert_eq!(
            found,
            [Err("the search failed: max_uses_exceeded".to_string())]
        );
        assert_eq!(reply.stop, Stop::Pause);
        // A failed search is not billed: none counted, nothing read twice.
        assert_eq!((reply.usage.searches, reply.usage.resent), (0, 0));
    }

    #[test]
    fn the_search_tool_is_sent_only_when_asked_for() {
        super::super::with_request(false, |r| {
            let tools = |b: &Value| b["tools"].as_array().unwrap().clone();
            assert!(tools(&body(r)).is_empty());
            let b = body(&Request {
                web_search: true,
                ..*r
            });
            assert_eq!(
                tools(&b),
                [json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 5})]
            );
        });
        // Another host of this API may not know the tool, or bill it another
        // way.
        assert!(first_party("https://api.anthropic.com"));
        assert!(!first_party("https://gateway.example/anthropic"));
    }

    #[test]
    fn citations_go_back_only_inside_the_text_they_follow() {
        let cited = |n: u64| Block::Opaque {
            provider: "anthropic".into(),
            value: json!({"type": "axio_citations", "citations": [n]}),
        };
        let text = |t: &str| Block::Text { text: t.into() };
        let m = Message::Assistant {
            content: vec![text("a"), text(""), cited(1), text("b"), cited(2)],
        };
        // The empty text is not sent, and what it cited is not given to "a".
        assert_eq!(
            message(&m)["content"],
            json!([{"type": "text", "text": "a"},
                   {"type": "text", "text": "b", "citations": [2]}])
        );
    }
}
