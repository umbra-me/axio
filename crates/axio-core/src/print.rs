//! `axio -p --output-format json|stream-json`: one turn as JSON on the
//! writer the host supplies (stdout for the binary), for scripts and CI, in
//! place of the terminal's drawing.

use crate::agent::Agent;
use crate::front_end::{Event, FrontEnd};
use crate::provider::Usage;
use crate::tool_status::NOT_RUN_MARKER;
use serde_json::{Value, json};
use std::io::Write;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Format {
    #[default]
    Text,
    /// One object once the turn has ended.
    Json,
    /// A line for each step as it happens, then the same object.
    StreamJson,
}

impl Format {
    pub fn parse(s: &str) -> Result<Format, String> {
        match s {
            "text" => Ok(Format::Text),
            "json" => Ok(Format::Json),
            "stream-json" => Ok(Format::StreamJson),
            _ => Err(format!(
                "--output-format takes text, json or stream-json, not {s}"
            )),
        }
    }
}

/// Keeps what the final object needs, and in stream mode writes each step
/// as a line. Once the reader has gone, the turn stops.
struct Lines<'a> {
    out: &'a mut dyn Write,
    /// Where a notice goes in json mode, which keeps stdout to one object.
    notice: &'a mut dyn FnMut(&str),
    stream: bool,
    usage: Usage,
    /// The call the next `tool_end` is about.
    call: Option<(String, Value)>,
    /// Calls that needed a permission no one was there to give.
    refused: Vec<Value>,
    gone: bool,
}

impl Lines<'_> {
    fn emit(&mut self, v: Value) {
        #[cfg(feature = "ordered-json")]
        let v = {
            let mut v = v;
            v.sort_all_objects();
            v
        };
        if writeln!(self.out, "{v}")
            .and_then(|_| self.out.flush())
            .is_err()
        {
            self.gone = true;
        }
    }

    fn step(&mut self, v: Value) {
        if self.stream {
            self.emit(v);
        }
    }
}

impl FrontEnd for Lines<'_> {
    fn local_tool(&self, _: &str) -> bool {
        true
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Text(text) => self.step(json!({"type": "text", "text": text})),
            Event::ToolStart { name, input, .. } => self.tool_start(name, input),
            Event::ToolEnd(result) => self.tool_end(result),
            Event::Usage(usage) => self.usage(usage),
            Event::Notice(text) => self.notice(text),
            _ => {}
        }
    }

    fn interrupted(&mut self) -> bool {
        self.gone
    }
}

impl Lines<'_> {
    fn tool_start(&mut self, name: &str, input: &Value) {
        self.step(json!({"type": "tool", "name": name, "input": input}));
        self.call = Some((name.into(), input.clone()));
    }

    fn tool_end(&mut self, result: &Result<String, String>) {
        let (ok, text) = match result {
            Ok(text) => (true, text),
            Err(text) => (false, text),
        };
        self.step(json!({"type": "tool_end", "ok": ok, "text": text}));
        if let Some((name, input)) = self.call.take()
            && !ok
            && text.starts_with(NOT_RUN_MARKER)
        {
            self.refused
                .push(json!({"name": name, "input": input, "reason": text}));
        }
    }

    fn usage(&mut self, u: Usage) {
        self.usage.input += u.input;
        self.usage.output += u.output;
        self.usage.cache_read += u.cache_read;
        self.usage.cache_write += u.cache_write;
    }

    fn notice(&mut self, text: &str) {
        if self.stream {
            self.emit(json!({"type": "notice", "text": text}));
        } else {
            (self.notice)(text);
        }
    }
}

/// Runs one prompt and writes it to `out` as `format` asks; in json mode
/// notices go to `notice`. Returns whether the turn succeeded; a failure is
/// the last line too, as an `error` object.
pub fn run(
    agent: &mut Agent,
    source: &str,
    prompt: &str,
    format: Format,
    out: &mut dyn Write,
    notice: &mut dyn FnMut(&str),
) -> bool {
    let session = agent.session.as_ref().map(|s| s.path.display().to_string());
    let model = format!("{}/{}", agent.model.provider, agent.model.id);
    let mut lines = Lines {
        out,
        notice,
        stream: format == Format::StreamJson,
        usage: Usage::default(),
        call: None,
        refused: Vec::new(),
        gone: false,
    };
    lines.step(json!({"type": "start", "model": model, "session": session,
                      "cwd": agent.cwd, "tools": agent.tool_names()}));
    let result = agent
        .start(source, &mut lines)
        .and_then(|()| agent.prompt(prompt, &mut lines));
    agent.end("other", &mut lines);
    let u = lines.usage;
    let mut last = json!({
        "model": model,
        "session": session,
        "usage": {"input": u.input, "output": u.output,
                  "cacheRead": u.cache_read, "cacheWrite": u.cache_write},
        "spend": agent.spent(),
        "refused": std::mem::take(&mut lines.refused),
    });
    let ok = result.is_ok();
    match result {
        Ok(()) => {
            last["type"] = json!("result");
            last["text"] = json!(
                agent
                    .messages
                    .last()
                    .filter(|m| matches!(m, crate::message::Message::Assistant { .. }))
                    .map(|m| m.text())
                    .unwrap_or_default()
            );
        }
        Err(e) => {
            last["type"] = json!("error");
            last["message"] = json!(e);
        }
    }
    lines.emit(last);
    ok
}

/// A run stopped before its turn, such as one with no sign-in: the
/// `error` object that ends either format, alone.
pub fn stopped(model: &str, message: &str, out: &mut dyn Write) {
    let last = json!({"type": "error", "model": model, "session": null, "message": message});
    let _ = writeln!(out, "{last}").and_then(|_| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Delta, Model, Reply, Stop};
    use std::io;

    #[test]
    fn a_broken_stream_writer_stops_before_the_next_delta() {
        #[derive(Default)]
        struct Writer {
            bytes: Vec<u8>,
            flushes: usize,
        }

        impl Write for Writer {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.bytes.write(bytes)
            }

            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                if self.flushes == 2 {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Ok(())
            }
        }

        let mut agent = Agent::new(
            Model::parse("golden/fixture"),
            "/fixture".into(),
            String::new(),
        );
        agent.set_complete(|_, on| {
            on(Delta::Text("first"));
            on(Delta::Text("second"));
            Ok(Reply {
                content: Vec::new(),
                stop: Stop::EndTurn,
                usage: Usage::default(),
            })
        });
        let mut writer = Writer::default();
        assert!(!run(
            &mut agent,
            "startup",
            "go",
            Format::StreamJson,
            &mut writer,
            &mut |text| panic!("no notice expected: {text}"),
        ));
        let bytes = String::from_utf8(writer.bytes).unwrap();
        let mut lines = bytes.lines();
        assert!(lines.next().unwrap().ends_with(r#""type":"start"}"#));
        assert_eq!(lines.next(), Some(r#"{"text":"first","type":"text"}"#));
        let last: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(last["type"], "error");
        assert_eq!(last["message"], crate::agent::ABORTED);
        assert_eq!(lines.next(), None);
        assert_eq!(writer.flushes, 3);
    }
}
