//! OpenCode Go, opencode.ai's subscription for open coding models. Console
//! takes OpenAI Chat Completions for every text model and translates them
//! to the model's own API, so one endpoint serves them all. Its decision and
//! embedding models cannot chat, so the model list leaves them out. The
//! service asks a client to name itself and to send one session id for a
//! conversation: https://opencode.ai/docs/console/go#where-can-i-use-it

use super::{
    Connection, Delta, ErrorDetails, Info, LIST_WAIT, Reply, Request, get_json_within, post_stream,
};
use serde_json::Value;
use std::sync::OnceLock;

pub const PROVIDER: &str = "opencode-go";

/// The conversation id Go routes by and caches prompts under. It has to stay
/// the same for a conversation; an axio process runs one, so an id made once
/// per process serves.
fn conversation() -> String {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| match crate::crypto::random(12) {
        Ok(bytes) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        Err(_) => format!("axio-{}", std::process::id()),
    })
    .clone()
}

/// The Go API's root, `OPENCODE_GO_BASE_URL` or its documented address, and
/// the headers every request to it carries.
fn connection() -> Result<Connection, String> {
    let mut headers = Vec::new();
    if let Some(key) = crate::auth::api_key(PROVIDER)? {
        headers.push(("authorization", format!("Bearer {key}")));
    }
    headers.push((
        "user-agent",
        concat!("axio/", env!("CARGO_PKG_VERSION")).to_string(),
    ));
    headers.push(("x-opencode-session", conversation()));
    Ok((super::openai::base(PROVIDER)?, headers))
}

/// Chat Completions, whichever API the model speaks natively.
pub fn complete(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
    let (root, headers) = connection()?;
    let url = format!("{root}/openai/v1/chat/completions");
    let reader = post_stream(
        &url,
        &headers,
        &super::openai::wire_body(req),
        ErrorDetails::Provider,
    )?;
    super::openai::parse_stream(reader, req, on)
}

/// The text models the key's plan covers, with what the list says each takes.
/// The list is public: with no key it names every Go model.
pub fn models() -> Result<Vec<String>, String> {
    let (root, headers) = connection()?;
    let url = format!("{root}/v1/models");
    let list = get_json_within(&url, &headers, ErrorDetails::Provider, LIST_WAIT)?;
    let data = list["data"]
        .as_array()
        .ok_or("the model list had no data")?;
    let mut ids = Vec::new();
    for m in data {
        let Some(id) = m["id"].as_str() else {
            continue;
        };
        // A decision or an embedding model cannot chat. Until the service's
        // model details load, a model's type is missing: it stays listed.
        if m["type"].as_str().is_some_and(|t| t != "chat") {
            continue;
        }
        let reasoning = &m["capabilities"]["reasoning"];
        let default = &reasoning["default"];
        let name = m["name"].as_str().filter(|name| *name != id);
        super::learn(
            &format!("{PROVIDER}/{id}"),
            Info {
                window: m["limit"]["context"].as_u64(),
                efforts: levels(&reasoning["effort"]),
                default_effort: default["value"]
                    .as_str()
                    .filter(|_| default["type"] == "effort")
                    .map(String::from),
                about: name.map(String::from),
                ..Info::default()
            },
        );
        ids.push(id.to_string());
    }
    ids.sort();
    Ok(ids)
}

fn levels(list: &Value) -> Vec<String> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(String::from))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_process_one_conversation_id() {
        assert_eq!(conversation(), conversation());
        assert!(conversation().len() >= 12);
    }

    #[test]
    fn a_level_without_a_name_is_no_level() {
        assert_eq!(
            levels(&serde_json::json!(["low", "high", "max"])),
            ["low", "high", "max"]
        );
        assert!(levels(&serde_json::json!(null)).is_empty());
        assert!(levels(&serde_json::json!({"toggle": true})).is_empty());
    }
}
