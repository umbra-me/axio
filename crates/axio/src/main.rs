mod auth;
mod child;
mod cli;
mod doctor;
mod export;
mod handoff;
mod oauth;
mod plugin_cli;
mod settings_cli;
mod setup;
mod stdin;
#[cfg(not(feature = "tui"))]
mod text_print;
mod update;

// The core crate holds the harness; the binary keeps its old paths.
pub use axio_core::{
    acp, agent, authlog, background, chatgpt, compact, context, cost, crypto, first_run, hooks,
    import, mcp, message, permissions, plan, plugins, print, private, profile, provider, roles,
    sandbox, search, session, settings, skills, sse, subagent, toml_lite, tools, web, workspace,
};

use std::io::{self, BufRead, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const USAGE_HEAD: &str = "axio: a minimal coding agent

Usage: axio [options] [prompt...]
       axio plugin install|list|update|remove ...
       axio import   (use hooks, plugins and MCP servers from other harnesses)
       axio mcp add|remove|list|enable|disable|login|logout
       axio auth list | set <provider> [field] | remove <provider>
       axio profile [name]   (show or set the default profile)
       axio settings [get <key> | set <key> <value> | list | path]
       axio setup [step]   (the first-run questions again, or one of them)
       axio update [--check]   (install the latest release)
       axio completions <bash|zsh|fish|powershell>   (print shell completions)
       axio doctor   (check this installation and its configuration)
       axio export [-s <session>] [-o <file>] [--full]   (a session as Markdown)
       axio sessions [--search <text>]   (this directory's saved sessions)
       axio gui   (the desktop app; axio app is the same command)
       axio acp [--profile <name>] [--trust]   (serve the Agent Client Protocol)
       axio work [options] <task>   (one task with the smallest axio; see --help)

ax is the same as axio; axio-full, axio-min (or any axio-<profile>) start
that profile.

Options:
  -p, --print           Answer one prompt (argument or stdin) and exit
      --output-format <format>  With -p: text (default), json (one object
                        at the end) or stream-json (a line for each step)
  -m, --model <model>   provider/model, e.g. anthropic/claude-opus-5-5,
                        openai/<id>, openrouter/<vendor>/<id>,
                        ollama-cloud/<model>, opencode-go/<model> (env AXIO_MODEL)
  -e, --effort <level>  low, medium, high, xhigh or max (env AXIO_EFFORT)
      --ultra           Turn ultra on, on a model whose list offers it
  -c, --continue        Continue the most recent session in this directory
  -r, --resume          Pick one of this directory's recent sessions
  -s, --session <file>  Continue a session, by its file or its id
      --fork <id>       Copy a saved session, by its id or file, and continue there
      --name <title>    Name this session
      --no-session      Do not save this session
      --profile <name>  minimal, standard (default), full or one in
                        ~/.axio/agent/profiles/ (env AXIO_PROFILE)
      --system-prompt <text|@file>  Replace axio's base prompt; AGENTS.md
                        files, skills, the date and the working directory
                        stay (setting systemPrompt)
      --append-system-prompt <text|@file>  Add to the system prompt
                        (setting appendSystemPrompt)
      --trust           Trust this project's configuration for this run
      --permission-mode <mode>  default, acceptEdits, plan or bypassPermissions
                        (env AXIO_PERMISSION_MODE";

const USAGE_OPTIONS_END: &str = ")
      --dangerously-skip-permissions  Never ask (bypassPermissions)
      --no-project-config  Ignore this project's .axio/ and .mcp.json
      --no-import       Skip hooks, plugins and servers from other harnesses
      --git-context     Add the branch and recent commits to the prompt
  -h, --help            Show this help
  -V, --version         Show the version

";

const INTERACTIVE_HELP: &str =
    "Interactive: Enter sends, Alt-Enter or a trailing \\ adds a line, Tab
completes a /command or an @path, Up/Down walk history, Ctrl-R searches it,
Esc or Ctrl-C stops a running turn, Enter during one sends what you typed to
the model at its next step, Ctrl-D exits. @path attaches a file.
Commands: /new, /undo, /rewind, /history, /output, /compact, /status, /context, /init,
/model <model>, /effort <level>, /ultra, /fast, /permissions, /settings, /mcp, /skills, /agents,
/hooks, /plugins, /name <title>, /sessions [text], /fork, /session, /help, /quit, plus your own

";

const USAGE_CREDENTIALS: &str = "Credentials come from the environment (ANTHROPIC_API_KEY or
ANTHROPIC_AUTH_TOKEN, OPENAI_API_KEY, OPENROUTER_API_KEY, OLLAMA_CLOUD_API_KEY,
OPENCODE_GO_API_KEY or OPENCODE_API_KEY, RESPONSES_BASE_URL and RESPONSES_API_KEY,
<NAME>_BASE_URL and <NAME>_API_KEY
for other providers) or from ~/.axio/agent/auth.json, which
`axio auth set <provider>` writes.";

const MISSING_TUI: &str = "built without the terminal UI (TUI); use -p or pipe a prompt";

fn usage() -> String {
    let (permission_hint, mode) = if cfg!(feature = "tui") {
        ("; Shift+Tab cycles it", INTERACTIVE_HELP)
    } else {
        (
            "",
            "This build comes without the terminal UI. Use -p or pipe a prompt.\n\n",
        )
    };
    [
        USAGE_HEAD,
        permission_hint,
        USAGE_OPTIONS_END,
        mode,
        USAGE_CREDENTIALS,
    ]
    .concat()
}

#[derive(Default)]
struct Args {
    print: bool,
    format: print::Format,
    model: Option<String>,
    effort: Option<String>,
    ultra: bool,
    resume_latest: bool,
    pick_session: bool,
    session: Option<PathBuf>,
    fork: Option<String>,
    name: Option<String>,
    no_session: bool,
    trust: bool,
    permission_mode: Option<String>,
    system_prompt: Option<String>,
    append_system_prompt: Option<String>,
    profile: Option<String>,
    no_project_config: bool,
    no_import: bool,
    git_context: bool,
    /// `axio mcp …`, run after configuration loads.
    mcp_command: Option<Vec<String>>,
    /// `axio agents`: list the sub-agent roles.
    list_roles: bool,
    prompt: Vec<String>,
}

impl Args {
    /// How to open the workspace for these arguments.
    fn options(&self, interactive: bool) -> workspace::Options {
        workspace::Options {
            interactive,
            trust: self.trust,
            no_project_config: self.no_project_config,
            no_import: self.no_import,
            git_context: self.git_context,
            profile: self.profile.clone().or_else(program_profile),
            model: self.model.clone(),
            effort: self.effort.clone(),
            ultra: self.ultra,
            permission_mode: self.permission_mode.clone(),
            system_prompt: self.system_prompt.clone(),
            append_system_prompt: self.append_system_prompt.clone(),
            resume: match (&self.session, self.resume_latest, self.pick_session) {
                (Some(p), _, _) => workspace::Resume::Named(p.clone()),
                (None, true, _) => workspace::Resume::Latest,
                (None, false, true) => workspace::Resume::Pick,
                _ => workspace::Resume::New,
            },
            no_session: self.no_session,
            name: self.name.clone(),
            inspect: if self.mcp_command.is_some() {
                Some(workspace::Inspect::Mcp)
            } else if self.list_roles {
                Some(workspace::Inspect::Roles)
            } else {
                None
            },
            ..workspace::Options::default()
        }
    }
}

/// The profile this program's name picks: `axio-full` picks `full`.
fn program_profile() -> Option<String> {
    std::env::args()
        .next()
        .and_then(|a| profile::from_program(&a))
}

fn version_line(release: &str, dev: Option<(&str, &str, &str)>) -> String {
    match dev {
        Some((version, source, built)) => format!("axio {version} ({source}, built {built})"),
        None => format!("axio {release}"),
    }
}

/// This executable, which sub-agents run as `axio agent --attached`.
fn axio_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot find axio itself: {e}"))
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--" {
            a.prompt.extend(it.by_ref());
            break;
        }
        if !arg.starts_with('-') || arg.len() == 1 {
            a.prompt.push(arg);
            continue;
        }
        let Some(flag) = cli::flag_named(&arg) else {
            return Err(format!("unknown option {arg}"));
        };
        let mut value = |value: Option<cli::Value>| -> Result<String, String> {
            debug_assert!(value.is_some(), "{} does not take a value", flag.names[0]);
            it.next().ok_or(format!("{arg} needs a value"))
        };
        match flag.id {
            cli::FlagId::Help => {
                println!("{}", usage());
                return Ok(None);
            }
            cli::FlagId::Version => {
                let dev = option_env!("AXIO_DEV").map(|version| {
                    (
                        version,
                        option_env!("AXIO_DEV_FROM").unwrap_or("main"),
                        option_env!("AXIO_DEV_BUILT").unwrap_or("unknown"),
                    )
                });
                println!("{}", version_line(env!("CARGO_PKG_VERSION"), dev));
                return Ok(None);
            }
            cli::FlagId::Print => a.print = true,
            cli::FlagId::OutputFormat => a.format = print::Format::parse(&value(flag.value)?)?,
            cli::FlagId::Model => a.model = Some(value(flag.value)?),
            cli::FlagId::Effort => a.effort = Some(value(flag.value)?),
            cli::FlagId::Ultra => a.ultra = true,
            cli::FlagId::Continue => a.resume_latest = true,
            cli::FlagId::Resume => a.pick_session = true,
            cli::FlagId::Session => a.session = Some(value(flag.value)?.into()),
            cli::FlagId::Fork => a.fork = Some(value(flag.value)?),
            cli::FlagId::Name => a.name = Some(value(flag.value)?),
            cli::FlagId::NoSession => a.no_session = true,
            cli::FlagId::Trust => a.trust = true,
            cli::FlagId::PermissionMode => a.permission_mode = Some(value(flag.value)?),
            cli::FlagId::SkipPermissions => a.permission_mode = Some("bypassPermissions".into()),
            cli::FlagId::Profile => a.profile = Some(value(flag.value)?),
            cli::FlagId::NoProjectConfig => a.no_project_config = true,
            cli::FlagId::NoImport => a.no_import = true,
            cli::FlagId::SystemPrompt => a.system_prompt = Some(value(flag.value)?),
            cli::FlagId::AppendSystemPrompt => a.append_system_prompt = Some(value(flag.value)?),
            cli::FlagId::GitContext => a.git_context = true,
        }
    }
    Ok(Some(a))
}

const MCP_USAGE: &str =
    "Usage: axio mcp add <name> [--env NAME]... [--project] -- <command> [args...]
       axio mcp remove|enable|disable <name> [--project]
       axio mcp list [--project]
       axio mcp login|logout <name>";

#[cold]
fn mcp_config(action: &str, args: &[String]) -> Result<ExitCode, String> {
    let mut args = args.iter().map(String::as_str);
    let mut project = false;
    let mut name = None;
    use serde_json::{Map, Value};

    let mut env = Map::new();
    while let Some(arg) = args.next() {
        match arg {
            "--project" => project = true,
            "--env" if action == "add" => {
                let key = args.next().ok_or(MCP_USAGE)?;
                if key.is_empty() || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                    return Err("--env needs a variable name".into());
                }
                env.insert(key.into(), Value::String(format!("${{{key}}}")));
            }
            "--" if action == "add" => break,
            arg if !arg.starts_with('-') && !arg.is_empty() && name.is_none() => name = Some(arg),
            _ => return Err(MCP_USAGE.into()),
        }
    }
    let home = context::home();
    let path = if project {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        settings::project_root(&cwd).join(".mcp.json")
    } else {
        home.join("mcp.json")
    };
    if action == "list" && name.is_none() {
        oauth::set_home(&home);
        let mut config = mcp::Config::default();
        config.add_file(&path, None)?;
        mcp_command(&[], &config)?;
        return Ok(ExitCode::SUCCESS);
    }
    let name = name.ok_or(MCP_USAGE)?;
    let edit = match action {
        "add" => {
            let command = args.next().filter(|s| !s.is_empty()).ok_or(MCP_USAGE)?;
            let argv = args.map(|arg| Value::String(arg.into())).collect();
            let mut entry = Map::new();
            entry.insert("command".into(), Value::String(command.into()));
            entry.insert("args".into(), Value::Array(argv));
            entry.insert("env".into(), Value::Object(env));
            mcp::ConfigEdit::Add(Value::Object(entry))
        }
        "remove" => mcp::ConfigEdit::Remove,
        "enable" => mcp::ConfigEdit::Enabled(true),
        "disable" => mcp::ConfigEdit::Enabled(false),
        _ => return Err(MCP_USAGE.into()),
    };
    mcp::edit_config(&path, name, edit)?;
    Ok(ExitCode::SUCCESS)
}

/// `axio mcp list | login <name> | logout <name>`.
fn mcp_command(sub: &[String], servers: &mcp::Config) -> Result<(), String> {
    let find = |name: &str| {
        servers
            .servers
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("no MCP server named {name}; `axio mcp list` shows them"))
    };
    let remote = |name: &str| -> Result<String, String> {
        find(name)?
            .url
            .clone()
            .ok_or_else(|| format!("{name} is a local server; only HTTP servers sign in"))
    };
    match sub
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] | [] => {
            for s in &servers.servers {
                let how = match &s.url {
                    Some(url) if oauth::signed_in(url) => format!("{} (signed in)", s.transport()),
                    Some(_) => s.transport().into(),
                    None => [s.command.as_str()]
                        .into_iter()
                        .chain(s.args.iter().map(String::as_str))
                        .collect::<Vec<_>>()
                        .join(" "),
                };
                println!("{}  {how}", s.name);
            }
            for server in &servers.disabled {
                println!("{}  disabled", server.name);
            }
            for skipped in &servers.skipped {
                println!("skipped: {skipped}");
            }
            Ok(())
        }
        ["login", name] => {
            let url = remote(name)?;
            oauth::login(&url, &oauth::open_browser)?;
            println!("signed in to {name}");
            Ok(())
        }
        ["logout", name] => {
            let url = remote(name)?;
            if oauth::logout(&url)? {
                println!("signed out of {name}");
            } else {
                println!("{name} was not signed in");
            }
            Ok(())
        }
        _ => Err(MCP_USAGE.into()),
    }
}

/// `axio sessions [--search <text>]`: this directory's saved sessions.
fn sessions_main(
    args: &[String],
    home: &std::path::Path,
    cwd: &std::path::Path,
) -> Result<(), String> {
    let mut search = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--search" => {
                search = Some(
                    it.next()
                        .map(String::as_str)
                        .ok_or("--search needs a value")?,
                );
            }
            other => {
                return Err(format!(
                    "unknown option {other}; usage: axio sessions [--search <text>]"
                ));
            }
        }
    }
    let dir = session::dir_for(home, cwd);
    let rows = match search {
        Some(query) => session::search(&dir, query),
        None => session::recent(&dir, 50),
    };
    if rows.is_empty() {
        println!(
            "{}",
            if search.is_some() {
                "no matching sessions"
            } else {
                "no saved sessions"
            }
        );
        return Ok(());
    }
    for s in rows {
        let id = session::plain(s.path.file_stem().and_then(|n| n.to_str()).unwrap_or(""));
        let shown = s.label();
        let label: String = session::plain(shown.lines().next().unwrap_or(""))
            .chars()
            .take(80)
            .collect();
        println!("{id}  {label}");
    }
    Ok(())
}

/// `axio agents`: the sub-agent roles.
fn list_roles(roles: &[roles::Role]) {
    for r in roles {
        let pick = |p: &roles::Pick| match p {
            roles::Pick::Inherit => "inherit".to_string(),
            roles::Pick::Choose => "choose".to_string(),
            roles::Pick::Value(v) => v.clone(),
        };
        let tools = r
            .tools
            .as_ref()
            .map_or("the main agent's".into(), |t| t.join(", "));
        println!(
            "{}  model {} · effort {} · tools {tools}\n    {}\n    {}",
            r.name,
            pick(&r.model),
            pick(&r.effort),
            r.description,
            r.source
        );
    }
}

/// `axio acp`: serves the Agent Client Protocol on stdin and stdout. Each
/// session is configured as a `-p` run in its folder would be.
fn acp_main(flags: &[String]) -> Result<(), String> {
    let mut trust = false;
    let mut profile = None;
    let mut it = flags.iter();
    while let Some(f) = it.next() {
        match f.as_str() {
            "--trust" => trust = true,
            "--profile" => profile = Some(it.next().ok_or("--profile needs a name")?.clone()),
            other => return Err(format!("axio acp: unknown option {other}")),
        }
    }
    let home = context::home();
    oauth::set_home(&home);
    let _ = private::dir(&home);
    private::set_logs(home.join("logs"));
    authlog::set_launch("acp");
    let sessions_home = home.clone();
    let (preview_home, preview_profile) = (home.clone(), profile.clone());
    let preview: acp::Preview = Box::new(move |cwd| {
        let options = workspace::Options {
            trust,
            profile: preview_profile.clone().or_else(program_profile),
            no_session: true,
            preview: true,
            ..workspace::Options::default()
        };
        match workspace::prepare(&preview_home, cwd, &options, &mut setup::Console::default())? {
            workspace::Opened::Ready(p) => Ok(p.agent),
            _ => Err("nothing to run".into()),
        }
    });
    let make: acp::Make = Box::new(move |cwd, resume, mcp| {
        let session = match resume {
            Some(id) => {
                let path = session::dir_for(&home, cwd).join(format!("{id}.jsonl"));
                if !path.is_file() {
                    return Err(format!("no session {id} in {}", cwd.display()));
                }
                Some(path)
            }
            None => None,
        };
        let options = workspace::Options {
            trust,
            profile: profile.clone().or_else(program_profile),
            resume: session.map_or(workspace::Resume::New, workspace::Resume::Named),
            client_mcp: Some(mcp.clone()),
            ..workspace::Options::default()
        };
        let workspace::Opened::Ready(p) =
            workspace::prepare(&home, cwd, &options, &mut setup::Console::default())?
        else {
            return Err("nothing to run".into());
        };
        let root = settings::project_root(cwd);
        let root = root.canonicalize().unwrap_or(root);
        // The sandbox is set once per process, for the first folder.
        if sandbox::active().is_some_and(|s| !s.writable.contains(&root)) {
            return Err(format!(
                "this axio acp process is sandboxed to another project; start another for {}",
                root.display()
            ));
        }
        Ok((p.agent, p.library))
    });
    let peer = acp::Peer::new(Box::new(io::stdout()));
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = peer.clone();
    let to_server = tx.clone();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(&line) {
                Ok(msg) => {
                    if let Some(m) = reader.route(msg) {
                        let _ = to_server.send(m);
                    }
                }
                Err(e) => eprintln!("axio acp: ignored a line that is not JSON: {e}"),
            }
        }
        reader.close();
    });
    // Model lists need the network; sessions start without waiting.
    std::thread::spawn(move || {
        let models: Vec<String> = provider::signed_in()
            .iter()
            .filter_map(|p| provider::models(p).ok())
            .flatten()
            .collect();
        let _ =
            tx.send(serde_json::json!({"method": "_axio/models", "params": {"models": models}}));
    });
    acp::Server::new(peer, make, sessions_home)
        .with_preview(preview)
        .run(rx);
    background::stop_all();
    Ok(())
}

fn main() -> ExitCode {
    #[cfg(feature = "tui")]
    let resume_token = std::env::var_os("OSC7577_TOKEN").and_then(|token| {
        // SAFETY: main has not started any threads. Never let child commands
        // inherit the capability to register a terminal resume command.
        unsafe { std::env::remove_var("OSC7577_TOKEN") };
        token.into_string().ok()
    });
    match run(
        #[cfg(feature = "tui")]
        resume_token,
    ) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("axio: {}", axio_core::text::clean(&e));
            ExitCode::FAILURE
        }
    }
}

/// `axio <command> --help`: the command's usage, for commands that would
/// otherwise act on the flag or ignore it.
fn command_help(command: &str) -> Option<&'static str> {
    cli::command_named(command)?;
    Some(match command {
        "import" => {
            "Usage: axio import\n\nOffers the hooks, plugins and MCP servers found in other harnesses and uses\nthe ones you accept."
        }
        "agent" => {
            "Usage: axio agent [--attached]\n\nA sub-agent's process, started by a parent axio: reads a JSON task spec on\nstdin and writes JSON lines on stdout."
        }
        "acp" => {
            "Usage: axio acp [--profile <name>] [--trust]\n\nServes the Agent Client Protocol on stdin and stdout."
        }
        "update" => update::USAGE,
        "completions" => {
            "Usage: axio completions <bash|zsh|fish|powershell>\n\nPrints a completion script generated from axio's command and flag table."
        }
        "doctor" => doctor::USAGE,
        "app" => "Usage: axio app\n\nOpens the desktop app. Same as `axio gui`.",
        #[cfg(feature = "gui")]
        "gui" => axio_gui::USAGE,
        #[cfg(not(feature = "gui"))]
        "gui" => "Usage: axio gui\n\nOpens the desktop app. Same as `axio app`.",
        "export" => export::USAGE,
        "settings" => settings_cli::USAGE,
        "setup" => SETUP_USAGE,
        "profile" => {
            "Usage: axio profile [name]\n\nShows the default profile, or sets it to <name>: minimal (min), standard,\nfull, or one in ~/.axio/agent/profiles/<name>.json."
        }
        "auth" => auth::USAGE,
        "plugin" => plugin_cli::USAGE,
        "agents" => "Usage: axio agents\n\nLists the sub-agent roles.",
        "mcp" => MCP_USAGE,
        "sessions" => {
            "Usage: axio sessions [--search <text>]\n\nLists this directory's saved sessions. --search keeps those whose name or\nfirst prompt contains <text>."
        }
        "work" => axio_core::work::USAGE,
        _ => return None,
    })
}

/// `-h` or `--help` anywhere after a subcommand, up to a `--`, after which
/// every argument is a value.
fn wants_help(rest: &[String]) -> bool {
    rest.iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "-h" || a == "--help")
}

fn run(#[cfg(feature = "tui")] resume_token: Option<String>) -> Result<ExitCode, String> {
    let all: Vec<String> = std::env::args().skip(1).collect();
    // Before anything touches the axio home, starts a program or reads stdin.
    if let [command, rest @ ..] = all.as_slice()
        && wants_help(rest)
        && let Some(help) = command_help(command)
    {
        println!("{help}");
        return Ok(ExitCode::SUCCESS);
    }
    if all.first().is_some_and(|a| a == "completions") {
        if all.len() != 2 {
            return Err("usage: axio completions <bash|zsh|fish|powershell>".into());
        }
        let shell = cli::Shell::parse(&all[1])
            .ok_or("usage: axio completions <bash|zsh|fish|powershell>")?;
        print!("{}", cli::completion(shell)?);
        return Ok(ExitCode::SUCCESS);
    }
    if all.first().is_some_and(|a| a == "doctor") {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        return doctor::main(&all[1..], &context::home(), &cwd);
    }
    if all.first().is_some_and(|a| a == "setup") {
        setup_main(&all[1..])?;
        return Ok(ExitCode::SUCCESS);
    }
    // Settings need no session, sign-in or network.
    if all.first().is_some_and(|a| a == "settings") {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        return settings_cli::main(&all[1..], &context::home(), &cwd);
    }
    if all.first().is_some_and(|a| a == "import") {
        let home = context::home();
        let accepted = workspace::imports(&home, true, true, &mut setup::Console::default())?;
        // Scanning is off until the user opts in; accepting something
        // turns it on so those items load and new ones are offered.
        if !accepted.is_empty() {
            settings::set(&home, "importFromOtherHarnesses", serde_json::json!("ask"))?;
        }
        println!(
            "{} item(s) from other harnesses in use{}",
            accepted.len(),
            if accepted.is_empty() {
                ""
            } else {
                "; axio now checks for new ones at start"
            }
        );
        return Ok(ExitCode::SUCCESS);
    }
    // Hidden: a sub-agent's process, started by a parent axio.
    if all.first().is_some_and(|a| a == "agent") {
        return Ok(if child::main(&all[1..])? {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    if all.first().is_some_and(|a| a == "work") {
        return work_main(&all[1..]);
    }
    if all.first().is_some_and(|a| a == "acp") {
        acp_main(&all[1..])?;
        return Ok(ExitCode::SUCCESS);
    }
    if all.first().is_some_and(|a| a == "update") {
        return update::main(&all[1..]);
    }
    // `ax app` is `ax gui`. With the gui feature the app runs in this
    // process; without it, both hand off to axio-gui.
    if all.first().is_some_and(|a| a == "app" || a == "gui") {
        return gui_command(&all[1..]);
    }
    if all.first().is_some_and(|a| a == "export") {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        export::main(&all[1..], &context::home(), &cwd)?;
        return Ok(ExitCode::SUCCESS);
    }
    if all.first().is_some_and(|a| a == "profile") {
        let home = context::home();
        match all.get(1) {
            Some(name) => println!(
                "default profile is now {}",
                profile::set_default(&home, name)?
            ),
            None => {
                let current = settings::Settings::load(&home, None)?
                    .profile
                    .unwrap_or_else(|| profile::DEFAULT.into());
                println!("default profile: {current}");
                println!(
                    "built in: minimal (min), standard, full; your own: ~/.axio/agent/profiles/<name>.json"
                );
                println!("one run: axio --profile <name>, or the axio-<name> / ax-<name> commands");
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    if all.first().is_some_and(|a| a == "auth") {
        auth::main(&all[1..], &context::home())?;
        return Ok(ExitCode::SUCCESS);
    }
    if all.first().is_some_and(|a| a == "plugin") {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let home = context::home();
        let importing = settings::Settings::load(&home, None)?
            .import_from_other_harnesses
            .is_some_and(|v| v == "ask");
        let imported = if importing {
            workspace::imports(&home, false, false, &mut setup::Console::default())?
        } else {
            Vec::new()
        };
        plugin_cli::main(&all[1..], &home, &cwd, imported)?;
        return Ok(ExitCode::SUCCESS);
    }
    if all.first().is_some_and(|a| a == "sessions") {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        sessions_main(&all[1..], &context::home(), &cwd)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let [command, action, rest @ ..] = all.as_slice()
        && command == "mcp"
        && (matches!(action.as_str(), "add" | "remove" | "enable" | "disable")
            || (action == "list" && rest == ["--project"]))
    {
        return mcp_config(action, rest);
    }
    // A word this binary does not know may be a piece's command. Flags and
    // a bare start never get here, so the normal path does not open
    // pieces.json. No file, or a file that is not the manifest, leaves the
    // word as a prompt: the error below is the one axio already returns.
    if let Some(command) = all.first().filter(|a| !a.starts_with('-'))
        && command != "agents"
        && command != "mcp"
        && let Some(piece) = handoff::piece_for(command)
    {
        // Dispatch distinguishes run history from scheduling by the first word.
        let args = if piece.name == "dispatch" && command == "runs" {
            all.as_slice()
        } else {
            &all[1..]
        };
        return match piece.path {
            Some(path) => handoff::run_at(&piece.name, &path, args),
            None => handoff::run(&piece.name, args),
        };
    }
    let mut args = if all.first().is_some_and(|a| a == "agents") {
        Args {
            list_roles: true,
            print: true,
            no_session: true,
            ..Args::default()
        }
    } else if all.first().is_some_and(|a| a == "mcp") {
        Args {
            mcp_command: Some(all[1..].to_vec()),
            print: true,
            no_session: true,
            ..Args::default()
        }
    } else {
        let Some(args) = parse_args()? else {
            return Ok(ExitCode::SUCCESS);
        };
        args
    };
    let interactive = !args.print && io::stdin().is_terminal();
    if !cfg!(feature = "tui") && interactive {
        return Err(MISSING_TUI.into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let home = context::home();
    oauth::set_home(&home);
    // Transcripts, history and tool output can hold anything a tool saw;
    // keep the whole folder private, including files from older versions.
    let _ = private::dir(&home);
    private::set_logs(home.join("logs"));
    // For the sign-in diagnostic log: how this axio was started.
    authlog::set_launch(if args.print || !cfg!(feature = "tui") {
        "cli"
    } else {
        "tui"
    });
    if interactive && args.format != print::Format::Text {
        return Err("--output-format json and stream-json need -p".into());
    }
    if let Some(id) = args.fork.take() {
        if args.session.is_some() || args.resume_latest || args.pick_session {
            return Err("--fork copies a session; leave off -s, -c and -r".into());
        }
        if args.no_session {
            return Err("--fork saves the copy; leave off --no-session".into());
        }
        let parent = session::named(&home, Path::new(&id))?;
        args.session = Some(session::fork(&home, &parent, &cwd)?);
    }
    // Only a terminal that a person can answer asks anything about signing
    // in; anything else stops with one line naming `ax setup`, before a
    // session is picked or started.
    let can_ask =
        io::stdin().is_terminal() && io::stdout().is_terminal() && std::env::var_os("CI").is_none();
    let mut options = args.options(interactive);
    options.require_key = !(interactive && can_ask);
    // Setup runs before the workspace opens, so its answers build the
    // session. Once it has finished this costs one stat.
    #[cfg(feature = "tui")]
    let mut terminal = None;
    #[cfg(feature = "tui")]
    if interactive && can_ask {
        let usable = || {
            !axio_core::auth::missing_key(&workspace::configured_model(&home, &options).provider)
        };
        if first_run::needed(&home, usable) {
            terminal = Some(axio_tui::first_run(
                &home,
                &cwd,
                usable(),
                resume_token.clone(),
            )?);
        }
    }
    #[cfg(feature = "tui")]
    let mut keys = terminal
        .as_mut()
        .map(|t: &mut axio_tui::Terminal| move |q: &str| t.ask(q));
    let mut console = setup::Console::default();
    #[cfg(feature = "tui")]
    if let Some(keys) = keys.as_mut() {
        console.keys = Some(keys);
    }
    let opened = workspace::prepare(&home, &cwd, &options, &mut console)?;
    let mut prepared = match opened {
        workspace::Opened::Ready(p) => *p,
        workspace::Opened::Mcp(servers) => {
            mcp_command(args.mcp_command.as_deref().unwrap_or_default(), &servers)?;
            return Ok(ExitCode::SUCCESS);
        }
        workspace::Opened::Roles(roles) => {
            list_roles(&roles);
            return Ok(ExitCode::SUCCESS);
        }
        workspace::Opened::NotSignedIn { model, hint } => {
            if args.format == print::Format::Text {
                return Err(hint);
            }
            print::stopped(&model, &hint, &mut io::stdout().lock());
            return Ok(ExitCode::FAILURE);
        }
    };

    let mut prompt = args.prompt.join(" ");
    #[cfg(feature = "tui")]
    if interactive {
        let resume_flags = [
            Some("--permission-mode"),
            Some(prepared.agent.permissions().mode.name()),
            args.no_project_config.then_some("--no-project-config"),
            args.no_import.then_some("--no-import"),
        ];
        axio_tui::interactive(axio_tui::Launch {
            home,
            cwd,
            prompt,
            prepared,
            terminal,
            resume_token,
            resume_flags,
        })?;
        return Ok(ExitCode::SUCCESS);
    }

    // With a prompt argument, stdin is extra input (`git diff | axio -p
    // "review"`); wait a little for it rather than forever.
    let has_input = prompt.is_empty() || stdin::input_within(Duration::from_secs(3));
    if !has_input {
        eprintln!("axio: nothing arrived on stdin within 3s; going on without it");
    }
    if has_input && (prompt.is_empty() || !io::stdin().is_terminal()) {
        let mut piped = String::new();
        io::stdin()
            .read_to_string(&mut piped)
            .map_err(|e| e.to_string())?;
        prompt = [prompt, piped].join("\n").trim().to_string();
    }
    if prompt.is_empty() {
        return Err("no prompt".into());
    }
    let library = &prepared.library;
    let expand = || match skills::command(library, &prompt) {
        Some(Ok(expanded)) => Ok(expanded),
        Some(Err(e)) => Err(e),
        None => Ok(prompt),
    };
    let agent = &mut prepared.agent;
    if args.format != print::Format::Text {
        let prompt = expand()?;
        let out = &mut io::stdout().lock();
        let ok = print::run(
            agent,
            prepared.source,
            &prompt,
            args.format,
            out,
            &mut |text| eprintln!("axio: {text}"),
        );
        background::stop_all();
        return Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    #[cfg(feature = "tui")]
    axio_tui::text(
        agent,
        prepared.source,
        &cwd,
        prepared.theme.as_deref(),
        expand,
    )?;
    #[cfg(not(feature = "tui"))]
    text_print::run(agent, prepared.source, &cwd, expand)?;
    Ok(ExitCode::SUCCESS)
}

const SETUP_USAGE: &str = "Usage: axio setup [step]

Asks the first-run questions again, with the current answers as defaults:
sign-in, model, import, profile, theme and pieces. Each is skippable with
Esc and saved as it is answered. With a step, asks only that one.
It needs a terminal; `axio settings set` and `axio auth set` script the
same answers.";

/// `axio setup [step]`: the first-run questions at a terminal.
fn setup_main(args: &[String]) -> Result<(), String> {
    let steps = match args {
        [] => first_run::Step::ALL.to_vec(),
        [step] => vec![first_run::Step::parse(step)?],
        _ => return Err(SETUP_USAGE.into()),
    };
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Err(
            "ax setup asks at a terminal; `axio settings set` and `axio auth set` script it".into(),
        );
    }
    let home = context::home();
    oauth::set_home(&home);
    let _ = private::dir(&home);
    private::set_logs(home.join("logs"));
    authlog::set_launch("tui");
    #[cfg(feature = "tui")]
    {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        axio_tui::setup(&home, &cwd, &steps)
    }
    #[cfg(not(feature = "tui"))]
    {
        let _ = steps;
        Err(MISSING_TUI.into())
    }
}

/// `axio work`: one task, then its result on stdout (`--json`: one JSON
/// object) and how it ended on stderr.
fn work_main(args: &[String]) -> Result<ExitCode, String> {
    let options = axio_core::work::parse(args)?;
    let home = context::home();
    // Keys and base URLs saved with `axio auth` or /login.
    crate::auth::set_home(&home);
    private::set_logs(home.join("logs"));
    authlog::set_launch("work");
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let (report, code) = axio_core::work::run(&options, &home, cwd);
    if options.json {
        println!("{report}");
    } else {
        println!("{}", report["answer"].as_str().unwrap_or_default());
        eprintln!("{}", axio_core::work::summary(&report));
    }
    Ok(ExitCode::from(code))
}

/// `ax gui` and `ax app`. In a `gui` build this is the GPUI app in this
/// process. Otherwise it is the `axio-gui` piece.
fn gui_command(args: &[String]) -> Result<ExitCode, String> {
    #[cfg(feature = "gui")]
    {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        axio_gui::main(args, &context::home(), &cwd)?;
        Ok(ExitCode::SUCCESS)
    }
    #[cfg(not(feature = "gui"))]
    {
        handoff::run("gui", args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_after_a_double_dash_is_a_value() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(wants_help(&args(&["-o", "x", "--help"])));
        assert!(wants_help(&args(&["-h"])));
        assert!(!wants_help(&args(&["-o", "--", "--help"])));
        assert!(!wants_help(&args(&["--", "-h"])));
        assert!(!wants_help(&args(&["list"])));
    }

    #[test]
    fn version_line_distinguishes_release_main_and_pr_builds() {
        let built = "2026-12-11T04:05:06Z";
        assert_eq!(version_line("0.13.1", None), "axio 0.13.1");
        assert_eq!(
            version_line("0.13.1", Some(("0.13.2-dev.4+ff5c632", "main", built))),
            "axio 0.13.2-dev.4+ff5c632 (main, built 2026-12-11T04:05:06Z)"
        );
        assert_eq!(
            version_line("0.13.1", Some(("0.13.1-pr.175+ff5c632", "#175", built))),
            "axio 0.13.1-pr.175+ff5c632 (#175, built 2026-12-11T04:05:06Z)"
        );
    }

    #[test]
    fn the_help_names_each_builtin_providers_key() {
        let usage = usage();
        assert!(usage.contains("openrouter/<vendor>/<id>"));
        for key in [
            "OLLAMA_CLOUD_API_KEY",
            "OPENCODE_GO_API_KEY",
            "OPENCODE_API_KEY",
            "RESPONSES_BASE_URL",
            "RESPONSES_API_KEY",
        ] {
            assert!(usage.contains(key), "the help does not name {key}");
        }
        // A local Ollama's key is not Ollama Cloud's.
        assert!(!usage.contains("OLLAMA_API_KEY"));
    }
}
