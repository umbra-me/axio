//! OpenAI's Responses API for ChatGPT sign-ins and configurable endpoints.
//! Reasoning comes back encrypted and is sent back unchanged, so a
//! model keeps its reasoning across tool calls without OpenAI storing it.

use super::anthropic::parse_input;
use super::{
    Delta, ErrorDetails, Reply, Request, Stop, Usage, post_stream, request_object, tool_arguments,
};
use crate::message::{Block, Message};
use crate::sse;
use serde_json::Value;
use std::io::BufRead;
use std::net::IpAddr;
use std::sync::Mutex;

pub const PROVIDER: &str = "responses";

pub(crate) const CONFIG_HINT: &str =
    "set RESPONSES_BASE_URL and RESPONSES_API_KEY together, or unset both to use auth.json";
pub(super) const BASE_HINT: &str = "set RESPONSES_BASE_URL or responses.baseUrl in auth.json to the Responses API base (without /responses)";
pub(super) const KEY_HINT: &str =
    "set RESPONSES_API_KEY or responses.apiKey in auth.json to a valid key for this endpoint";

fn base(url: &str, allow_insecure: bool) -> Result<Option<String>, String> {
    let invalid = |why| format!("{why}; {BASE_HINT}");
    if url.is_empty() {
        return Err(invalid("missing Responses API base URL"));
    }
    if url.contains('#') {
        return Err(invalid("the base URL must not contain a fragment"));
    }
    if url.contains('?') {
        return Err(invalid("the base URL must not contain a query"));
    }
    let uri: ureq::http::Uri = url.parse().map_err(|_| invalid("malformed base URL"))?;
    let scheme = match uri.scheme_str() {
        Some(scheme @ ("http" | "https")) => scheme,
        _ => return Err(invalid("the base URL scheme must be HTTP or HTTPS")),
    };
    if uri.authority().is_some_and(|a| a.as_str().contains('@')) {
        return Err(invalid("the base URL must not contain userinfo"));
    }
    let host = uri
        .host()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| invalid("missing host in the base URL"))?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if scheme == "https" || loopback {
        return Ok(None);
    }
    if allow_insecure {
        return Ok(Some(host.to_owned()));
    }
    Err(invalid(
        "remote endpoints require HTTPS unless responses.allowInsecureHttp is true in auth.json for a saved endpoint",
    ))
}

fn saved() -> Value {
    crate::auth::path()
        .and_then(|path| crate::auth::read(path).remove(PROVIDER))
        .unwrap_or_default()
}

pub fn validate_login_url(url: &str) -> Result<(), String> {
    base(url, saved()["allowInsecureHttp"].as_bool() == Some(true)).map(drop)
}

struct Endpoint {
    base: String,
    key: String,
}

impl Endpoint {
    fn headers(&self) -> [(&'static str, String); 1] {
        [("authorization", format!("Bearer {}", self.key))]
    }

    fn redact(&self, error: String) -> String {
        if error != super::ABORTED && error.contains(&self.key) {
            error.replace(&self.key, "[redacted]")
        } else {
            error
        }
    }
}

fn connection() -> Result<Endpoint, String> {
    match (
        std::env::var_os("RESPONSES_BASE_URL"),
        std::env::var_os("RESPONSES_API_KEY"),
    ) {
        (None, None) => {
            // A single read keeps the saved URL and key together during sign-in.
            let config = saved();
            endpoint(
                config["baseUrl"].as_str().unwrap_or_default(),
                config["apiKey"].as_str().unwrap_or_default(),
                config["allowInsecureHttp"].as_bool() == Some(true),
            )
        }
        (url, key) => {
            let env_value = |value: Option<std::ffi::OsString>| {
                value
                    .and_then(|value| value.into_string().ok())
                    .filter(|value| !value.is_empty())
            };
            let (Some(url), Some(key)) = (env_value(url), env_value(key)) else {
                return Err(CONFIG_HINT.into());
            };
            endpoint(&url, &key, false)
        }
    }
}

fn endpoint(url: &str, key: &str, allow_insecure: bool) -> Result<Endpoint, String> {
    let insecure_host = base(url, allow_insecure)?;
    if key.is_empty() {
        return Err(KEY_HINT.into());
    }
    if let Some(host) = insecure_host {
        static WARNED_HOST: Mutex<String> = Mutex::new(String::new());
        let mut warned = WARNED_HOST.lock().unwrap_or_else(|e| e.into_inner());
        if *warned != host {
            eprintln!("axio: warning: HTTP sends the Responses API key in cleartext to {host}");
            *warned = host;
        }
    }
    Ok(Endpoint {
        base: url.trim_end_matches('/').into(),
        key: key.into(),
    })
}

pub(crate) fn configured() -> bool {
    connection().is_ok()
}

pub(super) fn models() -> Result<Vec<String>, String> {
    let endpoint = connection()?;
    let list = super::get_json_within(
        &format!("{}/models", endpoint.base),
        &endpoint.headers(),
        ErrorDetails::Responses,
        super::LIST_WAIT,
    )
    .map_err(|error| endpoint.redact(error))?;
    super::model_ids(&list)
}

pub fn complete(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
    if req.model.provider == PROVIDER {
        let endpoint = connection()?;
        let reader = post_stream(
            &format!("{}/responses", endpoint.base),
            &endpoint.headers(),
            &wire_body(req),
            ErrorDetails::Responses,
        )
        .map_err(|error| endpoint.redact(error))?;
        return parse_stream(reader, req, on).map_err(|error| endpoint.redact(error));
    }
    complete_at(
        crate::chatgpt::API,
        crate::chatgpt::bearer,
        crate::chatgpt::bearer_after_rejection,
        req,
        on,
    )
}

/// [`complete`] against `api`, with the token `bearer` gives, and the one
/// `again` gives when the API refuses it.
pub(crate) fn complete_at(
    api: &str,
    bearer: impl FnOnce() -> Result<String, String>,
    again: impl FnOnce(&str) -> Result<String, String>,
    req: &Request,
    on: &mut dyn FnMut(Delta),
) -> Result<Reply, String> {
    let explained = |e: String| crate::chatgpt::explain(&e).unwrap_or(e);
    let url = format!("{api}/responses");
    // The body lives for the send and its retry, not the reply.
    let reader = {
        let body = wire_body(req);
        let send = |token: &str| {
            post_stream(
                &url,
                &[("authorization", format!("Bearer {token}"))],
                &body,
                ErrorDetails::ChatGpt,
            )
        };
        crate::chatgpt::with_retry("api-401", bearer()?, &send, again)
    }
    .map_err(explained)?;
    parse_stream(reader, req, on).map_err(explained)
}

/// The request body, its input written one message at a time.
pub(crate) fn wire_body(req: &Request) -> Vec<u8> {
    let each = |m: &Message, out: &mut Vec<Value>| push_input(out, m, &req.model.provider);
    super::Lazy {
        head: body(req),
        key: "input",
        messages: req.messages,
        each: &each,
    }
    .into_bytes()
}

fn body(req: &Request) -> Value {
    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            request_object! {
                "type": "function",
                "name": t.name.as_str(),
                "description": t.description.as_str(),
                "parameters": t.schema.clone(),
            }
        })
        .collect();
    let mut body = request_object! {
        "model": req.model.id.as_str(),
        "instructions": req.system,
        // Its place; `wire_body` writes the input there.
        "input": Value::Null,
        "tools": tools,
        "tool_choice": "auto",
        "stream": true,
        "store": false,
    };
    if req.model.provider == crate::chatgpt::PROVIDER {
        body["include"] = Value::from(["reasoning.encrypted_content"]);
        body["reasoning"] = request_object! { "summary": "auto" };
    }
    if let Some(effort) = req.effort {
        // `max` is axio's top level; the Responses API calls it `xhigh`.
        body["reasoning"]["effort"] = Value::from(if effort == "max" { "xhigh" } else { effort });
    }
    body
}

fn push_input(out: &mut Vec<Value>, m: &Message, provider: &str) {
    match m {
        Message::User { content } => {
            let mut parts = Vec::new();
            for b in content {
                match b {
                    Block::ToolResult { id, output, .. } => out.push(request_object! {
                        "type": "function_call_output", "call_id": id.as_str(), "output": output.as_str(),
                    }),
                    Block::Text { text } => {
                        parts.push(request_object! { "type": "input_text", "text": text.as_str() })
                    }
                    Block::Image { media_type, data } => parts.push(request_object! {
                        "type": "input_image",
                        "image_url": format!("data:{media_type};base64,{data}"),
                    }),
                    Block::ToolCall { .. } | Block::Opaque { .. } => {}
                }
            }
            if !parts.is_empty() {
                out.push(request_object! { "role": "user", "content": parts });
            }
        }
        Message::Assistant { content } => {
            for b in content {
                match b {
                    Block::Text { text } if !text.is_empty() => out.push(request_object! {
                        "role": "assistant",
                        "content": [request_object! { "type": "output_text", "text": text.as_str() }],
                    }),
                    Block::ToolCall { id, name, input } => out.push(request_object! {
                        "type": "function_call", "call_id": id.as_str(), "name": name.as_str(),
                        "arguments": tool_arguments(input),
                    }),
                    Block::Opaque { provider: p, value } if p == provider => {
                        out.push(value.clone())
                    }
                    _ => {}
                }
            }
        }
    }
}

struct ToolArguments {
    id: Option<String>,
    index: Option<u64>,
    text: String,
}

fn tool_item(items: &[ToolArguments], id: Option<&str>, index: Option<u64>) -> Option<usize> {
    items
        .iter()
        .position(|item| match (item.id.as_deref(), id, item.index, index) {
            (Some(a), Some(b), _, _) => a == b,
            (_, _, Some(a), Some(b)) => a == b,
            (None, None, None, None) => true,
            _ => false,
        })
}

fn append_arguments(items: &mut Vec<ToolArguments>, ev: &Value, id: &Value, delta: &str) {
    let id = id.as_str();
    let index = ev["output_index"].as_u64();
    if let Some(at) = tool_item(items, id, index) {
        let item = &mut items[at];
        if item.id.is_none() {
            item.id = id.map(String::from);
        }
        item.index = item.index.or(index);
        item.text.push_str(delta);
    } else {
        items.push(ToolArguments {
            id: id.map(String::from),
            index,
            text: delta.into(),
        });
    }
}

fn parse_stream<R: BufRead>(
    reader: R,
    req: &Request,
    on: &mut dyn FnMut(Delta),
) -> Result<Reply, String> {
    let mut content = Vec::new();
    let mut stop = None;
    let mut usage = Usage::default();
    let mut arguments = Vec::new();
    // A summary comes in parts, each from its own heading; without a break
    // between them they read as one run-on line.
    let mut thought = false;
    sse::read(reader, |data| {
        req.check()?;
        let ev: Value =
            serde_json::from_str(data).map_err(|e| format!("bad stream event: {e}: {data}"))?;
        let item = &ev["item"];
        match ev["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => on(Delta::Text(ev["delta"].as_str().unwrap_or(""))),
            "response.reasoning_summary_part.added" if thought => on(Delta::ThinkingText("\n\n")),
            "response.reasoning_summary_text.delta" => {
                let text = ev["delta"].as_str().unwrap_or("");
                thought |= !text.is_empty();
                on(Delta::ThinkingText(text))
            }
            "response.function_call_arguments.delta" => {
                let delta = ev["delta"].as_str().unwrap_or("");
                if !delta.is_empty() {
                    append_arguments(&mut arguments, &ev, &ev["item_id"], delta);
                }
                on(Delta::ToolInput(delta));
            }
            "response.output_item.added" => match item["type"].as_str() {
                Some("reasoning") => on(Delta::Thinking),
                Some("function_call") => {
                    if item["id"].is_string() || ev["output_index"].is_u64() {
                        append_arguments(&mut arguments, &ev, &item["id"], "");
                    }
                    on(Delta::ToolCall(item["name"].as_str().unwrap_or("")));
                }
                _ => {}
            },
            // Finished items, in order, are the reply.
            "response.output_item.done" => match item["type"].as_str() {
                Some("message") => {
                    let text: String = item["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c["text"].as_str().or(c["refusal"].as_str()))
                        .collect();
                    if !text.is_empty() {
                        content.push(Block::Text { text });
                    }
                }
                Some("function_call") => {
                    let deltas =
                        tool_item(&arguments, item["id"].as_str(), ev["output_index"].as_u64())
                            .map(|at| arguments.swap_remove(at).text);
                    let input = match &item["arguments"] {
                        input @ (Value::Object(_) | Value::Array(_)) => input.clone(),
                        Value::String(input) if !input.is_empty() => parse_input(input),
                        _ => parse_input(deltas.as_deref().unwrap_or("")),
                    };
                    content.push(Block::ToolCall {
                        id: item["call_id"].as_str().unwrap_or("").to_string(),
                        name: item["name"].as_str().unwrap_or("").to_string(),
                        input,
                    });
                }
                Some("reasoning") if item["encrypted_content"].is_string() => {
                    content.push(Block::Opaque {
                        provider: req.model.provider.clone(),
                        value: item.clone(),
                    });
                }
                _ => {}
            },
            kind @ ("response.completed" | "response.incomplete") => {
                let r = &ev["response"];
                let u = &r["usage"];
                // OpenAI counts cached tokens inside input_tokens.
                usage.cache_read = u["input_tokens_details"]["cached_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                usage.input = u["input_tokens"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_sub(usage.cache_read);
                usage.output = u["output_tokens"].as_u64().unwrap_or(0);
                stop = Some(if kind == "response.incomplete" {
                    match r["incomplete_details"]["reason"].as_str() {
                        Some("max_output_tokens") => Stop::MaxTokens,
                        Some("content_filter") => Stop::Refusal,
                        other => Stop::Other(other.unwrap_or("incomplete").to_string()),
                    }
                } else {
                    Stop::EndTurn
                });
                return Ok(false);
            }
            "response.failed" => {
                let e = &ev["response"]["error"];
                return Err(format!(
                    "{}: {}",
                    e["code"].as_str().unwrap_or("failed"),
                    e["message"].as_str().unwrap_or("the response failed")
                ));
            }
            "error" => {
                return Err(format!(
                    "{}: {}",
                    ev["code"].as_str().unwrap_or("error"),
                    ev["message"].as_str().unwrap_or(data)
                ));
            }
            _ => {}
        }
        Ok(true)
    })?;
    let mut stop = stop.ok_or("stream ended before the model finished")?;
    if stop == Stop::EndTurn && content.iter().any(|b| matches!(b, Block::ToolCall { .. })) {
        stop = Stop::ToolUse;
    }
    Ok(Reply {
        content,
        stop,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn minimal_request_wire_bytes() {
        let body = super::super::with_model("chatgpt/fixture", wire_body);
        let expected: Value = serde_json::from_str(
            r#"{"model":"fixture","instructions":"","input":[],"tools":[],"tool_choice":"auto","stream":true,"store":false,"include":["reasoning.encrypted_content"],"reasoning":{"summary":"auto"}}"#,
        )
        .unwrap();
        assert_eq!(body, serde_json::to_vec_pretty(&expected).unwrap());
    }

    /// A long history's request is not held while its reply is read, on
    /// the first try or after a refused token.
    #[test]
    fn the_request_is_freed_before_the_reply_is_read() {
        use crate::testserve::serve;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let http = |status: &str, body: &str| {
            format!(
                "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let stream = [
            json!({"type": "response.output_text.delta", "delta": "hi"}),
            json!({"type": "response.output_item.done", "item": {"type": "message", "content": [{"type": "output_text", "text": "hi"}]}}),
            json!({"type": "response.completed", "response": {"usage": {}}}),
        ]
        .iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>();
        let model = super::super::Model::parse("chatgpt/gpt-5.5");
        let messages = [Message::user_text("x".repeat(4 << 20))];
        let cancel = AtomicBool::new(false);
        let req = Request {
            model: &model,
            system: "",
            messages: &messages,
            tools: &[],
            effort: None,
            fast: false,
            web_search: false,
            cancel: &cancel,
        };
        for refused in [false, true] {
            let mut replies = vec![http("200 OK", &stream)];
            if refused {
                replies.insert(0, http("401 Unauthorized", "{}"));
            }
            let n = AtomicUsize::new(0);
            let server = serve(move |_| replies[n.fetch_add(1, Ordering::Relaxed)].clone());
            let before = crate::testalloc::live();
            let mut held = None;
            complete_at(
                &server.base,
                || Ok("t1".into()),
                |_| Ok("t2".into()),
                &req,
                &mut |d| {
                    if let Delta::Text(_) = d {
                        held.get_or_insert(crate::testalloc::live() - before);
                    }
                },
            )
            .unwrap();
            let held = held.expect("the reply's text was read");
            assert!(
                held < 1 << 20,
                "{held} bytes held while reading the reply (refused first: {refused})"
            );
        }
    }

    #[test]
    fn validates_https_loopback_and_explicit_plaintext_opt_in() {
        for url in [
            "https://192.0.2.1/v1",
            "http://127.23.45.67/v1",
            "http://[::1]:80/v1",
            "http://LOCALHOST:80/v1",
        ] {
            assert_eq!(base(url, false), Ok(None));
        }
        for url in [
            "http://192.0.2.1/v1",
            "http://localhost.example/v1",
            "http://[::ffff:127.0.0.1]/v1",
        ] {
            assert!(base(url, false).unwrap_err().contains("allowInsecureHttp"));
        }
        assert_eq!(
            base("http://192.0.2.1:80/v1", true),
            Ok(Some("192.0.2.1".into()))
        );
    }

    #[test]
    fn custom_effort_sends_no_chatgpt_only_fields() {
        for (provider, reasoning) in [
            ("responses", json!({"effort":"xhigh"})),
            ("chatgpt", json!({"effort":"xhigh", "summary":"auto"})),
        ] {
            super::super::with_model(&format!("{provider}/test"), |req| {
                let req = Request {
                    effort: Some("max"),
                    ..*req
                };
                let request: Value = serde_json::from_slice(&wire_body(&req)).unwrap();
                assert_eq!(request["reasoning"], reasoning);
                assert_eq!(request.get("include").is_some(), provider == "chatgpt");
            });
        }
    }

    #[test]
    fn url_validation_explains_each_rejection() {
        for (url, rule) in [
            ("", "missing"),
            ("ftp://localhost/v1", "scheme"),
            ("https://user@localhost/v1", "userinfo"),
            ("https://localhost/v1?q=x", "query"),
            ("https://localhost/v1#part", "fragment"),
        ] {
            let error = base(url, false).unwrap_err();
            assert!(error.contains(rule), "expected the {rule} rule in {error}");
            assert!(error.contains("RESPONSES_BASE_URL"));
        }
    }

    #[test]
    fn reads_structured_arguments_and_keeps_interleaved_deltas_with_their_item() {
        let stream = r#"data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"object","name":"Read","arguments":{"file_path":"note"}}}

data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"array","name":"Read","arguments":["note"]}}

data: {"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","id":"fc_a","name":"Read"}}

data: {"type":"response.function_call_arguments.delta","output_index":2,"delta":"{\"file_"}

data: {"type":"response.function_call_arguments.delta","item_id":"fc_b","delta":"{\"other\":true}"}

data: {"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"path\":\"a\"}"}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_a","call_id":"a","name":"Read","arguments":""}}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_b","call_id":"b","name":"Read","arguments":""}}

data: {"type":"response.completed"}

"#;
        let reply = super::super::with_model("responses/test", |req| {
            parse_stream(stream.as_bytes(), req, &mut |_| {})
        })
        .unwrap();
        let inputs: Vec<_> = reply
            .content
            .iter()
            .filter_map(|block| match block {
                Block::ToolCall { input, .. } => Some(input.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            inputs,
            [
                json!({"file_path":"note"}),
                json!(["note"]),
                json!({"file_path":"a"}),
                json!({"other":true})
            ]
        );
    }

    #[test]
    fn reads_reasoning_text_and_tool_calls_in_order() {
        let stream = r#"data: {"type":"response.output_item.added","item":{"type":"reasoning"}}

data: {"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"enc"}}

data: {"type":"response.output_text.delta","delta":"Hi"}

data: {"type":"response.output_item.done","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Hi"}]}}

data: {"type":"response.output_item.added","item":{"type":"function_call","name":"Read"}}

data: {"type":"response.function_call_arguments.delta","delta":"{\"path\":"}

data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_1","name":"Read","arguments":"{\"path\":\"a\"}"}}

data: {"type":"response.completed","response":{"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":60},"output_tokens":7}}}

"#;
        let reply =
            super::super::with_request(false, |r| parse_stream(stream.as_bytes(), r, &mut |_| {}))
                .unwrap();
        assert_eq!(reply.stop, Stop::ToolUse);
        assert_eq!(
            (
                reply.usage.input,
                reply.usage.cache_read,
                reply.usage.output
            ),
            (40, 60, 7)
        );
        assert!(
            matches!(&reply.content[0], Block::Opaque { value, .. } if value["encrypted_content"] == "enc")
        );
        assert_eq!(reply.content[1], Block::Text { text: "Hi".into() });
        assert_eq!(
            reply.content[2],
            Block::ToolCall {
                id: "call_1".into(),
                name: "Read".into(),
                input: json!({"path": "a"})
            }
        );
    }

    #[test]
    fn summary_parts_of_the_thinking_start_on_lines_of_their_own() {
        let stream = r#"data: {"type":"response.output_item.added","item":{"type":"reasoning"}}

data: {"type":"response.reasoning_summary_part.added","summary_index":0}

data: {"type":"response.reasoning_summary_text.delta","summary_index":0,"delta":"**Comparing**"}

data: {"type":"response.reasoning_summary_part.added","summary_index":1}

data: {"type":"response.reasoning_summary_text.delta","summary_index":1,"delta":"**Determining**"}

data: {"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"enc"}}

data: {"type":"response.output_item.added","item":{"type":"reasoning"}}

data: {"type":"response.reasoning_summary_part.added","summary_index":0}

data: {"type":"response.reasoning_summary_text.delta","summary_index":0,"delta":"**Later**"}

data: {"type":"response.completed","response":{"usage":{}}}

"#;
        let mut thinking = String::new();
        super::super::with_request(false, |r| {
            parse_stream(stream.as_bytes(), r, &mut |d| {
                if let Delta::ThinkingText(t) = d {
                    thinking.push_str(t);
                }
            })
        })
        .unwrap();
        assert_eq!(thinking, "**Comparing**\n\n**Determining**\n\n**Later**");
    }

    #[test]
    fn failures_and_cut_off_replies_say_so() {
        let failed = r#"data: {"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded","message":"slow down"}}}

"#;
        let err =
            super::super::with_request(false, |r| parse_stream(failed.as_bytes(), r, &mut |_| {}))
                .unwrap_err();
        assert_eq!(err, "rate_limit_exceeded: slow down");
        let cut = r#"data: {"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"},"usage":{}}}

"#;
        let reply =
            super::super::with_request(false, |r| parse_stream(cut.as_bytes(), r, &mut |_| {}))
                .unwrap();
        assert_eq!(reply.stop, Stop::MaxTokens);
    }

    #[test]
    fn history_becomes_input_items_with_reasoning_kept_for_its_provider() {
        let mut out = Vec::new();
        let reasoning =
            json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "enc", "summary": []});
        push_input(
            &mut out,
            &Message::Assistant {
                content: vec![
                    Block::Opaque {
                        provider: "chatgpt".into(),
                        value: reasoning.clone(),
                    },
                    Block::Opaque {
                        provider: "anthropic".into(),
                        value: json!({"type": "thinking"}),
                    },
                    Block::Text {
                        text: "Reading".into(),
                    },
                    Block::ToolCall {
                        id: "call_1".into(),
                        name: "Read".into(),
                        input: json!({"path": "a"}),
                    },
                ],
            },
            "chatgpt",
        );
        push_input(
            &mut out,
            &Message::User {
                content: vec![
                    Block::ToolResult {
                        id: "call_1".into(),
                        output: "text".into(),
                        is_error: false,
                    },
                    Block::Text {
                        text: "next".into(),
                    },
                ],
            },
            "chatgpt",
        );
        assert_eq!(
            out,
            vec![
                reasoning,
                json!({"role": "assistant", "content": [{"type": "output_text", "text": "Reading"}]}),
                json!({"type": "function_call", "call_id": "call_1", "name": "Read", "arguments": "{\"path\":\"a\"}"}),
                json!({"type": "function_call_output", "call_id": "call_1", "output": "text"}),
                json!({"role": "user", "content": [{"type": "input_text", "text": "next"}]}),
            ]
        );
    }
}
