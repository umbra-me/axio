//! The `Agent` tool: the main agent hands a task to a sub-agent, which runs
//! as its own `axio agent --attached` process. The host is told where axio is.

use crate::child::{Sees, Spec};
use crate::front_end::{Event, FrontEnd, Permission};
use crate::roles::{Call, Parent, Role};
use crate::settings::Subagents;
use crate::tool_status::{STOPPED, tool_status_text};
use crate::tools::ToolSpec;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// The depth of this process: 0 for the main agent, 1 for its sub-agents.
pub fn depth() -> u32 {
    std::env::var("AXIO_DEPTH")
        .ok()
        .and_then(|d| d.parse().ok())
        .unwrap_or(0)
}

pub struct Host {
    pub roles: Vec<Role>,
    pub settings: Subagents,
    pub depth: u32,
    exe: PathBuf,
}

/// A sub-agent call checked and ready to start.
#[derive(Clone)]
pub struct Planned {
    /// The model's id for the Agent call this runs.
    pub call: String,
    pub role: String,
    pub label: String,
    pub spec: Spec,
    pub notes: Vec<String>,
}

struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    stderr: std::thread::JoinHandle<String>,
    started: Instant,
    tools: usize,
    doing: String,
    end: Option<Value>,
}

impl Host {
    /// `exe` is the `axio` executable that runs `agent --attached`.
    pub fn new(exe: PathBuf, roles: Vec<Role>, settings: Subagents, depth: u32) -> Host {
        Host {
            roles,
            settings,
            depth,
            exe,
        }
    }

    /// Whether this process's sub-agents may start sub-agents of their own.
    pub fn children_may_nest(&self) -> bool {
        self.depth < self.settings.nesting.unwrap_or(0)
    }

    pub fn tool_spec(&self) -> ToolSpec {
        let names: Vec<&str> = self.roles.iter().map(|r| r.name.as_str()).collect();
        let list: String = self
            .roles
            .iter()
            .map(|r| format!("\n- {}: {}", r.name, r.description))
            .collect();
        ToolSpec {
            name: "Agent".into(),
            description: format!(
                "Hand a self-contained task to a sub-agent and get back its final answer. The sub-agent starts fresh: it sees only your prompt (plus the project's AGENTS.md for roles that use rules), so write a prompt that stands on its own, with the goal, the files involved and what to report. Use sub-agents for searches, research or reviews whose details you do not need in your own context, and for independent pieces of work. Agent calls in the same reply run one after the other. Roles:{list}"
            ),
            schema: json!({
                "type": "object",
                "properties": {
                    "description": {"type": "string", "description": "A 3-5 word label for the task, shown to the user"},
                    "prompt": {"type": "string", "description": "The full brief for the sub-agent"},
                    "subagent_type": {"type": "string", "enum": names, "description": "The role to run"},
                    "model": {"type": "string", "description": "Only for roles whose model is `choose`: provider/model, or fast"},
                    "effort": {"type": "string", "description": "Only for roles whose effort is `choose`"},
                    "context": {"type": "string", "enum": ["brief", "rules", "fork"], "description": "What the sub-agent sees besides the prompt; fork adds a transcript of this conversation. Leave out to use the role's default"}
                },
                "required": ["description", "prompt", "subagent_type"],
                "additionalProperties": false
            }),
        }
    }

    /// Checks one `Agent` call and builds its task spec.
    pub fn prepare(&self, input: &Value, parent: &Parent) -> Result<Planned, String> {
        let s = |k: &str| input[k].as_str().map(String::from);
        let role_name = s("subagent_type").ok_or("subagent_type is required")?;
        let role = self
            .roles
            .iter()
            .find(|r| r.name == role_name)
            .ok_or_else(|| {
                let names: Vec<&str> = self.roles.iter().map(|r| r.name.as_str()).collect();
                format!("no role named {role_name}; roles are {}", names.join(", "))
            })?;
        let task = s("prompt")
            .filter(|p| !p.trim().is_empty())
            .ok_or("prompt is required")?;
        let context = match s("context").as_deref() {
            None => None,
            Some("brief") => Some(Sees::Brief),
            Some("rules") => Some(Sees::Rules),
            Some("fork") => Some(Sees::Fork),
            Some(c) => return Err(format!("context must be brief, rules or fork, not {c}")),
        };
        let call = Call {
            task,
            model: s("model"),
            effort: s("effort"),
            context,
        };
        let (spec, notes) = crate::roles::spec(role, &call, parent, &self.settings)?;
        let label = match s("description").filter(|d| !d.trim().is_empty()) {
            Some(d) => format!("{} · {}", role.name, d.trim()),
            None => role.name.clone(),
        };
        Ok(Planned {
            call: String::new(),
            role: role.name.clone(),
            label,
            spec,
            notes,
        })
    }

    fn spawn(&self, plan: &Planned) -> Result<Running, String> {
        let mut cmd = Command::new(&self.exe);
        cmd.args(["agent", "--attached"])
            .env("AXIO_DEPTH", (self.depth + 1).to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start a sub-agent: {e}"))?;
        let mut stdin = child.stdin.take();
        let line = serde_json::to_string(&plan.spec).map_err(|e| e.to_string())?;
        if let Some(s) = &mut stdin {
            writeln!(s, "{line}").map_err(|e| format!("could not brief the sub-agent: {e}"))?;
            let _ = s.flush();
        }
        let out = child.stdout.take().expect("piped");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        let mut err = child.stderr.take().expect("piped");
        let stderr = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        Ok(Running {
            child,
            stdin,
            lines: rx,
            stderr,
            started: Instant::now(),
            tools: 0,
            doing: String::new(),
            end: None,
        })
    }

    /// Runs one approved plan. Esc closes the child's input and stops it.
    pub fn run(
        &self,
        plan: &Planned,
        mcp: std::sync::Arc<crate::mcp::Mcp>,
        ui: &mut dyn FrontEnd,
    ) -> Finished {
        let failed = |e: String| Finished {
            result: Err(e),
            session: None,
            spend: Default::default(),
        };
        let mut child = match self.spawn(plan) {
            Ok(running) => running,
            Err(error) => {
                ui.event(Event::SubagentDone {
                    call: &plan.call,
                    label: &plan.label,
                    result: &Err(error.clone()),
                    summary: "",
                });
                return failed(error);
            }
        };
        type McpDone = (Value, Result<String, String>, Vec<crate::message::Block>);
        let (mcp_tx, mcp_rx) = mpsc::channel::<McpDone>();
        loop {
            loop {
                match child.lines.try_recv() {
                    Ok(v) => match v["type"].as_str() {
                        Some("tool") => {
                            child.tools += 1;
                            child.doing = format!(
                                "{} {}",
                                v["name"].as_str().unwrap_or(""),
                                v["detail"].as_str().unwrap_or("")
                            )
                            .trim()
                            .to_string();
                            ui.event(Event::SubagentStep {
                                call: &plan.call,
                                title: &child.doing,
                            });
                        }
                        Some("result" | "error") => child.end = Some(v),
                        Some("ask") => {
                            let mut options: Vec<String> = v["options"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|o| o.as_str().map(String::from))
                                .collect();
                            let mut question = format!(
                                "{}: {}",
                                plan.label,
                                v["question"].as_str().unwrap_or("allow this?")
                            );
                            let relayed = &v["tool"];
                            let tool = relayed["name"].as_str().zip(relayed.get("input"));
                            let truncated = relayed["truncated"] == true;
                            if truncated {
                                question.push_str(" The full input exceeds the relay limit. Only denial is available.");
                                options = vec!["No".into()];
                            }
                            let choice = ui
                                .permission(Permission {
                                    prompt: &question,
                                    options: &options,
                                    tool,
                                })
                                .filter(|_| !truncated);
                            if let Some(stdin) = &mut child.stdin {
                                let line =
                                    json!({"type": "answer", "id": v["id"], "choice": choice});
                                let _ = writeln!(stdin, "{line}").and_then(|_| stdin.flush());
                            }
                        }
                        Some("mcp_call") => {
                            let name = v["name"].as_str().unwrap_or("").to_string();
                            let id = v["id"].clone();
                            if plan.spec.mcp.iter().any(|tool| tool.name == name) {
                                let (tx, mcp, input) =
                                    (mcp_tx.clone(), mcp.clone(), v["input"].clone());
                                std::thread::spawn(move || {
                                    let (result, images) = mcp.call(&name, &input, &mut || false);
                                    let _ = tx.send((id, result, images));
                                });
                            } else {
                                let _ = mcp_tx.send((
                                    id,
                                    Err(format!("this sub-agent may not use {name}")),
                                    Vec::new(),
                                ));
                            }
                        }
                        _ => {}
                    },
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if matches!(child.child.try_wait(), Ok(Some(_))) {
                            return self.finish(child, plan, ui);
                        }
                        break;
                    }
                }
            }
            while let Ok((id, out, images)) = mcp_rx.try_recv() {
                if let Some(stdin) = &mut child.stdin {
                    let ok = out.is_ok();
                    let (Ok(text) | Err(text)) = out;
                    let line = json!({"type": "mcp_result", "id": id, "ok": ok, "text": text,
                                      "images": images});
                    let _ = writeln!(stdin, "{line}").and_then(|_| stdin.flush());
                }
            }
            if child.doing.is_empty() {
                ui.event(Event::SubagentsRunning(&plan.label));
            } else {
                ui.event(Event::SubagentsRunning(&format!(
                    "{}: {}",
                    plan.label, child.doing
                )));
            }
            if ui.interrupted() {
                stop(&mut child);
                let error = format!(
                    concat!(tool_status_text!(NOT_FINISHED_PREFIX), " {}"),
                    STOPPED
                );
                ui.event(Event::SubagentDone {
                    call: &plan.call,
                    label: &plan.label,
                    result: &Err(error.clone()),
                    summary: "stopped",
                });
                return failed(error);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn finish(&self, r: Running, plan: &Planned, ui: &mut dyn FrontEnd) -> Finished {
        let Running {
            mut child,
            stderr,
            started,
            tools,
            end,
            ..
        } = r;
        let status = child.wait().ok();
        let stderr = stderr.join().unwrap_or_default();
        let secs = started.elapsed().as_secs();
        let summary = format!(
            "{} · {secs}s",
            match tools {
                1 => "1 tool call".to_string(),
                n => format!("{n} tool calls"),
            }
        );
        let session = end
            .as_ref()
            .and_then(|v| v["session"].as_str())
            .map(String::from);
        let spend = end
            .as_ref()
            .and_then(|v| serde_json::from_value(v["spend"].clone()).ok())
            .unwrap_or_default();
        let mut notes: String = plan
            .notes
            .iter()
            .map(|n| format!("\n[note: {n}]"))
            .collect();
        if let Some(path) = &session {
            notes.push_str(&format!("\n[sub-agent transcript: {path}]"));
        }
        let out = match end {
            Some(v) if v["type"] == "result" => {
                let mut text = v["text"].as_str().unwrap_or("").to_string();
                if v["truncated"] == true {
                    text.push_str(
                        "\n[answer cut at the result limit; the transcript has all of it]",
                    );
                }
                Ok(format!("{}\n{notes}", text.trim_end()))
            }
            Some(v) => Err(format!(
                "the sub-agent failed: {}{notes}",
                v["message"].as_str().unwrap_or("unknown error")
            )),
            None => Err(format!(
                "the sub-agent ended without an answer ({}){}{notes}",
                status.map_or("no status".into(), |s| s.to_string()),
                match stderr.trim() {
                    "" => String::new(),
                    e => format!(": {e}"),
                }
            )),
        };
        ui.event(Event::SubagentDone {
            call: &plan.call,
            label: &plan.label,
            result: &out,
            summary: &summary,
        });
        Finished {
            result: out,
            session: session.map(std::path::PathBuf::from),
            spend,
        }
    }
}

/// Closes the child's input to stop its turn. If it does not exit within
/// two seconds, kill its process group.
fn stop(running: &mut Running) {
    running.stdin.take();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !matches!(running.child.try_wait(), Ok(Some(_))) {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !matches!(running.child.try_wait(), Ok(Some(_))) {
        crate::tools::kill(&mut running.child);
    }
    let _ = running.child.wait();
}

/// A sub-agent's result, the transcript it left and what it spent.
pub struct Finished {
    pub result: Result<String, String>,
    pub session: Option<std::path::PathBuf>,
    pub spend: crate::cost::Spend,
}
