//! OpenAI's Responses API, used for ChatGPT sign-ins, which chat completions
//! refuses. Reasoning comes back encrypted and is sent back unchanged, so a
//! model keeps its reasoning across tool calls without OpenAI storing it.

use super::anthropic::parse_input;
use super::{
    Delta, ErrorDetails, Reply, Request, Stop, Usage, post_stream, request_object, tool_arguments,
};
use crate::message::{Block, Message};
use crate::sse;
use serde_json::Value;
use std::io::BufRead;

pub fn complete(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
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
    let mut reasoning = request_object! { "summary": "auto" };
    if let Some(effort) = req.effort {
        // `max` is axio's top level; the Responses API calls it `xhigh`.
        reasoning["effort"] = Value::from(if effort == "max" { "xhigh" } else { effort });
    }
    request_object! {
        "model": req.model.id.as_str(),
        "instructions": req.system,
        // Its place; `wire_body` writes the input there.
        "input": Value::Null,
        "tools": tools,
        "tool_choice": "auto",
        "stream": true,
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "reasoning": reasoning,
    }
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

fn parse_stream<R: BufRead>(
    reader: R,
    req: &Request,
    on: &mut dyn FnMut(Delta),
) -> Result<Reply, String> {
    let mut content = Vec::new();
    let mut stop = None;
    let mut usage = Usage::default();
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
                on(Delta::ToolInput(ev["delta"].as_str().unwrap_or("")))
            }
            "response.output_item.added" => match item["type"].as_str() {
                Some("reasoning") => on(Delta::Thinking),
                Some("function_call") => on(Delta::ToolCall(item["name"].as_str().unwrap_or(""))),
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
                Some("function_call") => content.push(Block::ToolCall {
                    id: item["call_id"].as_str().unwrap_or("").to_string(),
                    name: item["name"].as_str().unwrap_or("").to_string(),
                    input: parse_input(item["arguments"].as_str().unwrap_or("")),
                }),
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
