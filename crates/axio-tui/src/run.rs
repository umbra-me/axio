//! The interactive session: the prompt and its editor, slash commands, `!`
//! commands, and the status lines around them.

use crate::agent::{self, Agent};
use crate::provider::{self, Model};
use crate::queue::Queue;
use crate::{
    auth, authlog, background, chatgpt, context, cost, editor, interactive, mcp, menu, message,
    panels, permissions, private, profile, session, settings, skills, term, tools, ui, workspace,
};
use axio_core::front_end::{Event, FrontEnd};
use axio_core::tool_status::STOPPED;
use std::io::{self, Write};
use std::time::{Duration, Instant};
use term::ProgramStatus;

/// Branch name from `.git/HEAD`, including a worktree `gitdir:` file.
/// No subprocess: a dirty mark would mean reading the index and the
/// worktree, so the header shows the branch only. The name is cleaned
/// and capped: `.git/HEAD` is repository data, not a terminal sequence.
pub fn git_branch(start: &std::path::Path) -> Option<String> {
    let mut dir = start.to_path_buf();
    loop {
        let git = dir.join(".git");
        if git.is_dir() {
            return branch_from_gitdir(&git);
        }
        if git.is_file() {
            let text = read_text_file(&git, 512)?;
            let rest = text.trim().strip_prefix("gitdir:")?.trim();
            let rel = std::path::Path::new(rest);
            let gitdir = if rel.is_absolute() {
                rel.to_path_buf()
            } else {
                git.parent()?.join(rel)
            };
            return branch_from_gitdir(&gitdir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// A short regular file. A FIFO or a huge HEAD must not stall startup.
fn read_text_file(path: &std::path::Path, max: usize) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0; max];
    let n = std::io::Read::read(&mut file, &mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
}

fn branch_from_gitdir(git: &std::path::Path) -> Option<String> {
    let head = read_text_file(&git.join("HEAD"), 512)?;
    let head = head.trim();
    let raw = if let Some(name) = head.strip_prefix("ref: refs/heads/") {
        name.to_string()
    } else if let Some(rest) = head.strip_prefix("ref: ") {
        rest.rsplit('/').next().unwrap_or("").to_string()
    } else {
        head.chars().take(7).collect()
    };
    let name: String = term::clean(&raw).chars().take(80).collect();
    (!name.is_empty()).then_some(name)
}

/// The interactive header's name. A dev build adds a short `dev` tag.
fn program_title(dev: Option<&str>) -> &'static str {
    match dev {
        Some(sha) if !sha.is_empty() => "axio dev",
        _ => "axio",
    }
}

/// The model with its effort, for the header and /model. Ultra shows in
/// the level's place, since it is what a request then carries.
fn model_line(agent: &Agent) -> String {
    let mut s = agent.model.id.clone();
    if agent.ultra_on() {
        s.push_str(" ultra");
    } else if let Some(e) = &agent.effort {
        s.push_str(&format!(" {e}"));
    }
    let refused = agent
        .fast_refused
        .load(std::sync::atomic::Ordering::Relaxed);
    if agent.fast && !refused && agent.model.fast_mode().is_some() {
        s.push_str(" fast");
    }
    s
}

/// `/status`: what this session runs on, in a few lines.
fn status_lines(
    agent: &Agent,
    profile: &profile::Profile,
    project: Option<&std::path::Path>,
    term: &ui::Term,
    servers: usize,
    failed: &[String],
) -> Vec<String> {
    let fast = match (agent.model.fast_mode(), agent.fast) {
        (None, _) => "not available for this model".to_string(),
        (Some(_), true) => "on".to_string(),
        (Some(_), false) => "off (/fast)".to_string(),
    };
    let ultra = match (agent.model.ultra(), agent.ultra) {
        (None, _) => "not available for this model".to_string(),
        (Some(_), true) => "on".to_string(),
        (Some(_), false) => "off (/ultra)".to_string(),
    };
    let modules = agent.modules.names().join(", ");
    let running = agent.mcp().servers().len();
    let needs = failed.iter().filter(|f| f.contains(mcp::SIGN_IN)).count();
    let mcp = match (servers, needs) {
        (0, _) => "none configured".to_string(),
        (n, 0) => format!("{running} of {n} running"),
        (n, k) => format!("{running} of {n} running, {k} need sign-in (/mcp)"),
    };
    let window = agent.model.context_window();
    let used = agent.context.max(agent.estimated_context());
    let mut lines = vec![
        format!(
            "model      {} · {}",
            agent.model,
            agent.effort.as_deref().unwrap_or("default effort")
        ),
        format!("ultra      {ultra}"),
        format!("fast mode  {fast}"),
        format!(
            "profile    {} · {}",
            profile.name,
            if modules.is_empty() {
                "no modules".into()
            } else {
                modules
            }
        ),
        format!(
            "project    {}",
            project.map_or("no trusted project configuration".to_string(), |p| p
                .display()
                .to_string())
        ),
        format!(
            "session    {}",
            agent
                .session
                .as_ref()
                .map_or("not saved".to_string(), |s| s.path.display().to_string())
        ),
        format!(
            "context    {} of {} ({}%)",
            ui::tokens(used),
            ui::tokens(window),
            used * 100 / window.max(1)
        ),
        format!(
            "this run   {} · {} out · {}",
            panels::plural(term.turns as usize, "turn"),
            ui::tokens(term.total_out),
            cost_label(agent)
        ),
        format!(
            "speed      {}",
            agent
                .session_speed()
                .label()
                .map_or("not measured yet".to_string(), |l| format!(
                    "{l} (session average)"
                ))
        ),
        format!("MCP        {mcp}"),
        format!(
            "sub-agents {}",
            if agent.has_subagents() {
                "on (/agents)"
            } else {
                "off in this profile"
            }
        ),
    ];
    // The latest sign-in problem, when a ChatGPT model could have had one.
    if agent.model.provider == chatgpt::PROVIDER
        && let Some(brief) = authlog::latest().as_deref().and_then(authlog::brief)
    {
        lines.push(format!("sign-in    {brief}"));
    }
    lines
}

/// `/context`: what fills the context window, part by part.
fn context_lines(
    agent: &Agent,
    library: &skills::Library,
    cwd: &std::path::Path,
    color: bool,
) -> Vec<String> {
    let parts = context::context_parts(agent, library, cwd);
    let mut lines = panels::context_view(
        &parts,
        agent.model.context_window(),
        agent.compact_at(),
        color,
    );
    if agent.context > 0 {
        lines.push(format!(
            "the last reply measured {} in all",
            ui::tokens(agent.context)
        ));
    }
    lines
}

/// The status line under the prompt: model, context and what the session
/// has cost so far.
fn footer(agent: &Agent, items: &[&str]) -> String {
    let window = agent.model.context_window().max(1);
    let used = agent.context.max(agent.estimated_context());
    // The permission mode shows whenever it is not the default.
    let mode = match agent.permissions().mode {
        permissions::Mode::Default => None,
        m => Some(format!("{} (shift+tab)", m.label())),
    };
    mode.into_iter()
        .chain(items.iter().map(|item| match *item {
            "model" => model_line(agent),
            "context" => format!("{}% context", used * 100 / window),
            _ => cost_label(agent),
        }))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The line after a turn, with the chosen items; those not measured this
/// turn are left out.
fn turn_line(
    term: &ui::Term,
    agent: &Agent,
    items: &[&str],
    stopped: bool,
    files: usize,
) -> String {
    let t = &term.turn;
    let speed = agent.turn_speed();
    let parts: Vec<String> = items
        .iter()
        .filter_map(|item| match *item {
            "context" => Some(format!(
                "{} of {} context",
                ui::tokens(agent.context),
                ui::tokens(agent.model.context_window())
            )),
            "output" => Some(format!("{} out", ui::tokens(t.output))),
            "cache" => {
                let sent = t.input + t.cache_read + t.cache_write;
                (t.cache_read * 100)
                    .checked_div(sent)
                    .filter(|p| *p > 0)
                    .map(|p| format!("{p}% cached"))
            }
            "time" => Some(format!("{:.1}s", term.turn_started.elapsed().as_secs_f64())),
            "speed" => speed.rate().map(|r| format!("{r:.0} tok/s")),
            "first" => speed.first_token().map(|f| format!("first token {f:.1}s")),
            "files" if files > 0 => {
                let s = if files == 1 { "" } else { "s" };
                Some(format!("{files} file{s}"))
            }
            "stopped" if stopped => Some("stopped".into()),
            _ => None,
        })
        .collect();
    parts.join(" · ")
}

/// What the session has cost, or how this model is paid for before any
/// call has been priced.
fn cost_label(agent: &Agent) -> String {
    let spent = agent.spent();
    if spent != cost::Spend::default() {
        return spent.label();
    }
    if agent.model.provider == chatgpt::PROVIDER {
        "ChatGPT plan".into()
    } else if cost::price(&agent.model, false, 0).is_none() && !cost::reports(&agent.model) {
        "no price list".into()
    } else {
        spent.label()
    }
}

/// `/ultra`: turns ultra on or off for this session, on a model whose list
/// offers it, and says what the list says it does.
fn toggle_ultra(agent: &mut Agent) -> String {
    let Some(note) = agent.model.ultra() else {
        agent.ultra = false;
        return format!("{} has no ultra", agent.model);
    };
    agent.ultra = !agent.ultra;
    match (agent.ultra, note.is_empty()) {
        (false, _) => "ultra off for this session".into(),
        (true, true) => "ultra on for this session".into(),
        (true, false) => format!("ultra on for this session: {note}"),
    }
}

/// `/effort <level>` and `--effort`: sets the level. Ultra is a switch and
/// not a level, so asking for it here turns the switch on and keeps the
/// level.
fn set_effort(agent: &mut Agent, level: &str) -> String {
    if level == provider::ULTRA {
        agent.ultra = false;
        return toggle_ultra(agent);
    }
    agent.effort = Some(level.to_string());
    format!("effort: {level} for this session")
}

/// `/fast`: turns fast mode on or off for this session, on models that
/// have it, and says what it costs.
fn toggle_fast(agent: &mut Agent) -> String {
    let Some(f) = agent.model.fast_mode() else {
        return format!(
            "fast mode is not available for {}; it runs on Claude Opus 5.5, Fable 5.2 and Mythos 5.2 (research preview on Opus 5 and Opus 4.8)",
            agent.model
        );
    };
    agent.fast = !agent.fast;
    agent
        .fast_refused
        .store(false, std::sync::atomic::Ordering::Relaxed);
    if !agent.fast {
        return "fast mode off for this session".into();
    }
    format!(
        "fast mode on for this session: up to 2.5x faster output at ${} / ${} per million tokens{}",
        f.price.0,
        f.price.1,
        if f.preview { " (research preview)" } else { "" }
    )
}

fn history_path() -> std::path::PathBuf {
    context::home().join("history.jsonl")
}

/// Notices for loads that finish after the prompt is on screen.
#[derive(Default)]
struct LateHost {
    painted: bool,
    notices: Vec<String>,
}

fn clear_prompt() {
    print!("\r\x1b[J");
    let _ = io::stdout().flush();
}

impl LateHost {
    fn clear(&mut self) {
        if std::mem::take(&mut self.painted) {
            clear_prompt();
        }
    }
}

impl workspace::SetupHost for LateHost {
    fn notice(&mut self, notice: workspace::Notice<'_>) {
        self.notices.push(workspace::notice_line(notice));
    }

    fn trust_project(
        &mut self,
        _: &std::path::Path,
        _: &[std::path::PathBuf],
    ) -> Result<bool, String> {
        Err("the project is already open".into())
    }

    fn pick_session(&mut self, _: &[crate::session::Summary]) -> Result<usize, String> {
        Err("the project is already open".into())
    }

    fn review_imports(
        &mut self,
        _: workspace::ImportReview<'_>,
    ) -> Result<workspace::ImportDecision, String> {
        Err("the project is already open".into())
    }

    fn choose_import(&mut self, _: &axio_core::import::Item) -> Result<bool, String> {
        Err("the project is already open".into())
    }

    fn executable(&mut self) -> Result<std::path::PathBuf, String> {
        std::env::current_exe().map_err(|e| format!("cannot find axio itself: {e}"))
    }
}

fn load_history() -> Vec<String> {
    let text = std::fs::read_to_string(history_path()).unwrap_or_default();
    let mut all: Vec<String> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let skip = all.len().saturating_sub(500);
    all.drain(..skip);
    all
}

fn save_history(entry: &str) {
    let path = history_path();
    if let Some(dir) = path.parent() {
        let _ = private::dir(dir);
    }
    if let Ok(mut f) = private::append(&path) {
        let _ = writeln!(f, "{}", serde_json::Value::String(entry.into()));
    }
}

enum Input {
    Line(String),
    Exit,
    Error(&'static str),
}

/// The status line with the follow-up queue under it.
fn with_queue(status: &str, queue: &Queue) -> String {
    let mut rows = queue.lines();
    if !status.is_empty() {
        rows.insert(0, status.to_string());
    }
    rows.join("\n")
}

/// Edits one prompt until Enter. Ctrl-C twice on an empty line, or Ctrl-D,
/// exits.
/// `cycle` is Shift+Tab: it moves to the next permission mode and returns
/// the new status line.
/// While follow-ups wait under the prompt, Up on an empty line takes the
/// last one back to edit.
fn read_prompt(
    editor: &mut editor::Editor,
    term: &mut ui::Term,
    cycle: &mut dyn FnMut(&mut Agent) -> String,
    agent: &mut Agent,
    pastes: &std::path::Path,
    raw: &term::RawMode,
    (mut painted, mut initial_key): (bool, Option<term::Key>),
) -> Input {
    let keys = term.keys.as_mut().expect("keys");
    let queue = &mut term.follow_ups;
    let mut status = std::mem::take(&mut editor.footer);
    // Follow-ups taken back with Up during the turn continue here.
    let mut back = keys.take_recalled();
    if !back.is_empty() {
        let typed = editor.text();
        if !typed.is_empty() {
            back.insert(0, typed);
        }
        editor.prefill(&back.join("\n"));
    }
    editor.footer = with_queue(&status, queue);
    let (boot, mut watch) = agent.poll_mcp();
    if painted && !boot.is_empty() {
        clear_prompt();
        painted = false;
    }
    for line in boot {
        eprintln!("axio: {line}");
    }
    let mut width = term::width();
    let mut drawn = editor.layout(width);
    if !painted {
        print!("{}", drawn.redraw(0));
        let _ = io::stdout().flush();
    }
    let mut last_interrupt: Option<Instant> = None;
    loop {
        let key = if let Some(key) = initial_key.take() {
            key
        } else if watch {
            match keys.next_for(Duration::from_millis(200)) {
                None => return Input::Exit,
                Some(None) => {
                    let (lines, pending) = agent.poll_mcp();
                    watch = pending;
                    if !lines.is_empty() {
                        for line in lines {
                            eprintln!("axio: {line}");
                        }
                        drawn = editor.layout(width);
                        print!("{}", drawn.redraw(0));
                        let _ = io::stdout().flush();
                    }
                    continue;
                }
                Some(Some(key)) => key,
            }
        } else {
            let Some(key) = keys.next() else {
                return Input::Exit;
            };
            key
        };
        let outcome = match key {
            term::Key::Up if !queue.is_empty() && editor.text().is_empty() => {
                if let Some(text) = queue.pull_last() {
                    editor.prefill(&text);
                }
                editor.footer = with_queue(&status, queue);
                editor::Outcome::Editing
            }
            key => editor.handle(key),
        };
        let previous = drawn.cursor_row;
        match outcome {
            editor::Outcome::Submit(text) => {
                // Leave the submitted text on screen, then start below it.
                let mut done = editor::Editor::default();
                done.echo = true;
                done.handle(term::Key::Paste(text.clone()));
                println!("{}", done.layout(width).redraw(previous));
                let _ = io::stdout().flush();
                return Input::Line(text);
            }
            editor::Outcome::Exit => {
                println!();
                return Input::Exit;
            }
            editor::Outcome::Interrupt => {
                if last_interrupt.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                    println!();
                    return Input::Exit;
                }
                last_interrupt = Some(Instant::now());
                print!("\r\x1b[J\x1b[2m(Ctrl-C again or Ctrl-D to exit)\x1b[0m\n");
                drawn = editor.layout(width);
                print!("{}", drawn.redraw(0));
                let _ = io::stdout().flush();
                continue;
            }
            editor::Outcome::CycleMode => {
                status = cycle(agent);
                editor.footer = with_queue(&status, queue);
            }
            editor::Outcome::PasteImage => match crate::paste::from_clipboard(pastes) {
                Ok(path) => {
                    editor.handle(term::Key::Paste(path));
                }
                Err(note) => {
                    print!("\r\x1b[J\x1b[2m{note}\x1b[0m\n");
                    drawn = editor.layout(width);
                    print!("{}", drawn.redraw(0));
                    let _ = io::stdout().flush();
                    continue;
                }
            },
            editor::Outcome::Files(query) => {
                // The picker takes the prompt's place, then gives it back.
                // `\x1b[0A` would still move one row up.
                if previous > 0 {
                    print!("\x1b[{previous}A");
                }
                print!("\r\x1b[J");
                pick_file(editor, keys, &query);
                drawn = editor.layout(width);
                print!("{}", drawn.redraw(0));
                let _ = io::stdout().flush();
                continue;
            }
            editor::Outcome::Compose if !keys.can_compose() => {}
            editor::Outcome::Redraw | editor::Outcome::Compose => {
                if outcome == editor::Outcome::Compose {
                    if let Err(error) = crate::compose::edit_prompt(editor, raw, previous) {
                        return Input::Error(error);
                    }
                } else {
                    print!("\x1b[2J\x1b[H");
                }
                width = term::width();
                drawn = editor.layout(width);
                print!("{}", drawn.redraw(0));
                let _ = io::stdout().flush();
                continue;
            }
            editor::Outcome::Editing => {}
        }
        drawn = editor.layout(width);
        print!("{}", drawn.redraw(previous));
        let _ = io::stdout().flush();
    }
}

/// The `@` picker: the tree's files, ranked as the query is typed.
fn pick_file(editor: &mut editor::Editor, keys: &mut term::Keys, query: &str) {
    let Some(cwd) = editor.cwd.clone() else {
        return;
    };
    let found = editor
        .files
        .get_or_insert_with(|| {
            std::rc::Rc::new(crate::search::files(&cwd, 50_000, Duration::from_secs(1)))
        })
        .clone();
    let title = match found.1 {
        true => format!("Files (the first {} found)", found.0.len()),
        false => "Files".into(),
    };
    let choices = found
        .0
        .iter()
        .map(|p| menu::Choice::new(p.as_str(), ""))
        .collect();
    let paths = found.clone();
    let picker = menu::Picker::new(&title, choices, None)
        .ranked(query, move |q| crate::search::rank(&paths.0, q));
    if let Some(i) = menu::pick(keys, picker, editor.color) {
        editor.mention_file(&found.0[i]);
    }
}

/// The command after a leading `!`, which runs in the shell without the
/// model.
fn shell_command(input: &str) -> Option<&str> {
    Some(input.strip_prefix('!')?.trim()).filter(|c| !c.is_empty())
}

/// Runs a `!` command, printing its output line by line as it arrives.
/// Esc or Ctrl-C stops it.
fn run_shell(command: &str, cwd: &std::path::Path, term: &mut ui::Term) -> Result<String, String> {
    let mut pending = Vec::new();
    let print = |bytes: &[u8]| {
        let line = term::clean(&String::from_utf8_lossy(bytes));
        println!("{}", line.trim_end_matches('\n'));
    };
    let keys = &mut term.keys;
    let result = tools::shell(
        command,
        cwd,
        &mut || keys.as_mut().is_some_and(|k| k.stop_requested()),
        &mut |chunk| {
            pending.extend_from_slice(chunk);
            while let Some(i) = pending.iter().position(|b| *b == b'\n') {
                print(&pending.drain(..=i).collect::<Vec<u8>>());
            }
        },
    );
    if !pending.is_empty() {
        print(&pending);
    }
    match &result {
        Ok(_) => {}
        Err(e) if e.ends_with(STOPPED) => term.dim_line("stopped"),
        Err(e) => {
            let last = e.lines().last().unwrap_or_default();
            let status = last.trim_start_matches('[').trim_end_matches(']');
            eprintln!("{}", term.paint("\x1b[33m", status));
        }
    }
    let text = match &result {
        Ok(t) | Err(t) => t.clone(),
    };
    term.last_output = Some((format!("$ {command}"), text));
    result
}

/// Slash commands the terminal understands, including aliases.
pub fn builtin_slash_commands() -> Vec<String> {
    BUILTINS
        .iter()
        .map(|(name, ..)| format!("/{name}"))
        .collect()
}

/// Built-in commands: name, arguments, what each does and its section in
/// /help.
const BUILTINS: &[(&str, &str, &str, &str)] = &[
    ("new", "", "start a new session", "Session"),
    ("resume", "", "pick a saved session to continue", "Session"),
    ("name", "<title>", "name this session", "Session"),
    (
        "sessions",
        "[text]",
        "list sessions, or search names and first prompts",
        "Session",
    ),
    (
        "fork",
        "",
        "copy this session so far and continue in the copy",
        "Session",
    ),
    (
        "compact",
        "[focus]",
        "summarize the conversation now, on what you name",
        "Session",
    ),
    (
        "undo",
        "[path]",
        "put back the files the last turn wrote or edited, or one",
        "Session",
    ),
    (
        "output",
        "",
        "show the last tool call's full result",
        "Session",
    ),
    (
        "copy",
        "[N|code]",
        "copy an assistant reply or code block",
        "Session",
    ),
    (
        "status",
        "",
        "model, profile, context and servers at a glance",
        "Session",
    ),
    ("context", "", "what fills the context window", "Session"),
    (
        "rewind",
        "",
        "go back to an earlier message (or Esc twice)",
        "Session",
    ),
    ("history", "", "pick a prompt you typed before", "Session"),
    (
        "paste",
        "",
        "paste a clipboard image (or Ctrl-V)",
        "Session",
    ),
    (
        "queue",
        "[clear]",
        "follow-ups queued with Alt+Enter; clear drops them",
        "Session",
    ),
    (
        "init",
        "[notes]",
        "write or improve this project's AGENTS.md",
        "Session",
    ),
    ("session", "", "show the session file", "Session"),
    (
        "model",
        "[provider/model]",
        "pick or switch the model",
        "Model",
    ),
    ("permissions", "", "the permission mode and rules", "Model"),
    ("effort", "[level]", "pick or set reasoning effort", "Model"),
    (
        "ultra",
        "",
        "ultra on or off, on models that have it",
        "Model",
    ),
    (
        "fast",
        "",
        "fast mode on or off, on models that have it",
        "Model",
    ),
    (
        "login",
        "[provider]",
        "save an API key for a provider",
        "Model",
    ),
    (
        "logout",
        "[provider]",
        "remove a provider's saved key",
        "Model",
    ),
    (
        "mcp",
        "",
        "MCP servers: status, tools, session controls, sign-in",
        "Extensions",
    ),
    (
        "skills",
        "",
        "skills and commands; run or inspect one",
        "Extensions",
    ),
    ("agents", "", "sub-agent roles", "Extensions"),
    ("hooks", "", "configured hooks by event", "Extensions"),
    (
        "plugins",
        "",
        "installed plugins and what they provide",
        "Extensions",
    ),
    (
        "profile",
        "",
        "show the profile, modules and plugins",
        "Extensions",
    ),
    (
        "settings",
        "",
        "change settings for new sessions",
        "Extensions",
    ),
    ("help", "", "list the commands", "Help"),
    ("quit", "", "exit (or Ctrl-D)", "Help"),
    (
        "notify",
        "[off|bell|osc]",
        "notify when unfocused",
        "Session",
    ),
    ("exit", "", "exit (or Ctrl-D)", "Help"),
    ("clear", "", "start a new session", "Session"),
    ("models", "", "pick the model", "Model"),
];

/// Other names for built-ins, which work but stay out of the menu and help.
const ALIASES: [&str; 3] = ["exit", "clear", "models"];

/// Every slash command with what it does, built-ins first.
fn command_list(lib: &skills::Library) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = BUILTINS
        .iter()
        .filter(|(n, ..)| !ALIASES.contains(n))
        .map(|(n, _, about, _)| (n.to_string(), about.to_string()))
        .collect();
    for c in &lib.commands {
        rows.push((c.name.clone(), c.description.clone()));
    }
    for k in lib.skills.iter().filter(|k| k.invocable) {
        let about: String = k.description.chars().take(70).collect();
        rows.push((k.name.clone(), format!("{about} (skill)")));
    }
    rows
}

fn help(lib: &skills::Library) -> String {
    let usage = |n: &str, args: &str| {
        if args.is_empty() {
            format!("/{n}")
        } else {
            format!("/{n} {args}")
        }
    };
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (n, args, about, group) in BUILTINS.iter().filter(|(n, ..)| !ALIASES.contains(n)) {
        let row = (usage(n, args), about.to_string());
        match sections.iter_mut().find(|(g, _)| g == group) {
            Some((_, rows)) => rows.push(row),
            None => sections.push((group.to_string(), vec![row])),
        }
    }
    let mut yours: Vec<(String, String)> = lib
        .commands
        .iter()
        .map(|c| (format!("/{}", c.name), c.description.clone()))
        .collect();
    for k in lib.skills.iter().filter(|k| k.invocable) {
        let about: String = k.description.chars().take(70).collect();
        yours.push((format!("/{}", k.name), format!("{about} (skill)")));
    }
    if !yours.is_empty() {
        sections.push(("Yours".into(), yours));
    }
    let width = sections
        .iter()
        .flat_map(|(_, rows)| rows.iter().map(|(a, _)| a.chars().count()))
        .max()
        .unwrap_or(0);
    let mut s = String::new();
    for (group, rows) in &sections {
        s.push_str(&format!("  {group}\n"));
        for (a, b) in rows {
            s.push_str(&format!("    {a:width$}  {b}\n"));
        }
    }
    s.push_str(
        "\n  / opens the command menu · Tab completes · Up/Down history · Ctrl-R searches it",
    );
    s.push_str("\n  Ctrl-G opens the prompt in your editor");
    s.push_str("\n  Enter sends · Alt-Enter or a trailing \\ adds a line · Esc stops a turn");
    s.push_str(
        "\n  During a turn: Enter steers it · Alt-Enter queues a follow-up · Up takes one back",
    );
    s.push_str(
        "\n  !command runs in your shell without the model; the output goes with your next message",
    );
    s
}
/// A session at the terminal, in raw mode except during an editor handoff.
pub fn run(launch: crate::Launch) -> Result<(), String> {
    let crate::Launch {
        home,
        cwd,
        mut prompt,
        prepared,
        terminal,
        resume_token,
        resume_flags,
    } = launch;
    let sessions = session::dir_for(&home, &cwd);
    // After setup, its terminal and key reader carry on, and its sign-in
    // was the offer: Esc there is not asked again here.
    let after_setup = terminal.is_some();
    let (mut term, raw, mut models) = match terminal {
        Some(t) => (t.term, t.raw, t.models),
        None => {
            let mut term = crate::term_for(&cwd, prepared.theme.as_deref());
            let raw =
                term::RawMode::enter(resume_token).ok_or("could not configure the terminal")?;
            term.keys = Some(term::Keys::spawn());
            (term, raw, interactive::ModelCache::new())
        }
    };
    let mut prepared = prepared;
    term.reports = raw.reports;
    term.report(ProgramStatus::Idle);
    let report_resume = |agent: &Agent, profile: &str| {
        raw.resume(
            agent.session.as_ref().map(|s| s.path.as_path()),
            &cwd,
            profile,
            &resume_flags,
        );
    };
    report_resume(&prepared.agent, &prepared.profile.name);
    term.notify = prepared.notify;
    if term.notify != settings::Notify::Off {
        term::enable_focus_reporting();
    }
    eprintln!(
        "{} {}",
        term.paint("\x1b[1m", program_title(option_env!("AXIO_DEV"))),
        term.dim(&format!(
            "{} · {}{} · {}",
            model_line(&prepared.agent),
            prepared.profile.name,
            git_branch(&cwd)
                .map(|name| format!(" · {name}"))
                .unwrap_or_default(),
            ui::short_path(
                &cwd.display().to_string(),
                std::path::Path::new("/nonexistent")
            )
        ))
    );
    let resumed_line = match prepared.resumed {
        0 => String::new(),
        n => format!("resumed {n} message{} · ", if n == 1 { "" } else { "s" }),
    };
    term.dim_line(&format!(
        "{resumed_line}Esc stops a turn · /help · Ctrl-D exits"
    ));
    let recap = ui::recap(&prepared.agent.messages);
    if !recap.is_empty() {
        eprintln!();
        for line in recap {
            term.dim_line(&line);
        }
    }
    let mut shell_notes: Vec<String> = Vec::new();
    let mut editor = editor::Editor::default();
    editor.history = load_history();
    editor.cwd = Some(cwd.clone());
    editor.color = term.color;
    // With no credential for the model's provider there is nothing to talk
    // to yet: offer every way to sign in, a subscription included, before
    // the first prompt. Leaving the list still gets a prompt.
    if !after_setup && auth::missing_key(&prepared.agent.model.provider) {
        term.dim_line(&format!(
            "not signed in to {} yet",
            prepared.agent.model.provider
        ));
        term.report(ProgramStatus::Auth);
        interactive::login(&mut prepared.agent, &mut term, &mut models, "");
        term.report(ProgramStatus::Idle);
        if auth::missing_key(&prepared.agent.model.provider) {
            term.dim_line(
                "still not signed in: /login signs in, and /model picks another provider's model",
            );
        }
    }
    let mut late = LateHost::default();
    // The prompt is on screen before skills, instructions and connectors load,
    // and only when there is nothing to run yet. A prompt argument is the
    // first turn: drawing now would leave it under the reply.
    if prompt.is_empty() {
        println!();
        editor.footer = footer(
            &prepared.agent,
            &panels::shown(&prepared.status_line.under_prompt, &panels::UNDER_PROMPT),
        );
        print!("{}", editor.layout(term::width()).redraw(0));
        let _ = io::stdout().flush();
        late.painted = true;
    }
    let mut initial_key = None;
    let finished = if late.painted && prepared.background_startup() {
        std::thread::scope(|scope| {
            let loading = scope.spawn(|| prepared.finish(&mut late));
            let keys = term.keys.as_mut().expect("keys");
            // Echo typing while startup reads files. Keep the first editing
            // command or submission for the regular prompt loop.
            while !loading.is_finished() {
                match keys.next_for(Duration::from_millis(10)) {
                    Some(Some(key @ (term::Key::Char(_) | term::Key::Paste(_)))) => {
                        let width = term::width();
                        let previous = editor.layout(width).cursor_row;
                        editor.handle(key);
                        print!("{}", editor.layout(width).redraw(previous));
                        let _ = io::stdout().flush();
                    }
                    Some(Some(key)) => {
                        initial_key = Some(key);
                        break;
                    }
                    Some(None) => {}
                    None => break,
                }
            }
            loading.join().expect("workspace startup")
        })
    } else {
        prepared.finish(&mut late)
    };
    if finished.is_err()
        || !late.notices.is_empty()
        || prepared
            .agent
            .hooks
            .has(axio_core::hooks::Event::SessionStart)
    {
        late.clear();
    }
    for notice in late.notices.drain(..) {
        eprintln!("{notice}");
    }
    finished?;
    let source = prepared.source;
    prepared.agent.start(source, &mut term)?;
    editor.commands = command_list(&prepared.library);
    let workspace::Prepared {
        mut agent,
        library,
        sources,
        project,
        profile,
        mut status_line,
        mut servers,
        mcp_failed: _,
        role_list,
        ..
    } = prepared;
    term.live_speed = status_line.after_turn.is_none();
    let mut first_frame = true;
    loop {
        if prompt.is_empty()
            && let Some(next) = term.follow_ups.next()
        {
            println!();
            println!("{}{}", editor::PROMPT, term::clean(&next));
            prompt = next;
        }
        if prompt.is_empty() {
            if !first_frame {
                println!();
            }
            let status = footer(
                &agent,
                &panels::shown(&status_line.under_prompt, &panels::UNDER_PROMPT),
            );
            if editor.footer != status {
                late.clear();
                editor.footer = status;
            }
            let items = panels::shown(&status_line.under_prompt, &panels::UNDER_PROMPT);
            let mut cycle = |agent: &mut Agent| {
                agent.set_mode(agent.permissions().mode.next());
                footer(agent, &items)
            };
            let painted = std::mem::take(&mut late.painted);
            match read_prompt(
                &mut editor,
                &mut term,
                &mut cycle,
                &mut agent,
                &sessions,
                &raw,
                (painted, initial_key.take()),
            ) {
                Input::Line(line) => {
                    save_history(&line);
                    // A prompt the user sends, or Enter on an empty one, lets
                    // follow-ups that Esc held run after it; a command does not.
                    if !line.trim_start().starts_with(['/', '!']) {
                        term.follow_ups.release();
                    }
                    prompt = line;
                }
                Input::Exit => break,
                Input::Error(error) => return Err(error.into()),
            }
        }
        first_frame = false;
        let input = std::mem::take(&mut prompt);
        let input = input.trim();
        if input.starts_with('!') {
            if let Some(command) = shell_command(input) {
                let result = run_shell(command, &agent.cwd, &mut term);
                shell_notes.push(tools::shell_note(command, &result));
            }
            continue;
        }
        if crate::paste::command(input) {
            match crate::paste::from_clipboard(&sessions) {
                Ok(path) => {
                    editor.handle(term::Key::Paste(path));
                }
                Err(note) => eprintln!("{}", term.dim(note)),
            }
            continue;
        }
        match axio_core::skills::split_command(input) {
            ("", _) => continue,
            ("/queue", "") => {
                let rows = term.follow_ups.lines();
                if rows.is_empty() {
                    eprintln!(
                        "{}",
                        term.dim("no follow-ups queued; Alt+Enter during a turn queues one")
                    );
                }
                for row in rows {
                    let row = ui::fit(&row, term::width().saturating_sub(1));
                    eprintln!("{}", term.dim(&row));
                }
            }
            ("/queue", "clear") => {
                let n = term.follow_ups.clear();
                eprintln!("{}", term.dim(&format!("cleared {n} queued")));
            }
            ("/quit" | "/exit", _) => break,
            ("/model" | "/models", "") => {
                interactive::pick_model(&mut agent, &mut term, &mut models, None);
            }
            ("/login", p) => interactive::login(&mut agent, &mut term, &mut models, p),
            ("/logout", p) => interactive::logout(&mut term, &mut models, p),
            ("/effort", "") => interactive::pick_effort(&mut agent, &mut term),
            ("/resume", _) => {
                if interactive::resume(&mut agent, &mut term, &sessions) {
                    term.report(ProgramStatus::Ready);
                    report_resume(&agent, &profile.name);
                }
            }
            ("/name", title) => interactive::name(&mut agent, &term, title),
            ("/sessions", query) => interactive::sessions(&term, &sessions, query),
            ("/fork", _) => interactive::fork(&mut agent, &term, &home, &cwd),
            ("/new" | "/clear", _) => {
                shell_notes.clear();
                agent.messages.clear();
                agent.context = 0;
                if agent.session.is_some() {
                    agent.session = Some(session::Session::create(&sessions, &cwd)?);
                    report_resume(&agent, &profile.name);
                }
                term.report(ProgramStatus::Ready);
                term.dim_line("new session");
            }
            ("/compact", focus) => match agent.compact("manual", focus, &mut term) {
                Ok(true) => {}
                Ok(false) => term.dim_line("nothing older to compact"),
                Err(e) => eprintln!("axio: {}", term::clean(&e)),
            },
            ("/copy", target) => term.dim_line(&crate::clipboard::copy(&agent.messages, target)),
            ("/output", _) => match &term.last_output {
                Some((title, text)) => {
                    term.dim_line(&format!("── {title}"));
                    println!("{}", text.trim_end());
                }
                None => term.dim_line("no tool has run yet"),
            },
            ("/undo", path) => {
                for line in undo(&mut agent, path, &cwd) {
                    term.dim_line(&line);
                }
            }
            ("/fast", _) => term.dim_line(&toggle_fast(&mut agent)),
            ("/ultra", _) => term.dim_line(&toggle_ultra(&mut agent)),
            ("/mcp", args) => {
                agent.join_mcp(&mut term);
                if args.is_empty() {
                    interactive::mcp(&agent, &mut term, &servers);
                } else {
                    interactive::toggle_mcp(&mut agent, &term, &mut servers, args);
                }
            }
            ("/skills", _) => {
                if let Some(run) = interactive::skills(&mut term, &library) {
                    prompt = run;
                }
            }
            ("/agents", _) => interactive::agents(&mut term, &role_list, agent.has_subagents()),
            ("/hooks", _) => {
                for l in panels::hook_lines(&agent.hooks.list()) {
                    eprintln!("  {l}");
                }
            }
            ("/plugins", _) => {
                let plugins = sources.all_plugins();
                if plugins.is_empty() {
                    eprintln!(
                        "{}",
                        term.dim("no plugins installed; `axio plugin install <git url>` adds one")
                    );
                }
                for (name, version, root) in plugins {
                    let provides = panels::plugin_provides(&root).join(", ");
                    eprintln!(
                        "  {name}{}  {}",
                        version.map(|v| format!(" {v}")).unwrap_or_default(),
                        term.dim(&format!(
                            "{} · {}",
                            if provides.is_empty() {
                                "nothing axio uses"
                            } else {
                                &provides
                            },
                            root.display()
                        ))
                    );
                }
            }
            ("/notify", value) => {
                if let Some(mode) = settings::Notify::parse(value) {
                    term.notify = mode;
                    if mode != settings::Notify::Off {
                        term::enable_focus_reporting();
                    }
                } else if !value.is_empty() {
                    eprintln!("usage: /notify [off|bell|osc]");
                    continue;
                }
                eprintln!("notifications: {}", term.notify.name());
            }
            ("/permissions", _) => {
                let p = agent.permissions();
                eprintln!(
                    "  mode   {}  {}",
                    p.mode.name(),
                    term.dim(
                        "(Shift+Tab cycles default → acceptEdits → plan; defaultMode in /settings)"
                    )
                );
                let list = |rules: &[permissions::Rule]| match rules.len() {
                    0 => term.dim("none"),
                    _ => rules
                        .iter()
                        .map(|r| r.to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                };
                eprintln!("  allow  {}", list(&p.allow));
                eprintln!("  deny   {}", list(&p.deny));
                eprintln!(
                    "{}",
                    term.dim("  rules: \"permissions\": {\"allow\": [...], \"deny\": [...]} in settings.json; project answers in ~/.axio/agent/permissions.json")
                );
            }
            ("/settings", _) => {
                interactive::settings(Some(&mut agent), &mut term, &home, &mut models);
                // Status line changes apply at once.
                if let Ok(c) = settings::Settings::load(&home, project.as_deref()) {
                    status_line = c.status_line;
                    term.live_speed = status_line.after_turn.is_none();
                    term.set_theme(c.theme.as_deref());
                }
            }
            ("/rewind", _) => {
                if let Some(text) = interactive::rewind(&mut agent, &mut term) {
                    editor.prefill(&text);
                }
            }
            ("/history", _) => {
                if let Some(text) = interactive::history(&mut term, &editor.history.clone()) {
                    editor.prefill(&text);
                }
            }
            ("/context", _) => {
                agent.join_mcp(&mut term);
                for l in context_lines(&agent, &library, &cwd, term.color) {
                    eprintln!("  {l}");
                }
            }
            ("/init", extra) => prompt = context::init_prompt(&settings::project_root(&cwd), extra),
            ("/status", _) => {
                agent.join_mcp(&mut term);
                let failed = agent.mcp().failed.clone();
                for l in status_lines(
                    &agent,
                    &profile,
                    project.as_deref(),
                    &term,
                    servers.servers.len() + servers.disabled.len(),
                    &failed,
                ) {
                    eprintln!("  {l}");
                }
            }
            ("/effort", level) => term.dim_line(&set_effort(&mut agent, level)),
            ("/model", m) => {
                agent.model = Model::parse(m);
                term.dim_line(&format!("model: {}", agent.model));
            }
            ("/session", _) => match &agent.session {
                Some(s) => eprintln!("{}", s.path.display()),
                None => eprintln!("not saved"),
            },
            ("/help", _) => eprintln!("{}", help(&library)),
            ("/profile", _) => eprintln!(
                "{} · modules: {} · plugins: {}",
                profile.name,
                match agent.modules.names().join(", ") {
                    n if n.is_empty() => "none".to_string(),
                    n => n,
                },
                profile
                    .plugins
                    .as_ref()
                    .map_or("all".to_string(), |p| p.join(", "))
            ),
            _ => {
                let text = match skills::command(&library, input) {
                    Some(Ok(expanded)) => expanded,
                    Some(Err(e)) => {
                        eprintln!("axio: {e}");
                        continue;
                    }
                    None => input.to_string(),
                };
                term.begin_turn();
                term.report(ProgramStatus::Working);
                let notes = shell_notes
                    .drain(..)
                    .map(|text| message::Block::Text { text });
                let result = agent.prompt_with(&text, notes.collect(), &mut term);
                term::notify(term.keys.as_mut(), term.notify, term::Notification::Done);
                let status = match result {
                    Ok(()) => ProgramStatus::Done,
                    Err(e) if e == agent::ABORTED => {
                        term.event(Event::Notice("stopped"));
                        term.follow_ups.hold();
                        ProgramStatus::Ready
                    }
                    Err(e) => {
                        term.follow_ups.hold();
                        term.event(Event::Notice(""));
                        let e = term::clean(&e);
                        eprintln!("{}", term.paint("\x1b[31m", &format!("axio: {e}")));
                        ProgramStatus::Error
                    }
                };
                term.flush_reads();
                let stopped = matches!(status, ProgramStatus::Ready);
                term.report(status);
                let line = turn_line(
                    &term,
                    &agent,
                    &panels::shown(&status_line.after_turn, &panels::AFTER_TURN),
                    stopped,
                    agent.changed_file_count(),
                );
                if !line.is_empty() {
                    term.dim_line(&line);
                }
                let left = term.take_queued();
                if !left.is_empty() {
                    prompt = left.join("\n");
                    println!();
                    println!("{}{}", editor::PROMPT, term::clean(&prompt));
                }
            }
        }
    }
    agent.end("prompt_input_exit", &mut term);
    background::stop_all();
    eprintln!(
        "{}",
        term.farewell(agent.session.as_ref().map(|s| s.path.as_path()))
    );
    Ok(())
}

/// `/undo [path]`: what was put back, or why not.
fn undo(agent: &mut Agent, path: &str, cwd: &std::path::Path) -> Vec<String> {
    let only = (!path.is_empty()).then(|| tools::resolve(cwd, path));
    match agent.undo(only.as_deref()) {
        Ok(done) => done
            .into_iter()
            .map(|(path, restored)| {
                let what = if restored { "restored" } else { "removed" };
                format!(
                    "{what} {}",
                    ui::short_path(&path.display().to_string(), cwd)
                )
            })
            .collect(),
        Err(e) => vec![e],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/undo src/a.rs` asks for that file, found from the working folder.
    /// e2e/undo.py runs it after a turn: that file alone is put back, and
    /// refused once the user has changed it.
    #[test]
    fn undo_with_a_path_asks_for_that_file() {
        let dir = std::env::temp_dir();
        let mut agent = Agent::new(Model::parse("claude-test"), dir.clone(), String::new());
        assert_eq!(
            undo(&mut agent, "", &dir),
            ["nothing to undo: the last turn wrote or edited no files"]
        );
        let asked = undo(&mut agent, "src/a.rs", &dir);
        let want = tools::resolve(&dir, "src/a.rs");
        assert_eq!(
            asked,
            [format!(
                "nothing to undo: the last turn did not write or edit {}",
                want.display()
            )]
        );
        assert!(want.starts_with(&dir));
    }

    #[test]
    fn dev_builds_tag_the_header() {
        assert_eq!(program_title(None), "axio");
        assert_eq!(program_title(Some("")), "axio");
        assert_eq!(program_title(Some("0.13.2-dev.4+ff5c632")), "axio dev");
        assert_eq!(program_title(Some("0.13.1-pr.175+ff5c632")), "axio dev");
    }

    #[test]
    fn a_finished_turn_summarises_time_tokens_and_files() {
        let tmp = std::env::temp_dir();
        let a = Agent::new(
            Model::parse("anthropic/claude-opus-5-5"),
            tmp.clone(),
            String::new(),
        );
        let term = ui::Term::new(&tmp, false, false);
        assert_eq!(turn_line(&term, &a, &["files"], false, 2), "2 files");
        assert_eq!(turn_line(&term, &a, &["files"], false, 1), "1 file");
        assert_eq!(turn_line(&term, &a, &["files"], false, 0), "");
        assert_eq!(turn_line(&term, &a, &["stopped"], true, 0), "stopped");
        assert_eq!(turn_line(&term, &a, &["stopped"], false, 3), "");
        assert_eq!(
            turn_line(&term, &a, &["output"], true, 2),
            "0 out",
            "a chosen list is not given files or stopped"
        );
    }

    #[test]
    fn git_branch_reads_head_and_a_worktree_gitdir() {
        let root = std::env::temp_dir().join(format!("axio-branch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj = root.join("proj");
        let git = proj.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/feat/status\n").unwrap();
        assert_eq!(git_branch(&proj).as_deref(), Some("feat/status"));
        let src = proj.join("src");
        std::fs::create_dir_all(&src).unwrap();
        assert_eq!(git_branch(&src).as_deref(), Some("feat/status"));
        let linked = root.join("linked");
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(linked.join(".git"), "gitdir: ../proj/.git\n").unwrap();
        assert_eq!(git_branch(&linked).as_deref(), Some("feat/status"));
        std::fs::write(git.join("HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(git_branch(&proj).as_deref(), Some("0123456"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_branch_name_cannot_write_escape_codes() {
        let root = std::env::temp_dir().join(format!("axio-branch-esc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj = root.join("proj");
        let git = proj.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/\u{1b}]0;x\u{7}evil\n").unwrap();
        let name = git_branch(&proj).unwrap_or_default();
        assert!(
            !name.contains('\u{1b}') && name.chars().all(|c| !c.is_control()),
            "header branch {name:?}"
        );
        assert!(name.chars().count() <= 80);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_named_head_does_not_stall_startup() {
        let root = std::env::temp_dir().join(format!("axio-branch-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj = root.join("proj");
        let git = proj.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let head = git.join("HEAD");
        let made = std::process::Command::new("mkfifo").arg(&head).status();
        if made.as_ref().is_ok_and(|s| s.success()) {
            let started = std::time::Instant::now();
            assert_eq!(git_branch(&proj), None);
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn status_counts_one_turn_in_the_singular() {
        let tmp = std::env::temp_dir();
        let a = Agent::new(
            Model::parse("anthropic/claude-opus-5-5"),
            tmp.clone(),
            String::new(),
        );
        let profile = profile::load(&tmp, "standard").unwrap();
        let mut term = ui::Term::new(&tmp, false, false);
        term.turns = 1;
        let lines = status_lines(&a, &profile, None, &term, 0, &[]);
        let run = lines.iter().find(|l| l.starts_with("this run")).unwrap();
        assert!(run.contains("1 turn ·"), "{run}");
        term.turns = 2;
        let lines = status_lines(&a, &profile, None, &term, 0, &[]);
        assert!(lines.iter().any(|l| l.contains("2 turns ·")));
    }

    #[test]
    fn status_lines_show_only_the_chosen_items() {
        let tmp = std::env::temp_dir();
        let mut a = Agent::new(
            Model::parse("anthropic/claude-opus-5-5"),
            tmp.clone(),
            String::new(),
        );
        a.set_permissions(permissions::Permissions::default());
        assert_eq!(footer(&a, &["model", "cost"]), "claude-opus-5-5 · $0.00");
        a.set_mode(permissions::Mode::Plan);
        assert_eq!(
            footer(&a, &["model"]),
            "plan mode (shift+tab) · claude-opus-5-5",
            "the mode shows whenever it is not the default"
        );
        a.set_mode(permissions::Mode::Default);
        assert_eq!(footer(&a, &[]), "", "no items, no line");
        let term = ui::Term::new(&tmp, false, false);
        let line = turn_line(&term, &a, &["output", "time"], false, 0);
        assert!(
            line.starts_with("0 out · ") && line.ends_with('s'),
            "{line}"
        );
        assert!(!line.contains("context"));
        assert_eq!(
            turn_line(&term, &a, &["speed", "first"], false, 0),
            "",
            "nothing measured yet"
        );
    }

    #[test]
    fn status_shows_the_latest_sign_in_problem_only_for_chatgpt() {
        let tmp = std::env::temp_dir();
        let profile = profile::load(&tmp, "standard").unwrap();
        let term = ui::Term::new(&tmp, false, false);
        let a = Agent::new(
            Model::parse("chatgpt/gpt-6-luna"),
            tmp.clone(),
            String::new(),
        );
        let log = private::logs().unwrap().join("auth.log");
        let _ = std::fs::remove_file(&log);
        let entry = r#"{"time":"2026-12-11T06:24:09Z","version":"0.13.1","launch":"tui","what":"refresh","status":400,"error":"invalid_grant"}"#;
        std::fs::write(&log, entry).unwrap();
        let lines = status_lines(&a, &profile, None, &term, 0, &[]);
        let sign_in = lines.iter().find(|l| l.starts_with("sign-in")).unwrap();
        assert!(
            sign_in.contains(
                "last ChatGPT sign-in problem: 2026-12-11T06:24:09Z refresh 400 invalid_grant"
            ),
            "{sign_in}"
        );
        let legacy = serde_json::json!({
            "time": "2026-12-11T06:24:09Z",
            "what": "refresh",
            "status": 400,
            "error": "fixture-access fixture-refresh fixture-id Authorization: Bearer fixture-bearer",
            "error_description": "fixture-description"
        });
        std::fs::write(&log, legacy.to_string()).unwrap();
        let legacy_lines = status_lines(&a, &profile, None, &term, 0, &[]);
        std::fs::write(&log, entry).unwrap();
        // Other models never show it, and without a log nothing is added.
        let other = Agent::new(
            Model::parse("anthropic/claude-opus-5-5"),
            tmp.clone(),
            String::new(),
        );
        assert!(
            status_lines(&other, &profile, None, &term, 0, &[])
                .iter()
                .all(|l| !l.starts_with("sign-in"))
        );
        let _ = std::fs::remove_file(&log);
        assert!(
            status_lines(&a, &profile, None, &term, 0, &[])
                .iter()
                .all(|l| !l.starts_with("sign-in")),
            "no log, no line"
        );
        let sign_in = legacy_lines
            .iter()
            .find(|l| l.starts_with("sign-in"))
            .unwrap();
        assert!(!sign_in.contains("fixture-"));
        assert!(!sign_in.contains("Authorization: Bearer"));
        assert!(sign_in.ends_with("refresh 400 other"));
    }

    #[test]
    fn the_cost_label_suits_the_model_before_any_call() {
        let at = |spec: &str| {
            let a = Agent::new(Model::parse(spec), std::env::temp_dir(), String::new());
            cost_label(&a)
        };
        assert_eq!(at("anthropic/claude-opus-5-5"), "$0.00");
        assert_eq!(at("chatgpt/gpt-6-luna"), "ChatGPT plan");
        // OpenRouter says what each reply cost, so its spend is known.
        assert_eq!(at("openrouter/x/y"), "$0.00");
        assert_eq!(at("openai/gpt-x"), "no price list");
        // Subscription models have no per-token price to list.
        assert_eq!(at("ollama-cloud/gemma4:31b"), "no price list");
        assert_eq!(at("opencode-go/kimi-k3"), "no price list");
    }

    #[test]
    fn fast_mode_toggles_only_on_models_that_have_it() {
        let mut a = Agent::new(
            Model::parse("anthropic/claude-opus-5-5"),
            std::env::temp_dir(),
            String::new(),
        );
        assert_eq!(model_line(&a), "claude-opus-5-5");
        assert!(toggle_fast(&mut a).contains("$8 / $40"));
        assert!(a.fast);
        assert_eq!(model_line(&a), "claude-opus-5-5 fast");
        assert_eq!(toggle_fast(&mut a), "fast mode off for this session");
        assert!(!a.fast);
        a.model = Model::parse("anthropic/claude-opus-4-8");
        assert!(toggle_fast(&mut a).ends_with("(research preview)"));
        a.model = Model::parse("anthropic/claude-sonnet-5-5");
        assert!(toggle_fast(&mut a).contains("not available"));
        assert_eq!(
            model_line(&a),
            "claude-sonnet-5-5",
            "no label where it has no effect"
        );
    }

    #[test]
    fn ultra_toggles_only_on_models_that_list_it() {
        provider::learn(
            "chatgpt/gpt-ultra-main",
            provider::Info {
                efforts: vec!["low".into(), "high".into(), "ultra".into()],
                notes: vec!["quick".into(), "deep".into(), "the most reasoning".into()],
                ..Default::default()
            },
        );
        let mut a = Agent::new(
            Model::parse("chatgpt/gpt-ultra-main"),
            std::env::temp_dir(),
            String::new(),
        );
        a.effort = Some("high".into());
        assert_eq!(model_line(&a), "gpt-ultra-main high");
        assert_eq!(
            toggle_ultra(&mut a),
            "ultra on for this session: the most reasoning"
        );
        assert!(a.ultra);
        assert_eq!(
            model_line(&a),
            "gpt-ultra-main ultra",
            "it replaces the level"
        );
        assert_eq!(toggle_ultra(&mut a), "ultra off for this session");
        assert_eq!(model_line(&a), "gpt-ultra-main high");
        // Ultra asked for as an effort level turns the switch on instead.
        assert!(set_effort(&mut a, "ultra").contains("ultra on"));
        assert!(a.ultra);
        assert_eq!(a.effort.as_deref(), Some("high"), "the level is kept");
        a.model = Model::parse("anthropic/claude-opus-5-5");
        assert!(toggle_ultra(&mut a).contains("has no ultra"));
        assert!(!a.ultra);
        assert_eq!(model_line(&a), "claude-opus-5-5 high");
    }

    #[test]
    fn a_leading_bang_runs_the_rest_in_the_shell() {
        assert_eq!(shell_command("!ls -la"), Some("ls -la"));
        assert_eq!(shell_command("!  git status "), Some("git status"));
        assert_eq!(shell_command("!"), None, "nothing to run");
        assert_eq!(shell_command("!   "), None);
        assert_eq!(shell_command("why does !x fail"), None);
    }

    #[test]
    fn paste_is_listed_with_the_commands() {
        let about = command_list(&skills::Library::default())
            .into_iter()
            .find(|(name, _)| name == "paste")
            .map(|(_, about)| about);
        assert_eq!(
            about.as_deref(),
            Some("paste a clipboard image (or Ctrl-V)")
        );
    }
}
