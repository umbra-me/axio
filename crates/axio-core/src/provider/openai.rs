//! OpenAI chat completions, which most hosted and local endpoints also speak.
//! `openai`, `openrouter` and `ollama-cloud` have built-in endpoints; any
//! other provider name reads `<NAME>_BASE_URL` and an optional
//! `<NAME>_API_KEY`. OpenCode Go sends the same request and reads the same
//! stream from its own address.

use super::anthropic::parse_input;
use super::{Delta, Reply, Request, Stop, Usage, post_stream};
use crate::message::{Block, Message, Said};
use crate::sse;
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::Value;
use std::io::BufRead;

/// The endpoint's base, without a trailing slash, and its auth header.
fn connection(provider: &str) -> Result<super::Connection, String> {
    let mut headers = Vec::new();
    if let Some(key) = crate::auth::api_key(provider)? {
        headers.push(("authorization", format!("Bearer {key}")));
    }
    Ok((base(provider)?, headers))
}

/// The endpoint's base: `<NAME>_BASE_URL`, else the built-in address.
pub(crate) fn base(provider: &str) -> Result<String, String> {
    let name = provider.to_uppercase().replace('-', "_");
    let found = crate::auth::get(&format!("{name}_BASE_URL"), provider, "baseUrl")?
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
        &wire_body(req),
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

/// The request body, written from the borrowed history into one buffer:
/// a long session's text is not copied into JSON values first.
pub(crate) fn wire_body(req: &Request) -> Vec<u8> {
    let tools = req
        .tools
        .iter()
        .map(|t| {
            object(vec![
                ("type", Json::Str("function")),
                (
                    "function",
                    object(vec![
                        ("name", Json::Str(&t.name)),
                        ("description", Json::Str(&t.description)),
                        ("parameters", Json::Raw(&t.schema)),
                    ]),
                ),
            ])
        })
        .collect();
    let mut fields = vec![
        ("model", Json::Str(&req.model.id)),
        ("stream", Json::True),
        (
            "stream_options",
            object(vec![("include_usage", Json::True)]),
        ),
        (
            "messages",
            Json::History {
                system: req.system,
                messages: req.messages,
            },
        ),
        ("tools", Json::List(tools)),
    ];
    if let Some(effort) = req.effort {
        fields.push(("reasoning_effort", Json::Str(effort)));
    }
    super::json_body(&object(fields))
}

/// JSON that borrows what it says from the request.
enum Json<'a> {
    Str(&'a str),
    Null,
    True,
    Raw(&'a Value),
    /// A value sent as its compact JSON text.
    Compact(&'a Value),
    /// An assistant message's text.
    Said(Said<'a>),
    /// A user message's text blocks, a blank line between them.
    Joined(&'a [Block]),
    DataUrl {
        media_type: &'a str,
        data: &'a str,
    },
    List(Vec<Json<'a>>),
    Object(Vec<(&'static str, Json<'a>)>),
    /// The system prompt and the history, built one message at a time.
    History {
        system: &'a str,
        messages: &'a [Message],
    },
}

/// Match the order of a `json!` value, including the GUI's wire sort.
fn object<'a>(mut fields: Vec<(&'static str, Json<'a>)>) -> Json<'a> {
    static SORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let sorted = *SORTED.get_or_init(|| {
        let mut probe = serde_json::Map::new();
        probe.insert("b".into(), Value::Null);
        probe.insert("a".into(), Value::Null);
        probe.keys().next().is_some_and(|k| k == "a")
    });
    if cfg!(feature = "ordered-json") || sorted {
        fields.sort_by_key(|(k, _)| *k);
    }
    Json::Object(fields)
}

impl Serialize for Json<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Json::Str(v) => s.serialize_str(v),
            Json::Null => s.serialize_unit(),
            Json::True => s.serialize_bool(true),
            Json::Raw(v) => {
                #[cfg(feature = "ordered-json")]
                let v = &crate::sorted_json(v);
                v.serialize(s)
            }
            Json::Compact(v) => {
                #[cfg(feature = "ordered-json")]
                let v = &crate::sorted_json(v);
                s.collect_str(v)
            }
            Json::Said(said) => s.collect_str(said),
            Json::Joined(blocks) => s.collect_str(&Joined(blocks)),
            Json::DataUrl { media_type, data } => {
                s.collect_str(&format_args!("data:{media_type};base64,{data}"))
            }
            Json::List(items) => {
                let mut seq = s.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Json::Object(fields) => {
                let mut map = s.serialize_map(Some(fields.len()))?;
                for (k, v) in fields {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
            Json::History { system, messages } => {
                let mut seq = s.serialize_seq(None)?;
                seq.serialize_element(&object(vec![
                    ("role", Json::Str("system")),
                    ("content", Json::Str(system)),
                ]))?;
                let mut out = Vec::new();
                for m in *messages {
                    push_message(&mut out, m);
                    for item in out.drain(..) {
                        seq.serialize_element(&item)?;
                    }
                }
                seq.end()
            }
        }
    }
}

struct Joined<'a>(&'a [Block]);

impl std::fmt::Display for Joined<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut written = false;
        for b in self.0 {
            if let Block::Text { text } = b {
                if written {
                    f.write_str("\n\n")?;
                }
                written |= !text.is_empty();
                f.write_str(text)?;
            }
        }
        Ok(())
    }
}

fn push_message<'a>(out: &mut Vec<Json<'a>>, m: &'a Message) {
    match m {
        Message::User { content } => {
            let mut text = false;
            let mut images = Vec::new();
            for b in content {
                match b {
                    Block::Text { text: t } => text |= !t.is_empty(),
                    Block::ToolResult { id, output, .. } => out.push(object(vec![
                        ("role", Json::Str("tool")),
                        ("tool_call_id", Json::Str(id)),
                        ("content", Json::Str(output)),
                    ])),
                    Block::Image { media_type, data } => images.push(object(vec![
                        ("type", Json::Str("image_url")),
                        (
                            "image_url",
                            object(vec![("url", Json::DataUrl { media_type, data })]),
                        ),
                    ])),
                    _ => {}
                }
            }
            let text_part = || {
                object(vec![
                    ("type", Json::Str("text")),
                    ("text", Json::Joined(content)),
                ])
            };
            if !images.is_empty() {
                let mut parts = vec![text_part()];
                parts.extend(images);
                out.push(object(vec![
                    ("role", Json::Str("user")),
                    ("content", Json::List(parts)),
                ]));
            } else if text {
                out.push(object(vec![
                    ("role", Json::Str("user")),
                    ("content", Json::Joined(content)),
                ]));
            }
        }
        Message::Assistant { content } => {
            let said = m.said();
            let calls: Vec<Json> = content
                .iter()
                .filter_map(|b| match b {
                    Block::ToolCall { id, name, input } => Some(object(vec![
                        ("id", Json::Str(id)),
                        ("type", Json::Str("function")),
                        (
                            "function",
                            object(vec![
                                ("name", Json::Str(name)),
                                (
                                    "arguments",
                                    match input {
                                        Value::String(raw) => Json::Str(raw),
                                        other => Json::Compact(other),
                                    },
                                ),
                            ]),
                        ),
                    ])),
                    _ => None,
                })
                .collect();
            let mut fields = vec![
                ("role", Json::Str("assistant")),
                (
                    "content",
                    if said.is_empty() {
                        Json::Null
                    } else {
                        Json::Said(said)
                    },
                ),
            ];
            if !calls.is_empty() {
                fields.push(("tool_calls", Json::List(calls)));
            }
            out.push(object(fields));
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
        let result = Message::User {
            content: vec![Block::ToolResult {
                id: "c1".into(),
                output: "ok".into(),
                is_error: false,
            }],
        };
        let mut out = Vec::new();
        push_message(&mut out, &result);
        assert_eq!(
            serde_json::to_value(&out).unwrap(),
            json!([{"role":"tool","tool_call_id":"c1","content":"ok"}])
        );
    }
}
