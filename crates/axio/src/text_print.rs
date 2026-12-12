//! One plain-text turn in the CLI-only build.

use axio_core::agent::Agent;
use axio_core::front_end::{Event, FrontEnd};
use axio_core::text::turn::{self, Shown, Style, ToolCall};
use axio_core::{background, text};
use serde_json::Value;
use std::io::{self, StdoutLock, Write};
use std::path::Path;

struct Plain<'a> {
    out: StdoutLock<'a>,
    cwd: &'a Path,
    last: Shown,
    tool: Option<ToolCall>,
    mid_line: bool,
    error: Option<io::Error>,
}

impl Plain<'_> {
    fn write(&mut self, text: &str) {
        if self.error.is_some() {
            return;
        }
        self.error = self
            .out
            .write_all(text.as_bytes())
            .and_then(|()| self.out.flush())
            .err();
    }

    fn text(&mut self, part: &str) {
        let part = text::clean(part);
        if part.is_empty() {
            return;
        }
        // The redirected TUI skips blank deltas until the first visible text.
        self.mid_line = !part.ends_with('\n');
        if !part.trim().is_empty() || self.last == Shown::Text {
            self.shown(Shown::Text);
            self.write(&part);
        }
    }

    fn finish_line(&mut self) {
        if std::mem::take(&mut self.mid_line) {
            self.write("\n");
        }
    }

    fn shown(&mut self, next: Shown) {
        if self.last.change(next) {
            eprintln!();
        }
    }

    fn tool_start(&mut self, name: &str, input: &Value) {
        self.finish_line();
        self.shown(Shown::Tool);
        let (name, input) = (text::clean(name), text::clean_value(input));
        let (title, detail) = text::tool_title(&name, &input, self.cwd);
        eprintln!("{}", turn::tool_header(&name, &title, &detail, plain));
        self.tool = Some(ToolCall::new(name, input, self.cwd));
    }

    fn tool_end(&mut self, result: &Result<String, String>) {
        let tool = self.tool.take().unwrap_or_default();
        for line in tool.result_lines(&turn::clean_result(result), self.cwd, plain) {
            eprintln!("  {line}");
        }
    }
}

fn plain(_: Style, line: &str) -> String {
    line.to_owned()
}

impl FrontEnd for Plain<'_> {
    fn local_tool(&self, _: &str) -> bool {
        true
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Text(part) => self.text(part),
            Event::ToolCallDelta(_) => self.finish_line(),
            Event::ToolStart { name, input, .. } => self.tool_start(name, input),
            Event::ToolEnd(result) => self.tool_end(result),
            Event::Notice(message) => {
                self.finish_line();
                eprintln!("{}", text::clean(message));
            }
            Event::Stopped(stop) => {
                self.finish_line();
                if let Some(note) = turn::stop_line(stop) {
                    eprintln!("{note}");
                }
            }
            Event::SubagentDone {
                label,
                result,
                summary,
                ..
            } => {
                self.tool = None;
                let error = result.as_ref().err().map(|error| text::clean(error));
                let line =
                    turn::subagent_line(&text::clean(label), error.as_deref(), summary, plain);
                eprintln!("  {line}");
            }
            _ => {}
        }
    }

    fn interrupted(&mut self) -> bool {
        self.error.is_some()
    }
}

pub fn run(
    agent: &mut Agent,
    source: &str,
    cwd: &Path,
    prompt: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    let mut front = Plain {
        out: io::stdout().lock(),
        cwd,
        last: Shown::Nothing,
        tool: None,
        mid_line: false,
        error: None,
    };
    agent.start(source, &mut front)?;
    let prompt = prompt()?;
    let result = agent.prompt(&prompt, &mut front);
    agent.end("other", &mut front);
    background::stop_all();
    front.error.map_or(result, |error| Err(error.to_string()))
}
