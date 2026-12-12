//! `axio acp`: the Agent Client Protocol (version 1), so an editor or Axio
//! Atrium can run axio as its agent. One JSON-RPC message per line, written
//! to the `Peer`'s writer; the host reads its input and hands each message
//! to `Peer::route`. Prompts run one at a time on the main thread; the reader thread
//! hands the client's replies to permission requests straight to the waiting
//! turn and turns `session/cancel` into a stop.

use crate::agent::Agent;
use crate::front_end::{Event, FrontEnd, Permission, ToolReply};
use crate::message::{Block, Message};
use crate::provider::{Model, Stop, Usage};
use crate::skills::Library;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Characters of a tool's output shown to the client; the model gets it all.
const OUTPUT_LIMIT: usize = 20_000;
/// Files larger than this are shown as the edit alone, not the whole file.
const DIFF_FILE_LIMIT: u64 = 1024 * 1024;
const INVALID_PARAMS: i64 = -32602;
const NOT_FOUND: i64 = -32601;
const INTERNAL: i64 = -32603;
/// ACP's "authentication required".
const AUTH_REQUIRED: i64 = -32000;

/// Builds a session's agent for a folder: the session id to continue, if
/// any, and the client's MCP servers in `mcp.json` form.
pub type Make = Box<dyn FnMut(&Path, Option<&str>, &Value) -> Result<(Agent, Library), String>>;
/// The agent a new session in a folder would start with, built without the
/// session's side effects (no session file, MCP servers or sandbox).
pub type Preview = Box<dyn FnMut(&Path) -> Result<Agent, String>>;

/// The connection: our output, requests waiting for the client's reply, and
/// the running prompt's stop flag.
pub struct Peer {
    out: Mutex<Box<dyn Write + Send>>,
    waiting: Mutex<HashMap<u64, Sender<Value>>>,
    next_id: AtomicU64,
    next_call: AtomicU64,
    running: Mutex<Option<String>>,
    cancel: AtomicBool,
    closed: AtomicBool,
    /// The prompt that takes messages (`_axio/steer`), and those waiting
    /// for the model's next step, by the client's id. One lock, so a turn
    /// opens, takes and closes at once with respect to a steer.
    steer: Mutex<Steer>,
}

#[derive(Default)]
struct Steer {
    session: Option<String>,
    waiting: Vec<(String, String)>,
}

impl Peer {
    pub fn new(out: Box<dyn Write + Send>) -> Arc<Peer> {
        Arc::new(Peer {
            out: Mutex::new(out),
            waiting: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            next_call: AtomicU64::new(0),
            running: Mutex::new(None),
            cancel: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            steer: Mutex::new(Steer::default()),
        })
    }

    fn send(&self, v: &Value) {
        #[cfg(feature = "ordered-json")]
        let v = crate::sorted_json(v);
        if let Ok(mut o) = self.out.lock()
            && writeln!(o, "{v}").and_then(|_| o.flush()).is_err()
        {
            self.closed.store(true, Ordering::Relaxed);
        }
    }

    fn reply(&self, id: &Value, r: Result<Value, (i64, String)>) {
        self.send(&match r {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        });
    }

    fn update(&self, session: &str, update: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": "session/update",
                          "params": {"sessionId": session, "update": update}}));
    }

    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || self.closed.load(Ordering::Relaxed)
    }

    /// Asks the client and waits for its reply. `None` once the prompt is
    /// cancelled or the client has gone.
    fn request(&self, method: &str, params: Value) -> Option<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = channel();
        self.waiting.lock().ok()?.insert(id, tx);
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(v) => return Some(v),
                Err(RecvTimeoutError::Timeout) if !self.stopped() => continue,
                Err(_) => {
                    if let Ok(mut w) = self.waiting.lock() {
                        w.remove(&id);
                    }
                    return None;
                }
            }
        }
    }

    /// Sorts one message from the client. Replies go to whoever waits and
    /// `session/cancel` stops the running prompt; the rest is returned, to
    /// be handled in order.
    pub fn route(&self, msg: Value) -> Option<Value> {
        if msg.get("method").is_none() {
            let waiter = msg["id"]
                .as_u64()
                .and_then(|id| self.waiting.lock().ok()?.remove(&id));
            if let Some(tx) = waiter {
                let _ = tx.send(msg);
            }
            return None;
        }
        // Taken at once, like a cancel: the prompt it is for is running.
        if msg["method"] == "_axio/steer" {
            let params = &msg["params"];
            let text = params["text"].as_str().unwrap_or("").trim().to_string();
            let id = params["id"].as_str().unwrap_or("").to_string();
            // Answered while the turn's state is held, so the answer is
            // written before the turn can close and write its result: a
            // client never hears of a message after the turn it went to.
            let Ok(mut steer) = self.steer.lock() else {
                return None;
            };
            let answer = if text.is_empty() || id.is_empty() || id.len() > 64 {
                Err((
                    INVALID_PARAMS,
                    "a message needs its text and an id".to_string(),
                ))
            } else if steer
                .session
                .as_deref()
                .is_some_and(|s| params["sessionId"] == s)
            {
                steer.waiting.push((id, text));
                Ok(json!({"queued": true}))
            } else {
                Err((
                    INVALID_PARAMS,
                    "no prompt is running in that session".to_string(),
                ))
            };
            self.reply(&msg["id"], answer);
            drop(steer);
            return None;
        }
        if msg["method"] == "session/cancel" {
            let running = self.running.lock().ok().and_then(|r| r.clone());
            if running.is_some_and(|r| msg["params"]["sessionId"] == r.as_str()) {
                self.cancel.store(true, Ordering::Relaxed);
            }
            return None;
        }
        Some(msg)
    }

    /// The client closed its side: stop whatever runs.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

struct Session {
    agent: Agent,
    library: Library,
    /// Tokens the session's turns have used so far.
    spent: Usage,
}

pub struct Server {
    peer: Arc<Peer>,
    make: Make,
    /// `~/.axio/agent`, for listing saved sessions.
    home: PathBuf,
    sessions: HashMap<String, Session>,
    /// Every model the signed-in providers offer, once listed.
    models: Vec<String>,
    /// `_axio/options` requests waiting for the model list. `None` once it
    /// has come.
    waiting: Option<Vec<(Value, Agent)>>,
    preview: Option<Preview>,
    /// Whether the client reads and writes files for axio (its buffers).
    files: Editor,
}

/// The client's file capabilities.
#[derive(Clone, Copy, Default)]
struct Editor {
    read: bool,
    write: bool,
}

impl Server {
    pub fn new(peer: Arc<Peer>, make: Make, home: PathBuf) -> Server {
        Server {
            peer,
            make,
            home,
            sessions: HashMap::new(),
            models: Vec::new(),
            waiting: Some(Vec::new()),
            preview: None,
            files: Editor::default(),
        }
    }

    /// Answers `_axio/options`, which clients use to offer a session's
    /// options before starting one.
    pub fn with_preview(mut self, preview: Preview) -> Server {
        self.preview = Some(preview);
        self
    }

    /// Handles messages until the client goes, then ends every session.
    pub fn run(&mut self, incoming: Receiver<Value>) {
        loop {
            match incoming.recv_timeout(Duration::from_millis(100)) {
                Ok(msg) => self.dispatch(msg),
                Err(RecvTimeoutError::Timeout) if !self.peer.closed.load(Ordering::Relaxed) => {}
                Err(_) => break,
            }
        }
        for s in self.sessions.values() {
            s.agent.end("other", &mut Quiet);
        }
    }

    fn dispatch(&mut self, msg: Value) {
        let id = msg.get("id").cloned();
        let method = msg["method"].as_str().unwrap_or("").to_string();
        let params = &msg["params"];
        let r = match method.as_str() {
            "initialize" => {
                let fs = &params["clientCapabilities"]["fs"];
                self.files = Editor {
                    read: fs["readTextFile"] == true,
                    write: fs["writeTextFile"] == true,
                };
                Ok(capabilities(self.preview.is_some()))
            }
            "session/list" => Ok(list(&self.home, params)),
            "authenticate" => Ok(json!({})),
            "session/new" | "session/load" => {
                return self.open(id, &method, params);
            }
            // A copy of a session's history in another folder, to ask about
            // it on the side; the parent goes on untouched.
            "session/fork" => {
                let parent = params["sessionId"].as_str().filter(|s| valid_id(s));
                let found = parent.and_then(|s| crate::session::find(&self.home, s));
                let cwd = params["cwd"]
                    .as_str()
                    .map(PathBuf::from)
                    .filter(|c| c.is_absolute());
                let (Some(found), Some(cwd)) = (found, cwd) else {
                    if let Some(id) = &id {
                        let e = "an axio session and an absolute cwd are required".to_string();
                        self.peer.reply(id, Err((INVALID_PARAMS, e)));
                    }
                    return;
                };
                let mut opened = params.clone();
                match crate::session::fork(&self.home, &found, &cwd) {
                    Ok(path) => opened["sessionId"] = json!(session_id(&path)),
                    Err(e) => {
                        if let Some(id) = &id {
                            self.peer.reply(id, Err((INTERNAL, e)));
                        }
                        return;
                    }
                }
                return self.open(id, &method, &opened);
            }
            "session/prompt" => return self.prompt(id, params),
            "session/set_mode" => self.with(params, |s, _| {
                let mode = params["modeId"].as_str().unwrap_or("");
                set_mode(&s.agent, mode).map(|_| json!({}))
            }),
            "session/set_model" => self.with(params, |s, _| {
                set_option(&mut s.agent, "model", &params["modelId"]).map(|_| json!({}))
            }),
            "session/set_config_option" => {
                let models = self.models.clone();
                self.with(params, |s, _| {
                    let key = params["configId"].as_str().unwrap_or("");
                    set_option(&mut s.agent, key, &params["value"])?;
                    Ok(json!({"configOptions": options(&s.agent, &models)}))
                })
            }
            // Ours: the conversation goes back to before the last `prompts`
            // of the person's messages, as `/rewind` does. Files stay as
            // they are: a client that keeps checkpoints puts those back.
            "_axio/rewind" => self.with(params, |s, _| {
                let mine = s.agent.prompts();
                let back = params["prompts"].as_u64().unwrap_or(0) as usize;
                if back == 0 {
                    return Err((INVALID_PARAMS, "prompts must be 1 or more".into()));
                }
                let Some(kept) = mine.len().checked_sub(back) else {
                    let said = format!(
                        "this session holds {} of your messages to go back over",
                        mine.len()
                    );
                    return Err((INVALID_PARAMS, said));
                };
                s.agent
                    .rewind(mine[kept].0, false)
                    .map_err(|e| (INTERNAL, e))?;
                Ok(json!({"prompts": kept}))
            }),
            // Ours: the model list, read in the background at start.
            // Ours: the options a new session in `cwd` would offer, once the
            // model list is in.
            "_axio/options" => {
                let Some(id) = id else { return };
                let cwd = params["cwd"].as_str().map(PathBuf::from);
                let agent = match (&mut self.preview, cwd) {
                    (None, _) => Err((NOT_FOUND, format!("axio has no method {method}"))),
                    (_, Some(c)) if !c.is_absolute() || !c.is_dir() => {
                        Err((INVALID_PARAMS, "cwd must be an absolute folder".into()))
                    }
                    (_, None) => Err((INVALID_PARAMS, "cwd is required".into())),
                    (Some(make), Some(c)) => make(&c).map_err(|e| (INTERNAL, e)),
                };
                match (agent, &mut self.waiting) {
                    (Ok(agent), Some(waiting)) => waiting.push((id, agent)),
                    (Ok(agent), None) => self.peer.reply(&id, Ok(offer(&agent, &self.models))),
                    (Err(e), _) => self.peer.reply(&id, Err(e)),
                }
                return;
            }
            "_axio/models" => {
                self.models = serde_json::from_value(params["models"].clone()).unwrap_or_default();
                for (id, agent) in self.waiting.take().unwrap_or_default() {
                    self.peer.reply(&id, Ok(offer(&agent, &self.models)));
                }
                for (sid, s) in &self.sessions {
                    self.peer.update(
                        sid,
                        json!({"sessionUpdate": "config_option_update",
                               "configOptions": options(&s.agent, &self.models)}),
                    );
                }
                return;
            }
            _ => Err((NOT_FOUND, format!("axio has no method {method}"))),
        };
        if let Some(id) = id {
            self.peer.reply(&id, r);
        }
    }

    /// Runs `f` on the session `params` names.
    fn with(
        &mut self,
        params: &Value,
        f: impl FnOnce(&mut Session, &Arc<Peer>) -> Result<Value, (i64, String)>,
    ) -> Result<Value, (i64, String)> {
        let sid = params["sessionId"].as_str().unwrap_or("");
        match self.sessions.get_mut(sid) {
            Some(s) => f(s, &self.peer),
            None => Err((INVALID_PARAMS, format!("no session {sid}"))),
        }
    }

    /// `session/new` and `session/load`.
    fn open(&mut self, id: Option<Value>, method: &str, params: &Value) {
        let reply = |r| {
            if let Some(id) = &id {
                self.peer.reply(id, r);
            }
        };
        let Some(cwd) = params["cwd"].as_str().map(PathBuf::from) else {
            return reply(Err((INVALID_PARAMS, "cwd is required".into())));
        };
        if !cwd.is_absolute() {
            return reply(Err((INVALID_PARAMS, "cwd must be an absolute path".into())));
        }
        let resume = if method == "session/load" || method == "session/fork" {
            match params["sessionId"].as_str() {
                Some(s) if valid_id(s) => Some(s),
                _ => return reply(Err((INVALID_PARAMS, "not an axio session id".into()))),
            }
        } else {
            None
        };
        let servers = mcp_doc(&params["mcpServers"]);
        let (mut agent, library) = match (self.make)(&cwd, resume, &servers) {
            Ok(x) => x,
            Err(e) => return reply(Err((INTERNAL, e))),
        };
        let sid = match (resume, &agent.session) {
            (Some(s), _) => s.to_string(),
            (None, Some(s)) => session_id(&s.path),
            (None, None) => format!("unsaved-{}", self.sessions.len() + 1),
        };
        if let Err(e) = agent.start(
            if resume.is_some() {
                "resume"
            } else {
                "startup"
            },
            &mut Quiet,
        ) {
            return reply(Err((INTERNAL, e)));
        }
        if method == "session/load" {
            replay(&self.peer, &sid, &agent.messages, &agent.cwd);
        }
        let mut result = json!({
            "modes": modes(&agent),
            "configOptions": options(&agent, &self.models),
        });
        if method != "session/load" {
            result["sessionId"] = json!(sid);
        }
        reply(Ok(result));
        self.peer.update(
            &sid,
            json!({"sessionUpdate": "available_commands_update",
                   "availableCommands": commands(&library)}),
        );
        let spent = Usage::default();
        self.sessions.insert(
            sid,
            Session {
                agent,
                library,
                spent,
            },
        );
    }

    fn prompt(&mut self, id: Option<Value>, params: &Value) {
        let peer = self.peer.clone();
        let reply = |r| {
            if let Some(id) = &id {
                peer.reply(id, r);
            }
        };
        let sid = params["sessionId"].as_str().unwrap_or("").to_string();
        let Some(s) = self.sessions.get_mut(&sid) else {
            return reply(Err((INVALID_PARAMS, format!("no session {sid}"))));
        };
        // The handshake and sessions need no sign-in, so a client can list
        // and load them; a turn does.
        if let Some(hint) = s.agent.sign_in_hint() {
            return reply(Err((AUTH_REQUIRED, hint)));
        }
        let (text, attached) = content(&params["prompt"]);
        let (name, focus) = crate::skills::split_command(&text);
        let compact = (name == "/compact").then(|| focus.to_string());
        let blocks = params["prompt"].as_array().into_iter().flatten();
        if compact.is_some() && blocks.clone().any(|b| b["type"] != "text") {
            return reply(Err((
                INVALID_PARAMS,
                "/compact takes text only; attach files and images to a prompt".into(),
            )));
        }
        let mode = s.agent.permissions().mode;
        if let Ok(mut r) = peer.running.lock() {
            *r = Some(sid.clone());
        }
        peer.cancel.store(false, Ordering::Relaxed);
        if let Ok(mut steer) = peer.steer.lock() {
            *steer = Steer {
                session: Some(sid.clone()),
                waiting: Vec::new(),
            };
        }
        let mut turn = Turn {
            peer: &peer,
            session: sid.clone(),
            cwd: s.agent.cwd.clone(),
            pending: None,
            current: None,
            files: self.files,
            stop: None,
            spoke: false,
            gap: false,
            window: s.agent.model.context_window(),
            spent: Usage::default(),
            model: s.agent.model.clone(),
            fast: s.agent.fast && !s.agent.fast_refused.load(Ordering::Relaxed),
            cost: s.agent.spent(),
            agents: HashMap::new(),
        };
        let result = if let Some(focus) = compact {
            s.agent.compact("manual", &focus, &mut turn).map(|_| ())
        } else {
            match crate::skills::command(&s.library, &text) {
                Some(Err(e)) => Err(e),
                Some(Ok(expanded)) => s.agent.prompt_with(&expanded, attached, &mut turn),
                None => s.agent.prompt_with(&text, attached, &mut turn),
            }
        };
        let stop = turn.stop.take();
        let u = &mut s.spent;
        u.input += turn.spent.input;
        u.output += turn.spent.output;
        u.cache_read += turn.spent.cache_read;
        u.cache_write += turn.spent.cache_write;
        let usage = json!({
            "totalTokens": u.context(),
            "inputTokens": u.input + u.cache_read + u.cache_write,
            "outputTokens": u.output,
            "cachedReadTokens": u.cache_read,
            "cachedWriteTokens": u.cache_write,
        });
        // What fills the context now, for clients that show it part by part.
        let parts: Vec<Value> = crate::context::context_parts(&s.agent, &s.library, &s.agent.cwd)
            .iter()
            .map(|p| json!({"label": p.label, "tokens": p.tokens}))
            .collect();
        let used = match s.agent.context {
            0 => s.agent.estimated_context(),
            n => n,
        };
        let mut update = json!({"sessionUpdate": "usage_update", "used": used, "size": turn.window,
            "_meta": {"axio": {"context": {"parts": parts, "loadedTools": s.agent.loaded_mcp()}}}});
        if let Some(cost) = turn.whole_cost() {
            update["cost"] = cost;
        }
        peer.update(&sid, update);
        if let Ok(mut r) = peer.running.lock() {
            *r = None;
        }
        // Closed, and what came too late for a next step said by id: the
        // client keeps the text and sends it on itself.
        let unsteered: Vec<String> = peer
            .steer
            .lock()
            .map(|mut steer| std::mem::take(&mut *steer).waiting)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let cancelled = peer.cancel.swap(false, Ordering::Relaxed);
        let now = s.agent.permissions().mode;
        if now != mode {
            peer.update(
                &sid,
                json!({"sessionUpdate": "current_mode_update", "currentModeId": now.name()}),
            );
        }
        let meta = json!({"axio": {"unsteered": unsteered}});
        reply(match result {
            Err(e) if e == crate::agent::ABORTED || cancelled => {
                Ok(json!({"stopReason": "cancelled", "usage": usage, "_meta": meta}))
            }
            Err(e) => Err((INTERNAL, e)),
            Ok(()) => Ok(json!({"stopReason": match stop {
                Some(Stop::MaxTokens) => "max_tokens",
                Some(Stop::Refusal) => "refusal",
                _ => "end_turn",
            }, "usage": usage, "_meta": meta})),
        });
    }
}

/// A file name a session id may be: no separators, nothing hidden.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn capabilities(preview: bool) -> Value {
    let mut result: Value = serde_json::from_str(
        r#"{
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
                "mcpCapabilities": {"http": true, "sse": true},
                "sessionCapabilities": {"list": {}, "fork": {}},
                "_meta": {"axio": {"options": false, "rewind": true, "steer": true}}
            },
            "authMethods": [],
            "agentInfo": {"name": "axio", "title": "Axio", "version": ""}
        }"#,
    )
    .expect("valid ACP capabilities");
    result["agentCapabilities"]["_meta"]["axio"]["options"] = Value::Bool(preview);
    result["agentInfo"]["version"] = Value::from(env!("CARGO_PKG_VERSION"));
    result
}

fn session_id(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The client's MCP servers as an `mcp.json` document.
fn mcp_doc(list: &Value) -> Value {
    let pairs = |v: &Value, key: &str| -> serde_json::Map<String, Value> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["name"].as_str()?.to_string(), p[key].clone())))
            .collect()
    };
    let mut servers = serde_json::Map::new();
    for s in list.as_array().into_iter().flatten() {
        let Some(name) = s["name"].as_str() else {
            continue;
        };
        let entry = match s["type"].as_str() {
            Some(kind @ ("http" | "sse")) => json!({
                "type": kind,
                "url": s["url"],
                "headers": pairs(&s["headers"], "value"),
            }),
            _ => json!({
                "command": s["command"],
                "args": s["args"].as_array().cloned().unwrap_or_default(),
                "env": pairs(&s["env"], "value"),
            }),
        };
        servers.insert(name.to_string(), entry);
    }
    json!({ "mcpServers": servers })
}

/// The prompt's text, with linked files as `@` mentions, and the blocks
/// that stand on their own (images, embedded file contents).
fn content(blocks: &Value) -> (String, Vec<Block>) {
    let mut text = String::new();
    let mut attached = Vec::new();
    for b in blocks.as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => text.push_str(b["text"].as_str().unwrap_or("")),
            Some("image") => {
                if let (Some(m), Some(d)) = (b["mimeType"].as_str(), b["data"].as_str()) {
                    attached.push(Block::Image {
                        media_type: m.into(),
                        data: d.into(),
                    });
                }
            }
            Some("resource_link") => {
                let uri = b["uri"].as_str().unwrap_or("");
                match uri.strip_prefix("file://") {
                    Some(path) if !path.contains('"') => {
                        text.push_str(&format!(" @\"{}\" ", unescape(path)))
                    }
                    _ => text.push_str(&format!(" {uri} ")),
                }
            }
            Some("resource") => {
                let r = &b["resource"];
                let uri = r["uri"].as_str().unwrap_or("");
                if let Some(t) = r["text"].as_str() {
                    attached.push(Block::Text {
                        text: format!("<file uri=\"{uri}\">\n{t}\n</file>"),
                    });
                } else if let (Some(m), Some(d)) = (r["mimeType"].as_str(), r["blob"].as_str())
                    && m.starts_with("image/")
                {
                    attached.push(Block::Image {
                        media_type: m.into(),
                        data: d.into(),
                    });
                }
            }
            _ => {}
        }
    }
    (text, attached)
}

/// `%20` and friends in a file URI's path.
fn unescape(path: &str) -> String {
    let b = path.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const MODES: [(&str, &str, &str); 4] = [
    (
        "default",
        "Ask",
        "Ask before changing files or running commands",
    ),
    (
        "acceptEdits",
        "Accept edits",
        "Change files without asking; ask for commands",
    ),
    (
        "plan",
        "Plan",
        "Read and research only, then propose a plan",
    ),
    ("bypassPermissions", "Bypass permissions", "Never ask"),
];

fn modes(a: &Agent) -> Value {
    json!({
        "currentModeId": a.permissions().mode.name(),
        "availableModes": MODES.iter().map(|(id, name, about)|
            json!({"id": id, "name": name, "description": about})).collect::<Vec<_>>(),
    })
}

fn set_mode(a: &Agent, id: &str) -> Result<(), (i64, String)> {
    let mode = crate::permissions::Mode::parse(id)
        .ok_or_else(|| (INVALID_PARAMS, format!("unknown mode {id}")))?;
    a.set_mode(mode);
    Ok(())
}

/// The answer to `_axio/options`: the options a new session would start
/// with, and the providers with a credential. An empty `signedIn` is how a
/// client learns that a first prompt would fail for want of a sign-in.
fn offer(agent: &Agent, models: &[String]) -> Value {
    let mut signed_in = crate::provider::signed_in();
    // An endpoint set up only through the environment has no saved entry,
    // but the session would run on it.
    let own = &agent.model.provider;
    if !signed_in.contains(own) && !crate::auth::missing_key(own) {
        signed_in.push(own.clone());
    }
    json!({
        "configOptions": options(agent, models),
        "_meta": {"axio": {"signedIn": signed_in}},
    })
}

/// Model, effort and mode as select options.
fn options(a: &Agent, models: &[String]) -> Value {
    let select =
        |id: &str, name: &str, category: &str, current: &str, values: Vec<(String, String)>| {
            json!({"id": id, "name": name, "category": category, "type": "select",
               "currentValue": current,
               "options": values.into_iter().map(|(v, n)| json!({"value": v, "name": n}))
                   .collect::<Vec<_>>()})
        };
    let current = a.model.to_string();
    let mut names = vec![current.clone()];
    names.extend(models.iter().filter(|m| **m != current).cloned());
    let mut out = vec![select(
        "model",
        "Model",
        "model",
        &current,
        names.into_iter().map(|m| (m.clone(), m)).collect(),
    )];
    let efforts = a.model.efforts();
    if let Some(first) = efforts.first() {
        let effort = a
            .effort
            .clone()
            .filter(|e| efforts.contains(e))
            .or_else(|| a.model.default_effort())
            .unwrap_or_else(|| first.clone());
        out.push(select(
            "effort",
            "Effort",
            "thought_level",
            &effort,
            efforts.iter().map(|e| (e.clone(), e.clone())).collect(),
        ));
    }
    // Ultra is a switch beside the level, on a model whose list offers it.
    if let Some(note) = a.model.ultra() {
        let on = |on: bool| if on { "on" } else { "off" };
        let mut ultra = select(
            "ultra",
            "Ultra",
            "_switch",
            on(a.ultra),
            vec![("off".into(), "Off".into()), ("on".into(), "On".into())],
        );
        if !note.is_empty() {
            ultra["description"] = json!(note);
        }
        out.push(ultra);
    }
    let mut mode = select(
        "mode",
        "Mode",
        "mode",
        a.permissions().mode.name(),
        MODES
            .iter()
            .map(|(id, name, _)| (id.to_string(), name.to_string()))
            .collect(),
    );
    // What each mode does, where a client draws the choice.
    for (value, (_, _, about)) in mode["options"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .zip(MODES)
    {
        value["description"] = json!(about);
    }
    out.push(mode);
    json!(out)
}

fn set_option(a: &mut Agent, key: &str, value: &Value) -> Result<(), (i64, String)> {
    let Some(v) = value.as_str().filter(|v| !v.is_empty()) else {
        return Err((INVALID_PARAMS, format!("{key} needs a string value")));
    };
    match key {
        "model" => {
            a.model = Model::parse(v);
            if a.effort
                .as_ref()
                .is_some_and(|e| !a.model.efforts().contains(e))
            {
                a.effort = None;
            }
            // The switch belongs to the model it was turned on for.
            a.ultra = false;
            Ok(())
        }
        "ultra" if a.model.ultra().is_some() && matches!(v, "on" | "off") => {
            a.ultra = v == "on";
            Ok(())
        }
        "ultra" if a.model.ultra().is_some() => {
            Err((INVALID_PARAMS, "ultra is on or off".to_string()))
        }
        "ultra" => Err((INVALID_PARAMS, format!("{} has no ultra", a.model))),
        "effort" if a.model.efforts().iter().any(|e| e == v) => {
            a.effort = Some(v.to_string());
            Ok(())
        }
        // A client that still sends ultra as a level gets the switch.
        "effort" if v == crate::provider::ULTRA && a.model.ultra().is_some() => {
            a.ultra = true;
            Ok(())
        }
        "effort" => Err((INVALID_PARAMS, format!("{} has no effort {v}", a.model))),
        "mode" => set_mode(a, v),
        _ => Err((INVALID_PARAMS, format!("unknown option {key}"))),
    }
}

/// Commands and invocable skills, and the built-in /compact.
fn commands(lib: &Library) -> Value {
    let mut out = vec![json!({"name": "compact",
        "description": "Summarise the conversation to free context",
        "input": {"hint": "what to focus on"}})];
    for c in &lib.commands {
        out.push(json!({"name": c.name, "description": c.description,
                        "input": {"hint": "arguments"}}));
    }
    for k in lib.skills.iter().filter(|k| k.invocable) {
        out.push(json!({"name": k.name, "description": k.description}));
    }
    json!(out)
}

fn kind(tool: &str) -> &'static str {
    match tool {
        "Read" => "read",
        "Write" | "Edit" => "edit",
        "Bash" => "execute",
        "Grep" | "Glob" => "search",
        "WebFetch" | "WebSearch" => "fetch",
        "TodoWrite" => "think",
        _ => "other",
    }
}

fn title(tool: &str, input: &Value, cwd: &Path) -> String {
    let (_, detail) = crate::text::tool_title(tool, input, cwd);
    if detail.is_empty() {
        tool.to_string()
    } else {
        format!("{tool} {detail}")
    }
}

fn absolute(cwd: &Path, p: &str) -> PathBuf {
    let p = Path::new(p);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// What the client shows for a call before it runs: where it works and,
/// for Write and Edit, the change as a diff of the whole file.
fn preview(
    tool: &str,
    input: &Value,
    cwd: &Path,
    read: &mut dyn FnMut(&Path) -> Option<String>,
) -> (Value, Value) {
    let batch = tool == "Edit" && input.get("edits").is_some();
    let path = if batch {
        crate::tools::edit_batch_path(cwd, input).ok()
    } else {
        input["file_path"].as_str().map(|p| absolute(cwd, p))
    };
    let Some(path) = path else {
        return (json!([]), json!([]));
    };
    let shown = path.display().to_string();
    let locations = json!([{"path": shown}]);
    let old = match tool {
        "Write" | "Edit" => read(&path),
        _ => None,
    };
    if batch {
        let diff = |old: &str, new: &str| json!({"type": "diff", "path": shown, "oldText": old, "newText": new});
        let combined = old.and_then(|old| {
            let (new, _) = crate::tools::apply_edit_batch(old.clone(), input, &path).ok()?;
            Some(diff(&old, &new))
        });
        let content = combined.map_or_else(
            || {
                crate::tools::edit_batch_items(input)
                    .into_iter()
                    .flatten()
                    .filter_map(|edit| {
                        Some(diff(
                            edit["old_string"].as_str()?,
                            edit["new_string"].as_str()?,
                        ))
                    })
                    .collect()
            },
            |diff| vec![diff],
        );
        return (locations, json!(content));
    }
    let s = |k: &str| input[k].as_str().unwrap_or("");
    let diff = match tool {
        "Write" => diff_content(&shown, old.as_deref(), s("content")),
        "Edit" => {
            match old.filter(|o| o.contains(s("old_string")) && !s("old_string").is_empty()) {
                Some(o) => {
                    let new = if input["replace_all"] == true {
                        o.replace(s("old_string"), s("new_string"))
                    } else {
                        o.replacen(s("old_string"), s("new_string"), 1)
                    };
                    diff_content(&shown, Some(&o), &new)
                }
                None => diff_content(&shown, Some(s("old_string")), s("new_string")),
            }
        }
        _ => return (locations, json!([])),
    };
    (locations, json!([diff]))
}

#[inline(never)]
fn diff_content(path: &str, old: Option<&str>, new: &str) -> Value {
    json!({"type": "diff", "path": path, "oldText": old, "newText": new})
}

/// A file's text for a diff, unless it is too large to show whole.
fn disk_text(path: &Path) -> Option<String> {
    let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= DIFF_FILE_LIMIT);
    small.then(|| std::fs::read_to_string(path).ok()).flatten()
}

fn clip(text: &str) -> String {
    if text.chars().count() <= OUTPUT_LIMIT {
        return text.to_string();
    }
    let kept: String = text.chars().take(OUTPUT_LIMIT).collect();
    format!("{kept}\n… (cut; the model saw all of it)")
}

fn text_content(text: &str) -> Value {
    json!([{"type": "content", "content": {"type": "text", "text": clip(text)}}])
}

#[inline(never)]
fn text_chunk(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}})
}

#[inline(never)]
fn tool_call_update(
    id: &str,
    status: Option<&str>,
    content: Option<Value>,
    meta: Option<Value>,
) -> Value {
    let mut update = json!({"sessionUpdate": "tool_call_update", "toolCallId": id});
    if let Some(status) = status {
        update["status"] = Value::from(status);
    }
    if let Some(content) = content {
        update["content"] = content;
    }
    if let Some(meta) = meta {
        update["_meta"] = meta;
    }
    update
}

/// Replays a loaded session as updates, so the client can show it.
fn replay(peer: &Peer, sid: &str, messages: &[Message], cwd: &Path) {
    for m in messages {
        match m {
            Message::User { content } => {
                for b in content {
                    let update = match b {
                        Block::Text { text } if !text.starts_with("[axio]") => {
                            text_chunk("user_message_chunk", text)
                        }
                        Block::Image { media_type, data } => json!({
                            "sessionUpdate": "user_message_chunk",
                            "content": {"type": "image", "mimeType": media_type, "data": data}}),
                        Block::ToolResult {
                            id,
                            output,
                            is_error,
                        } => tool_call_update(
                            id,
                            Some(if *is_error { "failed" } else { "completed" }),
                            Some(text_content(output)),
                            None,
                        ),
                        _ => continue,
                    };
                    peer.update(sid, update);
                }
            }
            Message::Assistant { content } => {
                for b in content {
                    let update = match b {
                        Block::Text { text } => text_chunk("agent_message_chunk", text),
                        Block::ToolCall { id, name, input } => {
                            let (locations, _) = preview(name, input, cwd, &mut |_| None);
                            json!({"sessionUpdate": "tool_call", "toolCallId": id,
                                   "title": title(name, input, cwd), "kind": kind(name),
                                   "status": "pending", "rawInput": input,
                                   "locations": locations})
                        }
                        _ => continue,
                    };
                    peer.update(sid, update);
                }
            }
        }
    }
}

/// One prompt's link to the client.
struct Turn<'a> {
    peer: &'a Peer,
    session: String,
    cwd: PathBuf,
    /// A call shown for a permission question, before it starts.
    pending: Option<String>,
    /// The running call and its kind.
    current: Option<(String, &'static str)>,
    files: Editor,
    stop: Option<Stop>,
    /// Text was sent this turn, and a tool call has run since: the client
    /// joins chunks into one message, so the next reply starts a paragraph.
    spoke: bool,
    gap: bool,
    /// The model's context window, for `usage_update`.
    window: u64,
    /// Tokens this turn's requests used.
    spent: Usage,
    /// The session's model and speed, which price each request.
    model: Model,
    fast: bool,
    /// What the session has cost, with this turn's requests so far.
    cost: crate::cost::Spend,
    /// Sub-agents by the model's id for their Agent call.
    agents: HashMap<String, Sub>,
}

/// A sub-agent's Agent call, and the steps it has taken.
struct Sub {
    id: String,
    label: String,
    steps: Vec<String>,
    tools: usize,
}

/// Steps kept in each update: the client gets the latest ones and the count.
const SUB_STEPS: usize = 20;

impl Sub {
    /// The sub-agent as `_meta.axio.subagent`, for clients that show it.
    fn meta(&self, status: &str, summary: Option<&str>) -> Value {
        let steps: Vec<Value> = self.steps.iter().map(|t| json!({"title": t})).collect();
        let mut v = json!({"label": self.label, "status": status, "steps": steps,
                           "tools": self.tools});
        if let Some(s) = summary {
            v["summary"] = json!(s);
        }
        json!({"axio": {"subagent": v}})
    }
}

impl Turn<'_> {
    fn update(&self, v: Value) {
        self.peer.update(&self.session, v);
    }

    /// What the session has cost, only when whole: none when some tokens
    /// had no price or a plan paid for them.
    fn whole_cost(&self) -> Option<Value> {
        (self.cost.unpriced_tokens == 0 && !self.cost.on_plan && self.cost.usd > 0.0)
            .then(|| json!({"amount": self.cost.usd, "currency": "USD"}))
    }

    fn new_call(&self) -> String {
        format!(
            "call_{}",
            self.peer.next_call.fetch_add(1, Ordering::Relaxed) + 1
        )
    }
}

impl Turn<'_> {
    /// Where a call works and, for Write and Edit, the change it makes,
    /// from the client's own buffers when it offers them.
    fn shown(&mut self, name: &str, input: &Value) -> (Value, Value) {
        if !self.files.read {
            return preview(name, input, &self.cwd, &mut disk_text);
        }
        let mut files = Buffers {
            peer: self.peer,
            session: &self.session,
        };
        preview(name, input, &self.cwd, &mut |p| {
            crate::tools::Files::read(&mut files, p)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
        })
    }
}

impl Turn<'_> {
    fn asking(&mut self, name: &str, input: &Value) {
        let (locations, content) = self.shown(name, input);
        let id = self.new_call();
        self.update(json!({"sessionUpdate": "tool_call", "toolCallId": id,
                           "title": title(name, input, &self.cwd), "kind": kind(name),
                           "status": "pending", "rawInput": input,
                           "locations": locations, "content": content}));
        self.pending = Some(id);
    }

    fn tool_start(&mut self, name: &str, input: &Value) {
        self.gap = true;
        let (locations, content) = self.shown(name, input);
        let mut v = json!({"title": title(name, input, &self.cwd), "kind": kind(name),
                           "status": "in_progress", "rawInput": input,
                           "locations": locations, "content": content});
        let id = match self.pending.take() {
            Some(id) => {
                v["sessionUpdate"] = json!("tool_call_update");
                id
            }
            None => {
                v["sessionUpdate"] = json!("tool_call");
                self.new_call()
            }
        };
        v["toolCallId"] = json!(id);
        self.update(v);
        if name == "TodoWrite" {
            let entries: Vec<Value> = input["todos"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    json!({"content": t["content"], "priority": "medium",
                               "status": t["status"].as_str().unwrap_or("pending")})
                })
                .collect();
            self.update(json!({"sessionUpdate": "plan", "entries": entries}));
        }
        self.current = Some((id, kind(name)));
    }

    fn tool_end(&mut self, result: &Result<String, String>) {
        let Some((id, kind)) = self.current.take() else {
            return;
        };
        let (status, content) = match result {
            // A Write or Edit keeps its diff; the rest show their output.
            Ok(out) => ("completed", (kind != "edit").then(|| text_content(out))),
            Err(e) => ("failed", Some(text_content(e))),
        };
        self.update(tool_call_update(&id, Some(status), content, None));
    }

    fn stopped(&mut self, stop: &Stop) {
        self.stop = Some(stop.clone());
    }

    /// The call stays open after `tool_start`: the sub-agent's steps and its
    /// answer arrive later as updates to it.
    fn agent_planned(&mut self, call: &str, label: &str) {
        if let Some((id, _)) = self.current.take() {
            let sub = Sub {
                id,
                label: label.to_string(),
                steps: Vec::new(),
                tools: 0,
            };
            self.update(tool_call_update(
                &sub.id,
                None,
                None,
                Some(sub.meta("running", None)),
            ));
            self.agents.insert(call.to_string(), sub);
        }
    }

    fn agent_step(&mut self, call: &str, title: &str) {
        let Some(sub) = self.agents.get_mut(call) else {
            return;
        };
        sub.tools += 1;
        sub.steps.push(title.to_string());
        if sub.steps.len() > SUB_STEPS {
            sub.steps.remove(0);
        }
        let v = tool_call_update(
            &sub.id,
            Some("in_progress"),
            None,
            Some(sub.meta("running", None)),
        );
        self.update(v);
    }

    fn agent_done(&mut self, call: &str, result: &Result<String, String>, summary: &str) {
        let Some(sub) = self.agents.get(call) else {
            return;
        };
        let (status, text) = match result {
            Ok(t) => ("completed", t),
            Err(e) => ("failed", e),
        };
        self.update(tool_call_update(
            &sub.id,
            Some(status),
            Some(text_content(text)),
            Some(sub.meta(status, Some(summary))),
        ));
    }

    /// After each request: how full the context is, and what the turn used.
    fn usage(&mut self, u: Usage) {
        self.spent.input += u.input;
        self.spent.output += u.output;
        self.spent.cache_read += u.cache_read;
        self.spent.cache_write += u.cache_write;
        self.cost.add(&self.model, self.fast, &u);
        let mut update =
            json!({"sessionUpdate": "usage_update", "used": u.context(), "size": self.window});
        if let Some(cost) = self.whole_cost() {
            update["cost"] = cost;
        }
        self.update(update);
    }

    fn notice(&mut self, text: &str) {
        self.update(text_chunk(
            "agent_thought_chunk",
            &format!("[axio] {text}\n"),
        ));
    }
}

impl FrontEnd for Turn<'_> {
    fn take_steered(&mut self) -> Vec<String> {
        self.peer
            .steer
            .lock()
            .map(|mut steer| std::mem::take(&mut steer.waiting))
            .unwrap_or_default()
            .into_iter()
            .map(|(_, text)| text)
            .collect()
    }

    fn event(&mut self, event: Event<'_>) {
        let (kind, text) = match event {
            Event::Text(t) => {
                if self.gap && self.spoke {
                    self.update(text_chunk("agent_message_chunk", "\n\n"));
                }
                self.gap = false;
                self.spoke = true;
                ("agent_message_chunk", t)
            }
            Event::ThinkingText(t) => ("agent_thought_chunk", t),
            Event::PermissionPreview { name, input } => return self.asking(name, input),
            Event::ToolStart { name, input } => return self.tool_start(name, input),
            Event::ToolEnd(result) => return self.tool_end(result),
            Event::Stopped(stop) => return self.stopped(stop),
            Event::Usage(usage) => return self.usage(usage),
            Event::Notice(text) => return self.notice(text),
            Event::SubagentPlanned { call, label } => return self.agent_planned(call, label),
            Event::SubagentStep { call, title } => return self.agent_step(call, title),
            Event::SubagentDone {
                call,
                result,
                summary,
                ..
            } => {
                return self.agent_done(call, result, summary);
            }
            _ => return,
        };
        self.update(text_chunk(kind, text));
    }

    fn interrupted(&mut self) -> bool {
        self.peer.stopped()
    }

    fn can_ask_permission(&self) -> bool {
        true
    }

    /// Read, Write and Edit go through the client when it offers files, so
    /// they see unsaved buffers and the editor sees the changes.
    fn remote_tool(&mut self, name: &str, input: &Value) -> Option<ToolReply> {
        let path = input["file_path"].as_str()?;
        let through = match name {
            "Read" => self.files.read && crate::context::image_type(Path::new(path)).is_none(),
            "Write" => self.files.write,
            "Edit" => self.files.read && self.files.write,
            _ => false,
        };
        if !through {
            return None;
        }
        let mut files = Buffers {
            peer: self.peer,
            session: &self.session,
        };
        Some((
            crate::tools::run_files(name, input, &self.cwd, &mut files),
            Vec::new(),
        ))
    }

    fn confirm(&mut self, question: &str) -> bool {
        self.permission(Permission {
            prompt: question,
            options: &["Yes".into(), "No".into()],
            tool: None,
        }) == Some(0)
    }

    fn permission(
        &mut self,
        Permission {
            prompt: question,
            options,
            ..
        }: Permission<'_>,
    ) -> Option<usize> {
        let id = match &self.pending {
            Some(id) => id.clone(),
            None => {
                let id = self.new_call();
                self.update(json!({"sessionUpdate": "tool_call", "toolCallId": id,
                                   "title": question, "status": "pending"}));
                self.pending = Some(id.clone());
                id
            }
        };
        let last = options.len().saturating_sub(1);
        let opts: Vec<Value> = options
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let kind = match i {
                    0 => "allow_once",
                    _ if i == last && name.starts_with("No") => "reject_once",
                    _ => "allow_always",
                };
                json!({"optionId": i.to_string(), "name": name, "kind": kind})
            })
            .collect();
        let reply = self.peer.request(
            "session/request_permission",
            json!({"sessionId": self.session,
                   "toolCall": {"toolCallId": id, "title": question, "status": "pending"},
                   "options": opts}),
        )?;
        let outcome = &reply["result"]["outcome"];
        if outcome["outcome"] != "selected" {
            return None;
        }
        outcome["optionId"].as_str()?.parse().ok()
    }
}

/// Files read and written through the client.
struct Buffers<'a> {
    peer: &'a Peer,
    session: &'a str,
}

impl Buffers<'_> {
    fn ask(&self, method: &str, mut params: Value, path: &Path) -> Result<Value, String> {
        params["sessionId"] = json!(self.session);
        params["path"] = json!(path.display().to_string());
        let r = self
            .peer
            .request(method, params)
            .ok_or_else(|| crate::tools::STOPPED.to_string())?;
        match r.get("error") {
            Some(e) => Err(format!(
                "{}: {}",
                path.display(),
                e["message"].as_str().unwrap_or("the editor refused")
            )),
            None => Ok(r["result"].clone()),
        }
    }
}

impl crate::tools::Files for Buffers<'_> {
    fn read(&mut self, path: &Path) -> Result<Vec<u8>, String> {
        let r = self.ask("fs/read_text_file", json!({}), path)?;
        Ok(r["content"].as_str().unwrap_or("").as_bytes().to_vec())
    }
    fn write(&mut self, path: &Path, text: &str) -> Result<(), String> {
        self.ask("fs/write_text_file", json!({"content": text}), path)
            .map(|_| ())
    }
}

/// Saved sessions, newest first: one folder's when `cwd` is given, else all.
fn list(home: &Path, params: &Value) -> Value {
    const PAGE: usize = 50;
    let dirs: Vec<PathBuf> = match params["cwd"].as_str() {
        Some(c) => vec![crate::session::dir_for(home, Path::new(c))],
        None => crate::session::folders(home),
    };
    let mut rows: Vec<(std::time::SystemTime, Value)> = Vec::new();
    for dir in dirs {
        for s in crate::session::recent(&dir, usize::MAX) {
            let Some(cwd) = s.cwd.clone() else {
                continue;
            };
            let label = s.label();
            let title: String = crate::session::plain(label.lines().next().unwrap_or(""))
                .chars()
                .take(80)
                .collect();
            rows.push((
                s.modified,
                json!({"sessionId": session_id(&s.path), "cwd": cwd, "title": title,
                       "updatedAt": crate::context::iso_time(s.modified)}),
            ));
        }
    }
    rows.sort_by_key(|a| std::cmp::Reverse(a.0));
    let start: usize = params["cursor"]
        .as_str()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let page: Vec<Value> = rows
        .iter()
        .skip(start)
        .take(PAGE)
        .map(|(_, v)| v.clone())
        .collect();
    let mut out = json!({ "sessions": page });
    if start + PAGE < rows.len() {
        out["nextCursor"] = json!((start + PAGE).to_string());
    }
    out
}

/// For hooks run outside a prompt (SessionStart, SessionEnd).
struct Quiet;

impl FrontEnd for Quiet {
    fn event(&mut self, _: Event<'_>) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Delta, Reply, Request};
    use std::time::Instant;

    #[derive(Clone)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn replay_emits_stable_text_and_tool_update_bytes() {
        let out = Buf(Arc::new(Mutex::new(Vec::new())));
        let peer = Peer::new(Box::new(out.clone()));
        let messages = [
            Message::User {
                content: vec![text("look\nhere")],
            },
            Message::Assistant {
                content: vec![text("found")],
            },
            Message::User {
                content: vec![Block::ToolResult {
                    id: "call-1".into(),
                    output: "missing".into(),
                    is_error: true,
                }],
            },
        ];
        replay(&peer, "sid", &messages, Path::new("."));
        let expected = [
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"look\nhere"}}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"found"}}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid","update":{"sessionUpdate":"tool_call_update","toolCallId":"call-1","status":"failed","content":[{"type":"content","content":{"type":"text","text":"missing"}}]}}}"#,
        ]
        .map(|line| {
            let mut update: Value = serde_json::from_str(line).unwrap();
            update.sort_all_objects();
            update.to_string()
        })
        .join("\n")
            + "\n";
        assert_eq!(out.0.lock().unwrap().as_slice(), expected.as_bytes());
    }

    type Script = fn(&Request) -> Reply;

    /// A client wired to a server on its own thread, as stdin would be.
    struct Client {
        peer: Arc<Peer>,
        to_server: Option<Sender<Value>>,
        out: Buf,
        server: Option<std::thread::JoinHandle<()>>,
        next: u64,
    }

    impl Client {
        fn start(dir: &Path, script: Script) -> Client {
            let out = Buf(Arc::new(Mutex::new(Vec::new())));
            let peer = Peer::new(Box::new(out.clone()));
            let (tx, rx) = channel();
            let (p, sessions, home) = (peer.clone(), dir.to_path_buf(), dir.to_path_buf());
            let server = std::thread::spawn(move || {
                let make: Make = Box::new(move |cwd, resume, _| {
                    let mut a = Agent::new(
                        Model::parse("anthropic/claude-opus-5-5"),
                        cwd.to_path_buf(),
                        String::new(),
                    );
                    a.set_tools(crate::tools::Modules::default(), crate::mcp::Mcp::default());
                    a.max_retries = 0;
                    a.set_permissions(crate::permissions::Permissions::default());
                    let sessions = crate::session::dir_for(&sessions, cwd);
                    match resume {
                        Some(id) => {
                            let path = sessions.join(format!("{id}.jsonl"));
                            a.messages = crate::session::load(&path)?;
                            a.session = Some(crate::session::Session::open(path)?);
                        }
                        None => a.session = Some(crate::session::Session::create(&sessions, cwd)?),
                    }
                    a.set_complete(move |req, on| {
                        let r = script(req);
                        for b in &r.content {
                            if let Block::Text { text } = b {
                                on(Delta::Text(text));
                            }
                        }
                        Ok(r)
                    });
                    Ok((a, Library::default()))
                });
                let preview: Preview = Box::new(|cwd| {
                    let mut a = Agent::new(
                        Model::parse("anthropic/claude-opus-5-5"),
                        cwd.to_path_buf(),
                        String::new(),
                    );
                    a.set_permissions(crate::permissions::Permissions::default());
                    Ok(a)
                });
                Server::new(p, make, home).with_preview(preview).run(rx);
            });
            Client {
                peer,
                to_server: Some(tx),
                out,
                server: Some(server),
                next: 0,
            }
        }

        fn send(&self, msg: Value) {
            if let Some(m) = self.peer.route(msg) {
                self.to_server.as_ref().unwrap().send(m).unwrap();
            }
        }

        /// Whole lines only: the server may be partway through writing one.
        fn lines(&self) -> Vec<Value> {
            let out = self.out.0.lock().unwrap().clone();
            let done = out.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            String::from_utf8_lossy(&out[..done])
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }

        fn wait(&self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
            let start = Instant::now();
            loop {
                if let Some(v) = self.lines().into_iter().find(|v| f(v)) {
                    return v;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "no {what} in {:#?}",
                    self.lines()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Sends a request and waits for its response.
        fn call(&mut self, method: &str, params: Value) -> Value {
            self.next += 1;
            let id = self.next;
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
            self.wait(method, |v| v["id"] == id && v.get("method").is_none())
        }

        fn updates(&self, kind: &str) -> Vec<Value> {
            self.lines()
                .into_iter()
                .filter(|v| v["method"] == "session/update")
                .map(|v| v["params"]["update"].clone())
                .filter(|u| u["sessionUpdate"] == kind)
                .collect()
        }

        fn new_session(&mut self, cwd: &Path) -> String {
            let r = self.call("session/new", json!({"cwd": cwd, "mcpServers": []}));
            r["result"]["sessionId"].as_str().unwrap().to_string()
        }
    }

    impl Drop for Client {
        fn drop(&mut self) {
            self.peer.close();
            self.to_server.take();
            if let Some(s) = self.server.take() {
                let _ = s.join();
            }
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("axio-acp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn reply(stop: Stop, content: Vec<Block>) -> Reply {
        Reply {
            stop,
            content,
            usage: Usage::default(),
        }
    }

    fn text(t: &str) -> Block {
        Block::Text { text: t.into() }
    }

    fn call(name: &str, input: Value) -> Block {
        Block::ToolCall {
            id: "t1".into(),
            name: name.into(),
            input,
        }
    }

    /// Calls `tool` for each prompt, then says "done".
    fn once(req: &Request, tool: Block) -> Reply {
        let answered = matches!(req.messages.last(), Some(Message::User { content })
            if matches!(content.last(), Some(Block::ToolResult { .. })));
        if !answered {
            reply(Stop::ToolUse, vec![tool])
        } else {
            reply(Stop::EndTurn, vec![text("done")])
        }
    }

    #[test]
    fn initialize_reports_version_and_capabilities() {
        let dir = temp("init");
        let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![]));
        let r = c.call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        let r = &r["result"];
        assert_eq!(r["protocolVersion"], 1);
        assert_eq!(r["agentCapabilities"]["loadSession"], true);
        assert_eq!(r["agentCapabilities"]["promptCapabilities"]["image"], true);
        assert_eq!(r["agentInfo"]["name"], "axio");
        let r = c.call("no/such", json!({}));
        assert_eq!(r["error"]["code"], NOT_FOUND);
    }

    #[test]
    fn a_prompt_streams_text_and_tool_calls_then_ends_the_turn() {
        let dir = temp("prompt");
        std::fs::write(dir.join("notes.txt"), "hello").unwrap();
        let mut c = Client::start(&dir, |req| {
            once(req, call("Read", json!({"file_path": "notes.txt"})))
        });
        let sid = c.new_session(&dir);
        assert!(valid_id(&sid), "{sid}");
        assert_eq!(c.updates("available_commands_update").len(), 1);
        let r = c.call(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "read it"}]}),
        );
        assert_eq!(r["result"]["stopReason"], "end_turn");
        let start = &c.updates("tool_call")[0];
        assert_eq!(start["kind"], "read");
        assert_eq!(start["status"], "in_progress");
        assert_eq!(start["title"], "Read notes.txt");
        assert_eq!(
            start["locations"][0]["path"],
            dir.join("notes.txt").display().to_string()
        );
        let end = &c.updates("tool_call_update")[0];
        assert_eq!(end["toolCallId"], start["toolCallId"]);
        assert_eq!(end["status"], "completed");
        assert!(
            end["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("hello")
        );
        let said = c.updates("agent_message_chunk");
        assert_eq!(said.last().unwrap()["content"]["text"], "done");
    }

    /// What the compaction requests of `compact_takes_a_focus_and_text_only`
    /// asked for.
    static SUMMARIES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    #[test]
    fn compact_takes_a_focus_and_text_only() {
        let dir = temp("compact");
        let mut c = Client::start(&dir, |req| {
            if req.system.contains("compaction") {
                SUMMARIES.lock().unwrap().push(req.messages[0].text());
                return reply(Stop::EndTurn, vec![text("<summary>old work</summary>")]);
            }
            reply(Stop::EndTurn, vec![text("ok")])
        });
        let sid = c.new_session(&dir);
        let prompt = |sid: &str, blocks: Value| json!({"sessionId": sid, "prompt": blocks});
        c.call(
            "session/prompt",
            prompt(&sid, json!([{"type": "text", "text": "start"}])),
        );
        let r = c.call(
            "session/prompt",
            prompt(
                &sid,
                json!([{"type": "text", "text": "/compact\nfocus on the parser"}]),
            ),
        );
        assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
        let asked = SUMMARIES.lock().unwrap().clone();
        assert_eq!(asked.len(), 1, "a newline separates the focus: {asked:?}");
        assert!(asked[0].contains("focus on the parser"), "{asked:?}");

        c.call(
            "session/prompt",
            prompt(&sid, json!([{"type": "text", "text": "more"}])),
        );
        let r = c.call(
            "session/prompt",
            prompt(
                &sid,
                json!([
                    {"type": "text", "text": "/compact keep this"},
                    {"type": "image", "mimeType": "image/png", "data": "iVBORw=="}
                ]),
            ),
        );
        let error = r["error"]["message"].as_str().unwrap_or_default();
        assert!(error.contains("/compact takes text only"), "{r}");
        assert_eq!(SUMMARIES.lock().unwrap().len(), 1, "nothing compacted");
    }

    #[test]
    fn replies_either_side_of_a_tool_call_stay_apart() {
        let dir = temp("gap");
        let mut c = Client::start(&dir, |req| {
            let mut r = once(req, call("Bash", json!({"command": "true"})));
            if r.stop == Stop::ToolUse {
                r.content.insert(0, text("Let me check:"));
            }
            r
        });
        let sid = c.new_session(&dir);
        c.call(
            "session/set_mode",
            json!({"sessionId": sid, "modeId": "bypassPermissions"}),
        );
        c.call(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}),
        );
        let said: String = c
            .updates("agent_message_chunk")
            .iter()
            .map(|u| u["content"]["text"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(said, "Let me check:\n\ndone");
    }

    #[test]
    fn a_saved_session_loads_and_replays() {
        let dir = temp("load");
        let sid = {
            let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![text("hi there")]));
            let sid = c.new_session(&dir);
            c.call(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": "hello"}]}),
            );
            sid
        };
        let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![]));
        let r = c.call(
            "session/load",
            json!({"sessionId": sid, "cwd": dir, "mcpServers": []}),
        );
        assert!(r.get("error").is_none(), "{r}");
        assert_eq!(r["result"]["modes"]["currentModeId"], "default");
        let user = c.updates("user_message_chunk");
        assert_eq!(user[0]["content"]["text"], "hello");
        assert_eq!(
            c.updates("agent_message_chunk")[0]["content"]["text"],
            "hi there"
        );
        let bad = c.call(
            "session/load",
            json!({"sessionId": "../etc", "cwd": dir, "mcpServers": []}),
        );
        assert_eq!(bad["error"]["code"], INVALID_PARAMS);
        let rel = c.call("session/new", json!({"cwd": "relative", "mcpServers": []}));
        assert_eq!(rel["error"]["code"], INVALID_PARAMS);
    }

    /// Says how many messages the request carried.
    fn count(req: &Request) -> Reply {
        reply(
            Stop::EndTurn,
            vec![text(&format!("saw {}", req.messages.len()))],
        )
    }

    /// What the model was told the user wrote mid-turn, if anything.
    fn steer_seen(req: &Request) -> Option<String> {
        req.messages.iter().find_map(|m| match m {
            Message::User { content } => content.iter().find_map(|b| match b {
                Block::Text { text } => text
                    .strip_prefix("[The user wrote this while you were working:]\n")
                    .map(str::to_string),
                _ => None,
            }),
            _ => None,
        })
    }

    #[test]
    fn a_message_sent_while_a_turn_runs_reaches_the_model_at_its_next_step() {
        let dir = temp("steer");
        std::fs::write(dir.join("notes.txt"), "hi").unwrap();
        // First a slow step that reads a file, then a reply saying what the
        // user wrote meanwhile.
        let script = |req: &Request| {
            let after_tool = req.messages.iter().any(|m| {
                matches!(m, Message::User { content } if content.iter().any(|b| matches!(b, Block::ToolResult { .. })))
            });
            if !after_tool {
                std::thread::sleep(Duration::from_millis(400));
                return reply(
                    Stop::ToolUse,
                    vec![call("read", json!({"file_path": "notes.txt"}))],
                );
            }
            reply(
                Stop::EndTurn,
                vec![text(&format!(
                    "steered: {}",
                    steer_seen(req).unwrap_or_default()
                ))],
            )
        };
        let mut c = Client::start(&dir, script);
        let init = c.call("initialize", json!({"protocolVersion": 1}));
        assert_eq!(
            init["result"]["agentCapabilities"]["_meta"]["axio"]["steer"],
            true
        );
        let sid = c.new_session(&dir);
        let steer = |c: &mut Client, session: &str, text: &str, id: Option<&str>| {
            let mut params = json!({"sessionId": session, "text": text});
            if let Some(id) = id {
                params["id"] = json!(id);
            }
            c.call("_axio/steer", params)
        };
        // Nothing runs yet: there is nothing to steer.
        assert!(steer(&mut c, &sid, "early", Some("s0"))["error"].is_object());

        c.send(
            json!({"jsonrpc": "2.0", "id": 500, "method": "session/prompt",
                      "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}}),
        );
        std::thread::sleep(Duration::from_millis(100));
        // An id is needed, to say which were not taken.
        assert!(steer(&mut c, &sid, "no id", None)["error"].is_object());
        let queued = steer(&mut c, &sid, "use the other file", Some("s1"));
        assert_eq!(queued["result"]["queued"], true, "{queued}");
        let done = c.wait("the prompt", |v| {
            v["id"] == 500 && v.get("method").is_none()
        });
        assert_eq!(done["result"]["stopReason"], "end_turn");
        assert_eq!(
            done["result"]["_meta"]["axio"]["unsteered"],
            json!([]),
            "{done}"
        );
        let said = c.updates("agent_message_chunk");
        assert_eq!(
            said.last().unwrap()["content"]["text"],
            "steered: use the other file"
        );
    }

    #[test]
    fn a_message_the_model_never_got_comes_back_with_the_turn() {
        let dir = temp("steer-left");
        // One slow answer and no tools: no next step to take it.
        let script = |_: &Request| {
            std::thread::sleep(Duration::from_millis(400));
            reply(Stop::EndTurn, vec![text("done")])
        };
        let mut c = Client::start(&dir, script);
        c.call("initialize", json!({"protocolVersion": 1}));
        let sid = c.new_session(&dir);
        c.send(
            json!({"jsonrpc": "2.0", "id": 600, "method": "session/prompt",
                      "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}}),
        );
        std::thread::sleep(Duration::from_millis(100));
        let left = c.call(
            "_axio/steer",
            json!({"sessionId": sid, "text": "and then this", "id": "s2"}),
        );
        assert_eq!(left["result"]["queued"], true);
        // Another session's turn is not this one.
        let other = c.call(
            "_axio/steer",
            json!({"sessionId": "other", "text": "x", "id": "s3"}),
        );
        assert!(other["error"].is_object());
        let done = c.wait("the prompt", |v| {
            v["id"] == 600 && v.get("method").is_none()
        });
        // Only the ids come back: the client keeps what it sent.
        assert_eq!(done["result"]["_meta"]["axio"]["unsteered"], json!(["s2"]));
        // Once the turn is over, it takes none.
        let late = c.call(
            "_axio/steer",
            json!({"sessionId": sid, "text": "late", "id": "s4"}),
        );
        assert!(late["error"].is_object());
    }

    #[test]
    fn a_client_takes_the_conversation_back_over_the_last_prompts() {
        let dir = temp("rewind");
        // The model says which of the person's messages it can see.
        let seen = |req: &Request| {
            let said: Vec<&str> = req
                .messages
                .iter()
                .filter_map(|m| match m {
                    Message::User { content } => content.iter().find_map(|b| match b {
                        Block::Text { text } => Some(text.as_str()),
                        _ => None,
                    }),
                    _ => None,
                })
                .collect();
            reply(Stop::EndTurn, vec![text(&said.join("|"))])
        };
        let prompt = |c: &mut Client, sid: &str, said: &str| {
            c.call(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": said}]}),
            );
            c.updates("agent_message_chunk").last().unwrap()["content"]["text"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let sid = {
            let mut c = Client::start(&dir, seen);
            let init = c.call("initialize", json!({"protocolVersion": 1}));
            assert_eq!(
                init["result"]["agentCapabilities"]["_meta"]["axio"]["rewind"],
                true
            );
            let sid = c.new_session(&dir);
            for said in ["one", "two", "three"] {
                prompt(&mut c, &sid, said);
            }
            let rewind = |c: &mut Client, n: i64| {
                c.call("_axio/rewind", json!({"sessionId": sid, "prompts": n}))
            };
            assert!(rewind(&mut c, 0)["error"].is_object(), "at least one");
            let too_far = rewind(&mut c, 4);
            assert!(
                too_far["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("3 of your messages"),
                "{too_far}"
            );
            let r = rewind(&mut c, 2);
            assert_eq!(r["result"]["prompts"], 1, "{r}");
            assert_eq!(prompt(&mut c, &sid, "four"), "one|four");
            sid
        };
        // The session says so too: loaded again, it has what was kept.
        let mut c = Client::start(&dir, seen);
        c.call(
            "session/load",
            json!({"sessionId": sid, "cwd": dir, "mcpServers": []}),
        );
        let replayed: Vec<Value> = c
            .updates("user_message_chunk")
            .iter()
            .map(|u| u["content"]["text"].clone())
            .collect();
        assert_eq!(replayed, ["one", "four"]);
        assert_eq!(prompt(&mut c, &sid, "five"), "one|four|five");
    }

    #[test]
    fn a_session_forks_into_another_folder_with_its_history() {
        let dir = temp("fork");
        let side = dir.join("side");
        std::fs::create_dir_all(&side).unwrap();
        let sid = {
            let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![text("hi there")]));
            let sid = c.new_session(&dir);
            c.call(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": "hello"}]}),
            );
            sid
        };
        let mut c = Client::start(&dir, count);
        let init = c.call("initialize", json!({"protocolVersion": 1}));
        assert!(init["result"]["agentCapabilities"]["sessionCapabilities"]["fork"].is_object());
        let r = c.call(
            "session/fork",
            json!({"sessionId": sid, "cwd": side, "mcpServers": []}),
        );
        assert!(r.get("error").is_none(), "{r}");
        let fork = r["result"]["sessionId"].as_str().unwrap().to_string();
        assert_ne!(fork, sid);
        assert!(
            c.updates("user_message_chunk").is_empty(),
            "a fork does not replay"
        );
        c.call(
            "session/prompt",
            json!({"sessionId": fork, "prompt": [{"type": "text", "text": "and then?"}]}),
        );
        assert_eq!(
            c.updates("agent_message_chunk").last().unwrap()["content"]["text"],
            "saw 3",
            "the fork's first prompt carries the parent's turn"
        );
        // The parent goes on as it was.
        let parent = crate::session::dir_for(&dir, &dir).join(format!("{sid}.jsonl"));
        let kept = std::fs::read_to_string(parent).unwrap();
        assert!(!kept.contains("and then?"), "{kept}");
        let missing = c.call(
            "session/fork",
            json!({"sessionId": "no-such-session", "cwd": side, "mcpServers": []}),
        );
        assert_eq!(missing["error"]["code"], INVALID_PARAMS);
    }

    fn costly(_: &Request) -> Reply {
        Reply {
            stop: Stop::EndTurn,
            content: vec![text("ok")],
            usage: Usage {
                input: 100,
                output: 20,
                cache_read: 30,
                ..Usage::default()
            },
        }
    }

    #[test]
    fn a_turn_ends_with_what_fills_the_context() {
        let dir = temp("parts");
        let mut c = Client::start(&dir, costly);
        let sid = c.new_session(&dir);
        c.call(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}),
        );
        let last = c.updates("usage_update").last().unwrap().clone();
        let context = &last["_meta"]["axio"]["context"];
        let labels: Vec<&str> = context["parts"]
            .as_array()
            .unwrap_or_else(|| panic!("{last:#}"))
            .iter()
            .map(|p| p["label"].as_str().unwrap())
            .collect();
        assert!(labels.contains(&"Built-in tools"), "{labels:?}");
        assert!(labels.contains(&"Messages"), "{labels:?}");
        assert!(context["parts"][0]["tokens"].as_u64().unwrap() > 0);
        assert_eq!(context["loadedTools"], json!([]));
        assert_eq!(last["used"], 150);
        assert_eq!(last["cost"]["currency"], "USD");
    }

    #[test]
    fn a_turn_reports_its_context_and_the_sessions_tokens() {
        let dir = temp("usage");
        let mut c = Client::start(&dir, costly);
        let sid = c.new_session(&dir);
        let ask = |c: &mut Client| {
            c.call(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}),
            )
        };
        let first = ask(&mut c);
        let used = c.updates("usage_update");
        assert_eq!(used.last().unwrap()["used"], 150);
        assert_eq!(
            used.last().unwrap()["size"],
            Model::parse("anthropic/claude-opus-5-5").context_window()
        );
        let usage = &first["result"]["usage"];
        assert_eq!(
            (
                usage["totalTokens"].as_u64(),
                usage["inputTokens"].as_u64(),
                usage["outputTokens"].as_u64()
            ),
            (Some(150), Some(130), Some(20))
        );
        assert_eq!(usage["cachedReadTokens"], 30);
        // Totals run on across the session's turns.
        // What it cost, priced as the terminal prices it, running on too.
        let cost = |c: &Client| c.updates("usage_update").last().unwrap()["cost"].clone();
        assert_eq!(cost(&c)["currency"], "USD");
        let amount = |c: &Client| cost(c)["amount"].as_f64().unwrap();
        assert!((amount(&c) - 0.000806).abs() < 1e-12, "{}", amount(&c));
        let second = ask(&mut c);
        assert_eq!(second["result"]["usage"]["totalTokens"], 300);
        assert!((amount(&c) - 0.001612).abs() < 1e-12, "{}", amount(&c));
    }

    fn write_call(_: &Request) -> Block {
        call("Write", json!({"file_path": "out.txt", "content": "new"}))
    }

    /// Answers the next permission request with option `choice`.
    fn answer(c: &Client, nth: usize, choice: Option<&str>) -> Value {
        let ask = c.wait("permission request", |v| {
            v["method"] == "session/request_permission" && v["id"] == nth as u64
        });
        let outcome = match choice {
            Some(o) => json!({"outcome": "selected", "optionId": o}),
            None => json!({"outcome": "cancelled"}),
        };
        c.send(json!({"jsonrpc": "2.0", "id": ask["id"], "result": {"outcome": outcome}}));
        ask
    }

    #[test]
    fn writes_ask_the_client_and_follow_its_answer() {
        let dir = temp("permission");
        std::fs::write(dir.join("out.txt"), "old").unwrap();
        let mut c = Client::start(&dir, |req| once(req, write_call(req)));
        let sid = c.new_session(&dir);
        let prompt = json!({"sessionId": sid, "prompt": [{"type": "text", "text": "write"}]});
        c.next += 1;
        c.send(
            json!({"jsonrpc": "2.0", "id": c.next, "method": "session/prompt", "params": prompt}),
        );
        let ask = answer(&c, 1, Some("2"));
        let opts = &ask["params"]["options"];
        let kinds: Vec<&str> = opts
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
        let id = c.next;
        let done = c.wait("prompt result", |v| {
            v["id"] == id && v.get("method").is_none()
        });
        assert_eq!(done["result"]["stopReason"], "end_turn");
        assert_eq!(std::fs::read_to_string(dir.join("out.txt")).unwrap(), "old");
        let shown = &c.updates("tool_call")[0];
        assert_eq!(shown["status"], "pending");
        assert_eq!(shown["toolCallId"], ask["params"]["toolCall"]["toolCallId"]);
        // The question comes with what a yes would do, not only its words.
        assert_eq!(shown["kind"], "edit");
        assert_eq!(shown["rawInput"]["content"], "new");
        assert_eq!(shown["content"][0]["type"], "diff");
        assert_eq!(shown["content"][0]["oldText"], "old");
        assert_eq!(shown["content"][0]["newText"], "new");
        assert!(
            shown["locations"][0]["path"]
                .as_str()
                .unwrap()
                .ends_with("out.txt")
        );
        let failed = c.updates("tool_call_update");
        assert_eq!(failed.last().unwrap()["status"], "failed");

        // Yes, and accept edits: the file changes, the mode moves.
        c.next += 1;
        c.send(
            json!({"jsonrpc": "2.0", "id": c.next, "method": "session/prompt", "params": prompt}),
        );
        answer(&c, 2, Some("1"));
        let id = c.next;
        c.wait("prompt result", |v| {
            v["id"] == id && v.get("method").is_none()
        });
        assert_eq!(std::fs::read_to_string(dir.join("out.txt")).unwrap(), "new");
        let diff = c
            .updates("tool_call_update")
            .into_iter()
            .find(|u| u["status"] == "in_progress")
            .unwrap();
        assert_eq!(diff["content"][0]["type"], "diff");
        assert_eq!(diff["content"][0]["oldText"], "old");
        assert_eq!(diff["content"][0]["newText"], "new");
        let mode = c.updates("current_mode_update");
        assert_eq!(mode[0]["currentModeId"], "acceptEdits");
    }

    #[test]
    fn cancel_stops_a_waiting_prompt() {
        let dir = temp("cancel");
        let mut c = Client::start(&dir, |req| once(req, write_call(req)));
        let sid = c.new_session(&dir);
        c.next += 1;
        let id = c.next;
        c.send(
            json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
                      "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "w"}]}}),
        );
        c.wait("permission request", |v| {
            v["method"] == "session/request_permission"
        });
        c.send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}));
        let done = c.wait("prompt result", |v| {
            v["id"] == id && v.get("method").is_none()
        });
        assert_eq!(done["result"]["stopReason"], "cancelled");
        assert!(!dir.join("out.txt").exists());
        // The next prompt runs normally.
        let r = c.call(
            "session/set_mode",
            json!({"sessionId": sid, "modeId": "bypassPermissions"}),
        );
        assert!(r.get("error").is_none(), "{r}");
        let r = c.call(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "again"}]}),
        );
        assert_eq!(r["result"]["stopReason"], "end_turn");
        assert!(dir.join("out.txt").exists(), "{:#?}", c.lines());
    }

    #[test]
    fn ultra_is_its_own_option_on_models_that_list_it() {
        let dir = temp("ultra");
        let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![]));
        crate::provider::learn(
            "chatgpt/gpt-ultra-acp",
            crate::provider::Info {
                efforts: vec!["low".into(), "high".into(), "ultra".into()],
                notes: vec!["quick".into(), "deep".into(), "the most reasoning".into()],
                ..Default::default()
            },
        );
        let r = c.call("session/new", json!({"cwd": dir, "mcpServers": []}));
        let sid = r["result"]["sessionId"].clone();
        let set = |c: &mut Client, key: &str, value: &str| {
            c.call(
                "session/set_config_option",
                json!({"sessionId": sid, "configId": key, "value": value}),
            )
        };
        let option = |r: &Value, id: &str| -> Option<Value> {
            let all = r["result"]["configOptions"].as_array()?;
            all.iter().find(|o| o["id"] == id).cloned()
        };
        let values = |o: &Value| -> Vec<String> {
            let all = o["options"].as_array().unwrap();
            all.iter()
                .map(|v| v["value"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(option(&r, "ultra").is_none(), "the first model has none");
        assert_eq!(set(&mut c, "ultra", "on")["error"]["code"], INVALID_PARAMS);

        let r = set(&mut c, "model", "chatgpt/gpt-ultra-acp");
        assert_eq!(values(&option(&r, "effort").unwrap()), ["low", "high"]);
        let ultra = option(&r, "ultra").unwrap();
        assert_eq!(ultra["currentValue"], "off");
        assert_eq!(values(&ultra), ["off", "on"]);
        assert_eq!(ultra["description"], "the most reasoning");
        let r = set(&mut c, "ultra", "on");
        assert_eq!(option(&r, "ultra").unwrap()["currentValue"], "on");
        // A client that still sends ultra as a level gets the switch, and
        // the level stays what it was.
        set(&mut c, "ultra", "off");
        let level = option(&r, "effort").unwrap()["currentValue"].clone();
        let r = set(&mut c, "effort", "ultra");
        assert_eq!(option(&r, "ultra").unwrap()["currentValue"], "on");
        assert_eq!(option(&r, "effort").unwrap()["currentValue"], level);
        assert_eq!(
            set(&mut c, "ultra", "maybe")["error"]["code"],
            INVALID_PARAMS
        );
        // Leaving the model turns it off, so coming back does not turn it
        // on unasked.
        set(&mut c, "model", "openai/gpt-test");
        let r = set(&mut c, "model", "chatgpt/gpt-ultra-acp");
        assert_eq!(option(&r, "ultra").unwrap()["currentValue"], "off");
    }

    #[test]
    fn config_options_set_model_effort_and_mode() {
        let dir = temp("config");
        let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![]));
        let r = c.call("session/new", json!({"cwd": dir, "mcpServers": []}));
        let sid = r["result"]["sessionId"].clone();
        let ids: Vec<&str> = r["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["model", "effort", "mode"]);
        // A mode says what it does on the option a client draws, as it
        // does in `modes`.
        let modes = &r["result"]["configOptions"][2]["options"];
        assert_eq!(
            modes[0]["description"],
            "Ask before changing files or running commands"
        );
        assert_eq!(modes[3]["description"], "Never ask");
        let set = |c: &mut Client, key: &str, value: &str| {
            c.call(
                "session/set_config_option",
                json!({"sessionId": sid, "configId": key, "value": value}),
            )
        };
        let r = set(&mut c, "effort", "low");
        let effort = &r["result"]["configOptions"][1];
        assert_eq!(effort["currentValue"], "low");
        assert_eq!(
            set(&mut c, "effort", "ludicrous")["error"]["code"],
            INVALID_PARAMS
        );
        let r = set(&mut c, "mode", "plan");
        assert_eq!(r["result"]["configOptions"][2]["currentValue"], "plan");
        let r = set(&mut c, "model", "openai/gpt-test");
        assert_eq!(
            r["result"]["configOptions"][0]["currentValue"],
            "openai/gpt-test"
        );
        assert_eq!(
            set(&mut c, "colour", "red")["error"]["code"],
            INVALID_PARAMS
        );
        c.send(json!({"method": "_axio/models", "params": {"models": ["anthropic/a", "openai/gpt-test"]}}));
        let pushed = c.wait("model list", |v| {
            v["params"]["update"]["sessionUpdate"] == "config_option_update"
        });
        let values: Vec<&str> = pushed["params"]["update"]["configOptions"][0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap())
            .collect();
        assert_eq!(values, ["openai/gpt-test", "anthropic/a"]);
    }

    #[test]
    fn options_before_a_session_wait_for_the_model_list() {
        let dir = temp("preview");
        let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![]));
        c.send(
            json!({"jsonrpc": "2.0", "id": 90, "method": "_axio/options", "params": {"cwd": dir}}),
        );
        c.call("session/list", json!({"cwd": dir}));
        assert!(!c.lines().iter().any(|v| v["id"] == 90), "{:#?}", c.lines());
        c.send(json!({"method": "_axio/models", "params": {"models": ["openai/gpt-test"]}}));
        let r = c.wait("options", |v| v["id"] == 90);
        let values: Vec<&str> = r["result"]["configOptions"][0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap())
            .collect();
        assert_eq!(values, ["anthropic/claude-opus-5-5", "openai/gpt-test"]);
        assert_eq!(r["result"]["configOptions"][2]["currentValue"], "default");
        // Once the list is in, the answer comes at once.
        let again = c.call("_axio/options", json!({"cwd": dir}));
        assert_eq!(
            again["result"]["configOptions"],
            r["result"]["configOptions"]
        );
        assert_eq!(
            c.call("_axio/options", json!({"cwd": "relative"}))["error"]["code"],
            INVALID_PARAMS
        );
        assert!(!dir.join("sessions").exists());
    }

    #[test]
    fn multi_edit_preview_shows_each_replacement_for_large_files() {
        let dir = temp("large-batch");
        let path = dir.join("notes.txt");
        let mut original = vec![b'x'; DIFF_FILE_LIMIT as usize + 1];
        original[..3].copy_from_slice(b"one");
        std::fs::write(&path, original).unwrap();
        let input = json!({"file_path": "notes.txt", "edits": [
            {"old_string": "one", "new_string": "two"},
            {"old_string": "two", "new_string": "three"},
        ]});
        let (_, content) = preview("Edit", &input, &dir, &mut disk_text);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            content,
            json!([
                {"type": "diff", "path": path, "oldText": "one", "newText": "two"},
                {"type": "diff", "path": path, "oldText": "two", "newText": "three"},
            ])
        );
    }

    #[cfg(unix)]
    #[test]
    fn multi_edit_preview_keeps_the_clients_path_under_a_symlinked_cwd() {
        let dir = temp("aliased-batch");
        let project = dir.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("notes.txt"), "on disk").unwrap();
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(project, &alias).unwrap();
        let path = alias.join("notes.txt");
        let input = json!({"file_path": "notes.txt", "edits": [
            {"old_string": "unsaved", "new_string": "updated"},
        ]});
        let mut reads = Vec::new();
        let (locations, content) = preview("Edit", &input, &alias, &mut |p| {
            reads.push(p.to_path_buf());
            Some("unsaved buffer".into())
        });
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(reads.as_slice(), std::slice::from_ref(&path));
        assert_eq!(locations, json!([{"path": path}]));
        assert_eq!(
            content,
            json!([
                {"type": "diff", "path": path, "oldText": "unsaved buffer", "newText": "updated buffer"},
            ])
        );
    }

    #[test]
    fn files_go_through_an_editor_that_offers_them() {
        let dir = temp("clientfs");
        std::fs::write(dir.join("notes.txt"), "ON DISK").unwrap();
        let mut c = Client::start(&dir, |req| {
            let tool = match req.messages.len() {
                1 => call("Read", json!({"file_path": "notes.txt"})),
                3 => call(
                    "Write",
                    json!({"file_path": "out.txt", "content": "via editor"}),
                ),
                5 => call(
                    "Edit",
                    json!({"file_path": "notes.txt", "old_string": "UNSAVED", "new_string": "EDITED"}),
                ),
                _ => return reply(Stop::EndTurn, vec![text("done")]),
            };
            reply(Stop::ToolUse, vec![tool])
        });
        c.call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities":
                   {"fs": {"readTextFile": true, "writeTextFile": true}}}),
        );
        let sid = c.new_session(&dir);
        c.call(
            "session/set_mode",
            json!({"sessionId": sid, "modeId": "bypassPermissions"}),
        );
        c.next += 1;
        let id = c.next;
        c.send(
            json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
                      "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}}),
        );
        // Answer every file request as an editor would, until the turn ends.
        let mut answered = Vec::new();
        let mut writes = Vec::new();
        let done = loop {
            for v in c.lines() {
                let m = v["method"].as_str().unwrap_or("");
                if !m.starts_with("fs/") || answered.contains(&v["id"]) {
                    continue;
                }
                answered.push(v["id"].clone());
                assert_eq!(v["params"]["sessionId"], sid.as_str());
                let result = if m == "fs/read_text_file" {
                    json!({"content": "UNSAVED BUFFER"})
                } else {
                    writes.push(v["params"]["content"].clone());
                    json!({})
                };
                c.send(json!({"jsonrpc": "2.0", "id": v["id"], "result": result}));
            }
            let finished = |v: &Value| v["id"] == id && v.get("method").is_none();
            if let Some(r) = c.lines().into_iter().find(finished) {
                break r;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(writes, [json!("via editor"), json!("EDITED BUFFER")]);
        assert_eq!(done["result"]["stopReason"], "end_turn");
        let edit = c
            .updates("tool_call")
            .into_iter()
            .find(|u| u["title"] == "Edit notes.txt")
            .unwrap();
        assert_eq!(
            edit["content"][0]["oldText"], "UNSAVED BUFFER",
            "diff from the buffer"
        );
        let shown = c
            .updates("tool_call_update")
            .into_iter()
            .find(|u| u["status"] == "completed")
            .unwrap();
        assert!(
            shown["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("UNSAVED BUFFER")
        );
        assert!(!dir.join("out.txt").exists(), "the editor writes, not axio");
        assert_eq!(
            std::fs::read_to_string(dir.join("notes.txt")).unwrap(),
            "ON DISK"
        );
    }

    #[test]
    fn without_editor_files_axio_uses_the_disk() {
        let dir = temp("diskfs");
        std::fs::write(dir.join("notes.txt"), "ON DISK").unwrap();
        let mut c = Client::start(&dir, |req| {
            once(req, call("Read", json!({"file_path": "notes.txt"})))
        });
        c.call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        let sid = c.new_session(&dir);
        c.call(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}),
        );
        let shown = &c.updates("tool_call_update")[0];
        assert!(
            shown["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("ON DISK")
        );
        assert!(c.lines().iter().all(|v| v["method"] != "fs/read_text_file"));
    }

    #[test]
    fn sessions_list_newest_first() {
        let dir = temp("list");
        let mut c = Client::start(&dir, |_| reply(Stop::EndTurn, vec![text("ok")]));
        let r = c.call("initialize", json!({"protocolVersion": 1}));
        assert!(r["result"]["agentCapabilities"]["sessionCapabilities"]["list"].is_object());
        let first = c.new_session(&dir);
        c.call(
            "session/prompt",
            json!({"sessionId": first, "prompt": [{"type": "text", "text": "first task\nmore"}]}),
        );
        std::thread::sleep(Duration::from_millis(20));
        let second = c.new_session(&dir);
        c.call(
            "session/prompt",
            json!({"sessionId": second, "prompt": [{"type": "text", "text": "second task"}]}),
        );
        let r = c.call("session/list", json!({"cwd": dir}));
        let rows = r["result"]["sessions"].as_array().unwrap();
        let ids: Vec<&str> = rows
            .iter()
            .map(|s| s["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [second.as_str(), first.as_str()]);
        assert_eq!(rows[1]["title"], "first task");
        assert_eq!(rows[1]["cwd"], dir.display().to_string());
        let at = rows[0]["updatedAt"].as_str().unwrap();
        assert!(
            at.len() == 20 && at.ends_with('Z') && at.contains('T'),
            "{at}"
        );
        let all = c.call("session/list", json!({}));
        assert_eq!(all["result"]["sessions"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn client_mcp_servers_become_mcp_json() {
        let doc = mcp_doc(&json!([
            {"name": "files", "command": "/bin/fs", "args": ["-v"],
             "env": [{"name": "TOKEN", "value": "x"}]},
            {"type": "http", "name": "web", "url": "https://e.test/mcp",
             "headers": [{"name": "Authorization", "value": "Bearer y"}]}
        ]));
        assert_eq!(
            doc,
            json!({"mcpServers": {
                "files": {"command": "/bin/fs", "args": ["-v"], "env": {"TOKEN": "x"}},
                "web": {"type": "http", "url": "https://e.test/mcp",
                        "headers": {"Authorization": "Bearer y"}}
            }})
        );
    }

    #[test]
    fn prompt_blocks_become_text_mentions_and_attachments() {
        let (text, attached) = content(&json!([
            {"type": "text", "text": "look at"},
            {"type": "resource_link", "uri": "file:///w/my%20file.rs", "name": "my file.rs"},
            {"type": "text", "text": "and this"},
            {"type": "resource", "resource": {"uri": "file:///w/a.rs", "text": "fn a() {}"}},
            {"type": "image", "mimeType": "image/png", "data": "AAAA"},
            {"type": "audio", "mimeType": "audio/wav", "data": "AAAA"}
        ]));
        assert_eq!(text, "look at @\"/w/my file.rs\" and this");
        assert_eq!(attached.len(), 2);
        assert!(matches!(&attached[0], Block::Text { text } if text.contains("fn a() {}")));
        assert!(
            matches!(&attached[1], Block::Image { media_type, .. } if media_type == "image/png")
        );
    }
}
