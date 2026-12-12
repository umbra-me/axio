use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    User { content: Vec<Block> },
    Assistant { content: Vec<Block> },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        output: String,
        #[serde(default)]
        is_error: bool,
    },
    /// An image the user attached, base64-encoded.
    Image {
        media_type: String,
        data: String,
    },
    /// A provider-specific block (Anthropic thinking) that must be sent back
    /// byte-for-byte to the provider that produced it and dropped for others.
    Opaque {
        provider: String,
        value: Value,
    },
}

impl Message {
    /// A transcript `message` object. Strings are moved out of `v`, so a
    /// line parsed once is not copied again. Serde's derived `Deserialize`
    /// is test-only: in a release build it was one of the larger copies.
    pub fn from_stored(v: Value) -> Option<Self> {
        let mut obj = match v {
            Value::Object(map) => map,
            _ => return None,
        };
        let role = take_string(&mut obj, "role")?;
        let content = blocks_from_stored(obj.remove("content")?)?;
        match role.as_str() {
            "user" => Some(Message::User { content }),
            "assistant" => Some(Message::Assistant { content }),
            _ => None,
        }
    }

    pub fn user_text(text: impl Into<String>) -> Self {
        Message::User {
            content: vec![Block::Text { text: text.into() }],
        }
    }

    pub fn tool_calls(&self) -> Vec<(&str, &str, &Value)> {
        match self {
            Message::Assistant { content } => content
                .iter()
                .filter_map(|b| match b {
                    Block::ToolCall { id, name, input } => {
                        Some((id.as_str(), name.as_str(), input))
                    }
                    _ => None,
                })
                .collect(),
            Message::User { .. } => Vec::new(),
        }
    }

    /// The message's text. What is said before and after a call the
    /// provider ran inside the reply (a web search) is two paragraphs; the
    /// pieces a cited answer arrives in are one.
    pub fn text(&self) -> String {
        self.said().to_string()
    }

    /// [`Message::text`] without building it, for writing straight into a
    /// request.
    pub(crate) fn said(&self) -> Said<'_> {
        Said(match self {
            Message::User { content } | Message::Assistant { content } => content,
        })
    }
}

/// A message's text as `Display`; see [`Message::text`].
pub(crate) struct Said<'a>(&'a [Block]);

impl Said<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        !self
            .0
            .iter()
            .any(|b| matches!(b, Block::Text { text } if !text.is_empty()))
    }
}

impl std::fmt::Display for Said<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut written = false;
        let mut called = false;
        for b in self.0 {
            match b {
                Block::Text { text } if !text.is_empty() => {
                    if called && written {
                        f.write_str("\n\n")?;
                    }
                    called = false;
                    written = true;
                    f.write_str(text)?;
                }
                Block::Opaque { value, .. } if value["type"] == "server_tool_use" => called = true,
                _ => {}
            }
        }
        Ok(())
    }
}

/// A JSON array of transcript blocks. `None` when `v` is not that array,
/// including when one element is not a block. Strings are moved out of `v`.
pub fn blocks_from_stored(v: Value) -> Option<Vec<Block>> {
    let Value::Array(items) = v else {
        return None;
    };
    let mut blocks = Vec::with_capacity(items.len());
    for b in items {
        blocks.push(block(b)?);
    }
    Some(blocks)
}

fn take_string(obj: &mut serde_json::Map<String, Value>, key: &str) -> Option<String> {
    match obj.remove(key)? {
        Value::String(s) => Some(s),
        _ => None,
    }
}

fn block(v: Value) -> Option<Block> {
    let Value::Object(mut obj) = v else {
        return None;
    };
    match take_string(&mut obj, "type")?.as_str() {
        "text" => Some(Block::Text {
            text: take_string(&mut obj, "text")?,
        }),
        "tool_call" => Some(Block::ToolCall {
            id: take_string(&mut obj, "id")?,
            name: take_string(&mut obj, "name")?,
            input: obj.remove("input")?,
        }),
        "tool_result" => Some(Block::ToolResult {
            id: take_string(&mut obj, "id")?,
            output: take_string(&mut obj, "output")?,
            is_error: match obj.remove("is_error") {
                None => false,
                Some(Value::Bool(b)) => b,
                Some(_) => return None,
            },
        }),
        "image" => Some(Block::Image {
            media_type: take_string(&mut obj, "media_type")?,
            data: take_string(&mut obj, "data")?,
        }),
        "opaque" => Some(Block::Opaque {
            provider: take_string(&mut obj, "provider")?,
            value: obj.remove("value")?,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(text: &str) -> Block {
        Block::Text { text: text.into() }
    }

    fn opaque(value: Value) -> Block {
        Block::Opaque {
            provider: "anthropic".into(),
            value,
        }
    }

    // A loaded 1,000-turn session holds every block list for the whole
    // session, so spare capacity is resident memory (peak RSS, #288 review).
    #[test]
    fn a_stored_block_list_has_no_spare_capacity() {
        let blocks = blocks_from_stored(json!([{"type": "text", "text": "hi"}])).unwrap();
        assert_eq!(blocks.capacity(), blocks.len());
        let three = json!([
            {"type": "text", "text": "a"},
            {"type": "text", "text": "b"},
            {"type": "text", "text": "c"},
        ]);
        let blocks = blocks_from_stored(three).unwrap();
        assert_eq!(blocks.capacity(), blocks.len());
    }

    #[test]
    fn text_around_a_search_is_two_paragraphs_and_a_cited_answer_is_one() {
        let reply = Message::Assistant {
            content: vec![
                text("I'll look that up."),
                opaque(json!({"type": "server_tool_use", "name": "web_search"})),
                opaque(json!({"type": "web_search_tool_result"})),
                text("It was "),
                text("1916"),
                opaque(json!({"type": "axio_citations", "citations": []})),
                text(", in Petoskey."),
            ],
        };
        assert_eq!(
            reply.text(),
            "I'll look that up.\n\nIt was 1916, in Petoskey."
        );
        // A search before any text, or after the last of it, adds nothing.
        let bare = Message::Assistant {
            content: vec![
                opaque(json!({"type": "server_tool_use"})),
                text("Found."),
                opaque(json!({"type": "server_tool_use"})),
            ],
        };
        assert_eq!(bare.text(), "Found.");
    }

    #[test]
    fn a_stored_message_round_trips_and_omitted_is_error_is_false() {
        let original = Message::Assistant {
            content: vec![
                Block::Text { text: "hi".into() },
                Block::ToolCall {
                    id: "t".into(),
                    name: "bash".into(),
                    input: json!({"command": "ls"}),
                },
                Block::ToolResult {
                    id: "t".into(),
                    output: "ok".into(),
                    is_error: false,
                },
                Block::Image {
                    media_type: "image/png".into(),
                    data: "aa".into(),
                },
                Block::Opaque {
                    provider: "anthropic".into(),
                    value: json!({"type": "thinking"}),
                },
            ],
        };
        let mut stored = serde_json::to_value(&original).unwrap();
        stored["content"][2]
            .as_object_mut()
            .unwrap()
            .remove("is_error");
        stored["extra"] = json!(1);
        assert_eq!(Message::from_stored(stored), Some(original));
        assert_eq!(
            Message::from_stored(json!({"role": "nope", "content": []})),
            None
        );
    }
}
