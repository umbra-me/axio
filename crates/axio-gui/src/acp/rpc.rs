use serde_json::{Deserializer, Value};

pub(super) fn is_id(id: &Value) -> bool {
    id.is_string() || id.is_number() || id.is_null()
}

/// Recover fields from complete top-level members before the parse error.
/// Only answer recognizable requests. Replies can have malformed JSON too.
pub(super) fn recover_request_id(frame: &[u8]) -> Option<Value> {
    let mut rest = frame.trim_ascii_start().strip_prefix(b"{")?;
    let mut id = None;
    let mut method = false;
    loop {
        let mut keys = Deserializer::from_slice(rest).into_iter::<String>();
        let key = keys.next()?.ok()?;
        rest = rest[keys.byte_offset()..]
            .trim_ascii_start()
            .strip_prefix(b":")?;
        method |= key == "method";
        if key == "result" || key == "error" {
            return None;
        }
        if method && id.is_some() {
            return id;
        }
        let mut values = Deserializer::from_slice(rest).into_iter::<Value>();
        let value = values.next()?.ok()?;
        if key == "id" && is_id(&value) {
            id = Some(value);
            if method {
                return id;
            }
        }
        rest = rest[values.byte_offset()..]
            .trim_ascii_start()
            .strip_prefix(b",")?;
    }
}
