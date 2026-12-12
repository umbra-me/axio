use serde_json::{Value, json};
use std::fs::File;
use std::io::Take;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub(super) fn from_wire(value: &Value) -> Option<Self> {
        Some(Self {
            code: value["code"].as_i64()?,
            message: value["message"]
                .as_str()
                .unwrap_or("agent error without a message")
                .into(),
            data: value.get("data").cloned(),
        })
    }

    pub(super) fn into_wire(self) -> Value {
        let mut error = json!({"code":self.code,"message":self.message});
        if let Some(data) = self.data {
            error["data"] = data;
        }
        error
    }

    pub(super) fn missing_method() -> Self {
        Self::new(-32601, "method not found")
    }

    pub(super) fn invalid_params() -> Self {
        Self::new(-32602, "invalid params")
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ClientCapabilities {
    pub read_text_file: bool,
    pub write_text_file: bool,
    pub terminal: bool,
}

impl ClientCapabilities {
    pub(super) fn to_wire(self) -> Value {
        json!({
            "fs": {"readTextFile":self.read_text_file, "writeTextFile":self.write_text_file},
            "terminal": self.terminal,
        })
    }
}

#[derive(Clone, Debug)]
pub struct CallbackId(Arc<()>);

impl CallbackId {
    pub(super) fn new() -> Self {
        Self(Arc::new(()))
    }
}

impl PartialEq for CallbackId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CallbackId {}

#[derive(Debug)]
pub struct PermissionRequest {
    id: CallbackId,
    pub(super) wire_id: Value,
    pub session_id: String,
    pub tool_call: Value,
    pub options: Vec<PermissionOption>,
}

impl PermissionRequest {
    pub fn id(&self) -> &CallbackId {
        &self.id
    }

    pub(super) fn from_wire(id: Value, params: &Value) -> Option<Self> {
        let tool_call = params.get("toolCall")?;
        tool_call["toolCallId"].as_str()?;
        Some(Self {
            id: CallbackId::new(),
            wire_id: id,
            session_id: params["sessionId"].as_str()?.into(),
            tool_call: tool_call.clone(),
            options: params["options"]
                .as_array()?
                .iter()
                .map(PermissionOption::from_wire)
                .collect::<Option<Vec<_>>>()?,
        })
    }

    pub(super) fn outcome(&self, decision: PermissionDecision) -> Result<Value, RpcError> {
        let option = match decision {
            PermissionDecision::Select(id) => self.options.iter().find(|option| option.id == id),
            PermissionDecision::Deny => self
                .options
                .iter()
                .find(|option| option.kind == "reject_once"),
        };
        match option {
            Some(option) => Ok(json!({"outcome":{"outcome":"selected","optionId":option.id}})),
            None => Err(RpcError::new(-1, "permission denied")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: String,
}

impl PermissionOption {
    fn from_wire(option: &Value) -> Option<Self> {
        Some(Self {
            id: option["optionId"].as_str()?.into(),
            name: option["name"].as_str()?.into(),
            kind: option["kind"].as_str()?.into(),
        })
    }
}

#[derive(Debug)]
pub enum PermissionDecision {
    Deny,
    Select(String),
}

pub struct ReadFile<'a> {
    pub session_id: &'a str,
    pub path: &'a Path,
    pub line: Option<u32>,
    pub limit: Option<u32>,
    pub file: Take<File>,
    pub max_bytes: u64,
}

pub struct WriteFile<'a> {
    pub session_id: &'a str,
    pub path: &'a Path,
    pub content: &'a str,
    pub file: File,
    pub create: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalMethod {
    Create,
    Output,
    WaitForExit,
    Kill,
    Release,
}

impl TerminalMethod {
    pub(super) fn from_wire(method: &str) -> Option<Self> {
        Some(match method {
            "terminal/create" => Self::Create,
            "terminal/output" => Self::Output,
            "terminal/wait_for_exit" => Self::WaitForExit,
            "terminal/kill" => Self::Kill,
            "terminal/release" => Self::Release,
            _ => return None,
        })
    }
}

#[derive(Debug)]
pub struct TerminalRequest {
    pub(super) id: CallbackId,
    pub method: TerminalMethod,
    pub session_cwd: PathBuf,
    pub params: Value,
}

impl TerminalRequest {
    pub fn id(&self) -> &CallbackId {
        &self.id
    }
}

/// Callbacks run on the worker polling the client. Defer UI decisions and
/// long-running terminal operations by returning `None`. The client keeps
/// routing messages until the caller supplies the decision or terminal result.
pub trait ClientHandlers: Send {
    fn capabilities(&self) -> ClientCapabilities {
        ClientCapabilities::default()
    }

    fn request_permission(&mut self, _request: &PermissionRequest) -> Option<PermissionDecision> {
        Some(PermissionDecision::Deny)
    }

    /// `file` is checked against the session directory and limited to `max_bytes`.
    /// Use the handle for disk reads. The path identifies the file to the editor.
    fn read_text_file(&mut self, _request: ReadFile<'_>) -> Result<String, RpcError> {
        Err(RpcError::missing_method())
    }

    /// Use the verified handle for writes. An existing file is opened without truncation.
    fn write_text_file(&mut self, _request: WriteFile<'_>) -> Result<(), RpcError> {
        Err(RpcError::missing_method())
    }

    /// Terminal execution can reach outside the session directory. The adapter
    /// owns command approval, working-directory validation and process containment.
    /// `session_cwd` provides context for those decisions.
    fn terminal(&mut self, _request: &TerminalRequest) -> Option<Result<Value, RpcError>> {
        Some(Err(RpcError::missing_method()))
    }
}

pub struct DenyAll;

impl ClientHandlers for DenyAll {}

pub(super) fn optional_u32(params: &Value, name: &str) -> Result<Option<u32>, RpcError> {
    match &params[name] {
        Value::Null => Ok(None),
        value => value
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .map(Some)
            .ok_or_else(RpcError::invalid_params),
    }
}
