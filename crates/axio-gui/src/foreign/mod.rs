//! Read-only Claude Code and Codex transcripts, and a redacted Markdown export.
//!
//! Nothing here writes Axio's session store, and nothing here is called when
//! the app starts. The types stay free of GPUI so a later screen can render
//! them, or not.

mod claude;
mod codex;
mod discover;
mod export;
mod io;

#[cfg(test)]
mod review;

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub use claude::read as read_claude;
pub use codex::read as read_codex;
pub use discover::discover;
pub use export::markdown;

/// Which harness wrote the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    ClaudeCode,
    Codex,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::ClaudeCode => "claude-code",
            Source::Codex => "codex",
        }
    }
}

/// How far a reader will go. Past either cap it stops and reports the cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: u64,
    pub max_records: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 32 * 1024 * 1024,
            max_records: 100_000,
        }
    }
}

/// Records that were not kept, and why.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    pub malformed: u64,
    pub truncated: u64,
    pub duplicate: u64,
}

/// A record or content type this reader does not turn into a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsupported {
    pub kind: String,
    pub count: u64,
}

/// One step of a foreign transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    User {
        text: String,
        timestamp: Option<String>,
    },
    Assistant {
        text: String,
        timestamp: Option<String>,
    },
    Thinking {
        text: String,
        timestamp: Option<String>,
    },
    Tool(ToolCall),
    /// A result that arrived after other messages, kept where it arrived.
    ToolResult(ToolResult),
}

/// A tool call and, when nothing came between them, its result.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
    /// `None` while no result was logged, as for an interrupted call.
    pub output: Option<String>,
    pub is_error: bool,
    pub timestamp: Option<String>,
}

/// The result of the call with the same `id`, logged later in the session.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub output: String,
    pub is_error: bool,
    pub timestamp: Option<String>,
}

/// A foreign session, read from one file.
#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    pub source: Source,
    pub path: PathBuf,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub started: Option<String>,
    pub messages: Vec<Message>,
    pub skipped: Skipped,
    pub unsupported: Vec<Unsupported>,
    /// The byte or record cap stopped the read before the file ended.
    pub capped: bool,
    /// How many records were kept when the record cap stopped the read.
    pub records: Option<usize>,
    /// Messages from a side conversation (a Claude Code sub-agent), in order.
    pub sidechains: Vec<Sidechain>,
}

/// Marks `messages[message]` as part of a side conversation, not the main one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sidechain {
    pub message: usize,
    pub agent: Option<String>,
}

/// A session found from its name, file metadata, and a short header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub source: Source,
    pub path: PathBuf,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub started: Option<String>,
    pub bytes: u64,
    pub modified: Option<std::time::SystemTime>,
}

impl Transcript {
    pub(crate) fn empty(source: Source, path: &Path) -> Self {
        Self {
            source,
            path: path.to_path_buf(),
            title: None,
            cwd: None,
            model: None,
            started: None,
            messages: Vec::new(),
            skipped: Skipped::default(),
            unsupported: Vec::new(),
            capped: false,
            records: None,
            sidechains: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextKind {
    User,
    Assistant,
    Thinking,
}

/// Which of Codex's two records of the same turn a text came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Projection {
    /// A UI event (`event_msg`), or the only copy for Claude Code.
    Event,
    /// A model item (`response_item`).
    Item,
}

pub(crate) struct Builder {
    pub transcript: Transcript,
    lines: HashSet<String>,
    ids: HashSet<String>,
    /// Texts of this turn not yet paired with their copy from the other
    /// projection. A text pairs with exactly one copy; two candidates are
    /// ambiguous, so neither is dropped.
    events: Vec<(TextKind, String)>,
    items: Vec<(TextKind, String)>,
    /// Call id to the message that holds its result (or will).
    calls: HashMap<String, usize>,
    results: HashMap<String, usize>,
    notes: HashMap<String, u64>,
    /// The agent of the side conversation the current record belongs to.
    side: Option<Option<String>>,
}

impl Builder {
    pub(crate) fn new(source: Source, path: &Path, loaded: &io::Loaded) -> Self {
        let mut transcript = Transcript::empty(source, path);
        transcript.skipped = loaded.skipped;
        transcript.capped = loaded.capped;
        transcript.records = loaded.records;
        Self {
            transcript,
            lines: HashSet::new(),
            ids: HashSet::new(),
            events: Vec::new(),
            items: Vec::new(),
            calls: HashMap::new(),
            results: HashMap::new(),
            notes: HashMap::new(),
            side: None,
        }
    }

    /// A turn boundary. Texts never pair across turns.
    pub(crate) fn next_turn(&mut self) {
        self.events.clear();
        self.items.clear();
    }

    /// `Some(agent)` while reading a side conversation.
    pub(crate) fn set_side(&mut self, side: Option<Option<String>>) {
        self.side = side;
    }

    /// `false` when this exact line was already read.
    pub(crate) fn observe_line(&mut self, line: &str) -> bool {
        self.lines.insert(line.to_string())
    }

    /// `false` when this identity (a Claude uuid, or a Codex ordinal) repeated.
    pub(crate) fn observe_id(&mut self, id: &str) -> bool {
        id.is_empty() || self.ids.insert(id.to_string())
    }

    pub(crate) fn duplicate(&mut self) {
        self.transcript.skipped.duplicate += 1;
    }

    pub(crate) fn malformed(&mut self) {
        self.transcript.skipped.malformed += 1;
    }

    pub(crate) fn note(&mut self, kind: &str) {
        *self.notes.entry(note_kind(kind)).or_insert(0) += 1;
    }

    pub(crate) fn notes_from(&mut self, kinds: Vec<String>) {
        for kind in kinds {
            self.note(&kind);
        }
    }

    pub(crate) fn add_text(
        &mut self,
        from: Projection,
        kind: TextKind,
        text: &str,
        timestamp: Option<String>,
    ) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let other = match from {
            Projection::Event => &mut self.items,
            Projection::Item => &mut self.events,
        };
        let mut same = other
            .iter()
            .enumerate()
            .filter(|(_, (seen, body))| *seen == kind && body == text)
            .map(|(at, _)| at);
        if let (Some(at), None) = (same.next(), same.next()) {
            other.remove(at);
            self.duplicate();
            return;
        }
        let mine = match from {
            Projection::Event => &mut self.events,
            Projection::Item => &mut self.items,
        };
        mine.push((kind, text.to_string()));
        let text = text.to_string();
        self.push(match kind {
            TextKind::User => Message::User { text, timestamp },
            TextKind::Assistant => Message::Assistant { text, timestamp },
            TextKind::Thinking => Message::Thinking { text, timestamp },
        });
    }

    /// A second record of a known call (another projection of it) is a duplicate.
    pub(crate) fn begin_tool(
        &mut self,
        id: Option<String>,
        name: String,
        input: Value,
        timestamp: Option<String>,
    ) {
        let id = id.unwrap_or_default();
        if !id.is_empty() && self.calls.contains_key(&id) {
            self.duplicate();
            return;
        }
        if !id.is_empty() {
            self.calls
                .insert(id.clone(), self.transcript.messages.len());
        }
        self.push(Message::Tool(ToolCall {
            id,
            name,
            input,
            output: None,
            is_error: false,
            timestamp,
        }));
    }

    /// Joins the call when nothing was logged after it; otherwise the result
    /// stays where it was logged. Every completion of one call id merges into
    /// one result, and a failure wins over a plain output whichever comes
    /// first. `input` is the call as the completion records it, used when the
    /// call itself was not logged.
    pub(crate) fn finish_tool(&mut self, done: Done) {
        let Done {
            id,
            name,
            input,
            output,
            is_error,
            timestamp,
        } = done;
        if let Some(&at) = self.results.get(&id).filter(|_| !id.is_empty()) {
            self.merge(at, output, is_error);
            return;
        }
        let call = self.calls.get(&id).copied().filter(|_| !id.is_empty());
        let last = self.transcript.messages.len().checked_sub(1);
        if let Some(at) = call
            && Some(at) == last
            && let Some(Message::Tool(call)) = self.transcript.messages.get_mut(at)
        {
            call.output = Some(output);
            call.is_error = is_error;
            self.results.insert(id, at);
            return;
        }
        if !id.is_empty() {
            self.results
                .insert(id.clone(), self.transcript.messages.len());
        }
        if call.is_none()
            && let Some(input) = input
        {
            if !id.is_empty() {
                self.calls
                    .insert(id.clone(), self.transcript.messages.len());
            }
            self.push(Message::Tool(ToolCall {
                id,
                name: name.unwrap_or_else(|| "tool".into()),
                input,
                output: Some(output),
                is_error,
                timestamp,
            }));
            return;
        }
        let name = name
            .or_else(|| call.and_then(|at| self.tool_name(at)))
            .unwrap_or_else(|| "tool".into());
        self.push(Message::ToolResult(ToolResult {
            id,
            name,
            output,
            is_error,
            timestamp,
        }));
    }

    fn merge(&mut self, at: usize, output: String, is_error: bool) {
        let (slot, failed) = match self.transcript.messages.get_mut(at) {
            Some(Message::Tool(call)) => (call.output.get_or_insert_default(), &mut call.is_error),
            Some(Message::ToolResult(result)) => (&mut result.output, &mut result.is_error),
            _ => return,
        };
        if is_error && !*failed {
            *slot = output;
            *failed = true;
        } else {
            self.transcript.skipped.duplicate += 1;
        }
    }

    fn tool_name(&self, at: usize) -> Option<String> {
        match self.transcript.messages.get(at) {
            Some(Message::Tool(call)) => Some(call.name.clone()),
            _ => None,
        }
    }

    fn push(&mut self, message: Message) {
        if let Some(agent) = &self.side {
            self.transcript.sidechains.push(Sidechain {
                message: self.transcript.messages.len(),
                agent: agent.clone(),
            });
        }
        self.transcript.messages.push(message);
    }

    pub(crate) fn finish(mut self) -> Transcript {
        let mut unsupported: Vec<_> = self
            .notes
            .into_iter()
            .map(|(kind, count)| Unsupported { kind, count })
            .collect();
        unsupported.sort_by(|a, b| a.kind.cmp(&b.kind));
        self.transcript.unsupported = unsupported;
        self.transcript
    }
}

/// A tool completion as a reader decoded it.
pub(crate) struct Done {
    pub id: String,
    pub name: Option<String>,
    pub input: Option<Value>,
    pub output: String,
    pub is_error: bool,
    pub timestamp: Option<String>,
}

fn note_kind(raw: &str) -> String {
    // A type name is clipped, so it is redacted first like every clipped field.
    let raw = export::redact(raw);
    let kind: String = raw.chars().filter(|c| !c.is_control()).take(80).collect();
    if kind.is_empty() {
        "unknown".into()
    } else {
        kind
    }
}

/// Redacts before the 80-character clip, so a cut never keeps a key's prefix.
pub(crate) fn set_title(transcript: &mut Transcript, text: &str, replace: bool) {
    if !replace && transcript.title.is_some() {
        return;
    }
    let title = clip_title(&export::redact(text));
    if !title.is_empty() {
        transcript.title = Some(title);
    }
}

pub(crate) fn clip_title(text: &str) -> String {
    let line = text.lines().find(|line| !line.trim().is_empty());
    let line = line.unwrap_or("").trim();
    let mut chars = line.chars();
    let clipped: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        format!("{clipped}…")
    } else {
        clipped
    }
}

/// Text and markers from content blocks, decoded by type at every level.
/// Image, audio and file payloads become markers; their bytes are never
/// copied. A type this reader does not know is counted in `notes`.
pub(crate) fn render_content(value: &Value, notes: &mut Vec<String>) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| render_content(item, notes))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => render_block(value, notes),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn render_block(block: &Value, notes: &mut Vec<String>) -> String {
    let text = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or("");
    match block.get("type").and_then(Value::as_str) {
        Some("text" | "Text" | "input_text" | "output_text") => text("text").into(),
        Some("thinking") => text("thinking").into(),
        Some("image" | "input_image" | "output_image" | "image_url" | "local_image") => {
            "[image]".into()
        }
        Some("audio" | "input_audio" | "file" | "input_file" | "document" | "attachment") => {
            "[attachment]".into()
        }
        Some("tool_result") => block
            .get("content")
            .map(|inner| render_content(inner, notes))
            .unwrap_or_default(),
        Some(other) => {
            notes.push(format!("content/{other}"));
            ["content", "nested", "item"]
                .iter()
                .filter_map(|key| block.get(*key))
                .filter(|inner| inner.is_array() || inner.is_object())
                .map(|inner| render_content(inner, notes))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        None => match block.get("text").and_then(Value::as_str) {
            Some(text) => text.into(),
            None => {
                notes.push("content/unknown".into());
                String::new()
            }
        },
    }
}

/// A tool result in any of the shapes the logs use: plain text, content
/// blocks, an MCP `CallToolResult`, or a `{"Ok": ..}` / `{"Err": ..}` wrapper.
/// The flag is `true` for `Err` and for an MCP result marked `isError`.
pub(crate) fn tool_output(value: &Value, notes: &mut Vec<String>) -> (String, bool) {
    let Value::Object(map) = value else {
        return (render_content(value, notes), false);
    };
    if let Some(err) = map.get("Err") {
        return (tool_output(err, notes).0, true);
    }
    if let Some(ok) = map.get("Ok") {
        return tool_output(ok, notes);
    }
    let flagged = ["isError", "is_error"]
        .iter()
        .any(|key| map.get(*key).and_then(Value::as_bool) == Some(true));
    if let Some(content) = map.get("content") {
        return (render_content(content, notes), flagged);
    }
    if map.contains_key("type") || map.contains_key("text") {
        return (render_block(value, notes), flagged);
    }
    // A structured result with no content blocks is shown as its JSON.
    (value.to_string(), flagged)
}

pub(crate) fn fill_started(slot: &mut Option<String>, value: &Value) {
    if slot.is_none() {
        *slot = timestamp(value);
    }
}

pub(crate) fn timestamp(value: &Value) -> Option<String> {
    stamp(value.get("timestamp")).or_else(|| {
        value
            .get("payload")
            .and_then(|payload| stamp(payload.get("timestamp")))
    })
}

fn stamp(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

pub(crate) fn json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
pub(crate) use support::{Temp, link_dir, link_file};

#[cfg(test)]
mod support {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    pub struct Temp {
        pub path: PathBuf,
    }

    impl Temp {
        pub fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("axio-foreign-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        pub fn file(&self, rel: &str, body: &str) -> PathBuf {
            let path = self.path.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, body).unwrap();
            path
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    pub fn link_file(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(target, link).unwrap();
    }

    pub fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(target, link).unwrap();
    }
}
