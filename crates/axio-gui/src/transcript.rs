//! What a session window shows, built only from the core's public
//! interface: a saved session's history (`session::history`, which `axio
//! export` reads too) and the turn events every front end receives
//! (`front_end::Event`). It holds no GPUI types, so tests drive it from
//! recorded sessions without a window.

use axio_core::compact;
use axio_core::front_end::{ABORTED, Event, FrontEnd};
use axio_core::message::{Block, Message};
use axio_core::session::{self, Entry};
use axio_core::text;
use std::path::{Path, PathBuf};

/// How much of a tool's output a row shows before "N more lines".
pub const PREVIEW_LINES: usize = 8;

/// One row of the transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// What the person typed.
    Prompt(String),
    /// The model's words.
    Reply(String),
    /// The model's streamed reasoning summary.
    Thinking(String),
    /// A tool call: its title and the detail the terminal shows beside it.
    Tool { title: String, detail: String },
    /// The start of a tool's output, and how many lines are left out.
    Output {
        preview: String,
        more: usize,
        error: bool,
    },
    /// An image the person attached.
    Image,
    /// The person stopped the turn.
    Stopped,
    /// The history before this was replaced by a summary.
    Compacted,
    /// A notice or an error from a turn.
    Notice { text: String, error: bool },
}

/// A session as rows.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub items: Vec<Item>,
    /// Messages read from the session.
    pub messages: usize,
    /// The working directory tool paths are shown relative to.
    pub cwd: PathBuf,
}

impl Transcript {
    pub fn new(cwd: &Path) -> Transcript {
        Transcript {
            cwd: cwd.to_path_buf(),
            ..Transcript::default()
        }
    }

    /// Reads a saved session.
    pub fn load(path: &Path, cwd: &Path) -> Result<Transcript, String> {
        Ok(Transcript::from_history(&session::history(path)?, cwd))
    }

    /// Everything said in a session, in order, as `session::history` gives it.
    pub fn from_history(entries: &[Entry], cwd: &Path) -> Transcript {
        let mut t = Transcript::new(cwd);
        for entry in entries {
            match entry {
                Entry::Compacted(_) => t.items.push(Item::Compacted),
                Entry::Said(message) => t.message(message),
            }
        }
        t
    }

    fn message(&mut self, message: &Message) {
        self.messages += 1;
        let (content, mine) = match message {
            Message::User { content } => (content, true),
            Message::Assistant { content } => (content, false),
        };
        for block in content {
            match block {
                Block::Text { text } if text == compact::INTERRUPTED => {
                    self.items.push(Item::Stopped)
                }
                // Hook context and other notes axio adds to a prompt, which
                // the terminal leaves out too.
                Block::Text { text } if mine && text.starts_with('[') => {}
                Block::Text { text } if text.trim().is_empty() => {}
                Block::Text { text } if mine => self.items.push(Item::Prompt(clean(text))),
                Block::Text { text } => self.push(Item::Reply(text::clean(text))),
                Block::ToolCall { name, input, .. } => {
                    self.items.push(tool(name, input, &self.cwd))
                }
                Block::ToolResult {
                    output: value,
                    is_error,
                    ..
                } => self.items.push(output(value, *is_error)),
                Block::Image { .. } => self.items.push(Item::Image),
                Block::Opaque { .. } => {}
            }
        }
    }

    /// The first thing the person asked, for the window's title.
    pub fn first_prompt(&self) -> Option<&str> {
        self.items.iter().find_map(|i| match i {
            Item::Prompt(p) => Some(p.as_str()),
            _ => None,
        })
    }

    pub(crate) fn push(&mut self, item: Item) {
        match item {
            Item::Reply(piece) => match self.items.last_mut() {
                Some(Item::Reply(text)) => text.push_str(&piece),
                _ => self.items.push(Item::Reply(piece)),
            },
            Item::Thinking(piece) => match self.items.last_mut() {
                Some(Item::Thinking(text)) => text.push_str(&piece),
                _ if piece.trim().is_empty() => {}
                _ => self.items.push(Item::Thinking(piece)),
            },
            _ => self.items.push(item),
        }
    }
}

fn clean(s: &str) -> String {
    text::clean(s).trim().to_string()
}

/// The owned part of a borrowed event that the transcript displays.
pub(crate) fn row(event: Event<'_>, cwd: &Path) -> Option<Item> {
    Some(match event {
        Event::Text(piece) => Item::Reply(text::clean(piece)),
        Event::ThinkingText(piece) => {
            let text = text::clean(piece);
            if text.is_empty() {
                return None;
            }
            Item::Thinking(text)
        }
        Event::ToolStart { name, input, .. } => tool(name, input, cwd),
        Event::ToolEnd(result) => match result {
            Ok(value) => output(value, false),
            Err(value) => output(value, true),
        },
        Event::Notice(text) => Item::Notice {
            text: clean(text),
            error: false,
        },
        Event::TurnError(ABORTED) => Item::Stopped,
        Event::TurnError(text) => Item::Notice {
            text: clean(text),
            error: true,
        },
        _ => return None,
    })
}

fn tool(name: &str, input: &serde_json::Value, cwd: &Path) -> Item {
    let (title, detail) = text::tool_title(name, input, cwd);
    Item::Tool {
        title: clean(&title),
        detail: clean(&detail),
    }
}

fn output(output: &str, error: bool) -> Item {
    let output = text::clean(output);
    let mut lines = output.trim_end().lines();
    let preview = lines
        .by_ref()
        .take(PREVIEW_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    Item::Output {
        preview,
        more: lines.count(),
        error,
    }
}

impl FrontEnd for Transcript {
    fn local_tool(&self, _: &str) -> bool {
        true
    }

    fn event(&mut self, event: Event<'_>) {
        if let Some(item) = row(event, &self.cwd) {
            self.push(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn recorded(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/sessions")
            .join(name)
    }

    fn output(preview: &str, more: usize, error: bool) -> Item {
        Item::Output {
            preview: preview.into(),
            more,
            error,
        }
    }

    #[test]
    fn a_recorded_session_becomes_rows() {
        let t = Transcript::load(&recorded("small.jsonl"), Path::new("/work")).unwrap();
        let eight: Vec<String> = (1..=8).map(|i| format!("line {i}")).collect();
        assert_eq!(
            t.items,
            [
                // The hook's context is left out, as in the terminal.
                Item::Prompt("Fix the failing parser test".into()),
                Item::Reply("I'll run the tests first.".into()),
                Item::Tool {
                    title: "Bash".into(),
                    detail: "cargo test -p parser".into(),
                },
                output(&eight.join("\n"), 2, true),
                Item::Tool {
                    title: "Edit".into(),
                    detail: "src/parse.rs".into(),
                },
                output("edited /work/src/parse.rs", 0, false),
                // A reply in two pieces is one row.
                Item::Reply("Fixed: the parser now closes the bracket it opened.".into()),
                // What came before a compaction stays, marked.
                Item::Compacted,
                Item::Prompt("Now add a test".into()),
                Item::Image,
                // Thinking is not shown.
                Item::Reply("Adding one.".into()),
                Item::Stopped,
            ]
        );
        assert_eq!(t.messages, 9);
        assert_eq!(t.first_prompt(), Some("Fix the failing parser test"));
    }

    #[test]
    fn a_missing_session_is_an_error() {
        let err = Transcript::load(&recorded("none.jsonl"), Path::new("/work")).unwrap_err();
        assert!(err.contains("none.jsonl"), "{err}");
    }

    #[test]
    fn turn_events_become_the_same_rows() {
        let mut t = Transcript::new(Path::new("/work"));
        for piece in ["Let me ", "look", "."] {
            t.event(Event::Text(piece));
        }
        let input = json!({"command": "ls src"});
        t.event(Event::ToolStart {
            id: Some("fixture"),
            name: "Bash",
            input: &input,
        });
        t.event(Event::ToolEnd(&Ok("a.rs\nb.rs".into())));
        t.event(Event::Text("\x1b]52;c;aGk=\x07Done"));
        t.event(Event::Thinking);
        t.event(Event::Notice("compacted"));
        t.event(Event::TurnError("rate limited"));
        assert_eq!(
            t.items,
            [
                Item::Reply("Let me look.".into()),
                Item::Tool {
                    title: "Bash".into(),
                    detail: "ls src".into(),
                },
                output("a.rs\nb.rs", 0, false),
                // Escape sequences from outside never reach the screen.
                Item::Reply("Done".into()),
                Item::Notice {
                    text: "compacted".into(),
                    error: false,
                },
                Item::Notice {
                    text: "rate limited".into(),
                    error: true,
                },
            ]
        );
    }
}
