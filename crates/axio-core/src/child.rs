//! `axio agent`: one sub-agent's process. A JSON task spec arrives on stdin;
//! progress and the result leave as JSON lines on stdout. The child runs with
//! no hooks, plugins, MCP servers or imports, and only the tools it is given.
//! Reading the process's own stdin and stdout is the binary's.

use crate::agent::Agent;
use crate::front_end::{Event, FrontEnd, Permission, ToolReply};
use crate::provider::{Model, Usage};
use crate::tools::Modules;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};

#[derive(Clone, Deserialize, serde::Serialize, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Spec {
    /// The brief: everything the sub-agent knows about its work.
    pub task: String,
    pub tools: Vec<String>,
    /// The role's instructions.
    #[serde(default)]
    pub instructions: String,
    pub cwd: Option<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(default)]
    pub context: Sees,
    pub max_turns: Option<usize>,
    /// Characters of the final answer returned; the session keeps it all.
    pub result_limit: Option<usize>,
    pub session_dir: Option<PathBuf>,
    /// Limits on the child's commands, tighter than none.
    pub sandbox: Option<Confine>,
    /// For `context: fork`, a transcript of the main agent's conversation.
    pub history: Option<String>,
    /// MCP tools the main agent runs for this child, which asks for each
    /// call on stdout and reads the result on stdin.
    #[serde(default)]
    pub mcp: Vec<crate::tool_types::ToolSpec>,
    /// Continue this saved session instead of starting a new one.
    pub resume: Option<PathBuf>,
    /// Fast mode, on models that have it.
    #[serde(default)]
    pub fast: bool,
    /// The main agent's permission mode and rules; none means never ask.
    pub permissions: Option<PermSpec>,
    /// Whether the main agent can put a question to a person.
    #[serde(default)]
    pub can_ask: bool,
    /// Keep no session file (`axio work` without `--session`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_session: bool,
}

#[derive(Clone, Deserialize, serde::Serialize, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PermSpec {
    pub mode: String,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

/// A sandbox for a sub-agent's Bash, Write and Edit.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Confine {
    /// Writes only in temporary folders, no network.
    ReadOnly,
    /// Writes in the project and temporary folders, no network.
    Project,
}

/// What the sub-agent sees besides its brief.
#[derive(Clone, Copy, Deserialize, serde::Serialize, Debug, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Sees {
    #[default]
    Brief,
    /// The brief plus AGENTS.md / CLAUDE.md.
    Rules,
    /// The rules plus a copy of the main agent's conversation.
    Fork,
}

pub const RESULT_LIMIT: usize = 8000;
pub const MAX_TURNS: usize = 50;

/// The main agent's permissions as the spec carries them.
pub fn perm_spec(p: &crate::permissions::Permissions) -> PermSpec {
    PermSpec {
        mode: p.mode.name().into(),
        allow: p.allow.iter().map(|r| r.to_string()).collect(),
        deny: p.deny.iter().map(|r| r.to_string()).collect(),
    }
}

/// The permissions a spec carries, read back into the rules.
pub fn permissions_of(spec: &PermSpec) -> crate::permissions::Permissions {
    let rules = |l: &[String]| {
        l.iter()
            .filter_map(|r| crate::permissions::Rule::parse(r))
            .collect()
    };
    crate::permissions::Permissions {
        mode: crate::permissions::Mode::parse(&spec.mode).unwrap_or_default(),
        allow: rules(&spec.allow),
        deny: rules(&spec.deny),
    }
}

/// The modules a tool list needs. Background tasks would outlive the child,
/// so it never gets them.
fn modules_for(tools: &[String]) -> Modules {
    let has = |n: &str| tools.iter().any(|t| t == n);
    Modules {
        search: has("Grep") || has("Glob"),
        plan: has("TodoWrite"),
        web: has("WebFetch"),
        websearch: has(crate::tools::WEB_SEARCH),
        ..Modules::default()
    }
}

/// The sub-agent for `spec`, with its own session in `session_dir`, by
/// default an `agents` folder that `-c` and `-r` do not list. `host` runs
/// its own sub-agents when its tools include Agent.
pub fn agent(
    spec: &Spec,
    home: &Path,
    cwd: PathBuf,
    host: Option<crate::subagent::Host>,
) -> Result<Agent, String> {
    let model = spec
        .model
        .as_deref()
        .unwrap_or(crate::provider::DEFAULT_MODEL);
    let system =
        crate::context::sub_agent_prompt(&cwd, &spec.instructions, spec.context != Sees::Brief);
    if spec.context == Sees::Fork && spec.history.is_none() && spec.resume.is_none() {
        return Err("context fork needs the main agent's conversation".into());
    }
    let mut a = Agent::new(Model::parse(model), cwd.clone(), system);
    a.effort = spec.effort.clone();
    if let Some(p) = &spec.permissions {
        a.set_permissions(permissions_of(p));
        a.rules_home = Some((home.to_path_buf(), crate::settings::project_root(&cwd)));
    }
    a.fast = spec.fast;
    a.max_turns = Some(spec.max_turns.unwrap_or(MAX_TURNS));
    a.set_tools(modules_for(&spec.tools), crate::mcp::Mcp::default());
    a.add_tools(spec.mcp.clone());
    if let Some(h) = host {
        a.set_subagents(h);
    }
    a.keep_tools(&spec.tools)?;
    if spec.no_session && spec.resume.is_none() {
        return Ok(a);
    }
    if let Some(path) = &spec.resume {
        a.resume(path.clone())?;
    } else {
        let dir = match &spec.session_dir {
            Some(d) => d.clone(),
            None => crate::session::dir_for(home, &cwd).join("agents"),
        };
        a.session = Some(crate::session::Session::create(&dir, &cwd)?);
    }
    Ok(a)
}

/// MCP results from the main agent: (call id, result, images).
type Reply = (u64, Result<String, String>, Vec<crate::message::Block>);
/// Answers to permission questions from the main agent: (id, choice).
type Answer = (u64, Option<usize>);

/// What an attached child hears from the main agent once its spec is read:
/// MCP results, answers to its questions, and the end of its input.
pub struct Attached {
    /// Set when the main agent closes the child's input: stop the turn.
    cancel: Arc<AtomicBool>,
    replies: Receiver<Reply>,
    answers: Receiver<Answer>,
}

/// The reading end of an [`Attached`] connection: give it the child's input
/// after the spec line, on a thread of its own.
pub struct Inbox {
    cancel: Arc<AtomicBool>,
    replies: Sender<Reply>,
    answers: Sender<Answer>,
}

/// A new attached connection and the inbox that feeds it.
pub fn attach() -> (Attached, Inbox) {
    let cancel = Arc::new(AtomicBool::new(false));
    let (replies_tx, replies) = std::sync::mpsc::channel();
    let (answers_tx, answers) = std::sync::mpsc::channel();
    let attached = Attached {
        cancel: cancel.clone(),
        replies,
        answers,
    };
    let inbox = Inbox {
        cancel,
        replies: replies_tx,
        answers: answers_tx,
    };
    (attached, inbox)
}

impl Inbox {
    /// Routes the main agent's lines until `input` ends, then cancels.
    pub fn read(self, input: impl BufRead) {
        // MCP results arrive as lines; the end of input means stop.
        for line in input.lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v["type"] == "answer"
                && let Some(id) = v["id"].as_u64()
            {
                let _ = self
                    .answers
                    .send((id, v["choice"].as_u64().map(|c| c as usize)));
                continue;
            }
            if v["type"] == "mcp_result"
                && let Some(id) = v["id"].as_u64()
            {
                let text = v["text"].as_str().unwrap_or("").to_string();
                let images = v
                    .get("images")
                    .cloned()
                    .and_then(crate::message::blocks_from_stored)
                    .unwrap_or_default();
                let r = if v["ok"] == true { Ok(text) } else { Err(text) };
                let _ = self.replies.send((id, r, images));
            }
        }
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Writes progress as JSON lines. Once the reader has gone, the turn stops.
struct Lines<'a> {
    out: &'a mut dyn Write,
    /// The main agent's connection, for an attached child.
    link: Option<&'a Attached>,
    cwd: PathBuf,
    usage: Usage,
    gone: bool,
    /// MCP tools the main agent runs for this child.
    remote: Vec<String>,
    next_call: u64,
    /// The main agent can ask a person on this child's behalf.
    can_ask: bool,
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

    fn tool_start(&mut self, name: &str, input: &Value) {
        let (_, detail) = crate::text::tool_title(name, input, &self.cwd);
        self.emit(json!({"type": "tool", "name": name, "detail": detail}));
    }

    fn usage(&mut self, u: Usage) {
        self.usage.input += u.input;
        self.usage.output += u.output;
        self.usage.cache_read += u.cache_read;
        self.usage.cache_write += u.cache_write;
    }
}

impl FrontEnd for Lines<'_> {
    fn local_tool(&self, name: &str) -> bool {
        !self.remote.iter().any(|tool| tool == name)
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::ToolStart { name, input, .. } => self.tool_start(name, input),
            Event::ToolEnd(result) => self.emit(json!({"type": "tool_end", "ok": result.is_ok()})),
            Event::Usage(usage) => self.usage(usage),
            Event::Notice(text) => self.emit(json!({"type": "notice", "text": text})),
            _ => {}
        }
    }

    fn interrupted(&mut self) -> bool {
        self.gone || self.link.is_some_and(|l| l.cancel.load(Ordering::Relaxed))
    }

    fn can_ask_permission(&self) -> bool {
        self.can_ask
    }

    /// Asks through the main agent, which puts the question to the user.
    fn permission(
        &mut self,
        Permission {
            prompt: question,
            options,
            tool,
        }: Permission<'_>,
    ) -> Option<usize> {
        self.next_call += 1;
        let id = self.next_call;
        let mut message =
            json!({"type": "ask", "id": id, "question": question, "options": options});
        if let Some((name, input)) = tool {
            const LIMIT: usize = 64 * 1024;
            let serialized = input.to_string();
            message["tool"] = if serialized.len() > LIMIT {
                // The prefix is already JSON text and can grow 2x on re-encoding.
                let end = serialized.floor_char_boundary((LIMIT - 128) / 2);
                let preview = format!(
                    "…truncated ({} bytes more)\n{}",
                    serialized.len() - end,
                    &serialized[..end]
                );
                json!({"name": name, "input": {"preview": preview}, "truncated": true})
            } else {
                json!({"name": name, "input": input})
            };
        }
        self.emit(message);
        let rx = &self.link?.answers;
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok((got, choice)) if got == id => return choice,
                Ok(_) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !self.interrupted() => continue,
                Err(_) => return None,
            }
        }
    }

    fn remote_tool(&mut self, name: &str, input: &Value) -> Option<ToolReply> {
        if !self.remote.iter().any(|r| r == name) {
            return None;
        }
        self.next_call += 1;
        let id = self.next_call;
        self.emit(json!({"type": "mcp_call", "id": id, "name": name, "input": input}));
        let Some(rx) = self.link.map(|l| &l.replies) else {
            return Some((
                Err("MCP tools need an attached sub-agent".into()),
                Vec::new(),
            ));
        };
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok((got, r, images)) if got == id => return Some((r, images)),
                Ok(_) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !self.interrupted() => continue,
                Err(_) => return Some((Err(crate::tools::STOPPED.into()), Vec::new())),
            }
        }
    }
}

/// Runs the task and writes its lines. Returns whether it succeeded.
/// `link` is the main agent's connection when the child is attached.
pub fn drive(mut agent: Agent, spec: &Spec, out: &mut dyn Write, link: Option<&Attached>) -> bool {
    let session = agent.session.as_ref().map(|s| s.path.display().to_string());
    let mut lines = Lines {
        out,
        link,
        cwd: agent.cwd.clone(),
        usage: Usage::default(),
        gone: false,
        remote: spec.mcp.iter().map(|t| t.name.clone()).collect(),
        next_call: 0,
        can_ask: spec.can_ask && link.is_some(),
    };
    let tools = agent.tool_names();
    let model = format!("{}/{}", agent.model.provider, agent.model.id);
    lines.emit(json!({"type": "start", "model": model, "tools": tools, "session": session}));
    let task = match spec.history.as_ref().filter(|_| spec.resume.is_none()) {
        Some(h) => format!(
            "<conversation-so-far>\n{h}</conversation-so-far>\n\nThe conversation above is the main agent's, for context. Your task:\n\n{}",
            spec.task
        ),
        None => spec.task.clone(),
    };
    let result = agent.prompt(&task, &mut lines);
    let u = lines.usage;
    let usage = json!({"input": u.input, "output": u.output,
                       "cacheRead": u.cache_read, "cacheWrite": u.cache_write});
    match result {
        Ok(()) => {
            let answer = agent
                .messages
                .last()
                .filter(|m| matches!(m, crate::message::Message::Assistant { .. }))
                .map(|m| m.text())
                .unwrap_or_default();
            let limit = spec.result_limit.unwrap_or(RESULT_LIMIT);
            let truncated = answer.chars().count() > limit;
            let text: String = answer.chars().take(limit).collect();
            lines.emit(
                json!({"type": "result", "text": text, "truncated": truncated,
                              "session": session, "usage": usage, "spend": agent.spent()}),
            );
            true
        }
        Err(e) => {
            lines.emit(
                json!({"type": "error", "message": e, "session": session, "usage": usage,
                              "spend": agent.spent()}),
            );
            false
        }
    }
}

/// Where no sandbox runs (Windows, or Linux without a usable bubblewrap), a
/// read-only role keeps its promise by rule:
/// file changes are refused and every command needs the user's yes, even
/// one the main agent's rules allow. A
/// project sandbox only stops writes outside the project, which the main
/// agent's own permissions already govern, so it adds nothing.
pub fn without_sandbox(
    mut p: crate::permissions::Permissions,
    c: Confine,
) -> crate::permissions::Permissions {
    use crate::permissions::{Mode, Rule};
    if c == Confine::ReadOnly {
        p.deny
            .extend(["Edit", "Write"].into_iter().filter_map(Rule::parse));
        p.allow.retain(|r| r.tool != "Bash");
        if matches!(p.mode, Mode::Bypass | Mode::AcceptEdits) {
            p.mode = Mode::Default;
        }
    }
    p
}

/// Sub-agents of a sub-agent: the same roles and settings, read without
/// asking about trust (only a project trusted earlier counts). `exe` is
/// axio itself, which runs them.
pub fn nested_host(exe: PathBuf, home: &Path, cwd: &Path) -> Result<crate::subagent::Host, String> {
    let root = crate::settings::project_root(cwd);
    let trusted =
        crate::settings::Trust::load(home).decision(&root) == crate::settings::Decision::Trusted;
    let project = trusted.then_some(root.as_path());
    let settings = crate::settings::Settings::load(home, project)?;
    let plugins: Vec<PathBuf> = crate::plugins::list(&home.join("plugins"), None)
        .into_iter()
        .map(|p| p.root)
        .collect();
    let (roles, _) = crate::roles::load(&crate::roles::dirs(home, project, &plugins));
    Ok(crate::subagent::Host::new(
        exe,
        roles,
        settings.subagents,
        crate::subagent::depth(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Block, Message};
    use crate::provider::Reply;
    use crate::provider::Stop;

    fn spec(text: &str) -> Result<Spec, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("axio-child-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn lines(out: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(out)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn without_a_sandbox_read_only_is_kept_by_permissions() {
        use crate::permissions::{Mode, Permissions};
        let p = without_sandbox(
            Permissions {
                mode: Mode::Bypass,
                ..Permissions::default()
            },
            Confine::ReadOnly,
        );
        assert_eq!(
            p.mode,
            Mode::Default,
            "commands ask instead of running unconfined"
        );
        let edit = serde_json::json!({"file_path": "a.rs", "old_string": "a", "new_string": "b"});
        assert!(matches!(
            p.decide("Edit", &edit, std::path::Path::new("/w")),
            crate::permissions::Verdict::Deny(_)
        ));
        assert!(matches!(
            p.decide("Write", &edit, std::path::Path::new("/w")),
            crate::permissions::Verdict::Deny(_)
        ));
        let plan = Permissions {
            mode: Mode::Plan,
            ..Permissions::default()
        };
        assert_eq!(
            without_sandbox(plan.clone(), Confine::ReadOnly).mode,
            Mode::Plan,
            "stricter modes stay"
        );
        let allowed = Permissions {
            allow: vec![crate::permissions::Rule::parse("Bash(cargo test:*)").unwrap()],
            ..Permissions::default()
        };
        let p = without_sandbox(allowed, Confine::ReadOnly);
        assert!(
            !p.allows(
                "Bash",
                &serde_json::json!({"command": "cargo test"}),
                std::path::Path::new("/w")
            ),
            "every command asks, whatever the parent allowed"
        );
        let open = without_sandbox(Permissions::default(), Confine::Project);
        assert!(
            open.deny.is_empty(),
            "a project sandbox adds nothing the main agent lacks"
        );
    }

    #[test]
    fn permission_wire_keeps_full_input_and_marks_truncation() {
        let full = json!({"command": "printf first\nprintf second"});
        let large = json!({"command": "é".repeat(40_000)});
        for input in [&full, &large] {
            let mut out = Vec::new();
            Lines {
                out: &mut out,
                link: None,
                cwd: PathBuf::new(),
                usage: Usage::default(),
                gone: false,
                remote: Vec::new(),
                next_call: 0,
                can_ask: true,
            }
            .permission(Permission {
                prompt: "Confirm command?",
                options: &[],
                tool: Some(("Bash", input)),
            });
            let wire: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(wire["tool"]["name"], "Bash");
            if input == &full {
                assert_eq!(&wire["tool"]["input"], input);
            } else {
                let (marker, prefix) = wire["tool"]["input"]["preview"]
                    .as_str()
                    .unwrap()
                    .split_once('\n')
                    .unwrap();
                let complete = input.to_string();
                assert_eq!(
                    marker,
                    format!("…truncated ({} bytes more)", complete.len() - prefix.len())
                );
                assert!(complete.starts_with(prefix));
                assert_eq!(wire["tool"]["truncated"], true);
                assert!(serde_json::to_vec(&wire["tool"]["input"]).unwrap().len() <= 64 * 1024);
            }
        }
    }

    #[test]
    fn each_attached_connection_hears_only_its_own_input() {
        let (a, inbox) = attach();
        let (b, _open) = attach();
        inbox.read(std::io::Cursor::new(
            "{\"type\":\"answer\",\"id\":1,\"choice\":0}\nnot json\n{\"type\":\"mcp_result\",\"id\":2,\"ok\":true,\"text\":\"hi\"}\n",
        ));
        assert!(a.cancel.load(Ordering::Relaxed), "its input ended");
        assert!(!b.cancel.load(Ordering::Relaxed), "the other runs on");
        assert_eq!(a.answers.try_recv().unwrap(), (1, Some(0)));
        let (id, result, images) = a.replies.try_recv().unwrap();
        assert_eq!((id, result, images.len()), (2, Ok("hi".into()), 0));
        assert!(b.answers.try_recv().is_err() && b.replies.try_recv().is_err());
    }

    #[test]
    fn reads_a_spec_and_refuses_typos() {
        let s = spec(r#"{"task": "t", "tools": ["Read"]}"#).unwrap();
        assert_eq!(s.context, Sees::Brief);
        assert_eq!(s.max_turns, None);
        let s = spec(r#"{"task": "t", "tools": [], "context": "rules", "maxTurns": 3}"#).unwrap();
        assert_eq!((s.context, s.max_turns), (Sees::Rules, Some(3)));
        assert!(spec(r#"{"task": "t", "tools": [], "maxTurn": 3}"#).is_err());
        let fork = spec(r#"{"task": "t", "tools": [], "context": "fork"}"#).unwrap();
        let err = agent(&fork, &temp("fork"), temp("fork"), None)
            .err()
            .unwrap();
        assert!(err.contains("fork"), "{err}");
    }

    #[test]
    fn tools_pick_their_modules_but_never_background() {
        let m = modules_for(&["Grep".into(), "Bash".into()]);
        assert!(m.search && !m.web && !m.plan && !m.background && !m.websearch);
        assert!(modules_for(&["WebFetch".into()]).web);
        assert!(modules_for(&["WebSearch".into()]).websearch);
        assert!(modules_for(&["TodoWrite".into()]).plan);
    }

    #[test]
    fn runs_a_task_and_returns_a_capped_answer() {
        let dir = temp("run");
        std::fs::write(dir.join("AGENTS.md"), "PROJECT RULE").unwrap();
        std::fs::write(dir.join("notes.txt"), "hello").unwrap();
        let s = spec(&format!(
            r#"{{"task": "read notes", "tools": ["Read"], "instructions": "ROLE TEXT",
                "resultLimit": 10, "model": "anthropic/claude-test", "sessionDir": {:?}}}"#,
            dir.join("sessions").display().to_string()
        ))
        .unwrap();
        let mut a = agent(&s, &dir, dir.clone(), None).unwrap();
        a.set_complete(|req, _| {
            assert!(req.system.contains("ROLE TEXT"));
            assert!(
                !req.system.contains("PROJECT RULE"),
                "brief leaves out AGENTS.md"
            );
            let content = match req.messages.len() {
                1 => vec![Block::ToolCall {
                    id: "r".into(),
                    name: "Read".into(),
                    input: json!({"file_path": "notes.txt"}),
                }],
                _ => vec![Block::Text {
                    text: "the notes say hello, and more".into(),
                }],
            };
            Ok(Reply {
                stop: if req.messages.len() == 1 {
                    Stop::ToolUse
                } else {
                    Stop::EndTurn
                },
                content,
                usage: Usage {
                    input: 5,
                    output: 2,
                    ..Usage::default()
                },
            })
        });
        let mut out = Vec::new();
        assert!(drive(a, &s, &mut out, None));
        let l = lines(&out);
        let types: Vec<&str> = l.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["start", "tool", "tool_end", "result"]);
        assert_eq!(l[0]["tools"], json!(["Read"]));
        assert_eq!(l[0]["model"], "anthropic/claude-test");
        assert_eq!(
            (&l[1]["name"], &l[1]["detail"]),
            (&json!("Read"), &json!("notes.txt"))
        );
        assert_eq!(l[2]["ok"], true);
        assert_eq!(l[3]["text"], "the notes ");
        assert_eq!(l[3]["truncated"], true);
        assert_eq!(l[3]["usage"]["input"], 10);
        let session = PathBuf::from(l[3]["session"].as_str().unwrap());
        assert!(session.starts_with(dir.join("sessions")));
        let saved = crate::session::load(&session).unwrap();
        assert!(
            saved.last().unwrap().text().contains("and more"),
            "the session keeps it all"
        );
    }

    #[test]
    fn rules_adds_project_instructions() {
        let dir = temp("rules");
        std::fs::write(dir.join("AGENTS.md"), "PROJECT RULE").unwrap();
        let brief = crate::context::sub_agent_prompt(&dir, "ROLE", false);
        let rules = crate::context::sub_agent_prompt(&dir, "ROLE", true);
        assert!(brief.contains("ROLE") && !brief.contains("PROJECT RULE"));
        assert!(rules.contains("ROLE") && rules.contains("PROJECT RULE"));
        assert!(brief.contains(&dir.display().to_string()));
    }

    #[test]
    fn a_failed_task_ends_with_an_error_line() {
        let dir = temp("fail");
        let s = spec(r#"{"task": "t", "tools": ["Read"]}"#).unwrap();
        let mut a = agent(&s, &dir, dir.clone(), None).unwrap();
        a.set_complete(|_, _| Err("boom".into()));
        a.max_retries = 0;
        let mut out = Vec::new();
        assert!(!drive(a, &s, &mut out, None));
        let l = lines(&out);
        assert_eq!(l.last().unwrap()["type"], "error");
        assert_eq!(l.last().unwrap()["message"], "boom");
        assert!(matches!(Message::user_text("x"), Message::User { .. }));
    }

    #[test]
    fn an_unknown_tool_is_refused_before_any_call() {
        let dir = temp("unknown");
        let s = spec(r#"{"task": "t", "tools": ["Read", "Teleport"]}"#).unwrap();
        let err = agent(&s, &dir, dir.clone(), None).err().unwrap();
        assert!(err.contains("Teleport"), "{err}");
    }
}
