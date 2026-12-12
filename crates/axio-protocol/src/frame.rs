use crate::{Extras, VERSION};
use serde::de::Error as _;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;
use std::io::{self, BufRead, Write};

/// Maximum UTF-8 JSON payload in bytes, excluding the terminating LF.
pub const MAX_FRAME: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Request {
        id: u64,
        method: String,
        params: Value,
        extra: Extras,
    },
    Notification {
        method: String,
        params: Value,
        extra: Extras,
    },
    Response {
        id: u64,
        result: Value,
        extra: Extras,
    },
    Error {
        id: Option<u64>,
        error: RpcError,
        extra: Extras,
    },
}

impl Frame {
    pub fn request(id: u64, method: &str, params: impl Serialize) -> serde_json::Result<Self> {
        Ok(Self::Request {
            id,
            method: method.into(),
            params: serde_json::to_value(params)?,
            extra: Extras::new(),
        })
    }

    pub fn notification(method: &str, params: impl Serialize) -> serde_json::Result<Self> {
        Ok(Self::Notification {
            method: method.into(),
            params: serde_json::to_value(params)?,
            extra: Extras::new(),
        })
    }

    pub fn response(id: u64, result: impl Serialize) -> serde_json::Result<Self> {
        Ok(Self::Response {
            id,
            result: serde_json::to_value(result)?,
            extra: Extras::new(),
        })
    }

    pub fn error(id: Option<u64>, error: RpcError) -> Self {
        Self::Error {
            id,
            error,
            extra: Extras::new(),
        }
    }
}

impl Serialize for Frame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("jsonrpc", "2.0")?;
        map.serialize_entry("protocolVersion", &VERSION)?;
        let extra = match self {
            Self::Request {
                id,
                method,
                params,
                extra,
            } => {
                map.serialize_entry("id", id)?;
                map.serialize_entry("method", method)?;
                map.serialize_entry("params", params)?;
                extra
            }
            Self::Notification {
                method,
                params,
                extra,
            } => {
                map.serialize_entry("method", method)?;
                map.serialize_entry("params", params)?;
                extra
            }
            Self::Response { id, result, extra } => {
                map.serialize_entry("id", id)?;
                map.serialize_entry("result", result)?;
                extra
            }
            Self::Error { id, error, extra } => {
                map.serialize_entry("id", id)?;
                map.serialize_entry("error", error)?;
                extra
            }
        };
        for (key, value) in extra {
            if !matches!(
                key.as_str(),
                "jsonrpc" | "protocolVersion" | "id" | "method" | "params" | "result" | "error"
            ) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

// A JSON null is present, which matters for error ids and exclusivity.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wire {
    jsonrpc: String,
    protocol_version: u32,
    #[serde(default, deserialize_with = "present")]
    id: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    method: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    params: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    error: Option<Value>,
    #[serde(flatten)]
    extra: Extras,
}
impl Wire {
    fn into_frame<E: serde::de::Error>(self) -> Result<Frame, E> {
        let extra = self.extra;
        let id = self.id.as_ref().and_then(Value::as_u64);
        match (self.method, self.params, self.result, self.error) {
            (Some(Value::String(method)), Some(params @ Value::Object(_)), None, None)
                if !method.is_empty() =>
            {
                if let Some(id) = id {
                    Ok(Frame::Request {
                        id,
                        method,
                        params,
                        extra,
                    })
                } else if self.id.is_none() {
                    Ok(Frame::Notification {
                        method,
                        params,
                        extra,
                    })
                } else {
                    Err(E::custom("invalid request id"))
                }
            }
            (None, None, Some(result), None) if id.is_some() => Ok(Frame::Response {
                id: id.unwrap(),
                result,
                extra,
            }),
            (None, None, None, Some(error)) if id.is_some() || self.id == Some(Value::Null) => {
                let error = serde_json::from_value(error).map_err(E::custom)?;
                Ok(Frame::Error { id, error, extra })
            }
            _ => Err(E::custom("invalid JSON-RPC envelope")),
        }
    }
}

impl<'de> Deserialize<'de> for Frame {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        if wire.jsonrpc != "2.0" || wire.protocol_version != VERSION {
            return Err(D::Error::custom("unsupported envelope version"));
        }
        wire.into_frame()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, flatten)]
    pub extra: Extras,
}

impl RpcError {
    pub fn new(reason: ErrorReason, message: impl Into<String>, mut data: Extras) -> Self {
        data.insert("reason".into(), Value::String(reason.as_str().into()));
        Self {
            code: reason.code(),
            message: message.into(),
            data: Some(Value::Object(data.into_iter().collect())),
            extra: Extras::new(),
        }
    }

    pub fn reason(&self) -> Option<&str> {
        self.data.as_ref()?.get("reason")?.as_str()
    }
}

macro_rules! reasons {
    ($($name:ident => ($code:literal, $reason:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum ErrorReason { $($name),+ }

        impl ErrorReason {
            pub fn code(self) -> i64 { match self { $(Self::$name => $code),+ } }
            pub fn as_str(self) -> &'static str { match self { $(Self::$name => $reason),+ } }
        }
    };
}

reasons! {
    Parse => (-32700, "parse"),
    InvalidRequest => (-32600, "invalid_request"),
    NotFoundMethod => (-32601, "not_found_method"),
    InvalidParams => (-32602, "invalid_params"),
    Internal => (-32603, "internal"),
    UnsupportedVersion => (-32001, "unsupported_version"),
    Busy => (-32002, "busy"),
    HostBusy => (-32002, "host_busy"),
    AlreadyAnswered => (-32003, "already_answered"),
    UnknownQuestion => (-32004, "unknown_question"),
    NotFound => (-32005, "not_found"),
    Forbidden => (-32006, "forbidden"),
    RateLimited => (-32007, "rate_limited"),
    TooLarge => (-32008, "too_large"),
    Elsewhere => (-32009, "elsewhere"),
    ProjectNotTrusted => (-32010, "project_not_trusted"),
    PairingFailed => (-32011, "pairing_failed"),
}

#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    Json(serde_json::Error),
    TooLarge,
    Version(u32),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Json(error) => error.fmt(f),
            Self::Version(version) => write!(f, "unsupported protocol version {version}"),
            Self::TooLarge => write!(f, "frame exceeds {MAX_FRAME} bytes"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::TooLarge | Self::Version(_) => None,
        }
    }
}

/// Returns false on clean EOF. After an error, close the connection.
pub fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> Result<bool, FrameError> {
    line.clear();
    loop {
        let available = match reader.fill_buf() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => result.map_err(FrameError::Io)?,
        };
        if available.is_empty() {
            return if line.is_empty() {
                Ok(false)
            } else {
                Err(FrameError::Io(io::Error::from(
                    io::ErrorKind::UnexpectedEof,
                )))
            };
        }
        let remaining = MAX_FRAME - line.len();
        let lf = available
            .iter()
            .take(remaining + 1)
            .position(|&byte| byte == b'\n');
        let count = lf.unwrap_or(available.len());
        if count > remaining {
            return Err(FrameError::TooLarge);
        }
        let len = line.len() + count;
        if len > line.capacity() {
            let capacity = len.max(line.capacity().saturating_mul(2)).min(MAX_FRAME);
            line.reserve_exact(capacity - line.len());
        }
        line.extend_from_slice(&available[..count]);
        reader.consume(count + usize::from(lf.is_some()));
        if lf.is_some() {
            return Ok(true);
        }
    }
}

pub fn decode(line: &[u8]) -> Result<Frame, FrameError> {
    if line.len() > MAX_FRAME {
        return Err(FrameError::TooLarge);
    }
    let wire: Wire = serde_json::from_slice(line).map_err(FrameError::Json)?;
    if wire.jsonrpc != "2.0" {
        return Err(FrameError::Json(serde_json::Error::custom(
            "expected JSON-RPC 2.0",
        )));
    }
    if wire.protocol_version != VERSION {
        return Err(FrameError::Version(wire.protocol_version));
    }
    wire.into_frame().map_err(FrameError::Json)
}

pub fn encode(writer: &mut impl Write, frame: &Frame) -> Result<(), FrameError> {
    let line = serde_json::to_vec(frame).map_err(FrameError::Json)?;
    if line.len() > MAX_FRAME {
        return Err(FrameError::TooLarge);
    }
    writer
        .write_all(&line)
        .and_then(|()| writer.write_all(b"\n"))
        .map_err(FrameError::Io)
}
