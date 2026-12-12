use crate::{Frame, Question, Update, Usage, method};
use serde::de::Error as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub type Extras = BTreeMap<String, Value>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Empty {}

pub type PingParams = Empty;
pub type PingResult = Empty;
pub type DetachParams = SessionId;
pub type DetachResult = Empty;
pub type CancelParams = SessionId;
pub type CancelResult = Empty;
pub type PermissionResult = Empty;
pub type ProjectListParams = Empty;
pub type ForgetParams = Empty;
pub type ForgetResult = Empty;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AxioMeta<T> {
    pub axio: T,
    #[serde(flatten)]
    pub extra: Extras,
}

impl<T> AxioMeta<T> {
    pub fn new(axio: T) -> Self {
        Self {
            axio,
            extra: Extras::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Host {
    pub id: String,
    pub name: String,
}

pub type Device = Host;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Remote,
    Pair,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: u32,
    pub client_info: Info,
    pub purpose: Purpose,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub agent_info: Info,
    pub agent_capabilities: AgentCapabilities,
    pub auth_methods: Vec<Value>,
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<InitializeMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing: Option<PairingWindow>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InitializeMeta {
    pub host: Host,
    pub limits: Limits,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<Device>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<Capabilities>,
    #[serde(flatten)]
    pub extra: Extras,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub steer: bool,
    pub new_session: bool,
    pub projects: bool,
    pub history: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_frame: usize,
    pub tool_output: usize,
    pub prompt_text: usize,
    pub ring_events: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairingWindow {
    pub open: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResult {
    pub sessions: Vec<SessionRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Running,
    Waiting,
    Elsewhere,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RowState {
    pub state: SessionStatus,
    pub pending: u32,
    pub project: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: String,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<AxioMeta<RowState>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionsChanged {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub updated_at: String,
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<SessionsChangedMeta>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub removed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionsChangedMeta {
    pub state: SessionStatus,
    pub pending: u32,
}

pub(crate) fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub epoch: String,
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachParams {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<Cursor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachResult {
    pub session_id: String,
    #[serde(flatten)]
    pub cursor: Cursor,
    pub resumed: bool,
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<AttachMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Vec<Update>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<SequencedUpdate>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttachMeta {
    pub state: SessionState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    pub title: String,
    pub cwd: String,
    pub mode: String,
    pub model: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub elsewhere: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<SessionStateMeta>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionStateMeta {
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Question>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequencedUpdate {
    pub seq: u64,
    pub update: Update,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionUpdate {
    pub session_id: String,
    pub seq: u64,
    pub epoch: Option<String>,
    pub update: Update,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionUpdateParams {
    session_id: String,
    update: Update,
}

impl SessionUpdate {
    pub fn into_frame(self) -> serde_json::Result<Frame> {
        let mut frame = Frame::notification(
            method::UPDATE,
            SessionUpdateParams {
                session_id: self.session_id,
                update: self.update,
            },
        )?;
        if let Frame::Notification { extra, .. } = &mut frame {
            extra.insert("seq".into(), self.seq.into());
            if let Some(epoch) = self.epoch {
                extra.insert("epoch".into(), epoch.into());
            }
        }
        Ok(frame)
    }

    pub fn from_parts(params: Value, mut envelope: Extras) -> serde_json::Result<Self> {
        let seq = envelope
            .remove("seq")
            .ok_or_else(|| serde_json::Error::missing_field("seq"))?;
        let epoch = envelope
            .remove("epoch")
            .map(serde_json::from_value)
            .transpose()?;
        let params: SessionUpdateParams = serde_json::from_value(params)?;
        Ok(Self {
            session_id: params.session_id,
            seq: serde_json::from_value(seq)?,
            epoch,
            update: params.update,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryParams {
    pub session_id: String,
    pub before: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryResult {
    pub updates: Vec<Update>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionId {
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentBlock {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(flatten)]
    pub extra: Extras,
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: "text".into(),
            text: Some(text.into()),
            extra: Extras::new(),
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        self.text.as_deref().filter(|_| self.kind == "text")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    Keyboard,
    Dictation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptMeta {
    pub input: InputKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptParams {
    pub session_id: String,
    pub prompt: Vec<ContentBlock>,
    pub client_message_id: String,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<AxioMeta<PromptMeta>>,
}

pub fn valid_client_message_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResult {
    pub turn_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteerParams {
    pub session_id: String,
    pub client_message_id: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SteerResult {
    pub queued: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionParams {
    pub session_id: String,
    pub question_id: String,
    pub tool_call_id: String,
    pub option_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub project_id: String,
    pub name: String,
    pub path: String,
    pub last_used_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectListResult {
    pub projects: Vec<Project>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewParams {
    pub project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<Vec<ContentBlock>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewResult {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}
