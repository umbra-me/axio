use crate::{AxioMeta, ContentBlock, Extras};
use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

macro_rules! updates {
    ($($name:ident($payload:ty) => $kind:literal),+ $(,)?) => {
        #[derive(Clone, Debug, PartialEq)]
        pub enum Update {
            $($name($payload),)+
            Unknown(Value),
        }

        impl Serialize for Update {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let (kind, payload) = match self {
                    $(Self::$name(value) => ($kind, serde_json::to_value(value)),)+
                    Self::Unknown(value) => return value.serialize(serializer),
                };
                let payload = payload.map_err(S::Error::custom)?;
                let Value::Object(mut object) = payload else {
                    return Err(S::Error::custom("update payload must be an object"));
                };
                object.insert("sessionUpdate".into(), Value::String(kind.into()));
                object.serialize(serializer)
            }
        }

        impl<'de> Deserialize<'de> for Update {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let mut value = Value::deserialize(deserializer)?;
                let kind = value.get("sessionUpdate").and_then(Value::as_str)
                    .ok_or_else(|| D::Error::custom("missing update kind"))?;
                match kind {
                    $($kind => {
                        if let Value::Object(object) = &mut value {
                            object.remove("sessionUpdate");
                        }
                        serde_json::from_value(value).map(Self::$name).map_err(D::Error::custom)
                    },)+
                    _ => Ok(Self::Unknown(value)),
                }
            }
        }
    };
}

updates! {
    UserMessageChunk(MessageChunk) => "user_message_chunk",
    TurnStart(TurnStart) => "_axio/turn_start",
    AgentMessageChunk(MessageChunk) => "agent_message_chunk",
    AgentThoughtChunk(MessageChunk) => "agent_thought_chunk",
    Status(Status) => "_axio/status",
    ToolCall(ToolCall) => "tool_call",
    ToolCallUpdate(ToolCall) => "tool_call_update",
    Plan(Plan) => "plan",
    UsageUpdate(Usage) => "usage_update",
    Notice(Notice) => "_axio/notice",
    PermissionRequest(Box<Question>) => "_axio/permission_request",
    PermissionResolved(PermissionResolved) => "_axio/permission_resolved",
    CurrentModeUpdate(ModeUpdate) => "current_mode_update",
    TurnEnd(TurnEnd) => "_axio/turn_end",
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub kind: String,
    pub name: String,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageChunk {
    pub content: ContentBlock,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<AxioMeta<MessageMeta>>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Source>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStart {
    pub turn_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
    pub from: Source,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<StatusMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusMeta {
    pub state: String,
}

/// ACP's tool call and partial tool call update share these fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub tool_call_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<Value>>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub entries: Vec<PlanEntry>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub priority: String,
    pub status: String,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub used: u64,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<Value>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    pub text: String,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    /// Unique for the lifetime of the host identity, including restarts and epochs.
    /// The host generates 64 random bits and encodes them as 16 hex digits.
    pub question_id: String,
    #[serde(
        serialize_with = "serialize_permission_tool",
        deserialize_with = "deserialize_permission_tool"
    )]
    pub tool_call: ToolCall,
    pub options: Vec<PermissionOption>,
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<QuestionMeta>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionMeta {
    pub input_truncated: bool,
    pub asked_at: String,
}

fn serialize_permission_tool<S: Serializer>(
    tool: &ToolCall,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if tool.title.is_none() {
        return Err(S::Error::custom("permission tool call requires a title"));
    }
    tool.serialize(serializer)
}

fn deserialize_permission_tool<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<ToolCall, D::Error> {
    let tool = ToolCall::deserialize(deserializer)?;
    if tool.title.is_none() {
        return Err(D::Error::missing_field("title"));
    }
    Ok(tool)
}

impl Question {
    pub fn reject_option(&self) -> Option<&PermissionOption> {
        self.options
            .iter()
            .find(|option| option.kind == "reject_once")
    }

    pub fn can_select(&self, option_id: &str) -> bool {
        self.options.iter().any(|option| {
            option.option_id == option_id
                && (!self.meta.axio.input_truncated || option.kind == "reject_once")
        })
    }

    /// Describe how an unanswered question closed at the observer. The
    /// caller decides whether to send a separate answer to the host.
    pub fn unanswered(&self, cause: Unanswered) -> PermissionResolved {
        let outcome = self
            .reject_option()
            .map_or(PermissionOutcome::Cancelled, |option| {
                PermissionOutcome::Selected {
                    option_id: option.option_id.clone(),
                }
            });
        PermissionResolved {
            question_id: self.question_id.clone(),
            outcome,
            by: Source {
                kind: "host".into(),
                name: "Axio".into(),
                extra: Extras::new(),
            },
            meta: Some(AxioMeta::new(ResolutionMeta { cause })),
            extra: Extras::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<AxioMeta<PermissionMeta>>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermissionMeta {
    pub scope: String,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PermissionOutcome {
    Selected {
        #[serde(rename = "optionId")]
        option_id: String,
    },
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unanswered {
    Dismissed,
    TimedOut,
    Disconnected,
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionResolved {
    pub question_id: String,
    pub outcome: PermissionOutcome,
    pub by: Source,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<AxioMeta<ResolutionMeta>>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolutionMeta {
    pub cause: Unanswered,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeUpdate {
    pub current_mode_id: String,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEnd {
    pub turn_id: String,
    pub stop_reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub usage: TokenUsage,
    pub unsteered: Vec<String>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_read_tokens: u64,
    pub cached_write_tokens: u64,
    #[serde(flatten)]
    pub extra: Extras,
}
