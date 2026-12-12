use axio_core::message::{Block, Message};
use axio_core::session::Entry;
use axio_core::tool_status::{
    BASH_EXIT_CODE_PREFIX, DENY_RULE_PREFIX, HOOK_BLOCK_PREFIX, HOOK_ENDED_TURN_PREFIX,
    INTERRUPTED_BEFORE_RUN, NOT_RUN_PREFIX, PERMISSION_WITHOUT_PROMPT, PLAN_MODE_DENIAL_PREFIX,
    POST_TOOL_USE_MARKER, SKIPPED_AFTER_STOP, STOPPED, TURN_LIMIT_REACHED, USER_DECLINED,
    WORK_SCOPE_REFUSAL_PREFIX,
};
use axio_core::{compact, text};
use serde_json::Value;
use std::{borrow::Cow, collections::HashMap, path::Path, time::Duration};

pub(super) const PREVIEW_LINES: usize = 8;
const MAX_LINE_CHARS: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Search,
    Write,
    Edit,
    Bash,
    Agent,
    Mcp,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
    Denied,
    Cancelled,
}

impl ToolStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The requested change. A replay has the replacement text for a write,
/// but only a live caller with a captured original can supply its before text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub before: Option<String>,
    pub after: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutput {
    text: String,
    pub summary: String,
    pub exit_code: Option<i32>,
}

impl ToolOutput {
    pub fn output(&self) -> &str {
        &self.text
    }

    /// The first eight lines and how many more the card can reveal.
    pub fn preview(&self) -> (&str, usize) {
        preview_lines(&self.text, PREVIEW_LINES)
    }
}

pub(super) fn preview_lines(text: &str, limit: usize) -> (&str, usize) {
    let mut breaks = text.match_indices('\n');
    let Some((cut, _)) = breaks.nth(limit - 1) else {
        return (text, 0);
    };
    (&text[..cut], breaks.count() + 1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCard {
    pub id: String,
    pub kind: ToolKind,
    pub title: String,
    pub target: String,
    pub status: ToolStatus,
    pub duration: Option<Duration>,
    pub result: Option<ToolOutput>,
    pub change: Option<FileChange>,
    input: Value,
}

impl ToolCard {
    /// Starts a card from a recorded or live tool call.
    pub fn from_call(call: &Block, cwd: &Path) -> Option<Self> {
        let Block::ToolCall { id, name, input } = call else {
            return None;
        };
        let kind = match name.as_str() {
            "Read" => ToolKind::Read,
            "Grep" | "Glob" => ToolKind::Search,
            "Write" => ToolKind::Write,
            "Edit" => ToolKind::Edit,
            "Bash" => ToolKind::Bash,
            "Agent" => ToolKind::Agent,
            _ if name.starts_with("mcp__") => ToolKind::Mcp,
            _ => ToolKind::Other,
        };
        let arg = |key: &str| input[key].as_str();
        let (title, detail) = text::tool_title(name, input, cwd);
        let (title, target) = match kind {
            ToolKind::Mcp => ("MCP".into(), title),
            ToolKind::Bash => (
                title,
                text::without_cd(arg("command").unwrap_or(""), cwd).into(),
            ),
            ToolKind::Agent if detail.is_empty() => (title, arg("prompt").unwrap_or("").into()),
            ToolKind::Other if detail.is_empty() => (
                title,
                ["file_path", "command", "path", "query", "url"]
                    .iter()
                    .find_map(|key| arg(key))
                    .unwrap_or("")
                    .into(),
            ),
            _ => (title, detail),
        };
        let change = match kind {
            ToolKind::Write => arg("content").map(|after| FileChange {
                before: None,
                after: after.into(),
            }),
            ToolKind::Edit => arg("new_string").map(|after| FileChange {
                before: arg("old_string").map(String::from),
                after: after.into(),
            }),
            _ => None,
        };
        let target = text::clean(&target);
        Some(Self {
            id: id.clone(),
            kind,
            title: clip_line(text::clean(&title).lines().next().unwrap_or(""), 48).into_owned(),
            target: header_target(target.trim_end()),
            status: ToolStatus::Running,
            duration: None,
            result: None,
            change,
            input: input.clone(),
        })
    }

    /// Applies the result of this call. Session messages carry no call timing.
    pub fn finish(&mut self, output: &str, is_error: bool, duration: Option<Duration>) {
        let text = text::clean(output);
        let text = text.trim_end();
        let result_text = text
            .match_indices(POST_TOOL_USE_MARKER)
            .find_map(|(index, _)| text[..index].strip_suffix("\n\n"))
            .unwrap_or(text);
        let exit_code = if self.kind == ToolKind::Bash && is_error {
            result_text.trim_end().lines().next_back().and_then(|line| {
                line.strip_prefix(BASH_EXIT_CODE_PREFIX)?
                    .strip_suffix(']')?
                    .parse()
                    .ok()
            })
        } else {
            None
        };
        self.status = if is_error {
            if exit_code.is_some() {
                ToolStatus::Failed
            } else {
                failure_status(result_text)
            }
        } else {
            ToolStatus::Done
        };
        self.duration = duration;
        let summary = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map_or_else(
                || "No output".into(),
                |line| clip_line(line, 90).into_owned(),
            );
        self.result = Some(ToolOutput {
            text: clip_lines(text),
            summary,
            exit_code,
        });
    }

    pub(super) fn display_input(&self) -> String {
        let render_value = |value: &Value| match value {
            Value::String(value) => text::clean(value),
            value => serde_json::to_string_pretty(&text::clean_value(value))
                .expect("a JSON value serializes as JSON"),
        };
        let input = if let Some(fields) = self.input.as_object().filter(|fields| !fields.is_empty())
        {
            fields
                .iter()
                .map(|(key, value)| {
                    format!("{}\n{}", text::clean(key), render_value(value).trim_end())
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            render_value(&self.input)
        };
        clip_lines(input.trim_end())
    }

    pub fn accessible_label(&self) -> String {
        let mut label = if self.target.is_empty() {
            format!("{}, {}", self.title, self.status.label())
        } else {
            format!("{} {}, {}", self.title, self.target, self.status.label())
        };
        if let Some(duration) = self.duration_label() {
            label.push_str(&format!(", {duration}"));
        }
        if let Some(result) = &self.result {
            if let Some(code) = result.exit_code {
                label.push_str(&format!(", exit {code}"));
            } else {
                label.push_str(&format!(", {}", result.summary));
            }
        }
        label
    }

    pub(super) fn duration_label(&self) -> Option<String> {
        self.duration.map(|duration| {
            if duration < Duration::from_secs(1) {
                format!("{} ms", duration.as_millis())
            } else {
                format!("{:.1} s", duration.as_secs_f64())
            }
        })
    }
}

fn header_target(target: &str) -> String {
    let mut lines = target.lines();
    let first = lines.next().unwrap_or("");
    let more = lines.count();
    if more == 0 {
        return clip_line(first, 90).into_owned();
    }
    let suffix = format!(" (+{more} {})", if more == 1 { "line" } else { "lines" });
    format!("{}{suffix}", clip_line(first, 90 - suffix.len()))
}

fn clip_lines(text: &str) -> String {
    text.lines()
        .map(|line| clip_line(line, MAX_LINE_CHARS))
        .collect::<Vec<_>>()
        .join("\n")
}

fn clip_line(line: &str, limit: usize) -> Cow<'_, str> {
    if line.len() <= limit {
        return Cow::Borrowed(line);
    }
    let mut chars = line.char_indices();
    let Some((mut end, next)) = chars.nth(limit - 1) else {
        return Cow::Borrowed(line);
    };
    if chars.next().is_none() {
        return Cow::Borrowed(line);
    }
    if combining(next) {
        // Drop the whole trailing cluster when its mark cannot fit.
        for (index, ch) in line[..end].char_indices().rev() {
            end = index;
            if !combining(ch) {
                break;
            }
        }
    }
    Cow::Owned(format!("{}…", &line[..end]))
}

fn combining(ch: char) -> bool {
    matches!(ch, '\u{0300}'..='\u{036f}' | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

fn failure_status(output: &str) -> ToolStatus {
    let first = output.lines().next().unwrap_or("");
    if matches!(
        first,
        INTERRUPTED_BEFORE_RUN | SKIPPED_AFTER_STOP | TURN_LIMIT_REACHED
    ) || first.starts_with(HOOK_ENDED_TURN_PREFIX)
        || output
            .split("\n\n")
            .any(|part| part.trim_end().ends_with(STOPPED))
    {
        ToolStatus::Cancelled
    } else if first
        .strip_prefix(USER_DECLINED)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(" ("))
        || first.starts_with(DENY_RULE_PREFIX)
        || first.starts_with(HOOK_BLOCK_PREFIX)
        || first.starts_with(PLAN_MODE_DENIAL_PREFIX)
        || first.starts_with(WORK_SCOPE_REFUSAL_PREFIX)
        || first.starts_with(NOT_RUN_PREFIX) && first.contains(PERMISSION_WITHOUT_PROMPT)
    {
        ToolStatus::Denied
    } else {
        ToolStatus::Failed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolRow {
    /// The (entry, block) position of the first call in the row.
    pub at: (usize, usize),
    cards: Vec<ToolCard>,
}

impl ToolRow {
    pub fn cards(&self) -> &[ToolCard] {
        &self.cards
    }

    pub(super) fn into_cards(self) -> Vec<ToolCard> {
        self.cards
    }

    pub fn read_summary(&self) -> Option<String> {
        if self.cards.len() < 2 {
            return None;
        }
        let files = self
            .cards
            .iter()
            .filter(|card| card.kind == ToolKind::Read)
            .count();
        let searches = self.cards.len() - files;
        let read = || format!("Read {files} file{}", if files == 1 { "" } else { "s" });
        let searched = |verb| {
            format!(
                "{verb} {searches} time{}",
                if searches == 1 { "" } else { "s" }
            )
        };
        Some(match (files, searches) {
            (0, _) => searched("Searched"),
            (_, 0) => read(),
            _ => format!("{}, {}", read(), searched("searched")),
        })
    }
}

/// Projects tool rows at their original call positions. A result counts
/// only for a call in the preceding assistant message, as in session replay.
/// The transcript can emit a row at each `at` and skip the original tool blocks.
/// In a live turn, unanswered calls in the last assistant batch stay running.
pub fn tool_rows(entries: &[Entry], cwd: &Path, live: bool) -> Vec<ToolRow> {
    let mut rows: Vec<ToolRow> = Vec::new();
    let mut read_run = false;
    let active_batch = live
        .then(|| {
            entries
                .iter()
                .rposition(|entry| matches!(entry, Entry::Said(Message::Assistant { .. })))
        })
        .flatten();
    for (entry_index, entry) in entries.iter().enumerate() {
        let Entry::Said(message) = entry else {
            read_run = false;
            continue;
        };
        let (content, mine) = match message {
            Message::Assistant { content } => (content, false),
            Message::User { content } => (content, true),
        };
        // The core attaches tool images after the results in the same message.
        let tool_images = mine
            && content
                .iter()
                .any(|block| matches!(block, Block::ToolResult { .. }));
        let mut results = match entries.get(entry_index + 1) {
            Some(Entry::Said(Message::User { content }))
                if matches!(message, Message::Assistant { .. }) =>
            {
                content
                    .iter()
                    .filter_map(|block| match block {
                        Block::ToolResult {
                            id,
                            output,
                            is_error,
                        } => Some((id.as_str(), (output.as_str(), *is_error))),
                        _ => None,
                    })
                    .collect::<HashMap<_, _>>()
            }
            _ => HashMap::new(),
        };
        for (block_index, block) in content.iter().enumerate() {
            match block {
                Block::ToolCall { .. } if matches!(message, Message::Assistant { .. }) => {
                    let Some(mut card) = ToolCard::from_call(block, cwd) else {
                        continue;
                    };
                    if let Some((output, is_error)) = results.remove(card.id.as_str()) {
                        card.finish(output, is_error, None);
                    } else if Some(entry_index) != active_batch {
                        card.finish(INTERRUPTED_BEFORE_RUN, true, None);
                    }
                    let joins = matches!(card.kind, ToolKind::Read | ToolKind::Search)
                        && card.status == ToolStatus::Done;
                    if read_run && joins {
                        rows.last_mut()
                            .expect("a run starts with a row")
                            .cards
                            .push(card);
                    } else {
                        rows.push(ToolRow {
                            at: (entry_index, block_index),
                            cards: vec![card],
                        });
                    }
                    read_run = joins;
                }
                Block::Text { text } if text == compact::INTERRUPTED => read_run = false,
                Block::Text { text }
                    if !text.trim().is_empty() && !(mine && text.starts_with('[')) =>
                {
                    read_run = false
                }
                Block::Image { .. } if !tool_images => read_run = false,
                _ => {}
            }
        }
    }
    rows
}
