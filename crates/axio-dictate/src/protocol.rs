use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TakeMode {
    Hold,
    HandsFree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ClientMessage {
    // Empty struct variants reject extra fields, even on commands with no payload.
    Status {},
    Begin { mode: TakeMode },
    End {},
    Cancel {},
    Shutdown {},
}

impl ClientMessage {
    /// Encode one socket or pipe frame, including its terminating newline.
    pub fn to_json_line(self) -> String {
        json_line(&self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DictationState {
    Idle,
    Listening,
    Transcribing,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    NotInstalled,
    MicDenied,
    NoModel,
    Failed,
}

/// A single normalized meter reading in the inclusive range 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct Level(f32);

impl TryFrom<f32> for Level {
    type Error = &'static str;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err("meter level must be between 0 and 1")
        }
    }
}

impl From<Level> for f32 {
    fn from(level: Level) -> Self {
        level.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ModuleMessage {
    State { state: DictationState },
    Level { level: Level },
    Partial { text: String },
    Final { text: String },
    Error { code: ErrorCode },
}

impl ModuleMessage {
    /// Encode one socket or pipe frame, including its terminating newline.
    pub fn to_json_line(&self) -> String {
        json_line(self)
    }
}

fn json_line(message: &impl Serialize) -> String {
    let mut line = serde_json::to_string(message).expect("dictation messages serialize to JSON");
    line.push('\n');
    line
}
