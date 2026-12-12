//! Blocking front-end callbacks for one session. Events borrow their payloads
//! for the duration of the call. A GUI can construct its adapter on a worker,
//! or move a `FrontEnd + Send` there, and forward owned updates to its UI thread.

use crate::cost::Spend;
use crate::message::{Block, Message};
use crate::provider::{Stop, Usage};
use crate::session;
use crate::tool_status::ASK_USER_UNAVAILABLE;
use crate::tool_types::{Answer, Question};
use crate::workspace::{self, Opened, Options, SetupHost};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The prompt ended because its front end interrupted it.
pub use crate::agent::ABORTED;

/// The caller owns the adapter and invokes it on the thread running the turn.
/// A blocking question should return on cancellation or connection closure.
pub trait FrontEnd {
    /// Receives an update at the point it occurs, in turn order.
    fn event(&mut self, event: Event<'_>);

    /// Whether the caller should stop the turn. Polled while work is in flight.
    fn interrupted(&mut self) -> bool {
        false
    }

    /// Installs a callback to call after making input available to `interrupted`.
    /// Adapters can clone it for each input producer. `None` ends the
    /// registration, and polling still works without one.
    fn set_input_waker(&mut self, _: Option<InputWake>) {}

    /// Takes queued messages to include with the next tool results.
    fn take_steered(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Whether a permission question can reach a person.
    fn can_ask_permission(&self) -> bool {
        false
    }

    /// Chooses a zero-based option. Closing the question returns `None`.
    fn permission(&mut self, _: Permission<'_>) -> Option<usize> {
        None
    }

    /// Asks a model's multiple-choice question in a front end with a user.
    fn answer_question(&mut self, _: Question<'_>) -> Result<Answer, &'static str> {
        Err(ASK_USER_UNAVAILABLE)
    }

    /// Asks a yes/no question. The default answer is no.
    fn confirm(&mut self, _: &str) -> bool {
        false
    }

    /// Runs a tool the front end owns. Returns `None` to use the local runner.
    fn remote_tool(&mut self, _: &str, _: &Value) -> Option<ToolReply> {
        None
    }
}

/// Wakes the turn thread from an input-producing thread.
pub type InputWake = Arc<dyn Fn() + Send + Sync>;

/// A tool result and any image blocks to send to the model.
pub type ToolReply = (Result<String, String>, Vec<Block>);

/// An ordered permission picker. The core interprets the selected index.
#[derive(Clone, Copy, Debug)]
pub struct Permission<'a> {
    pub prompt: &'a str,
    pub options: &'a [String],
    /// The tool and its input, or a marked preview for an oversized child input.
    pub tool: Option<(&'a str, &'a Value)>,
}

/// Notifications sent to the front end. Each streamed piece is delivered
/// separately, with its original boundaries.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Event<'a> {
    Text(&'a str),
    Thinking,
    ThinkingText(&'a str),
    ToolCallDelta(&'a str),
    ToolInputDelta(&'a str),
    /// Sent before the corresponding local permission question.
    PermissionPreview {
        name: &'a str,
        input: &'a Value,
    },
    ToolStart {
        name: &'a str,
        input: &'a Value,
    },
    ToolEnd(&'a Result<String, String>),
    /// Bash progress, between its `ToolStart` and `ToolEnd`. `Some` carries
    /// the newest non-blank line the command has printed, cleaned, each time
    /// it changes. `None` comes once, after the command ends, and only if a
    /// `Some` came before it.
    CommandLine(Option<&'a str>),
    /// Usage reported by a model reply.
    Usage(Usage),
    /// Cumulative session spend after a model reply or child result is counted.
    Cost(Spend),
    Stopped(&'a Stop),
    Waiting(&'a str),
    Notice(&'a str),
    /// The prompt returned this error.
    TurnError(&'a str),
    /// The tool just started will finish through `SubagentDone`.
    SubagentPlanned {
        call: &'a str,
        label: &'a str,
    },
    SubagentsRunning(&'a str),
    SubagentStep {
        call: &'a str,
        title: &'a str,
    },
    SubagentDone {
        call: &'a str,
        label: &'a str,
        result: &'a Result<String, String>,
        summary: &'a str,
    },
}

/// Startup policy for a front end that continues a saved session.
pub trait SessionHost: SetupHost {
    /// Whether startup may ask this host about project trust and imports.
    fn interactive_setup(&self) -> bool {
        false
    }
}

/// The identity and working directory of a saved session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub path: PathBuf,
    pub cwd: PathBuf,
}

/// An opened transcript whose header and location were checked together.
pub struct SavedSession {
    info: SessionInfo,
    home: PathBuf,
    file: File,
    body: u64,
}

impl SavedSession {
    pub fn info(&self) -> &SessionInfo {
        &self.info
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn history(&mut self) -> Result<Vec<session::Entry>, String> {
        self.replay(true, None).map(|(_, entries)| entries)
    }

    fn replay(
        &mut self,
        history: bool,
        log: Option<&mut crate::changes::Log>,
    ) -> Result<(Vec<Message>, Vec<session::Entry>), String> {
        let err = |e: String| format!("{}: {e}", self.info.path.display());
        self.file
            .seek(SeekFrom::Start(self.body))
            .map_err(|e| err(e.to_string()))?;
        session::replay_reader(BufReader::new(&mut self.file), history, log).map_err(err)
    }
}

/// A saved session continued by a blocking front end. Keep it on the turn
/// thread and call its methods in order.
pub struct Session {
    info: SessionInfo,
    agent: crate::agent::Agent,
}

impl Session {
    /// Reads the identity and working directory from a resolved session file.
    pub fn directory(home: &Path, path: &Path) -> Result<SavedSession, String> {
        let err = |e: String| format!("{}: {e}", path.display());
        let home = home.canonicalize().map_err(|e| err(e.to_string()))?;
        let path = path.canonicalize().map_err(|e| err(e.to_string()))?;
        if !path.starts_with(home.join("sessions")) || !path.is_file() {
            return Err(err(
                "open a saved transcript from its Axio session directory".into(),
            ));
        }
        let mut file = fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .map_err(|e| err(e.to_string()))?;
        let metadata = file.metadata().map_err(|e| err(e.to_string()))?;
        if !metadata.is_file() {
            return Err(err("the session transcript is not a regular file".into()));
        }
        let (cwd, body) = saved_directory(BufReader::new(&mut file)).map_err(err)?;
        if path.parent() != Some(session::dir_for(&home, &cwd).as_path())
            || path.canonicalize().ok().as_ref() != Some(&path)
        {
            return Err(err(
                "the file is outside the recorded workspace's Axio session directory".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let current = path.metadata().map_err(|e| err(e.to_string()))?;
            if (metadata.dev(), metadata.ino()) != (current.dev(), current.ino()) {
                return Err(err(
                    "the session file changed while it was being opened".into()
                ));
            }
        }
        Ok(SavedSession {
            info: SessionInfo {
                id: path
                    .file_stem()
                    .map(|id| id.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path,
                cwd,
            },
            home,
            file,
            body,
        })
    }

    /// Opens the resolved session file using the supplied host's startup policy.
    pub fn resume(
        saved: &mut SavedSession,
        host: &mut dyn SessionHost,
        ui: &mut dyn FrontEnd,
    ) -> Result<Self, String> {
        let info = saved.info.clone();
        if !info.cwd.is_dir() {
            return Err(format!("{} is not a directory", info.cwd.display()));
        }
        let interactive = host.interactive_setup();
        let options = Options {
            interactive,
            no_import: !interactive,
            ..Options::default()
        };
        let mut log = crate::changes::Log::default();
        let (messages, _) = saved.replay(false, Some(&mut log))?;
        log.loaded();
        let file = saved
            .file
            .try_clone()
            .map_err(|e| format!("{}: {e}", info.path.display()))?;
        let transcript = session::Session::from_open_file(info.path.clone(), file)?;
        let Opened::Ready(prepared) = workspace::prepare_with_session(
            &saved.home,
            &info.cwd,
            &options,
            host,
            Some((transcript, messages, log)),
        )?
        else {
            return Err("workspace setup did not return a session".into());
        };
        let mut agent = prepared.agent;
        agent.start(prepared.source, ui)?;
        Ok(Self { info, agent })
    }

    pub fn info(&self) -> &SessionInfo {
        &self.info
    }

    /// Runs a text-only turn, reporting errors through the callback and result.
    pub fn prompt(&mut self, text: &str, ui: &mut dyn FrontEnd) -> Result<(), String> {
        self.agent.prompt_with(text, Vec::new(), ui)
    }

    pub fn end(self, ui: &mut dyn FrontEnd) {
        self.agent.end("prompt_input_exit", ui);
    }
}

fn saved_directory(mut reader: impl BufRead) -> Result<(PathBuf, u64), String> {
    let mut header = Vec::new();
    session::read_record(&mut reader, &mut header)?;
    let bytes = header.len() as u64;
    let header: Value =
        serde_json::from_slice(&header).map_err(|e| format!("invalid session header: {e}"))?;
    if header["type"] == "session"
        && header["version"] == 1
        && let Some(cwd) = header["cwd"].as_str().map(PathBuf::from)
        && cwd.is_absolute()
    {
        return Ok((cwd, bytes));
    }
    Err("the session header has no supported working directory".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{ImportDecision, ImportReview, Notice};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    struct Host {
        trust_asked_for: Option<PathBuf>,
    }

    impl SetupHost for Host {
        fn notice(&mut self, _: Notice<'_>) {}

        fn trust_project(&mut self, root: &Path, _: &[PathBuf]) -> Result<bool, String> {
            self.trust_asked_for = Some(root.to_path_buf());
            Ok(true)
        }

        fn pick_session(&mut self, _: &[crate::session::Summary]) -> Result<usize, String> {
            panic!("a named session does not ask for a picker")
        }

        fn review_imports(&mut self, _: ImportReview<'_>) -> Result<ImportDecision, String> {
            panic!("the fixture has no configured imports")
        }

        fn choose_import(&mut self, _: &crate::import::Item) -> Result<bool, String> {
            panic!("the fixture has no configured imports")
        }

        fn executable(&mut self) -> Result<PathBuf, String> {
            std::env::current_exe().map_err(|e| e.to_string())
        }
    }

    impl SessionHost for Host {
        fn interactive_setup(&self) -> bool {
            true
        }
    }

    struct Events(Vec<String>);

    impl FrontEnd for Events {
        fn event(&mut self, event: Event<'_>) {
            if let Event::TurnError(error) = event {
                self.0.push(error.to_owned());
            }
        }
    }

    #[test]
    fn resume_uses_the_supplied_host_and_returns_the_saved_identity() {
        let root =
            Scratch(std::env::temp_dir().join(format!("axio-resume-test-{}", std::process::id())));
        let cwd = root.0.join("project");
        std::fs::create_dir_all(cwd.join(".axio")).unwrap();
        std::fs::write(cwd.join(".axio/settings.json"), "{}").unwrap();
        let home = root.0.join("home");
        std::fs::create_dir(&home).unwrap();
        let path = crate::session::Session::create(&crate::session::dir_for(&home, &cwd), &cwd)
            .unwrap()
            .path;
        let expected_id = path.file_stem().unwrap().to_str().unwrap();
        let mut saved = Session::directory(&home, &path).unwrap();
        let info = saved.info().clone();
        assert_eq!(info.path, path.canonicalize().unwrap());
        assert_eq!(info.id, expected_id);
        assert_eq!(info.cwd, cwd);

        let mut host = Host {
            trust_asked_for: None,
        };
        let mut events = Events(Vec::new());
        let session = Session::resume(&mut saved, &mut host, &mut events).unwrap();
        assert_eq!(host.trust_asked_for, Some(cwd));
        assert_eq!(session.info(), &info);
        assert!(events.0.is_empty());
    }

    #[test]
    fn resumed_session_replays_a_tool_permission_and_stop() {
        struct Replay {
            ask: bool,
            stop: bool,
            errors: Vec<String>,
        }
        impl FrontEnd for Replay {
            fn event(&mut self, event: Event<'_>) {
                if let Event::TurnError(error) = event {
                    self.errors.push(error.into());
                }
            }
            fn interrupted(&mut self) -> bool {
                self.stop
            }
            fn can_ask_permission(&self) -> bool {
                true
            }
            fn permission(&mut self, question: Permission<'_>) -> Option<usize> {
                assert_eq!(question.tool.unwrap().0, "Write");
                self.ask = true;
                Some(0)
            }
        }

        let root =
            Scratch(std::env::temp_dir().join(format!("axio-core-replay-{}", std::process::id())));
        let home = root.0.join("home");
        let cwd = root.0.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let path = session::Session::create(&session::dir_for(&home, &cwd), &cwd)
            .unwrap()
            .path;
        let mut saved = Session::directory(&home, &path).unwrap();
        let mut host = Host {
            trust_asked_for: None,
        };
        let mut ui = Replay {
            ask: false,
            stop: false,
            errors: Vec::new(),
        };
        let mut session = Session::resume(&mut saved, &mut host, &mut ui).unwrap();
        session
            .agent
            .set_permissions(crate::permissions::Permissions::default());
        let steps = std::sync::atomic::AtomicUsize::new(0);
        session.agent.set_complete(move |request, on| {
            let first = steps.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
            let sse = if first {
                concat!(
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"write_1\",\"name\":\"Write\",\"input\":{}}}\n\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"file_path\\\":\\\"approved.txt\\\",\\\"content\\\":\\\"ok\\\"}\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                )
            } else {
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n"
            };
            crate::provider::anthropic::parse_stream(sse.as_bytes(), request, on)
        });
        session.prompt("Write a marker.", &mut ui).unwrap();
        assert!(ui.ask);
        assert_eq!(
            std::fs::read_to_string(cwd.join("approved.txt")).unwrap(),
            "ok"
        );
        ui.stop = true;
        assert_eq!(
            session.prompt("Stop this turn.", &mut ui),
            Err(ABORTED.into())
        );
        assert_eq!(ui.errors, [ABORTED]);
        session.end(&mut ui);
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .contains(crate::compact::INTERRUPTED)
        );
    }

    #[test]
    fn outside_session_is_rejected_before_workspace_startup() {
        let root = Scratch(
            std::env::temp_dir().join(format!("axio-outside-session-{}", std::process::id())),
        );
        let home = root.0.join("home");
        let cwd = root.0.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("settings.json"), r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo ran > startup-marker"}]}]}}"#).unwrap();
        let path = crate::session::Session::create(&root.0.join("outside"), &cwd)
            .unwrap()
            .path;
        assert!(
            Session::directory(&home, &path)
                .err()
                .unwrap()
                .contains("session directory")
        );
        assert!(!cwd.join("startup-marker").exists());
    }

    #[test]
    fn replaced_session_keeps_the_opened_identity() {
        let root = Scratch(
            std::env::temp_dir().join(format!("axio-replaced-session-{}", std::process::id())),
        );
        let home = root.0.join("home");
        let cwd = root.0.join("project");
        let other = root.0.join("other");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir(&other).unwrap();
        let path = crate::session::Session::create(&crate::session::dir_for(&home, &cwd), &cwd)
            .unwrap()
            .path;
        let mut saved = Session::directory(&home, &path).unwrap();
        std::fs::rename(&path, path.with_extension("old")).unwrap();
        let replace = crate::session::Session::create(&other, &other)
            .unwrap()
            .path;
        std::fs::rename(replace, &path).unwrap();
        let mut host = Host {
            trust_asked_for: None,
        };
        let session = Session::resume(&mut saved, &mut host, &mut Events(Vec::new())).unwrap();
        assert_eq!(session.info().cwd, cwd);
    }

    #[test]
    fn saved_workspace_comes_from_the_session_header() {
        use std::io::Cursor;

        let cwd = std::env::temp_dir();
        let valid =
            serde_json::json!({"type":"session", "version":1, "cwd":cwd}).to_string() + "\n";
        assert_eq!(
            saved_directory(Cursor::new(valid.as_bytes())).unwrap().0,
            cwd
        );
        for bad in [
            r#"{"type":"message","cwd":"/another/project"}"#,
            r#"{"type":"session","version":1,"cwd":"relative/project"}"#,
            "not JSON",
        ] {
            assert!(saved_directory(Cursor::new(bad)).is_err(), "{bad}");
        }
    }
}
