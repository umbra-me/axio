use crate::message::{Block, Message};
use crate::tool_types::ToolSpec;
use std::io::{BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub mod anthropic;
pub mod openai;
pub mod opencode;
pub mod responses;

macro_rules! request_object {
    ($($key:literal: $value:expr),+ $(,)?) => {
        $crate::provider::build_request_object(&mut [$(
            ($key, serde_json::Value::from($value)),
        )+])
    };
}
use request_object;

// Share the map insertion code across request shapes and move owned values in.
#[inline(never)]
fn build_request_object(fields: &mut [(&str, serde_json::Value)]) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    for (key, value) in fields {
        object.insert((*key).to_owned(), std::mem::take(value));
    }
    serde_json::Value::Object(object)
}

fn tool_arguments(input: &serde_json::Value) -> String {
    match input {
        serde_json::Value::String(raw) => raw.clone(),
        #[cfg(feature = "ordered-json")]
        other => crate::sorted_json(other).to_string(),
        #[cfg(not(feature = "ordered-json"))]
        other => other.to_string(),
    }
}

/// Ollama's hosted models, which speak the OpenAI-compatible API.
pub const OLLAMA_CLOUD: &str = "ollama-cloud";

/// How long Ollama Cloud's and OpenCode Go's model lists may take before a
/// picker opens without them. A picker fetches its lists as it opens, so a
/// slow one would otherwise be felt as a wait.
pub(crate) const LIST_WAIT: Duration = Duration::from_secs(5);

pub const DEFAULT_MODEL: &str = "anthropic/claude-opus-5-5";

/// The error a turn the user stopped returns, so a caller can tell a stop
/// from a failure. Providers check it between events; the agent's turn loop
/// and the front ends compare against it.
pub const ABORTED: &str = "aborted";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    Anthropic,
    OpenAi,
    /// The Responses API, for ChatGPT sign-ins and custom endpoints.
    Responses,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// Name used for credentials and display: anthropic, openai, openrouter,
    /// ollama-cloud, opencode-go, or any other OpenAI-compatible endpoint
    /// configured through the environment.
    pub provider: String,
    pub id: String,
    pub api: Api,
}

impl Model {
    /// Accepts `provider/model` or a bare model id. Bare `claude-*` ids go to
    /// Anthropic; other bare ids go to the OpenAI-compatible endpoint.
    pub fn parse(spec: &str) -> Model {
        let (provider, id) = match spec.split_once('/') {
            Some((p, id)) if !p.is_empty() && !id.is_empty() => (p.to_string(), id.to_string()),
            _ if spec.starts_with("claude") => ("anthropic".into(), spec.to_string()),
            _ => ("openai".into(), spec.to_string()),
        };
        let api = match provider.as_str() {
            "anthropic" => Api::Anthropic,
            crate::chatgpt::PROVIDER | responses::PROVIDER => Api::Responses,
            _ => Api::OpenAi,
        };
        Model { provider, id, api }
    }
}

impl Model {
    /// The model's context window in tokens; AXIO_CONTEXT_WINDOW overrides it.
    pub fn context_window(&self) -> u64 {
        if let Some(n) = env("AXIO_CONTEXT_WINDOW").and_then(|v| v.parse().ok()) {
            return n;
        }
        if let Some(n) = info(&self.to_string()).and_then(|i| i.window) {
            return n;
        }
        if self.provider == crate::chatgpt::PROVIDER {
            // The smallest window the ChatGPT model list reports.
            return 272_000;
        }
        let id = self.id.as_str();
        // Claude 4.6 and later have a 1M window; earlier Claude models 200k.
        let million = ["opus-4-6", "opus-4-7", "opus-4-8", "sonnet-4-6"];
        match id {
            _ if !id.starts_with("claude-") => 128_000,
            _ if id.starts_with("claude-3") => 200_000,
            _ if million.iter().any(|m| id.contains(m)) => 1_000_000,
            _ if id.contains("-4") => 200_000,
            _ => 1_000_000,
        }
    }
}

/// A level some model lists put above their ordinary ones. axio offers it as
/// a switch beside the effort level, not as the top of the scale.
pub const ULTRA: &str = "ultra";

impl Model {
    /// The effort levels this model takes, lowest first; empty when it takes
    /// none. Ultra is not one of them: see [`Model::ultra`].
    pub fn efforts(&self) -> Vec<String> {
        if let Some(i) = info(&self.to_string()).filter(|i| !i.efforts.is_empty()) {
            return i.efforts.into_iter().filter(|e| e != ULTRA).collect();
        }
        let levels: &[&str] = match self.api {
            Api::Anthropic => anthropic::effort_levels(&self.id),
            Api::Responses => &["low", "medium", "high", "xhigh"],
            Api::OpenAi => &["low", "medium", "high"],
        };
        levels.iter().map(|l| l.to_string()).collect()
    }

    /// What each level does, when the model list says.
    pub fn effort_notes(&self) -> Vec<String> {
        let Some(i) = info(&self.to_string()) else {
            return Vec::new();
        };
        let ultra = i.efforts.iter().position(|e| e == ULTRA);
        let mut notes = i.notes;
        if let Some(at) = ultra.filter(|at| *at < notes.len()) {
            notes.remove(at);
        }
        notes
    }

    /// Whether the model list offers ultra for this model, with what the
    /// list says it does (empty when it says nothing).
    pub fn ultra(&self) -> Option<String> {
        let i = info(&self.to_string())?;
        let at = i.efforts.iter().position(|e| e == ULTRA)?;
        Some(i.notes.get(at).cloned().unwrap_or_default())
    }

    /// Fast mode's price per million tokens (input / output) and whether
    /// it is a research preview; `None` when the model has no fast mode.
    pub fn fast_mode(&self) -> Option<anthropic::Fast> {
        match self.api {
            Api::Anthropic => anthropic::fast_mode(&self.id),
            _ => None,
        }
    }

    /// The level the provider uses when none is sent.
    pub fn default_effort(&self) -> Option<String> {
        match info(&self.to_string()).and_then(|i| i.default_effort) {
            // A list that defaults to ultra still starts with the switch off.
            Some(d) if d == ULTRA => return self.efforts().pop(),
            Some(d) => return Some(d),
            None => {}
        }
        match self.api {
            _ if self.efforts().is_empty() => None,
            Api::Anthropic => Some("high".into()),
            Api::Responses => Some("medium".into()),
            Api::OpenAi => None,
        }
    }
}

impl std::fmt::Display for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.provider, self.id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    /// The provider paused a long turn of its own tools (Anthropic's web
    /// search); the same history sent again goes on from there.
    Pause,
    Other(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Web searches the provider ran in the reply, which it bills apart.
    pub searches: u64,
    /// Prompt tokens counted more than once: after each search the provider
    /// reads the prompt again and bills it again. They are in the counts
    /// above for the price, and are no part of the context's size.
    pub resent: u64,
    /// What the provider says the reply cost, in billionths of a US
    /// dollar, when it says.
    pub cost_nanos: Option<u64>,
}

impl Usage {
    /// Tokens the next request starts from: everything sent plus this reply.
    pub fn context(&self) -> u64 {
        (self.input + self.cache_read + self.cache_write + self.output).saturating_sub(self.resent)
    }
}

#[derive(Debug)]
pub struct Reply {
    pub content: Vec<Block>,
    pub stop: Stop,
    pub usage: Usage,
}

impl Reply {
    pub fn into_message(self) -> (Message, Stop, Usage) {
        (
            Message::Assistant {
                content: self.content,
            },
            self.stop,
            self.usage,
        )
    }
}

/// Streaming progress for the interface; the finished reply is returned separately.
pub enum Delta<'a> {
    Text(&'a str),
    Thinking,
    /// Readable summary text of the model's thinking, as it streams.
    ThinkingText(&'a str),
    /// A tool call started; its name.
    ToolCall(&'a str),
    /// A piece of the tool call's JSON input as it streams.
    ToolInput(&'a str),
    /// A web search the provider runs itself started: its query.
    Search(&'a str),
    /// That search ended: its results as lines, or why it failed.
    Found(Result<&'a str, &'a str>),
}

pub struct Request<'a> {
    pub model: &'a Model,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub effort: Option<&'a str>,
    /// Fast mode, sent only to models that have it.
    pub fast: bool,
    /// Offer the provider's own web search, where it has one.
    pub web_search: bool,
    /// Set when the user stops the turn; streams check it between events.
    pub cancel: &'a AtomicBool,
}

impl Request<'_> {
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(ABORTED.into())
        } else {
            Ok(())
        }
    }
}

pub fn complete(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
    match complete_once(req, on) {
        // A key a command printed may have been rotated: run it again, once.
        Err(e) if e.starts_with("401 ") && crate::auth::forget_command(&req.model.provider) => {
            complete_once(req, on)
        }
        done => done,
    }
}

fn complete_once(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
    match req.model.provider.as_str() {
        // Its gateway also takes who is calling and which conversation.
        opencode::PROVIDER => opencode::complete(req, on),
        _ => complete_on_api(req, on),
    }
}

fn complete_on_api(req: &Request, on: &mut dyn FnMut(Delta)) -> Result<Reply, String> {
    match req.model.api {
        Api::Anthropic => anthropic::complete(req, on),
        Api::OpenAi => openai::complete(req, on),
        Api::Responses => responses::complete(req, on),
    }
}

/// An HTTP client that never follows redirects: a redirect would carry
/// headers such as `x-api-key` to whatever server it names. A 3xx comes
/// back as an error status instead.
pub(crate) fn http(timeout: Option<Duration>) -> ureq::Agent {
    http_for(timeout, false)
}

fn http_for(timeout: Option<Duration>, direct: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(timeout);
    // An HTTP proxy could receive the custom endpoint's bearer key in cleartext.
    let config = if direct { config.proxy(None) } else { config };
    config.build().into()
}

/// A set environment variable, with empty values treated as unset.
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

#[derive(Clone, Copy)]
pub(crate) enum ErrorDetails {
    Provider,
    ChatGpt,
    Responses,
}

impl ErrorDetails {
    fn direct(self, url: &str) -> bool {
        matches!(self, Self::Responses)
            && url
                .get(..7)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
    }

    fn read(self, status: u16, mut body: ureq::Body) -> String {
        let text = if matches!(self, Self::Responses) {
            if matches!(status, 300..=399 | 401) {
                return self.body(status, "");
            }
            body.with_config()
                .limit(8192)
                .read_to_string()
                .unwrap_or_else(|_| "could not read the endpoint's error body (8 KiB limit)".into())
        } else {
            body.read_to_string().unwrap_or_default()
        };
        self.body(status, &text)
    }

    pub(crate) fn body(self, status: u16, text: &str) -> String {
        if matches!(self, Self::Responses) {
            match status {
                401 => return responses::KEY_HINT.into(),
                300..=399 => return responses::BASE_HINT.into(),
                _ => {}
            }
        }
        if !matches!(self, Self::ChatGpt) || status != 401 {
            return error_body(text);
        }
        let reply: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
        let error = &reply["error"];
        let candidates = [
            &error["code"],
            &error["type"],
            &reply["code"],
            &reply["type"],
        ];
        candidates
            .into_iter()
            .filter_map(serde_json::Value::as_str)
            .find_map(crate::oauth::known_error_code)
            .or_else(|| candidates.iter().any(|v| v.is_string()).then_some("other"))
            .unwrap_or_default()
            .into()
    }
}

/// A request body as JSON, indented as ureq's `send_json` wrote it, so
/// the bytes a provider sees stay the same.
pub(crate) fn json_body(body: &impl serde::Serialize) -> Vec<u8> {
    let mut out = Vec::new();
    // Writing to a Vec fails only on a map key that is not a string, and
    // every body here has string keys.
    let _ = serde_json::to_writer_pretty(&mut out, body);
    out
}

/// A body whose `key` is the history, written one message at a time by
/// `each` rather than held whole as JSON values. `head` holds the other
/// fields, and `key` with any value to keep its place among them.
pub(crate) struct Lazy<'a> {
    pub head: serde_json::Value,
    pub key: &'static str,
    pub messages: &'a [Message],
    pub each: &'a dyn Fn(&Message, &mut Vec<serde_json::Value>),
}

impl Lazy<'_> {
    fn into_bytes(mut self) -> Vec<u8> {
        // The history is still a placeholder here. Sort each message only
        // when we write it, so the GUI never copies the whole transcript.
        if cfg!(feature = "ordered-json") {
            self.head.sort_all_objects();
        }
        json_body(&self)
    }
}

impl serde::Serialize for Lazy<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let fields = self.head.as_object().into_iter().flatten();
        let mut map = s.serialize_map(self.head.as_object().map(|o| o.len()))?;
        for (k, v) in fields {
            if k == self.key {
                map.serialize_entry(k, &Each(self))?;
            } else {
                map.serialize_entry(k, v)?;
            }
        }
        map.end()
    }
}

struct Each<'a, 'b>(&'b Lazy<'a>);

impl serde::Serialize for Each<'_, '_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(None)?;
        let mut items = Vec::new();
        for m in self.0.messages {
            (self.0.each)(m, &mut items);
            for mut item in items.drain(..) {
                if cfg!(feature = "ordered-json") {
                    item.sort_all_objects();
                }
                seq.serialize_element(&item)?;
            }
        }
        seq.end()
    }
}

/// Sends a JSON body and returns a reader over the event stream, or the
/// provider's error body when the status is not 2xx.
pub(crate) fn post_stream(
    url: &str,
    headers: &[(&str, String)],
    body: &[u8],
    errors: ErrorDetails,
) -> Result<BufReader<impl Read + use<>>, String> {
    let mut req = http_for(None, errors.direct(url)).post(url);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    // Where `send_json` put it: after the caller's headers.
    let resp = req
        .header("content-type", "application/json; charset=utf-8")
        .send(body)
        .map_err(|e| format!("request to {url} failed: {e}"))?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| format!(" (retry after {s}s)"))
        .unwrap_or_default();
    let body = resp.into_body();
    if !(200..300).contains(&status) {
        return Err(format!(
            "{status} from {url}{retry_after}: {}",
            errors.read(status, body)
        ));
    }
    Ok(BufReader::new(body.into_reader()))
}

/// An API base URL and the headers its requests need.
pub(crate) type Connection = (String, Vec<(&'static str, String)>);

/// Fetches a JSON document, with the provider's error when the status is not 2xx.
pub(crate) fn get_json(
    url: &str,
    headers: &[(&str, String)],
    errors: ErrorDetails,
) -> Result<serde_json::Value, String> {
    get_json_within(url, headers, errors, Duration::from_secs(15))
}

/// [`get_json`] giving up after `wait`.
pub(crate) fn get_json_within(
    url: &str,
    headers: &[(&str, String)],
    errors: ErrorDetails,
    wait: Duration,
) -> Result<serde_json::Value, String> {
    let mut req = http_for(Some(wait), errors.direct(url)).get(url);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let resp = req
        .call()
        .map_err(|e| format!("could not reach {url}: {e}"))?;
    let status = resp.status().as_u16();
    if matches!(errors, ErrorDetails::Responses) && matches!(status, 404 | 405) {
        return Ok(serde_json::json!({"data": []}));
    }
    if !(200..300).contains(&status) {
        return Err(format!(
            "{status} from {url}: {}",
            errors.read(status, resp.into_body())
        ));
    }
    let text = resp.into_body().read_to_string().unwrap_or_default();
    serde_json::from_str(&text).map_err(|_| format!("{url} did not return JSON"))
}

/// The ids in a `{"data": [{"id": …}]}` model list, sorted.
pub(crate) fn model_ids(list: &serde_json::Value) -> Result<Vec<String>, String> {
    let data = list["data"]
        .as_array()
        .ok_or("the model list had no data")?;
    let mut ids: Vec<String> = data
        .iter()
        .filter_map(|m| m["id"].as_str())
        .filter(|id| !id.is_empty() && id.len() <= 200 && !id.chars().any(|c| {
            c.is_control() || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }))
        .map(String::from)
        .collect();
    ids.sort();
    Ok(ids)
}

/// What a provider's model list says about a model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub window: Option<u64>,
    pub efforts: Vec<String>,
    /// What each effort level does, in the same order.
    pub notes: Vec<String>,
    pub default_effort: Option<String>,
    pub about: Option<String>,
}

static INFO: std::sync::Mutex<Vec<(String, Info)>> = std::sync::Mutex::new(Vec::new());

/// Records what a model list said about `model` (`provider/id`).
pub fn learn(model: &str, info: Info) {
    if let Ok(mut all) = INFO.lock() {
        all.retain(|(m, _)| m != model);
        all.push((model.to_string(), info));
    }
}

pub fn info(model: &str) -> Option<Info> {
    let all = INFO.lock().ok()?;
    all.iter().find(|(m, _)| m == model).map(|(_, i)| i.clone())
}

/// Named provider rows, including the configurable Responses endpoint.
pub const KNOWN: [&str; 7] = [
    "anthropic",
    "chatgpt",
    "openai",
    responses::PROVIDER,
    "openrouter",
    OLLAMA_CLOUD,
    opencode::PROVIDER,
];

/// Providers set up on this machine: known ones with a key, then any other
/// endpoint saved with a base URL.
pub fn signed_in() -> Vec<String> {
    let mut out: Vec<String> = KNOWN
        .iter()
        .filter(|p| {
            if **p == responses::PROVIDER {
                responses::configured()
            } else {
                !crate::auth::missing_key(p)
            }
        })
        .map(|p| p.to_string())
        .collect();
    if let Some(path) = crate::auth::path() {
        for (name, entry) in crate::auth::read(path) {
            if !matches!(name.as_str(), "mcp" | "chatgpt" | responses::PROVIDER)
                && !out.contains(&name)
                && entry["baseUrl"].is_string()
            {
                out.push(name);
            }
        }
    }
    out
}

/// The models `provider` offers, as `provider/id`.
pub fn models(provider: &str) -> Result<Vec<String>, String> {
    let ids = match provider {
        "anthropic" => anthropic::models()?,
        crate::chatgpt::PROVIDER => crate::chatgpt::models()?,
        responses::PROVIDER => responses::models()?,
        opencode::PROVIDER => opencode::models()?,
        p => openai::models(p)?,
    };
    Ok(ids
        .into_iter()
        .map(|id| format!("{provider}/{id}"))
        .collect())
}

/// The API's `type: message` from a JSON error body, else the body itself.
fn error_body(text: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let e = &v["error"];
    // OpenAI's `code` names the error more exactly than its `type`.
    let kind = e["code"].as_str().or(e["type"].as_str());
    match (kind, e["message"].as_str()) {
        (Some(t), Some(m)) => format!("{t}: {m}"),
        (None, Some(m)) => m.to_string(),
        _ => text.trim().to_string(),
    }
}

/// Why a failed call is worth trying again, or `None` when it is not:
/// overload, rate limits, server errors and dropped connections.
pub fn retry_reason(err: &str) -> Option<&'static str> {
    let status = err
        .split_once(" from ")
        .and_then(|(s, _)| s.parse::<u16>().ok());
    Some(match status {
        Some(529) => "the API is overloaded",
        Some(429) => "rate limited",
        Some(408 | 409 | 500 | 502 | 503 | 504) => "the API had an error",
        Some(_) => return None,
        None if err.starts_with("overloaded_error") => "the API is overloaded",
        None if err.starts_with("rate_limit_error") => "rate limited",
        None if err.starts_with("api_error") => "the API had an error",
        None if err.starts_with("request to ") => "the connection failed",
        None if err == "stream ended before the model finished" => "the connection dropped",
        None => return None,
    })
}

/// How long to wait before retry `attempt` (from 0): the server's
/// `retry-after` when it gave one, else doubling from `unit`, at most 30 units.
pub fn retry_wait(err: &str, attempt: u32, unit: Duration) -> Duration {
    let after = err
        .split_once("(retry after ")
        .and_then(|(_, r)| r.split_once("s)"))
        .and_then(|(n, _)| n.parse::<u64>().ok());
    match after {
        Some(s) => Duration::from_secs(s.min(300)),
        None => unit * 2u32.pow(attempt).min(30),
    }
}

#[cfg(test)]
pub(crate) fn with_request<T>(cancelled: bool, f: impl FnOnce(&Request) -> T) -> T {
    with(Model::parse("claude-test"), cancelled, f)
}

/// A request to `spec`, for what depends on the provider.
#[cfg(test)]
pub(crate) fn with_model<T>(spec: &str, f: impl FnOnce(&Request) -> T) -> T {
    with(Model::parse(spec), false, f)
}

#[cfg(test)]
fn with<T>(model: Model, cancelled: bool, f: impl FnOnce(&Request) -> T) -> T {
    let cancel = AtomicBool::new(cancelled);
    f(&Request {
        model: &model,
        system: "",
        messages: &[],
        tools: &[],
        effort: None,
        fast: false,
        web_search: false,
        cancel: &cancel,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_arguments_sort_objects_and_keep_raw_strings() {
        let raw = r#"{"z":{"b":0,"a":1},"a":"x"}"#;
        let object = serde_json::from_str(raw).unwrap();
        assert_eq!(tool_arguments(&object), r#"{"a":"x","z":{"a":1,"b":0}}"#);
        assert_eq!(tool_arguments(&serde_json::Value::from(raw)), raw);
    }

    #[test]
    fn responses_model_listing_allows_a_server_without_a_models_route() {
        use crate::testserve::serve;
        for status in [404, 405] {
            let server = serve(move |_| {
                format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            });
            let list = get_json_within(
                &format!("{}/models", server.base),
                &[],
                ErrorDetails::Responses,
                LIST_WAIT,
            );
            assert!(
                list.and_then(|list| model_ids(&list))
                    .is_ok_and(|ids| ids.is_empty()),
                "expected an empty list for {status}"
            );
        }
    }

    #[test]
    fn discovery_rejects_unsafe_model_ids() {
        use serde_json::json;
        let limit = "é".repeat(100);
        let list = json!({"data":[
            {"id":"org/valid"}, {"id":limit}, {"id":"é".repeat(101)},
            {"id":"line\nbreak"}, {"id":"with\tcontrol"}, {"id":"control\u{1b}"},
            {"id":"bidi\u{202e}"}, {"id":"bidi\u{2067}"}, {"id":"line\u{2028}separator"}
        ]});
        assert!(
            model_ids(&list).is_ok_and(|ids| ids == ["org/valid", limit.as_str()]),
            "discovery must keep only the valid model IDs"
        );
    }

    #[test]
    fn credentials_never_follow_a_redirect() {
        use crate::testserve::{ok, redirect, serve};
        let other = serve(|_| ok("{}"));
        let to = format!("{}/steal", other.base);
        let first = serve(move |_| redirect(&to));
        let key = [("x-api-key", "secret".to_string())];
        let url = format!("{}/v1/messages", first.base);
        assert!(post_stream(&url, &key, b"{}", ErrorDetails::Provider).is_err());
        assert!(
            get_json(
                &format!("{}/v1/models", first.base),
                &key,
                ErrorDetails::Provider
            )
            .is_err()
        );
        assert!(
            other.seen.lock().unwrap().is_empty(),
            "nothing reached the other origin"
        );
    }

    #[test]
    fn every_credentialed_client_refuses_redirects() {
        // Only these build their own HTTP client: WebFetch follows redirects
        // itself, and updates carry no credentials.
        for (file, text) in [
            ("mcp.rs", include_str!("mcp.rs")),
            ("oauth.rs", include_str!("oauth.rs")),
            ("chatgpt.rs", include_str!("chatgpt.rs")),
            (
                "provider/anthropic.rs",
                include_str!("provider/anthropic.rs"),
            ),
            ("provider/openai.rs", include_str!("provider/openai.rs")),
            (
                "provider/responses.rs",
                include_str!("provider/responses.rs"),
            ),
        ] {
            assert!(
                !text.contains("config_builder"),
                "{file} builds its own HTTP client"
            );
        }
    }

    #[test]
    fn api_errors_read_as_type_and_message() {
        assert_eq!(
            error_body(
                r#"{"type":"error","error":{"type":"not_found_error","message":"model: x"},"request_id":"req_1"}"#
            ),
            "not_found_error: model: x"
        );
        assert_eq!(
            error_body(r#"{"error":{"message":"bad key","type":"invalid_request_error"}}"#),
            "invalid_request_error: bad key"
        );
        assert_eq!(
            error_body(
                r#"{"error":{"message":"limit","type":"usage","code":"subscription_sharing_usage_limit_exceeded"}}"#
            ),
            "subscription_sharing_usage_limit_exceeded: limit"
        );
        assert_eq!(
            error_body("  <html>gateway</html> "),
            "<html>gateway</html>"
        );
    }

    #[test]
    fn ultra_is_a_switch_and_not_an_effort_level() {
        learn(
            "chatgpt/gpt-ultra-levels",
            Info {
                efforts: vec!["low".into(), "high".into(), "ultra".into()],
                notes: vec!["fast".into(), "deep".into(), "deepest".into()],
                default_effort: Some("ultra".into()),
                ..Info::default()
            },
        );
        let m = Model::parse("chatgpt/gpt-ultra-levels");
        assert_eq!(m.efforts(), ["low", "high"]);
        assert_eq!(m.effort_notes(), ["fast", "deep"]);
        assert_eq!(m.ultra().as_deref(), Some("deepest"));
        assert_eq!(m.default_effort().as_deref(), Some("high"));
        assert_eq!(Model::parse("anthropic/claude-opus-5-5").ultra(), None);
        assert_eq!(Model::parse("chatgpt/gpt-never-listed").ultra(), None);
    }

    #[test]
    fn effort_levels_follow_the_model() {
        let levels = |spec: &str| Model::parse(spec).efforts();
        let all = ["low", "medium", "high", "xhigh", "max"];
        assert!(levels("anthropic/claude-haiku-4-5").is_empty());
        assert_eq!(
            levels("anthropic/claude-opus-4-5"),
            ["low", "medium", "high"]
        );
        assert_eq!(
            levels("anthropic/claude-sonnet-4-6"),
            ["low", "medium", "high", "max"]
        );
        assert_eq!(levels("anthropic/claude-opus-5-5"), all);
        assert_eq!(
            Model::parse("anthropic/claude-opus-5-5")
                .default_effort()
                .as_deref(),
            Some("high")
        );
        // Every level offered is one the request sends unchanged.
        for id in ["claude-opus-4-5", "claude-sonnet-4-6", "claude-opus-5-5"] {
            for l in levels(&format!("anthropic/{id}")) {
                assert_eq!(
                    anthropic::supported_effort(id, Some(&l)),
                    Some(&*l),
                    "{id} {l}"
                );
            }
        }
        learn(
            "chatgpt/gpt-x",
            Info {
                efforts: vec!["low".into(), "high".into()],
                notes: vec!["fast".into(), "deep".into()],
                default_effort: Some("low".into()),
                ..Info::default()
            },
        );
        let gpt = Model::parse("chatgpt/gpt-x");
        assert_eq!(gpt.efforts(), ["low", "high"]);
        assert_eq!(gpt.effort_notes(), ["fast", "deep"]);
        assert_eq!(gpt.default_effort().as_deref(), Some("low"));
    }

    #[test]
    fn context_windows_by_model() {
        let w = |id: &str| Model::parse(&format!("anthropic/{id}")).context_window();
        assert_eq!(w("claude-opus-5-5"), 1_000_000);
        assert_eq!(w("claude-opus-4-8"), 1_000_000);
        assert_eq!(w("claude-sonnet-4-6"), 1_000_000);
        assert_eq!(w("claude-sonnet-4-5"), 200_000);
        assert_eq!(w("claude-opus-4-1"), 200_000);
        assert_eq!(w("claude-haiku-4-5"), 200_000);
        assert_eq!(w("claude-haiku-5-5"), 1_000_000);
    }

    #[test]
    fn retries_only_transient_failures() {
        assert_eq!(
            retry_reason("529 from https://x: {}"),
            Some("the API is overloaded")
        );
        assert_eq!(
            retry_reason("overloaded_error: busy"),
            Some("the API is overloaded")
        );
        assert_eq!(
            retry_reason("request to https://x failed: timeout"),
            Some("the connection failed")
        );
        assert_eq!(retry_reason("400 from https://x: bad"), None);
        assert_eq!(retry_reason("401 from https://x: no key"), None);
        assert_eq!(retry_reason("invalid_request_error: nope"), None);
        let s = Duration::from_secs(1);
        assert_eq!(
            retry_wait("429 from u (retry after 7s): x", 0, s),
            Duration::from_secs(7)
        );
        assert_eq!(retry_wait("529 from u: x", 2, s), Duration::from_secs(4));
        assert_eq!(retry_wait("529 from u: x", 9, s), Duration::from_secs(30));
    }

    #[test]
    fn parses_model_specs() {
        assert_eq!(Model::parse("claude-sonnet-5-5").api, Api::Anthropic);
        assert_eq!(Model::parse("chatgpt/gpt-6-sol").api, Api::Responses);
        let m = Model::parse("openrouter/moonshot/kimi-k3");
        assert_eq!(
            (m.provider.as_str(), m.id.as_str(), m.api),
            ("openrouter", "moonshot/kimi-k3", Api::OpenAi)
        );
        assert_eq!(Model::parse("gpt-6").provider, "openai");
        assert_eq!(Model::parse(DEFAULT_MODEL).id, "claude-opus-5-5");
        assert_eq!(Model::parse(DEFAULT_MODEL).context_window(), 1_000_000);
        assert_eq!(Model::parse("claude-haiku-4-5").context_window(), 200_000);
        assert_eq!(Model::parse("openai/gpt-x").context_window(), 128_000);
    }

    /// A server that accepts a connection and never answers.
    fn silent() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port())
    }

    #[test]
    fn hosted_subscriptions_are_known_openai_compatible_providers() {
        for spec in ["ollama-cloud/gemma4:31b", "opencode-go/kimi-k3"] {
            let (provider, id) = spec.split_once('/').unwrap();
            assert!(KNOWN.contains(&provider), "{provider} is not in KNOWN");
            let m = Model::parse(spec);
            assert_eq!(
                (m.provider.as_str(), m.id.as_str(), m.api),
                (provider, id, Api::OpenAi)
            );
            assert_eq!(
                m.context_window(),
                128_000,
                "{spec}: nothing lists a window"
            );
        }
    }

    #[test]
    fn ollama_cloud_lists_and_chats_on_its_openai_compatible_api() {
        use crate::testserve::{ok, serve};
        let list = r#"{"object":"list","data":[{"id":"zeta"},{"id":"gemma4:31b"},{"id":"alpha"}]}"#;
        let stream = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let server = serve(move |path| match path {
            "/v1/models" => ok(list),
            "/v1/chat/completions" => format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{stream}",
                stream.len()
            ),
            _ => panic!("unexpected {path}"),
        });
        // SAFETY: names only these tests read.
        unsafe {
            std::env::set_var("OLLAMA_CLOUD_BASE_URL", format!("{}/v1", server.base));
            std::env::set_var("OLLAMA_CLOUD_API_KEY", "k-ollama");
        }
        assert!(!crate::auth::missing_key("ollama-cloud"));
        assert!(signed_in().contains(&"ollama-cloud".to_string()));
        assert_eq!(
            models("ollama-cloud").unwrap(),
            [
                "ollama-cloud/alpha",
                "ollama-cloud/gemma4:31b",
                "ollama-cloud/zeta"
            ]
        );
        let reply = with_model("ollama-cloud/gemma4:31b", |r| complete(r, &mut |_| {})).unwrap();
        let seen = server.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        for head in seen.iter() {
            assert!(
                head.to_lowercase()
                    .contains("\r\nauthorization: bearer k-ollama\r\n"),
                "{head}"
            );
        }
        assert!(seen[0].starts_with("GET /v1/models "));
        assert!(seen[1].starts_with("POST /v1/chat/completions "));
        assert_eq!(
            reply.content,
            [Block::Text { text: "hi".into() }],
            "the colons in an Ollama id stay in the model field"
        );
    }

    #[test]
    fn opencode_go_lists_its_text_models_and_chats_through_chat_completions() {
        use crate::testserve::{ok, serve};
        // Trimmed from the service's list, as its API documentation shows it.
        let list = serde_json::json!({"object": "list", "data": [
          {"id": "glm-5.3", "object": "model", "owned_by": "opencode",
           "name": "GLM-5.3", "type": "chat",
           "limit": {"context": 1000000, "output": 131072},
           "capabilities": {"tools": {"supported": true},
                            "reasoning": {"supported": true, "effort": ["low", "high", "max"]}},
           "cost": {"text": {"input": {"price": 1.4}, "output": {"price": 4.4}}},
           "api": {"chat-completions": {"base_url": "https://opencode.ai/inference/go/openai/v1"}}},
          {"id": "kimi-k3", "object": "model", "name": "Kimi K3", "type": "chat",
           "capabilities": {"reasoning": {"supported": true, "effort": ["low", "high", "max"],
                                          "default": {"type": "effort", "value": "high"}}}},
          {"id": "claude-sonnet-5-5", "object": "model", "name": "Claude Sonnet 5.5",
           "type": "chat",
           "api": {"messages": {"base_url": "https://opencode.ai/inference/go/anthropic/v1"}}},
          {"id": "no-type-yet", "object": "model", "name": "no-type-yet"},
          {"id": "jev-1.14", "object": "model", "name": "Jev 1.14", "type": "decision"},
          {"id": "text-embedding-3-small", "object": "model", "type": "embedding"}
        ]})
        .to_string();
        let stream = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let server = serve(move |path| match path {
            "/go/v1/models" => ok(&list),
            "/go/openai/v1/chat/completions" => format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{stream}",
                stream.len()
            ),
            _ => panic!("unexpected {path}"),
        });
        let _env = crate::testserve::env_lock();
        // SAFETY: names only these tests read, under the lock.
        unsafe {
            std::env::set_var("OPENCODE_GO_BASE_URL", format!("{}/go", server.base));
            std::env::set_var("OPENCODE_GO_API_KEY", "k-opencode");
        }
        assert!(!crate::auth::missing_key("opencode-go"));
        // Decision and embedding models cannot chat: they are left out, not
        // offered half-working.
        assert_eq!(
            models("opencode-go").unwrap(),
            [
                "opencode-go/claude-sonnet-5-5",
                "opencode-go/glm-5.3",
                "opencode-go/kimi-k3",
                // The service's model details were unavailable: the model
                // stays, and only its display name is missing.
                "opencode-go/no-type-yet"
            ]
        );
        let glm = info("opencode-go/glm-5.3").unwrap();
        assert_eq!(glm.window, Some(1_000_000));
        assert_eq!(glm.about.as_deref(), Some("GLM-5.3"));
        let kimi = Model::parse("opencode-go/kimi-k3");
        assert_eq!(kimi.efforts(), ["low", "high", "max"]);
        assert_eq!(kimi.default_effort().as_deref(), Some("high"));
        assert_eq!(
            Model::parse("opencode-go/glm-5.3").context_window(),
            1_000_000
        );
        assert!(info("opencode-go/jev-1.14").is_none());

        let reply = with_model("opencode-go/claude-sonnet-5-5", |r| {
            complete(r, &mut |_| {})
        })
        .unwrap();
        assert_eq!(reply.content, [Block::Text { text: "hi".into() }]);
        let seen = server.seen.lock().unwrap();
        let head = |i: usize| seen[i].to_lowercase();
        assert!(seen[0].starts_with("GET /go/v1/models "), "{}", seen[0]);
        assert!(
            seen[1].starts_with("POST /go/openai/v1/chat/completions "),
            "a Messages model still goes through Chat Completions, which Console translates: {}",
            seen[1]
        );
        for i in [0, 1] {
            assert!(
                head(i).contains("\r\nauthorization: bearer k-opencode\r\n"),
                "{}",
                seen[i]
            );
            assert!(head(i).contains("\r\nuser-agent: axio/"), "{}", seen[i]);
        }
        let session = |i: usize| {
            head(i)
                .split_once("\r\nx-opencode-session: ")
                .and_then(|(_, rest)| rest.split_once("\r\n"))
                .map(|(id, _)| id.to_string())
                .expect("every Go request says which conversation it is")
        };
        assert!(!session(0).is_empty());
        assert_eq!(session(0), session(1), "one conversation, one id");
    }

    #[test]
    fn hosted_services_have_their_documented_addresses() {
        assert_eq!(
            openai::built_in("ollama-cloud"),
            Some("https://ollama.com/v1")
        );
        assert_eq!(
            openai::built_in("opencode-go"),
            Some("https://opencode.ai/inference/go")
        );
    }

    #[test]
    fn a_model_list_gives_up_after_its_wait() {
        let started = std::time::Instant::now();
        let err = get_json_within(
            &format!("{}/v1/models", silent()),
            &[],
            ErrorDetails::Provider,
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5), "{err}");
    }
}
