//! The blocking core stays on one worker thread. Owned updates cross to
//! GPUI, and each permission question carries its own one-shot reply.

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;

use crate::transcript::{self, Item};
use axio_core::front_end::{
    ABORTED, Event, FrontEnd, InputWake, Permission, SavedSession, Session, SessionHost,
};
use axio_core::text;
use axio_core::workspace::{ImportDecision, ImportReview, Notice, SetupHost};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::Waker;

pub(crate) enum Update {
    Row(Item),
    Permission(PermissionRequest),
    Done(Result<(), String>),
}

pub(crate) struct PermissionRequest {
    pub prompt: String,
    pub detail: Option<String>,
    pub options: Vec<String>,
    pub answer: mpsc::Sender<Option<usize>>,
}

impl PermissionRequest {
    pub fn reply(self, answer: Option<usize>) {
        let _ = self.answer.send(answer);
    }
}

pub(crate) struct Worker(mpsc::Sender<Command>);

enum Command {
    Prompt(Request),
    End(mpsc::Sender<()>),
}

#[derive(Default)]
pub(crate) struct UpdateWake(Mutex<Option<Waker>>);

impl UpdateWake {
    pub fn register(&self, waker: &Waker) {
        self.0
            .lock()
            .unwrap()
            .get_or_insert_with(|| waker.clone())
            .clone_from(waker);
    }

    pub(crate) fn wake(&self) {
        let pending = self.0.lock().unwrap().take();
        if let Some(waker) = pending {
            waker.wake();
        }
    }
}

struct Updates {
    tx: Option<mpsc::Sender<Update>>,
    wake: Arc<UpdateWake>,
}

impl Updates {
    fn send(&self, update: Update) -> bool {
        let sent = self.tx.as_ref().unwrap().send(update).is_ok();
        self.wake.wake();
        sent
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        drop(self.tx.take());
        self.wake.wake();
    }
}

struct Request {
    prompt: String,
    updates: Updates,
    control: Arc<Control>,
}

#[derive(Default)]
struct Control {
    stopped: AtomicBool,
    wake: Mutex<Option<InputWake>>,
}

pub(crate) struct Running {
    pub updates: mpsc::Receiver<Update>,
    pub wake: Arc<UpdateWake>,
    control: Arc<Control>,
}

impl Running {
    pub fn stop(&self) {
        self.control.stopped.store(true, Ordering::Relaxed);
        let wake = self.control.wake.lock().unwrap().clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    pub fn stopping(&self) -> bool {
        self.control.stopped.load(Ordering::Relaxed)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Worker {
    pub fn spawn(mut saved: SavedSession) -> Result<Self, String> {
        let cwd = saved.info().cwd.clone();
        let home = saved.home().to_path_buf();
        let (commands, requests) = mpsc::channel::<Command>();
        std::thread::Builder::new()
            .name("axio-gui-turn".into())
            .spawn(move || {
                let mut session = None;
                let mut end = None;
                for command in requests {
                    let request = match command {
                        Command::Prompt(request) => request,
                        Command::End(ack) => {
                            end = Some(ack);
                            break;
                        }
                    };
                    let mut ui = Adapter {
                        updates: &request.updates,
                        control: &request.control,
                        cwd: &cwd,
                    };
                    let result = (|| {
                        if ui.interrupted() {
                            return Err(ABORTED.into());
                        }
                        if session.is_none() {
                            let mut host = GuiSetupHost(&request.updates);
                            session = Some(host.resume(&home, &mut saved, &mut ui)?);
                        }
                        if ui.interrupted() {
                            return Err(ABORTED.into());
                        }
                        session.as_mut().unwrap().prompt(&request.prompt, &mut ui)
                    })();
                    if let Err(error) = &result
                        && let Some(row) = transcript::row(Event::TurnError(error), &cwd)
                    {
                        request.updates.send(Update::Row(row));
                    }
                    let _ = request.updates.send(Update::Done(result));
                }
                if let Some(session) = session {
                    session.end(&mut Closed);
                }
                axio_core::background::stop_all();
                if let Some(ack) = end {
                    let _ = ack.send(());
                }
            })
            .map_err(|e| format!("could not start the turn worker: {e}"))?;
        Ok(Self(commands))
    }

    pub fn send(&self, prompt: String) -> Result<Running, String> {
        let (updates, receiver) = mpsc::channel();
        let control = Arc::new(Control::default());
        let wake = Arc::new(UpdateWake::default());
        self.0
            .send(Command::Prompt(Request {
                prompt,
                updates: Updates {
                    tx: Some(updates),
                    wake: wake.clone(),
                },
                control: control.clone(),
            }))
            .map_err(|_| "the turn worker has closed".to_string())?;
        Ok(Running {
            updates: receiver,
            control,
            wake,
        })
    }

    pub fn end(self) -> mpsc::Receiver<()> {
        let (ack, received) = mpsc::channel();
        let _ = self.0.send(Command::End(ack));
        received
    }
}

struct GuiSetupHost<'a>(&'a Updates);

impl GuiSetupHost<'_> {
    fn resume(
        &mut self,
        home: &Path,
        saved: &mut SavedSession,
        ui: &mut dyn FrontEnd,
    ) -> Result<Session, String> {
        axio_core::private::dir(home).map_err(|e| format!("{}: {e}", home.display()))?;
        axio_core::auth::set_home(home);
        axio_core::private::set_logs(home.join("logs"));
        axio_core::authlog::set_launch("gui");
        Session::resume(saved, self, ui)
    }
}

impl SessionHost for GuiSetupHost<'_> {}

impl SetupHost for GuiSetupHost<'_> {
    fn notice(&mut self, notice: Notice<'_>) {
        let message = match notice {
            Notice::Untrusted => {
                "Project configuration was left out because it is untrusted.".into()
            }
            Notice::Duplicate(what) => format!("Ignored duplicate {what}."),
            Notice::InvalidRule(rule) => format!("Ignored invalid permission rule {rule}."),
            Notice::SkippedHook(why) => format!("Skipped hook: {why}"),
            Notice::SkippedMcp(why) => format!("Skipped MCP server: {why}"),
            Notice::McpFailed(why) => format!("MCP server failed to start: {why}"),
            Notice::McpPending(line) => line.into(),
            Notice::SkippedRole(why) => format!("Skipped role file: {why}"),
            Notice::DeprecatedSetting(key) => format!("{key} is deprecated and ignored."),
            Notice::ImportLater => return,
        };
        let _ = self.0.send(Update::Row(Item::Notice {
            text: text::clean(&message),
            error: false,
        }));
    }

    fn trust_project(&mut self, _: &Path, _: &[PathBuf]) -> Result<bool, String> {
        Ok(false)
    }

    fn pick_session(&mut self, _: &[axio_core::session::Summary]) -> Result<usize, String> {
        Err("no saved session was selected".into())
    }

    fn review_imports(&mut self, _: ImportReview<'_>) -> Result<ImportDecision, String> {
        Ok(ImportDecision::Later)
    }

    fn choose_import(&mut self, _: &axio_core::import::Item) -> Result<bool, String> {
        Ok(false)
    }

    fn executable(&mut self) -> Result<PathBuf, String> {
        std::env::current_exe().map_err(|e| e.to_string())
    }
}

struct Closed;

impl FrontEnd for Closed {
    fn event(&mut self, _: Event<'_>) {}
}

struct Adapter<'a> {
    updates: &'a Updates,
    control: &'a Control,
    cwd: &'a Path,
}

impl FrontEnd for Adapter<'_> {
    fn event(&mut self, event: Event<'_>) {
        // The completion message carries the error once, including failures to resume.
        if matches!(event, Event::TurnError(_)) {
            return;
        }
        if let Some(row) = transcript::row(event, self.cwd) {
            let _ = self.updates.send(Update::Row(row));
        }
    }

    fn interrupted(&mut self) -> bool {
        self.control.stopped.load(Ordering::Relaxed)
    }

    fn set_input_waker(&mut self, wake: Option<InputWake>) {
        *self.control.wake.lock().unwrap() = wake;
    }

    fn can_ask_permission(&self) -> bool {
        true
    }

    fn permission(&mut self, question: Permission<'_>) -> Option<usize> {
        let (answer, received) = mpsc::channel();
        let request = PermissionRequest {
            prompt: text::clean(question.prompt),
            detail: question
                .tool
                .map(|(name, input)| permission_detail(name, input)),
            options: question
                .options
                .iter()
                .map(|option| text::clean(option))
                .collect(),
            answer,
        };
        if self.interrupted() || !self.updates.send(Update::Permission(request)) {
            return None;
        }
        let answer = received.recv().ok().flatten();
        if self.interrupted() {
            return None;
        }
        answer
    }

    fn confirm(&mut self, prompt: &str) -> bool {
        self.permission(Permission {
            prompt,
            options: &["Yes".into(), "No".into()],
            tool: None,
        }) == Some(0)
    }
}

fn permission_detail(name: &str, input: &serde_json::Value) -> String {
    let mut preview = format!("{}\n", text::clean(name));
    let json = serde_json::to_string_pretty(input).unwrap_or_default();
    for ch in json.chars() {
        // Directional controls must not rearrange the command in the dialog.
        if matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            preview.extend(ch.escape_unicode());
        } else {
            preview.push(ch);
        }
    }
    preview
}
