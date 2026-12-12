//! OpenAI chat completions, which most hosted and local endpoints also speak.
//! `openai`, `openrouter` and `ollama-cloud` have built-in endpoints; any
//! other provider name reads `<NAME>_BASE_URL` and an optional
//! `<NAME>_API_KEY`. OpenCode Go sends the same request and reads the same
//! stream from its own address.

use super::anthropic::parse_input;
use super::{Delta, Reply, Request, Stop, Usage, post_stream, request_object, tool_arguments};
use crate::message::{Block, Message};
use crate::sse;
use serde_json::Value;
use std::io::BufRead;

/// The endpoint's base, without a trailing slash, and its auth header.
fn connection(provider: &str) -> Result<super::Connection, String> {
    let mut headers = Vec::new();
    if let Some(key) = crate::auth::api_key(provider) {
        headers.push(("authorization", format!("Bearer {key}")));
    }
    Ok((base(provider)?, headers))
}

/// The endpoint's base: `<NAME>_BASE_URL`, else the built-in address.
pub(crate) fn base(provider: &str) -> Result<String, String> {
    let name = provider.to_uppercase().replace('-', "_");
    let found = crate::auth::get(&format!("{name}_BASE_URL"), provider, "baseUrl")
        .or_else(|| built_in(provider).map(String::from))
        .ok_or_else(|| format!("set {name}_BASE_URL, or run /login"))?;
    Ok(found.trim_end_matches('/').to_string())
}

/// The address a provider with a built-in endpoint talks to.
pub(crate) fn built_in(provider: &str) -> Option<&'static str> {
    match provider {
        "openai" => Some("https://api.openai.com/v1"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        // Ollama Cloud's OpenAI-compatible API; its models are listed at
        // `/v1/models` (https://docs.ollama.com/api/introduction#base-urls).
        super::OLLAMA_CLOUD => Some("https://ollama.com/v1"),
        // The root of OpenCode Go's APIs: Chat Completions under its
        // `/openai/v1`, the model list under its `/v1`
        // (https://opencode.ai/docs/console/harnesses#base-urls).
        super::opencode::PROVIDER => Some("https://opencode.ai/inference/go"),
        _ => None,
    }
}

pub fn complete(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
    let (base, headers) = connection(&req.model.provider)?;
    let reader = post_stream(
        &format!("{base}/chat/completions"),
        &headers,
        &body(req),
        super::ErrorDetails::Provider,
    )?;
    parse_stream(reader, req, on)
}

/// The model ids the endpoint offers. OpenAI's list also holds models that
/// cannot chat, such as embeddings and speech, which are left out.
pub fn models(provider: &str) -> Result<Vec<String>, String> {
    let (base, headers) = connection(provider)?;
    let url = format!("{base}/models");
    let errors = super::ErrorDetails::Provider;
    let list = match provider {
        super::OLLAMA_CLOUD => super::get_json_within(&url, &headers, errors, super::LIST_WAIT),
        _ => super::get_json(&url, &headers, errors),
    }?;
    let ids = super::model_ids(&list)?;
    if provider != "openai" {
        return Ok(ids);
    }
    let not_chat = [
        "embedding",
        "tts",
        "whisper",
        "dall-e",
        "moderation",
        "image",
        "audio",
        "realtime",
        "transcribe",
        "davinci",
        "babbage",
        "sora",
    ];
    Ok(ids
        .into_iter()
        .filter(|id| !not_chat.iter().any(|n| id.contains(n)))
        .collect())
}

pub(crate) fn body(req: &Request) -> Value {
    let mut messages = vec![request_object! { "role": "system", "content": req.system }];
    for m in req.messages {
        push_message(&mut messages, m);
    }
    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            request_object! {
                "type": "function",
                "function": request_object! {
                    "name": t.name.as_str(),
                    "description": t.description.as_str(),
                    "parameters": t.schema.clone(),
                },
            }
        })
        .collect();
    let mut body = request_object! {
        "model": req.model.id.as_str(),
        "stream": true,
        "stream_options": request_object! { "include_usage": true },
        "messages": messages,
        "tools": tools,
    };
    if let Some(effort) = req.effort {
        body["reasoning_effort"] = Value::from(effort);
    }
    body
}

fn push_message(out: &mut Vec<Value>, m: &Message) {
    match m {
        Message::User { content } => {
            let mut text = String::new();
            let mut images = Vec::new();
            for b in content {
                match b {
                    Block::Text { text: t } => {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(t)
                    }
                    Block::ToolResult { id, output, .. } => out.push(request_object! {
                        "role": "tool", "tool_call_id": id.as_str(), "content": output.as_str(),
                    }),
                    Block::Image { media_type, data } => images.push(request_object! {
                        "type": "image_url",
                        "image_url": request_object! {
                            "url": format!("data:{media_type};base64,{data}"),
                        },
                    }),
                    _ => {}
                }
            }
            if !images.is_empty() {
                let mut parts = vec![request_object! { "type": "text", "text": text }];
                parts.extend(images);
                out.push(request_object! { "role": "user", "content": parts });
            } else if !text.is_empty() {
                out.push(request_object! { "role": "user", "content": text });
            }
        }
        Message::Assistant { content } => {
            let text = m.text();
            let calls: Vec<Value> = content
                .iter()
                .filter_map(|b| match b {
                    Block::ToolCall { id, name, input } => Some(request_object! {
                        "id": id.as_str(),
                        "type": "function",
                        "function": request_object! {
                            "name": name.as_str(),
                            "arguments": tool_arguments(input),
                        },
                    }),
                    _ => None,
                })
                .collect();
            let mut msg = request_object! {
                "role": "assistant",
                "content": if text.is_empty() { Value::Null } else { Value::String(text) },
            };
            if !calls.is_empty() {
                msg["tool_calls"] = Value::Array(calls);
            }
            out.push(msg);
        }
    }
}

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    args: String,
}

pub(crate) fn parse_stream<R: BufRead>(
    reader: R,
    req: &Request,
    on: &mut dyn FnMut(Delta),
) -> Result<Reply, String> {
    let mut text = String::new();
    let mut calls: Vec<Call> = Vec::new();
    let mut stop = None;
    let mut usage = Usage::default();

    sse::read(reader, |data| {
        req.check()?;
        if data == "[DONE]" {
            return Ok(false);
        }
        let ev: Value =
            serde_json::from_str(data).map_err(|e| format!("bad stream event: {e}: {data}"))?;
        if let Some(err) = ev.get("error") {
            return Err(format!("provider error: {err}"));
        }
        if let Some(u) = ev.get("usage").filter(|u| u.is_object()) {
            // prompt_tokens already counts the cached ones.
            usage.cache_read = u["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or(0);
            usage.input = u["prompt_tokens"]
                .as_u64()
                .unwrap_or(0)
                .saturating_sub(usage.cache_read);
            usage.output = u["completion_tokens"].as_u64().unwrap_or(0);
            if crate::cost::reports(req.model) {
                usage.cost_nanos = u["cost"]
                    .as_f64()
                    .filter(|usd| usd.is_finite() && *usd >= 0.0)
                    .map(|usd| (usd * 1e9).round() as u64);
            }
        }
        let Some(choice) = ev["choices"].get(0) else {
            return Ok(true);
        };
        let d = &choice["delta"];
        if let Some(s) = d["content"].as_str() {
            text.push_str(s);
            on(Delta::Text(s));
        }
        for tc in d["tool_calls"].as_array().into_iter().flatten() {
            let i = tc["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
            if calls.len() <= i {
                calls.resize_with(i + 1, Call::default);
            }
            let c = &mut calls[i];
            if let Some(id) = tc["id"].as_str() {
                c.id = id.to_string();
            }
            if let Some(n) = tc["function"]["name"].as_str() {
                c.name.push_str(n);
                on(Delta::ToolCall(n));
            }
            let part = tc["function"]["arguments"].as_str().unwrap_or("");
            c.args.push_str(part);
            on(Delta::ToolInput(part));
        }
        if let Some(r) = choice["finish_reason"].as_str() {
            stop = Some(match r {
                "stop" => Stop::EndTurn,
                "tool_calls" | "function_call" => Stop::ToolUse,
                "length" => Stop::MaxTokens,
                "content_filter" => Stop::Refusal,
                other => Stop::Other(other.to_string()),
            });
        }
        Ok(true)
    })?;

    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(Block::Text { text });
    }
    for (i, c) in calls.into_iter().enumerate() {
        content.push(Block::ToolCall {
            id: if c.id.is_empty() {
                format!("call_{i}")
            } else {
                c.id
            },
            name: c.name,
            input: parse_input(&c.args),
        });
    }
    Ok(Reply {
        content,
        stop: stop.ok_or("stream ended before the model finished")?,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assembles_text_and_split_tool_calls() {
        let stream = r#"data: {"choices":[{"delta":{"content":"Hel"}}]}

data: {"choices":[{"delta":{"content":"lo","tool_calls":[{"index":0,"id":"c1","function":{"name":"read","arguments":"{\"pa"}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a\"}"}}]},"finish_reason":"tool_calls"}]}

data: {"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":2}}}

data: [DONE]

"#;
        let reply =
            super::super::with_request(false, |r| parse_stream(stream.as_bytes(), r, &mut |_| {}))
                .unwrap();
        assert_eq!(reply.stop, Stop::ToolUse);
        assert_eq!(reply.usage.output, 3);
        assert_eq!(
            (reply.usage.input, reply.usage.cache_read),
            (3, 2),
            "cached counted once"
        );
        assert_eq!(
            reply.content[0],
            Block::Text {
                text: "Hello".into()
            }
        );
        assert_eq!(
            reply.content[1],
            Block::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                input: json!({"path": "a"})
            }
        );
    }

    #[test]
    fn openrouter_says_what_a_reply_cost() {
        let stream = r#"data: {"choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}]}

data: {"choices":[],"usage":{"prompt_tokens":194,"completion_tokens":2,"cost":0.000484}}

data: [DONE]

"#;
        let cost = |spec: &str| {
            super::super::with_model(spec, |r| parse_stream(stream.as_bytes(), r, &mut |_| {}))
                .unwrap()
                .usage
                .cost_nanos
        };
        assert_eq!(cost("openrouter/vendor/m"), Some(484_000));
        // Only OpenRouter documents the field and its unit.
        assert_eq!(cost("other/m"), None);
    }

    #[test]
    fn maps_tool_results_to_tool_messages() {
        let mut out = Vec::new();
        push_message(
            &mut out,
            &Message::User {
                content: vec![Block::ToolResult {
                    id: "c1".into(),
                    output: "ok".into(),
                    is_error: false,
                }],
            },
        );
        assert_eq!(
            out,
            [json!({"role":"tool","tool_call_id":"c1","content":"ok"})]
        );
    }
}
