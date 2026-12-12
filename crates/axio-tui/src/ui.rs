//! The interactive terminal: streamed markdown on stdout, and on stderr a
//! spinner with elapsed time while the model or a tool works, a short header
//! for each tool call and a compact summary of its result.

use crate::markdown::Markdown;
use crate::message::Message;
use crate::provider::{Stop, Usage};
use crate::term;
use axio_core::front_end::{Event, FrontEnd, InputWake, Permission};
use serde_json::Value;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// The pure text helpers live in the core; the binary keeps their old paths.
use axio_core::text::clip;
use axio_core::text::turn::{self, Shown, Style, ToolCall};
pub use axio_core::text::{short_path, tokens, tool_title};

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
pub const DIM: &str = "\x1b[2m";

/// Live output speed for the spinner. The same floor as
/// [`axio_core::agent::Speed::rate`]: too little output is not a speed.
/// Whether to show it is `Term::live_speed`, not an argument here.
pub fn live_speed_mark(tokens: u64, secs: f64) -> Option<String> {
    if tokens < 20 || secs < 0.2 {
        return None;
    }
    Some(format!("{:.0} tok/s", tokens as f64 / secs))
}

/// Speed of streaming replies only. Each pair is one reply's output tokens
/// and the seconds from its first token to its end. A tool between replies
/// is not a pair, so it cannot pull the rate down.
pub fn reply_speed(replies: &[(u64, f64)]) -> Option<String> {
    let tokens = replies.iter().map(|(t, _)| *t).sum();
    let secs = replies.iter().map(|(_, s)| *s).sum();
    live_speed_mark(tokens, secs)
}

/// Summary of a run of read-only tools. A single call is not summarised:
/// it keeps the header it has today.
pub fn read_group_line(files: usize, searches: usize) -> String {
    if files + searches < 2 {
        return String::new();
    }
    let mut parts = Vec::new();
    if files > 0 {
        let s = if files == 1 { "" } else { "s" };
        parts.push(format!("read {files} file{s}"));
    }
    if searches > 0 {
        let s = if searches == 1 { "" } else { "s" };
        parts.push(format!("searched {searches} time{s}"));
    }
    parts.join(", ")
}

/// A successful Read, Grep or Glob joins a group. A failure or a refusal
/// is its own line.
pub fn joins_read_group(name: &str, ok: bool) -> bool {
    ok && note_read(name, 0, 0).is_some()
}

/// `Some((files, searches))` after counting `name`, when it is read-only.
fn note_read(name: &str, files: usize, searches: usize) -> Option<(usize, usize)> {
    match name {
        "Read" => Some((files + 1, searches)),
        "Grep" | "Glob" => Some((files, searches + 1)),
        _ => None,
    }
}

/// Headers and results held back while Read, Grep and Glob run in a row.
struct ReadRun {
    files: usize,
    searches: usize,
    shown: Vec<String>,
    detail: String,
    last_title: String,
    last_text: String,
}
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

pub struct Term {
    /// Colour and spinner on stderr.
    pub color: bool,
    pub keys: Option<term::Keys>,
    pub notify: crate::settings::Notify,
    pub turn: Usage,
    pub turn_started: Instant,
    /// Live speed on the spinner. Off when settings.json sets `statusLine`,
    /// so that file is not given a mark it did not have.
    pub live_speed: bool,
    /// First token of the reply that is streaming now.
    reply_open: Option<Instant>,
    reply_tokens: u64,
    reply_secs: f64,
    live_rate: Option<String>,
    /// Totals for the whole session, for the summary on exit.
    pub turns: u32,
    pub total_out: u64,
    started: Instant,
    cwd: PathBuf,
    md: Markdown,
    spinner: Option<(String, Instant)>,
    drawn: bool,
    last_frame: Instant,
    frame: usize,
    tool: Option<ToolCall>,
    /// The call shown above its permission question, header and change
    /// already printed, so that running it does not print them again.
    previewed: Option<Value>,
    /// Lines the user sent during this turn, not yet given to the model.
    queued: Vec<String>,
    /// Prompts queued with Alt+Enter, each run as its own turn.
    pub follow_ups: crate::queue::Queue,
    /// Notes to print once the running tool's output is shown.
    held_notes: Vec<String>,
    /// The latest tool call's header and full result, for /output.
    pub last_output: Option<(String, String)>,
    /// Summary of the model's current thinking, shown after the spinner.
    thought: String,
    /// The tool call the model is writing now.
    writing: Option<Writing>,
    /// What the turn printed last, to put a blank line between text and tools.
    last: Shown,
    /// Consecutive Read, Grep and Glob calls, drawn as one line when the run ends.
    reads: Option<ReadRun>,
}

impl Term {
    pub fn new(cwd: &Path, color_err: bool, color_out: bool) -> Term {
        let mut md = Markdown::new(color_out);
        md.links = io::stdout().is_terminal()
            && crate::settings::Settings::load(&crate::context::home(), None)
                .ok()
                .and_then(|s| s.hyperlinks)
                .unwrap_or(true);
        Term {
            color: color_err,
            keys: None,
            notify: crate::settings::Notify::Off,
            turn: Usage::default(),
            turn_started: Instant::now(),
            live_speed: true,
            reply_open: None,
            reply_tokens: 0,
            reply_secs: 0.0,
            live_rate: None,
            turns: 0,
            total_out: 0,
            started: Instant::now(),
            cwd: cwd.to_path_buf(),
            md,
            spinner: None,
            drawn: false,
            last_frame: Instant::now(),
            frame: 0,
            tool: None,
            previewed: None,
            last_output: None,
            queued: Vec::new(),
            follow_ups: Default::default(),
            held_notes: Vec::new(),
            writing: None,
            thought: String::new(),
            last: Shown::Nothing,
            reads: None,
        }
    }

    /// Colours code blocks as the `theme` setting names.
    pub fn set_theme(&mut self, name: Option<&str>) {
        self.md.theme = crate::highlight::theme(name);
    }

    pub fn paint(&self, code: &str, s: &str) -> String {
        paint(self.color, code, s)
    }

    pub fn dim(&self, s: &str) -> String {
        self.paint(DIM, s)
    }

    #[inline(never)]
    pub fn dim_line(&self, text: &str) {
        if self.color {
            eprintln!("{DIM}{text}{RESET}");
        } else {
            eprintln!("{text}");
        }
    }

    /// Lines sent during the turn that the model never got to; they become
    /// the next prompt.
    pub fn take_queued(&mut self) -> Vec<String> {
        std::mem::take(&mut self.queued)
    }

    /// A notice now, or after the running tool's output.
    fn note(&mut self, note: String) {
        if self.tool.is_some() {
            self.held_notes.push(note);
        } else {
            self.notice(&note);
        }
    }

    pub fn begin_turn(&mut self) {
        self.turn = Usage::default();
        self.turn_started = Instant::now();
        self.turns += 1;
        self.md.reset();
        self.last = Shown::Nothing;
        self.reply_open = None;
        self.reply_tokens = 0;
        self.reply_secs = 0.0;
        self.live_rate = None;
        if let Some(k) = &mut self.keys {
            k.queued = self.follow_ups.len();
        }
        self.flush_reads();
    }

    /// Draw a finished run of reads. One call is printed as it always was.
    /// A longer run is one line; Ctrl-O shows each header and result.
    pub fn flush_reads(&mut self) {
        let Some(run) = self.reads.take() else {
            return;
        };
        // The next spinner may already be on this row. Clear it first so the
        // held lines are not written onto it.
        self.unspin();
        // A blank line when the previous thing was the model's text.
        self.shown(Shown::Tool);
        let summary = read_group_line(run.files, run.searches);
        if summary.is_empty() {
            for line in run.shown {
                eprintln!("{line}");
            }
            self.last_output = Some((run.last_title, run.last_text));
            for line in std::mem::take(&mut self.held_notes) {
                eprintln!("{}", self.dim(&line));
            }
            return;
        }
        eprintln!("  {}", self.dim(&summary));
        self.last_output = Some((summary, run.detail));
        self.last = Shown::Tool;
        for line in std::mem::take(&mut self.held_notes) {
            eprintln!("{}", self.dim(&line));
        }
    }

    /// A tool call's header line: its name and what it works on.
    fn header(&self, name: &str, input: &Value) {
        let (title, detail) = tool_title(name, input, &self.cwd);
        eprintln!(
            "{}",
            turn::tool_header(name, &title, &detail, turn_paint(self.color))
        );
    }

    fn relabel(&mut self, label: String) {
        match &mut self.spinner {
            Some((l, _)) if *l != label => {
                *l = label;
                self.tick(false);
            }
            Some(_) => {}
            None => self.spin(&label),
        }
    }

    fn spin(&mut self, label: &str) {
        if self.spinner.as_ref().is_none_or(|(l, _)| l != label) {
            self.spinner = Some((label.to_string(), Instant::now()));
            self.thought.clear();
        }
        self.tick(true);
    }

    fn tick(&mut self, now: bool) {
        if !self.color {
            return;
        }
        let Some((label, since)) = &self.spinner else {
            return;
        };
        if !now && self.last_frame.elapsed() < Duration::from_millis(80) {
            return;
        }
        self.frame = (self.frame + 1) % FRAMES.len();
        let secs = since.elapsed().as_secs();
        let time = if secs > 0 {
            format!(" · {secs}s")
        } else {
            String::new()
        };
        let speed = if self.live_speed {
            self.live_rate
                .as_deref()
                .map(|r| format!(" · {r}"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let width = term_width().saturating_sub(4);
        let mut text = fit(&format!("{label}{time}{speed}"), width);
        let room = width.saturating_sub(term::text_width(&text) + 3);
        let typing = self.keys.as_ref().map(|k| k.typing()).unwrap_or_default();
        let note = if typing.is_empty() {
            latest_line(&self.thought, room)
        } else {
            // What the user is typing, so they are not typing blind.
            Some(fit_tail(
                &format!("› {} (Enter sends it)", typing.replace('\n', " ")),
                room,
            ))
        };
        if let Some(note) = note {
            text.push_str(&format!(" · {note}"));
        }
        eprint!(
            "\r\x1b[K{CYAN}{}{RESET} {DIM}{text}{RESET}",
            FRAMES[self.frame]
        );
        let _ = io::stderr().flush();
        self.drawn = true;
        self.last_frame = Instant::now();
    }

    fn unspin(&mut self) {
        self.spinner = None;
        if self.drawn {
            eprint!("\r\x1b[K");
            let _ = io::stderr().flush();
            self.drawn = false;
        }
    }

    fn shown(&mut self, now: Shown) {
        if self.last.change(now) {
            eprintln!();
        }
    }

    fn settle(&mut self) {
        self.unspin();
        let rest = self.md.flush();
        if !rest.is_empty() {
            print!("{rest}");
            let _ = io::stdout().flush();
        }
    }

    /// One dim line on exit: what the session did and how to come back.
    pub fn farewell(&self, session: Option<&Path>) -> String {
        let secs = self.started.elapsed().as_secs();
        let time = match secs {
            0..60 => format!("{secs}s"),
            60..3600 => format!("{}m {}s", secs / 60, secs % 60),
            _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        };
        let turns = match self.turns {
            1 => "1 turn".to_string(),
            n => format!("{n} turns"),
        };
        let mut s = format!("{turns} · {} out · {time}", tokens(self.total_out));
        if session.is_some() && self.turns > 0 {
            s.push_str(" · `axio -c` continues this session");
        }
        self.dim(&s)
    }
}

/// Progress on a tool call whose input is still streaming.
struct Writing {
    name: String,
    /// The start of the input, where the short fields named in the label
    /// are; the rest is only counted, so a large file costs no rescans.
    head: String,
    bytes: usize,
    fields: serde_json::Map<String, Value>,
    lines: usize,
    escaped: bool,
}

/// How much of a tool call's input to search for the label's fields.
const LABEL_HEAD: usize = 4096;

impl Writing {
    fn new(name: &str) -> Writing {
        Writing {
            name: name.to_string(),
            head: String::new(),
            bytes: 0,
            fields: serde_json::Map::new(),
            lines: 0,
            escaped: false,
        }
    }

    fn push(&mut self, part: &str) {
        for c in part.chars() {
            if self.escaped {
                self.lines += usize::from(c == 'n');
                self.escaped = false;
            } else {
                self.escaped = c == '\\';
            }
        }
        self.bytes += part.len();
        if self.head.len() < LABEL_HEAD {
            self.head.push_str(part);
            for key in ["file_path", "command", "pattern", "url"] {
                if !self.fields.contains_key(key)
                    && let Some(v) = string_field(&self.head, key)
                {
                    self.fields.insert(key.into(), Value::String(v));
                }
            }
        }
    }

    /// "Write src/main.rs · 212 lines", from what has arrived so far.
    fn label(&self, cwd: &Path) -> String {
        let (title, detail) = tool_title(&self.name, &Value::Object(self.fields.clone()), cwd);
        let mut s = format!("writing {title}");
        if !detail.is_empty() {
            s.push_str(&format!(" {detail}"));
        }
        if self.lines > 0 {
            s.push_str(&format!(" · {} lines", self.lines + 1));
        } else if self.bytes >= 1024 {
            s.push_str(&format!(" · {:.1} KB", self.bytes as f64 / 1024.0));
        }
        s
    }
}

/// A complete string field from partial JSON, if it has fully arrived.
fn string_field(json: &str, key: &str) -> Option<String> {
    let at = json.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = json[at..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut end = None;
    let mut escaped = false;
    for (i, c) in rest.char_indices() {
        match (escaped, c) {
            (true, _) => escaped = false,
            (false, '\\') => escaped = true,
            (false, '"') => {
                end = Some(i);
                break;
            }
            _ => {}
        }
    }
    serde_json::from_str(&format!("\"{}\"", &rest[..end?])).ok()
}

/// The newest line of `text`, without markdown emphasis, fitted to `room`
/// columns by keeping its end.
fn latest_line(text: &str, room: usize) -> Option<String> {
    let line = text.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_start_matches('#').replace("**", "");
    let line = line.trim();
    if room < 12 || line.is_empty() {
        return None;
    }
    Some(fit_tail(line, room))
}

/// The start of `s` that fits in `cols` terminal columns.
pub(crate) fn fit(s: &str, cols: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|c| {
            used += term::char_width(*c);
            used <= cols
        })
        .collect()
}

/// `s`, or `…` and as much of its end as fits in `cols` columns.
fn fit_tail(s: &str, cols: usize) -> String {
    if term::text_width(s) <= cols {
        return s.to_string();
    }
    let mut used = 1;
    let mut tail: Vec<char> = s
        .chars()
        .rev()
        .take_while(|c| {
            used += term::char_width(*c);
            used <= cols
        })
        .collect();
    tail.reverse();
    format!("…{}", tail.into_iter().collect::<String>())
}

#[inline(never)]
pub(crate) fn assistant_text(message: &Message) -> Option<String> {
    matches!(message, Message::Assistant { .. }).then(|| message.text())
}

/// Where a resumed session left off: the last prompt and the end of the
/// last reply, as dim lines.
pub fn recap(messages: &[Message]) -> Vec<String> {
    use crate::message::Block;
    let prompt = messages.iter().rev().find_map(|m| match m {
        Message::User { content } => {
            fn typed(b: &Block) -> Option<&str> {
                match b {
                    Block::Text { text } if !text.starts_with('[') => Some(text.as_str()),
                    _ => None,
                }
            }
            let is_summary = |b: &Block| {
                matches!(b, Block::Text { text } if text.starts_with(crate::compact::SUMMARY_MARK))
            };
            // A compaction folds the kept requests and the summary into the
            // first message, and the next prompt is appended to it.
            match content.iter().rposition(is_summary) {
                Some(i) => content[i + 1..]
                    .iter()
                    .find_map(typed)
                    .or_else(|| content[..i].iter().rev().find_map(typed)),
                None => content.iter().find_map(typed),
            }
        }
        Message::Assistant { .. } => None,
    });
    let reply = messages
        .iter()
        .rev()
        .find_map(|message| assistant_text(message).filter(|text| !text.trim().is_empty()));
    let mut out = Vec::new();
    if let Some(p) = prompt {
        out.push(format!("› {}", clip(p.trim(), 100)));
    }
    if let Some(r) = reply {
        let lines: Vec<&str> = r
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .collect();
        let start = lines.len().saturating_sub(3);
        if start > 0 {
            out.push("  …".into());
        }
        out.extend(lines[start..].iter().map(|l| format!("  {}", clip(l, 100))));
    }
    // Shown as is when a session is resumed; the transcript is outside text.
    out.iter().map(|l| crate::term::clean(l)).collect()
}

fn term_width() -> usize {
    term::width()
}

/// `s` in colour `code`, or plain when colour is off.
pub fn paint(color: bool, code: &str, s: &str) -> String {
    if color {
        format!("{code}{s}{RESET}")
    } else {
        s.to_string()
    }
}

fn turn_paint(color: bool) -> impl Fn(Style, &str) -> String {
    move |style, s| {
        let code = match style {
            Style::Mark => CYAN,
            Style::Title => BOLD,
            Style::Dim => DIM,
            Style::Error => RED,
            Style::Success => GREEN,
            Style::Active => "\x1b[1m\x1b[33m",
        };
        paint(color, code, s)
    }
}

/// What a yes to this call would do, to show above the question: an edit
/// as the change it would make, a write by its size. It reads the file and
/// changes nothing.
fn preview(name: &str, input: &Value, cwd: &Path, color: bool) -> Option<Vec<String>> {
    let read = || std::fs::read_to_string(cwd.join(input["file_path"].as_str()?)).ok();
    let lines = |s: &str| s.lines().count();
    match name {
        "Edit" if input.get("edits").is_some() => {
            let path = axio_core::tools::edit_batch_path(cwd, input).ok()?;
            let before = std::fs::read_to_string(&path).ok()?;
            let (after, _) =
                axio_core::tools::apply_edit_batch(before.clone(), input, &path).ok()?;
            Some(turn::combined_edit_diff(
                &before,
                &after,
                None,
                &turn_paint(color),
            ))
        }
        "Edit" => {
            let now = read()?;
            let (old, new) = (input["old_string"].as_str()?, input["new_string"].as_str()?);
            let at = now.find(old)?;
            let after = format!("{}{new}{}", &now[..at], &now[at + old.len()..]);
            let places = Ok(format!("in {} places", now.matches(old).count()));
            Some(turn::tool_lines(
                name,
                input,
                &places,
                Some((&after, Some(at))),
                cwd,
                turn_paint(color),
            ))
        }
        "Write" => {
            let new = lines(input["content"].as_str()?);
            let size = format!("{new} line{}", if new == 1 { "" } else { "s" });
            Some(vec![paint(
                color,
                DIM,
                &match read() {
                    Some(old) => format!("{size}, replacing {}", lines(&old)),
                    None => format!("{size}, a new file"),
                },
            )])
        }
        _ => None,
    }
}

impl Term {
    fn asking(&mut self, name: &str, input: &Value) {
        self.flush_reads();
        let (clean_name, clean_input) = (term::clean(name), term::clean_value(input));
        let preview_input = if name == "Edit" && input.get("edits").is_some() {
            input
        } else {
            &clean_input
        };
        let Some(lines) = preview(&clean_name, preview_input, &self.cwd, self.color) else {
            return;
        };
        self.writing = None;
        self.settle();
        self.shown(Shown::Tool);
        self.header(&clean_name, &clean_input);
        for line in lines {
            eprintln!("  {line}");
        }
        self.previewed = Some(clean_input);
    }

    fn tool_start(&mut self, name: &str, input: &Value) {
        let call = ToolCall::new(name, input, &self.cwd);
        let (name, input) = call.parts();
        let readonly = note_read(name, 0, 0).is_some();
        if !readonly {
            self.flush_reads();
        }
        self.writing = None;
        self.settle();
        let (title, detail) = tool_title(name, input, &self.cwd);
        if !readonly {
            self.shown(Shown::Tool);
            // Asked about and shown already: its header is above the question.
            if self.previewed.as_ref() != Some(input) {
                self.previewed = None;
                eprintln!(
                    "{}",
                    turn::tool_header(name, &title, &detail, turn_paint(self.color))
                );
            }
        }
        self.tool = Some(call);
        let label = if detail.is_empty() {
            title
        } else {
            format!("{title} {detail}")
        };
        self.spin(&label);
    }

    fn tool_end(&mut self, result: &Result<String, String>) {
        let result = turn::clean_result(result);
        self.unspin();
        let call = self.tool.take().unwrap_or_default();
        let (name, input) = call.parts();
        if joins_read_group(name, result.is_ok()) {
            let Some((files, searches)) = note_read(name, 0, 0) else {
                return;
            };
            let (title, detail) = tool_title(name, input, &self.cwd);
            let header = turn::tool_header(name, &title, &detail, turn_paint(self.color));
            let body = call.result_lines(&result, &self.cwd, turn_paint(self.color));
            let mut shown = vec![header];
            for line in &body {
                shown.push(format!("  {line}"));
            }
            let (Ok(text) | Err(text)) = &result;
            let run = self.reads.get_or_insert(ReadRun {
                files: 0,
                searches: 0,
                shown: Vec::new(),
                detail: String::new(),
                last_title: String::new(),
                last_text: String::new(),
            });
            run.files += files;
            run.searches += searches;
            if !run.detail.is_empty() {
                run.detail.push('\n');
            }
            run.detail.push_str(&shown.join("\n"));
            run.shown.extend(shown);
            run.last_title = format!("{title} {detail}").trim_end().to_string();
            run.last_text = text.clone();
            return;
        }
        if note_read(name, 0, 0).is_some() {
            self.flush_reads();
            self.shown(Shown::Tool);
            let (title, detail) = tool_title(name, input, &self.cwd);
            eprintln!(
                "{}",
                turn::tool_header(name, &title, &detail, turn_paint(self.color))
            );
            for line in call.result_lines(&result, &self.cwd, turn_paint(self.color)) {
                eprintln!("  {line}");
            }
            let (Ok(text) | Err(text)) = result;
            self.last_output = Some((format!("{title} {detail}").trim_end().to_string(), text));
            for line in std::mem::take(&mut self.held_notes) {
                eprintln!("{}", self.dim(&line));
            }
            return;
        }
        let (title, detail) = tool_title(name, input, &self.cwd);
        // An edit shown above its question is not printed a second time.
        let shown = self.previewed.take().is_some() && name == "Edit" && result.is_ok();
        if !shown {
            for line in call.result_lines(&result, &self.cwd, turn_paint(self.color)) {
                let line = if self.md.links {
                    crate::markdown::linkify(&line, &self.cwd)
                } else {
                    line
                };
                eprintln!("  {line}");
            }
        }
        let (Ok(text) | Err(text)) = result;
        self.last_output = Some((format!("{title} {detail}").trim_end().to_string(), text));
        // Lines queued while the tool ran, shown after its output.
        for line in std::mem::take(&mut self.held_notes) {
            eprintln!("{}", self.dim(&term::clean(&line)));
        }
    }

    fn stopped(&mut self, stop: &Stop) {
        self.flush_reads();
        self.settle();
        if let Some(note) = turn::stop_line(stop) {
            eprintln!("{}", self.paint(YELLOW, &note));
        }
    }

    fn usage(&mut self, u: Usage) {
        self.turn.output += u.output;
        self.total_out += u.output;
        self.turn.input = u.input;
        self.turn.cache_read = u.cache_read;
        self.turn.cache_write = u.cache_write;
        if let Some(start) = self.reply_open.take() {
            self.reply_secs += start.elapsed().as_secs_f64();
            self.reply_tokens += u.output;
            self.live_rate = reply_speed(&[(self.reply_tokens, self.reply_secs)]);
        }
    }

    fn notice(&mut self, text: &str) {
        self.flush_reads();
        self.settle();
        self.dim_line(&term::clean(text));
    }

    fn agents_running(&mut self, line: &str) {
        self.relabel(term::clean(line));
    }

    fn agent_done(&mut self, label: &str, result: &Result<String, String>, summary: &str) {
        let label = term::clean(label);
        let result = turn::clean_result(result);
        self.unspin();
        self.tool = None;
        let error = result.as_ref().err().map(String::as_str);
        let line = turn::subagent_line(&label, error, summary, turn_paint(self.color));
        eprintln!("  {line}");
        let (Ok(text) | Err(text)) = result;
        self.last_output = Some((format!("Agent {label}"), text));
    }
}

impl FrontEnd for Term {
    // Everything handed to these methods comes from outside axio and is
    // cleaned of terminal sequences before it is shown (see `term::clean`).
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Text(t) => {
                if self.reply_open.is_none() {
                    self.reply_open = Some(Instant::now());
                }
                self.flush_reads();
                self.unspin();
                self.md.width = term_width();
                let out = self.md.push(&term::clean(t));
                if !out.trim().is_empty() || self.last == Shown::Text {
                    self.shown(Shown::Text);
                    print!("{out}");
                    let _ = io::stdout().flush();
                }
            }
            Event::Thinking => {
                self.flush_reads();
                self.spin("thinking");
                self.thought.clear();
            }
            Event::ThinkingText(t) => {
                self.thought.push_str(&term::clean(t));
                self.tick(false);
            }
            Event::ToolCallDelta(name) => {
                let name = term::clean(name);
                if note_read(&name, 0, 0).is_none() {
                    self.flush_reads();
                }
                self.settle();
                let w = Writing::new(&name);
                self.spin(&w.label(&self.cwd));
                self.writing = Some(w);
            }
            Event::ToolInputDelta(part) => {
                if let Some(w) = &mut self.writing {
                    w.push(&term::clean(part));
                    let label = w.label(&self.cwd);
                    self.relabel(label);
                }
            }
            Event::Waiting(label) => self.spin(&term::clean(label)),
            Event::PermissionPreview { name, input } => self.asking(name, input),
            Event::ToolStart { name, input } => self.tool_start(name, input),
            Event::ToolEnd(result) => self.tool_end(result),
            Event::Stopped(stop) => self.stopped(stop),
            // Before the error prints, so it does not take a colour the
            // half-written line left on. Plain output opened none and keeps
            // its partial line as it was.
            Event::TurnError(_) if self.md.color => self.settle(),
            Event::TurnError(_) => self.unspin(),
            Event::Usage(usage) => self.usage(usage),
            Event::CommandLine(Some(line)) => self.thought = line.into(),
            Event::Notice(text) => self.notice(text),
            Event::SubagentsRunning(line) => self.agents_running(line),
            Event::SubagentDone {
                label,
                result,
                summary,
                ..
            } => self.agent_done(label, result, summary),
            _ => {}
        }
    }

    fn set_input_waker(&mut self, wake: Option<InputWake>) {
        if let Some(keys) = &mut self.keys {
            keys.set_input_waker(wake);
        }
    }

    fn interrupted(&mut self) -> bool {
        self.tick(false);
        let stop = self.keys.as_mut().is_some_and(|k| k.stop_requested());
        let sent = self
            .keys
            .as_mut()
            .map(|k| k.take_steered())
            .unwrap_or_default();
        for line in sent {
            let note = format!(
                "queued: {} (the model sees it at its next step)",
                clip(&line, 80)
            );
            self.note(note);
            self.queued.push(line);
        }
        let (follow_ups, recalls) = self
            .keys
            .as_mut()
            .map(|k| (k.take_follow_ups(), k.take_recalls()))
            .unwrap_or_default();
        for line in follow_ups {
            let note = format!("{} (runs when this turn ends)", clip(&line, 80));
            let n = self.follow_ups.push(line);
            self.note(format!("follow-up {n}: {note}"));
        }
        for _ in 0..recalls {
            let n = self.follow_ups.len();
            if let Some(text) = self.follow_ups.pull_last() {
                self.note(format!("follow-up {n} back to edit: {}", clip(&text, 80)));
                if let Some(k) = &mut self.keys {
                    k.recall(text);
                }
            }
        }
        if stop {
            // Text taken back to edit goes back in the queue, which waits.
            let back = self
                .keys
                .as_mut()
                .map(|k| k.take_recalled())
                .unwrap_or_default();
            for text in back {
                self.follow_ups.push(text);
            }
            self.follow_ups.hold();
        }
        if let Some(k) = &mut self.keys {
            k.queued = self.follow_ups.len();
        }
        stop
    }

    fn take_steered(&mut self) -> Vec<String> {
        std::mem::take(&mut self.queued)
    }

    fn can_ask_permission(&self) -> bool {
        self.keys.is_some()
    }

    fn permission(
        &mut self,
        Permission {
            prompt: question,
            options,
            ..
        }: Permission<'_>,
    ) -> Option<usize> {
        let question = &term::clean(question);
        self.settle();
        let color = self.color;
        let title = format!("{} {question}", self.paint(YELLOW, "?"));
        term::notify(
            self.keys.as_mut(),
            self.notify,
            term::Notification::Permission,
        );
        let keys = self.keys.as_mut()?;
        let choices = options
            .iter()
            .map(|o| crate::menu::Choice::new(o.clone(), ""))
            .collect();
        let picker = crate::menu::Picker::new(&title, choices, None)
            .with_hint("↑↓ move · Enter choose · Esc means no");
        let picked = crate::menu::pick(keys, picker, color);
        let answer = picked.map_or("No".to_string(), |i| options[i].clone());
        if !answer.starts_with("Yes") {
            self.previewed = None;
        }
        eprintln!(
            "{} {question} {}",
            self.paint(YELLOW, "?"),
            self.dim(&answer)
        );
        picked
    }

    fn confirm(&mut self, question: &str) -> bool {
        let question = term::clean(question);
        self.settle();
        let mark = self.paint(YELLOW, "?");
        term::notify(
            self.keys.as_mut(),
            self.notify,
            term::Notification::Question,
        );
        let Some(keys) = &mut self.keys else {
            return false;
        };
        eprint!("{mark} {question} [y/N] ");
        let _ = io::stderr().flush();
        let yes = matches!(keys.next(), Some(term::Key::Char('y' | 'Y')));
        eprintln!("{}", if yes { "yes" } else { "no" });
        yes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axio_core::tool_status::BASH_EXIT_CODE_PREFIX;
    use serde_json::json;

    /// A turn's front end whose keys come from the returned channel, with
    /// one follow-up queued.
    fn turn_with_a_follow_up() -> (std::sync::mpsc::Sender<Vec<u8>>, Term) {
        let (tx, keys) = term::Keys::for_test();
        let mut t = Term::new(Path::new("/tmp"), false, false);
        t.keys = Some(keys);
        t.follow_ups.push("later".into());
        t.begin_turn();
        (tx, t)
    }

    #[test]
    fn a_follow_up_taken_back_with_up_survives_a_later_esc() {
        let (tx, mut t) = turn_with_a_follow_up();
        tx.send(b"\x1b[A".to_vec()).unwrap();
        assert!(!t.interrupted());
        assert!(t.follow_ups.is_empty(), "Up took it back to edit");
        tx.send(b"\x1b".to_vec()).unwrap();
        assert!(t.interrupted(), "Esc on a later poll stops the turn");
        assert_eq!(t.follow_ups.next().as_deref(), None, "held after the stop");
        t.follow_ups.release();
        assert_eq!(t.follow_ups.next().as_deref(), Some("later"));
    }

    #[test]
    fn a_follow_up_taken_back_with_up_survives_a_permission_question() {
        let (tx, mut t) = turn_with_a_follow_up();
        tx.send(b"\x1b[A".to_vec()).unwrap();
        assert!(!t.interrupted());
        // Down then Enter answer "No", the second choice; Esc comes after.
        // Every key is sent first, so a wrong reader ends instead of waiting.
        tx.send(b"\x1b[B\r".to_vec()).unwrap();
        tx.send(b"\x1b".to_vec()).unwrap();
        drop(tx);
        let options = ["Yes".to_string(), "No".to_string()];
        let answer = t.permission(Permission {
            prompt: "Run `ls`?",
            options: &options,
            tool: None,
        });
        assert_eq!(answer, Some(1), "the taken-back text did not answer it");
        assert!(t.interrupted());
        t.follow_ups.release();
        assert_eq!(t.follow_ups.next().as_deref(), Some("later"));
    }

    /// A turn that fails mid-line, as in a string in a code block, closes
    /// the colours it opened before the error prints, so neither the error
    /// nor the shell after it comes out green.
    #[test]
    fn a_failed_turn_settles_the_markdown_before_the_error() {
        let mut term = Term::new(&std::env::temp_dir(), false, true);
        term.set_theme(None);
        term.event(Event::Text("```rust\nlet s = \"open"));
        term.event(Event::TurnError("provider error"));
        assert_eq!(term.md.flush(), "", "settled when the turn failed");
    }

    fn tool_lines(
        name: &str,
        input: &Value,
        result: &Result<String, String>,
        after: Option<(&str, Option<usize>)>,
        color: bool,
    ) -> Vec<String> {
        turn::tool_lines(
            name,
            input,
            result,
            after,
            &std::env::current_dir().unwrap(),
            turn_paint(color),
        )
    }

    #[test]
    fn live_speed_is_on_by_default_and_a_set_status_line_is_unchanged() {
        assert_eq!(
            live_speed_mark(100, 1.0).as_deref(),
            Some("100 tok/s"),
            "the default status line shows live speed once a reply is long enough"
        );
        let custom: crate::settings::StatusLine =
            serde_json::from_str(r#"{"afterTurn": ["context", "output"]}"#).unwrap();
        assert_eq!(
            crate::panels::shown(&custom.after_turn, &crate::panels::AFTER_TURN),
            ["context", "output"],
            "time and speed stay off that list"
        );
    }

    #[test]
    fn two_replies_keep_their_speed_across_a_slow_tool() {
        assert_eq!(
            reply_speed(&[(100, 1.0), (100, 1.0)]).as_deref(),
            Some("100 tok/s"),
            "a tool between replies is not part of the speed"
        );
    }

    #[test]
    fn a_run_of_reads_is_one_line_and_one_read_is_not() {
        assert_eq!(read_group_line(4, 2), "read 4 files, searched 2 times");
        assert_eq!(read_group_line(1, 1), "read 1 file, searched 1 time");
        assert_eq!(read_group_line(1, 0), "", "one Read stays its own line");
        assert_eq!(read_group_line(0, 1), "", "one search stays its own line");
        assert_eq!(note_read("Read", 3, 1), Some((4, 1)));
        assert_eq!(note_read("Grep", 4, 1), Some((4, 2)));
        assert_eq!(note_read("Glob", 4, 2), Some((4, 3)));
        assert_eq!(note_read("Bash", 0, 0), None);
        assert_eq!(note_read("Edit", 0, 0), None);
        assert!(joins_read_group("Read", true));
        assert!(joins_read_group("Grep", true));
        assert!(joins_read_group("Glob", true));
        assert!(
            !joins_read_group("Read", false),
            "a failed or refused Read stays visible"
        );
        assert!(!joins_read_group("Grep", false));
        assert!(!joins_read_group("Glob", false));
        assert!(!joins_read_group("Bash", true));
    }

    #[test]
    fn review_fixes_for_small_helpers() {
        assert_eq!(tokens(999_949), "999.9k");
        assert_eq!(tokens(999_960), "1.0M");
        assert_eq!(
            tool_lines(
                "TodoWrite",
                &json!({}),
                &Ok("[x]\n[x]é\n[>] go".into()),
                None,
                false
            ),
            ["✓ ", "✓ é", "▸ go"],
            "short or unusual lines do not panic"
        );
        if let Some(home) = std::env::var_os("HOME") {
            let home = home.to_string_lossy().trim_end_matches('/').to_string();
            assert_eq!(
                short_path(&format!("{home}x/notes.md"), Path::new("/nowhere")),
                format!("{home}x/notes.md")
            );
            assert_eq!(
                short_path(&format!("{home}/a.md"), Path::new("/nowhere")),
                "~/a.md"
            );
        }
    }

    #[test]
    fn very_long_paths_keep_their_end() {
        let long = "/private/tmp/claude-501/some-very-long-session-directory/scratch/h.X/out.s";
        assert_eq!(short_path(long, Path::new("/elsewhere")), "…/h.X/out.s");
        assert_eq!(
            short_path("/a/b/c.rs", Path::new("/elsewhere")),
            "/a/b/c.rs"
        );
    }

    #[test]
    fn titles_are_short_and_relative() {
        let cwd = Path::new("/work/proj");
        assert_eq!(
            tool_title("Read", &json!({"file_path": "/work/proj/src/lib.rs"}), cwd),
            ("Read".into(), "src/lib.rs".into())
        );
        assert_eq!(
            tool_title("Bash", &json!({"command": "cargo test\n--more"}), cwd),
            ("Bash".into(), "cargo test (+1 line)".into())
        );
        assert_eq!(
            tool_title("mcp__github__create_issue", &json!({}), cwd).0,
            "github · create_issue"
        );
        assert_eq!(tool_title("TodoWrite", &json!({}), cwd).0, "Plan");
        let bash = |c: &str| tool_title("Bash", &json!({"command": c}), cwd).1;
        assert_eq!(
            bash("python3 - <<'EOF'\nprint(1)\nEOF\n"),
            "python3 - <<'EOF' (+2 lines)"
        );
        assert_eq!(bash("cd /work/proj && ls -la"), "ls -la");
        assert_eq!(bash("cd '/work/proj'; make"), "make");
        assert_eq!(
            bash("cd /work/proj/sub && make"),
            "cd /work/proj/sub && make"
        );
        assert_eq!(bash("cd /work/proj"), "cd /work/proj");
    }

    #[test]
    fn large_tool_input_is_not_rescanned() {
        let mut w = Writing::new("Write");
        w.push(r#"{"file_path": "/w/big.txt", "content": ""#);
        let chunk = "x".repeat(1000) + "\\n";
        let started = Instant::now();
        for _ in 0..20_000 {
            w.push(&chunk);
            w.label(Path::new("/w"));
        }
        assert!(
            w.head.len() < LABEL_HEAD + chunk.len(),
            "only the head is kept"
        );
        assert_eq!(
            w.label(Path::new("/w")),
            "writing Write big.txt · 20001 lines"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "20 MB in small pieces stays cheap"
        );
    }

    #[test]
    fn streaming_tool_input_shows_progress() {
        let cwd = Path::new("/w");
        let mut w = Writing::new("Write");
        assert_eq!(w.label(cwd), "writing Write");
        w.push(r#"{"file_path": "/w/a.s", "content": "x\\nliteral\n"#);
        w.push(r#"y\"#);
        w.push(r#"nz"#);
        assert_eq!(w.label(cwd), "writing Write a.s · 3 lines");
        assert_eq!(string_field(r#"{"command": "ls \"a"#, "command"), None);
        assert_eq!(
            string_field(r#"{"command": "ls \"a\""}"#, "command").as_deref(),
            Some(r#"ls "a""#)
        );
    }

    #[test]
    fn recap_shows_the_last_prompt_and_reply_end() {
        use crate::message::{Block, Message};
        let messages = vec![
            Message::user_text("first ask"),
            Message::Assistant {
                content: vec![Block::Text {
                    text: "one\ntwo\n\nthree\nfour".into(),
                }],
            },
            Message::user_text("fix the tests\nplease"),
            Message::Assistant { content: vec![] },
            Message::User {
                content: vec![Block::ToolResult {
                    id: "1".into(),
                    output: "x".into(),
                    is_error: false,
                }],
            },
            Message::user_text(crate::compact::INTERRUPTED),
        ];
        assert_eq!(
            recap(&messages),
            ["› fix the tests…", "  …", "  two", "  three", "  four"]
        );
        assert!(recap(&[]).is_empty());
    }

    #[test]
    fn recap_shows_the_prompt_without_hook_context() {
        use crate::message::{Block, Message};
        let text = |t: &str| Block::Text { text: t.into() };
        // A first prompt with SessionStart and UserPromptSubmit hook context,
        // as the agent's `prompt_and_session_hooks` test leaves it.
        let messages = [
            Message::User {
                content: vec![
                    text("[Context from a SessionStart hook:]\nbranch: main"),
                    text("hello"),
                    text("it is Tuesday"),
                ],
            },
            Message::Assistant {
                content: vec![text("ok")],
            },
        ];
        assert_eq!(recap(&messages)[0], "› hello");
    }

    #[test]
    fn recap_after_a_compaction_shows_the_newest_prompt() {
        use crate::compact::SUMMARY_MARK;
        use crate::message::{Block, Message};
        let text = |t: &str| Block::Text { text: t.into() };
        let summary = format!("{SUMMARY_MARK} summary");
        let folded = vec![
            Message::User {
                content: vec![
                    text("old ask"),
                    text("older fix"),
                    text(&summary),
                    text("latest ask"),
                    text("<file path=\"a.rs\">\nfn a() {}\n</file>"),
                ],
            },
            Message::Assistant {
                content: vec![text("done")],
            },
        ];
        assert_eq!(recap(&folded), ["› latest ask", "  done"]);
        let just_compacted = vec![Message::User {
            content: vec![text("old ask"), text("older fix"), text(&summary)],
        }];
        assert_eq!(recap(&just_compacted), ["› older fix"]);
    }

    #[test]
    fn search_results_show_paths_from_the_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        let text = format!(
            "{0}/src/config.rs:1:pub fn parse_config\n{0}/src/main.rs\n/etc/hosts",
            cwd.display()
        );
        assert_eq!(
            tool_lines("Grep", &json!({}), &Ok(text), None, false),
            [
                "src/config.rs:1:pub fn parse_config",
                "src/main.rs",
                "/etc/hosts"
            ]
        );
    }

    #[test]
    fn a_web_search_shows_its_count_and_its_first_pages() {
        let found = "5 results\na — https://a.test\nb — https://b.test\nc — https://c.test\nd — https://d.test\ne — https://e.test";
        assert_eq!(
            tool_lines("WebSearch", &json!({}), &Ok(found.into()), None, false),
            [
                "5 results",
                "a — https://a.test",
                "b — https://b.test",
                "c — https://c.test",
                "… Ctrl-O shows all"
            ]
        );
        assert_eq!(
            tool_lines(
                "WebSearch",
                &json!({}),
                &Ok("no results".into()),
                None,
                false
            ),
            ["no results"]
        );
    }

    #[test]
    fn fitting_counts_columns_not_characters() {
        assert_eq!(fit("日本語abc", 5), "日本");
        assert_eq!(fit_tail("abc日本語", 5), "…本語");
        assert_eq!(fit_tail("short", 5), "short");
    }

    #[test]
    fn thinking_note_keeps_the_newest_words() {
        assert_eq!(
            latest_line("**Planning**\n\nChecking the compiler", 40).as_deref(),
            Some("Checking the compiler")
        );
        assert_eq!(
            latest_line("abcdefghijklmnopqrstuvwxyz", 12).as_deref(),
            Some("…pqrstuvwxyz")
        );
        assert_eq!(latest_line("anything", 5), None);
        assert_eq!(latest_line("\n  \n", 40), None);
    }

    #[test]
    fn numbered_edits_omit_nonadjacent_unchanged_lines() {
        let after = "x\ndef f(n=1):\n    \"\"\"Doc.\n\n    More.\n    \"\"\"\n    return n\n";
        let input = json!({
            "old_string": "def f():\n    \"\"\"Doc.\n\n    More.\n    \"\"\"\n    return 1",
            "new_string": "def f(n=1):\n    \"\"\"Doc.\n\n    More.\n    \"\"\"\n    return n"
        });
        assert_eq!(
            tool_lines("Edit", &input, &Ok("ok".into()), Some((after, None)), false),
            [
                "1   x",
                "2 - def f():",
                "2 + def f(n=1):",
                "3       \"\"\"Doc.",
                "    ⋮",
                "6       \"\"\"",
                "7 -     return 1",
                "7 +     return n",
            ]
        );
    }

    #[test]
    fn no_gap_marker_above_the_first_line() {
        let after = "a\n\nb\nc\nD\n";
        let input = json!({"old_string": "b\nc\nd", "new_string": "b\nc\nD"});
        assert_eq!(
            tool_lines("Edit", &input, &Ok("ok".into()), Some((after, None)), false),
            ["4   c", "5 - d", "5 + D"]
        );
    }

    #[test]
    fn edit_diff_anchors_where_the_edit_happened() {
        // `}` also closes the earlier block; the edit was the second one.
        let after = "fn a() {\n}\nfn b() {\n}\n";
        let input = json!({"old_string": "    todo!();\n}", "new_string": "}"});
        let at = Some("fn a() {\n}\nfn b() {\n".len());
        assert_eq!(
            tool_lines("Edit", &input, &Ok("ok".into()), Some((after, at)), false),
            ["3   fn b() {", "4 -     todo!();", "4   }"]
        );
    }

    #[test]
    fn an_edit_is_previewed_as_the_change_it_would_make() {
        let dir = std::env::temp_dir().join(format!("axio-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("main.rs");
        let before = "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n";
        std::fs::write(&file, before).unwrap();
        let path = file.display().to_string();
        let edit = json!({"file_path": path, "old_string": "1", "new_string": "2"});
        assert_eq!(
            preview("Edit", &edit, &dir, false).unwrap(),
            [
                "1   fn main() {",
                "2 -     let x = 1;",
                "2 +     let x = 2;",
                "3       println!(\"{x}\");"
            ]
        );
        // Looking changes nothing.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        // An edit that cannot apply has nothing to show; the tool says why.
        let missing = json!({"file_path": path, "old_string": "nowhere", "new_string": "x"});
        assert_eq!(preview("Edit", &missing, &dir, false), None);

        let over = json!({"file_path": path, "content": "one\ntwo\n"});
        assert_eq!(
            preview("Write", &over, &dir, false).unwrap(),
            ["2 lines, replacing 4"]
        );
        let fresh =
            json!({"file_path": dir.join("new.rs").display().to_string(), "content": "one\n"});
        assert_eq!(
            preview("Write", &fresh, &dir, false).unwrap(),
            ["1 line, a new file"]
        );
        assert_eq!(
            preview("Bash", &json!({"command": "ls"}), &dir, false),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_edit_permission_preview_shows_the_combined_diff() {
        let dir = std::env::temp_dir().join(format!("axio-batch-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("batch.txt");
        let original = "first\nkeep A\nkeep B\nkeep C\nlast\n";
        std::fs::write(&file, original).unwrap();
        let edit = json!({"file_path": "batch.txt", "edits": [
            {"old_string": "first", "new_string": "intermediate"},
            {"old_string": "intermediate", "new_string": "start"},
            {"old_string": "last\n", "new_string": ""},
        ]});
        let previewed = preview("Edit", &edit, &dir, false).unwrap();
        let before_approval = std::fs::read_to_string(&file).unwrap();
        let call = ToolCall::new("Edit", &edit, &dir);
        let result = axio_core::tools::run("Edit", &edit, &dir, &mut || false);
        let rendered = call.result_lines(&result, &dir, turn_paint(false));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(before_approval, original);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            previewed,
            [
                "1 - first",
                "1 + start",
                "2   keep A",
                "    ⋮",
                "4   keep C",
                "5 - last",
            ]
        );
        assert_eq!(rendered, previewed);
    }

    #[test]
    fn multi_edit_permission_preview_shows_every_changed_line() {
        let dir = std::env::temp_dir().join(format!("axio-long-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let original: String = (1..=20).map(|n| format!("old {n:02}\n")).collect();
        std::fs::write(dir.join("batch.txt"), original).unwrap();
        let edits: Vec<_> = (1..=20)
            .map(|n| {
                json!({
                    "old_string": format!("old {n:02}"), "new_string": format!("new {n:02}"),
                })
            })
            .collect();
        let edit = json!({"file_path": "batch.txt", "edits": edits});
        let previewed = preview("Edit", &edit, &dir, false).unwrap();
        let call = ToolCall::new("Edit", &edit, &dir);
        let result = axio_core::tools::run("Edit", &edit, &dir, &mut || false);
        let rendered = call.result_lines(&result, &dir, turn_paint(false));
        std::fs::remove_dir_all(dir).unwrap();
        for n in 1..=20 {
            assert!(
                previewed.contains(&format!("{n:>2} - old {n:02}")),
                "missing removal for edit {n}"
            );
            assert!(
                previewed.contains(&format!("{n:>2} + new {n:02}")),
                "missing addition for edit {n}"
            );
        }
        assert_eq!(previewed.len(), 40);
        assert_eq!(rendered.len(), 17);
        assert!(rendered[16].contains("24 more changed lines"));
    }

    #[test]
    fn edits_show_numbered_lines_with_context() {
        let after = "fn main() {\n    let x = 2;\n    println!(\"{x}\");\n}\n";
        let input = json!({"old_string": "1", "new_string": "2"});
        assert_eq!(
            tool_lines(
                "Edit",
                &input,
                &Ok("edited".into()),
                Some((after, None)),
                false
            ),
            [
                "1   fn main() {",
                "2 -     let x = 1;",
                "2 +     let x = 2;",
                "3       println!(\"{x}\");"
            ]
        );
        let added = json!({"old_string": "}", "new_string": "    done();\n}"});
        let after = "fn f() {\n    done();\n}";
        assert_eq!(
            tool_lines(
                "Edit",
                &added,
                &Ok("edited".into()),
                Some((after, None)),
                false
            ),
            ["1   fn f() {", "2 +     done();", "3   }"]
        );
    }

    #[test]
    fn results_are_summarized() {
        let edit = json!({"old_string": "a\nb", "new_string": "c"});
        assert_eq!(
            tool_lines("Edit", &edit, &Ok("edited x".into()), None, false),
            ["- a", "- b", "+ c"]
        );
        assert_eq!(
            tool_lines("Read", &json!({}), &Ok("1\n2\n3".into()), None, false),
            ["read 3 lines"]
        );
        assert_eq!(
            tool_lines(
                "TodoWrite",
                &json!({}),
                &Ok("[x] one\n[>] two\n[ ] three".into()),
                None,
                false
            ),
            ["✓ one", "▸ two", "○ three"]
        );
        let long = (1..=10)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            tool_lines("Bash", &json!({}), &Ok(long), None, false),
            ["… 6 lines above · Ctrl-O shows all", "7", "8", "9", "10"]
        );
        assert_eq!(
            tool_lines("Bash", &json!({}), &Ok(String::new()), None, false),
            ["(no output)"]
        );
        assert_eq!(
            tool_lines(
                "Bash",
                &json!({}),
                &Err(format!("boom\n{BASH_EXIT_CODE_PREFIX}1]")),
                None,
                false
            ),
            ["boom", "✗ exit code 1"]
        );
    }
}
