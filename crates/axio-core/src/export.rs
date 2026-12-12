//! `axio export`: a saved session as Markdown, to read or to pass on.

use crate::message::{Block, Message};
use crate::session::{self, Entry};
use crate::tool_status::NOT_RUN_MARKER;
use serde_json::Value;
use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

/// The session's header line: its folder and the day it started.
fn header(path: &Path) -> (PathBuf, Option<String>) {
    let first = std::fs::File::open(path)
        .ok()
        .and_then(|f| std::io::BufReader::new(f).lines().next()?.ok())
        .and_then(|l| serde_json::from_str::<Value>(&l).ok())
        .unwrap_or_default();
    let day = first["created_ms"].as_u64().map(|ms| {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
        crate::context::iso_time(at)[..10].to_string()
    });
    (first["cwd"].as_str().unwrap_or_default().into(), day)
}

/// `text` as inline code, whatever backticks it holds.
fn code(text: &str) -> String {
    let ticks = "`".repeat(longest_run(text) + 1);
    match ticks.len() {
        1 => format!("`{text}`"),
        _ => format!("{ticks} {text} {ticks}"),
    }
}

/// `text` as a fenced block that its own fences cannot close.
fn fenced(kind: &str, text: &str) -> String {
    let fence = "`".repeat((longest_run(text) + 1).max(3));
    format!("{fence}{kind}\n{}\n{fence}\n\n", text.trim_end())
}

fn longest_run(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

struct Page {
    out: String,
    /// Whose words the text above is, so a turn of many steps has one heading.
    speaker: &'static str,
    /// Whether the last line was a tool call's, which the next call joins.
    listing: bool,
}

impl Page {
    fn say(&mut self, who: &'static str) {
        if self.speaker != who {
            self.block(&format!("## {who}\n\n"));
            self.speaker = who;
        }
    }

    /// Adds a paragraph, closing a list of tool calls before it.
    fn block(&mut self, text: &str) {
        if std::mem::take(&mut self.listing) {
            self.out.push('\n');
        }
        self.out.push_str(text);
    }
}

/// The session as Markdown. A tool call is one line; its input and output
/// are added only when `full`, because they hold whatever the tool saw.
pub fn markdown(path: &Path, full: bool) -> Result<String, String> {
    let entries = session::history(path)?;
    let (cwd, day) = header(path);
    let mut results: HashMap<&str, (&str, bool)> = HashMap::new();
    for entry in &entries {
        if let Entry::Said(Message::User { content }) = entry {
            for block in content {
                if let Block::ToolResult {
                    id,
                    output,
                    is_error,
                } = block
                {
                    results.insert(id, (output, *is_error));
                }
            }
        }
    }
    let mut out = String::from("# axio session\n\n");
    // Under the home folder it reads `~/…`, which names no one.
    let folder = crate::text::short_path(&cwd.display().to_string(), Path::new("/nonexistent"));
    let facts: Vec<String> = [(!folder.is_empty()).then(|| code(&folder)), day]
        .into_iter()
        .flatten()
        .collect();
    if !facts.is_empty() {
        out.push_str(&format!("{}\n\n", facts.join(" · ")));
    }
    let mut page = Page {
        out,
        speaker: "",
        listing: false,
    };
    for entry in &entries {
        let (who, content) = match entry {
            Entry::Compacted(summary) => {
                page.block("---\n\n_The conversation was compacted here: the agent went on from a summary of everything above._\n\n");
                if full {
                    page.out.push_str(&fenced("text", summary));
                }
                page.speaker = "";
                continue;
            }
            Entry::Said(Message::User { content }) => ("You", content),
            Entry::Said(Message::Assistant { content }) => ("axio", content),
        };
        for block in content {
            match block {
                Block::Text { text } if text == crate::compact::INTERRUPTED => {
                    page.say(who);
                    page.block("_Stopped by the user._\n\n");
                }
                Block::Text { text } if !text.trim().is_empty() => {
                    page.say(who);
                    page.block(&format!("{}\n\n", text.trim()));
                }
                Block::Image { .. } => {
                    page.say(who);
                    page.block("_[image]_\n\n");
                }
                Block::ToolCall { id, name, input } => {
                    page.say(who);
                    let (_, detail) = crate::text::tool_title(name, input, &cwd);
                    let result = results.get(id.as_str());
                    let ended = match result {
                        Some((output, true)) if output.starts_with(NOT_RUN_MARKER) => " (not run)",
                        Some((_, true)) => " (failed)",
                        _ => "",
                    };
                    let detail = match detail.as_str() {
                        "" => String::new(),
                        d => format!(" {}", code(d)),
                    };
                    page.out.push_str(&format!("- **{name}**{detail}{ended}\n"));
                    page.listing = true;
                    if full {
                        let input = serde_json::to_string_pretty(input).unwrap_or_default();
                        page.block(&fenced("json", &input));
                        if let Some((output, _)) = result {
                            page.block(&fenced("text", output));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let out = page.out;
    Ok(out.trim_end().to_string() + "\n")
}
