//! Opening a workspace: where configuration comes from, whether a project's
//! may load, what other harnesses offer, and the agent built from all of it.
//! The questions and notices go to a [`SetupHost`]; this module neither
//! prints nor reads.

use crate::agent::Agent;
use crate::provider::Model;
use crate::{
    context, hooks, import, mcp, permissions, plugins, profile, provider, roles, sandbox, session,
    settings, skills, subagent,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Which saved session to continue, if any.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Resume {
    #[default]
    New,
    /// The most recent one in this directory.
    Latest,
    /// One the host picks from this directory's recent sessions.
    Pick,
    /// A session file, or an id.
    Named(PathBuf),
}

/// A listing to stop at instead of building a ready agent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Inspect {
    /// The configured MCP servers, before any starts.
    Mcp,
    /// The sub-agent roles, once role files have loaded.
    Roles,
}

/// How to open the workspace. Fields left empty fall back to the
/// environment, then settings, then the profile.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The host can ask about trust and imports.
    pub interactive: bool,
    /// Trust this project's configuration for this run only.
    pub trust: bool,
    pub no_project_config: bool,
    pub no_import: bool,
    /// Add git state to the system prompt for this run (`--git-context`).
    pub git_context: bool,
    /// Before `AXIO_PROFILE`; the host puts a program-name profile here.
    pub profile: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub ultra: bool,
    pub permission_mode: Option<String>,
    /// Replaces the base system prompt: text, or `@file`.
    pub system_prompt: Option<String>,
    /// Added to the system prompt: text, or `@file`.
    pub append_system_prompt: Option<String>,
    pub resume: Resume,
    /// A display name for the session this run opens.
    pub name: Option<String>,
    pub no_session: bool,
    /// Only what a new session would offer: no session file, MCP servers
    /// or sandbox.
    pub preview: bool,
    /// MCP servers a client adds, in `mcp.json` form.
    pub client_mcp: Option<Value>,
    pub inspect: Option<Inspect>,
    /// Nothing can sign in later in this run (`-p`, a pipe, `CI`): stop
    /// with [`Opened::NotSignedIn`] once the model is known, before a
    /// session is picked, created or started.
    pub require_key: bool,
}

/// Something startup could not use, or chose not to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Notice<'a> {
    /// The project's configuration is left out.
    Untrusted,
    /// A skill or command that an earlier one shadows.
    Duplicate(&'a str),
    /// A permission rule that does not parse.
    InvalidRule(&'a str),
    /// A legacy setting has no effect.
    DeprecatedSetting(&'a str),
    SkippedHook(&'a str),
    SkippedMcp(&'a str),
    /// An MCP server that did not start, as the server said it.
    McpFailed(&'a str),
    /// A line about servers that are still connecting.
    McpPending(&'a str),
    SkippedRole(&'a str),
    /// Imports were neither accepted nor declined.
    ImportLater,
}

/// The line a host prints for `notice`. Shared so the terminal and the
/// command-line host say the same thing.
pub fn notice_line(notice: Notice<'_>) -> String {
    match notice {
        Notice::Untrusted => "axio: ignoring this project's configuration (not trusted; run with --trust to allow it)".into(),
        Notice::Duplicate(what) => format!("axio: ignored duplicate {what}"),
        Notice::InvalidRule(rule) => format!("axio: ignored the permission rule {rule:?}"),
        Notice::DeprecatedSetting(key) => format!("axio: {key} is deprecated and ignored"),
        Notice::SkippedHook(why) => format!("axio: skipped hook: {why}"),
        Notice::SkippedMcp(why) => format!("axio: skipped MCP server: {why}"),
        Notice::McpFailed(why) => {
            format!("axio: MCP server failed to start: {}", crate::text::clean(why))
        }
        Notice::McpPending(line) => format!("axio: {line}"),
        Notice::SkippedRole(why) => format!("axio: skipped role file {why}"),
        Notice::ImportLater => "asking again next time; `axio import` reviews this any time".into(),
    }
}

/// New or changed items from other harnesses, in order.
pub struct ImportReview<'a> {
    pub pending: &'a [&'a import::Item],
    /// The user's home, where the other harnesses live.
    pub user_home: &'a Path,
    /// The settings file that turns the offer off.
    pub settings: PathBuf,
}

/// The answer to an [`ImportReview`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImportDecision {
    /// Everything that works.
    All,
    /// Each usable item in turn, through [`SetupHost::choose_import`].
    Choose,
    Later,
    Never,
}

/// The startup questions and notices: a terminal, a protocol client or a
/// window.
pub trait SetupHost {
    fn notice(&mut self, notice: Notice<'_>);
    /// Whether to trust the project at `root`, whose `files` can run
    /// programs. The answer is remembered.
    fn trust_project(&mut self, root: &Path, files: &[PathBuf]) -> Result<bool, String>;
    /// The index in `sessions` (newest first) to continue.
    fn pick_session(&mut self, sessions: &[session::Summary]) -> Result<usize, String>;
    fn review_imports(&mut self, review: ImportReview<'_>) -> Result<ImportDecision, String>;
    fn choose_import(&mut self, item: &import::Item) -> Result<bool, String>;
    /// The axio executable sub-agents run as, asked for when the agent gets
    /// sub-agents.
    fn executable(&mut self) -> Result<PathBuf, String>;
}

/// The project root when its configuration may load. Asks once per project
/// when the host can ask; otherwise only projects trusted earlier or
/// `trust` load.
fn trusted_project(
    home: &Path,
    cwd: &Path,
    options: &Options,
    host: &mut dyn SetupHost,
) -> Result<Option<PathBuf>, String> {
    let root = settings::project_root(cwd);
    let files = settings::project_config(&root);
    if options.no_project_config || files.is_empty() {
        return Ok(None);
    }
    let mut trust = settings::Trust::load(home);
    let trusted = match trust.decision(&root) {
        settings::Decision::Trusted => true,
        _ if options.trust => true,
        settings::Decision::Declined => false,
        settings::Decision::Unknown if options.interactive => {
            let yes = host.trust_project(&root, &files)?;
            trust.record(home, &root, yes)?;
            yes
        }
        settings::Decision::Unknown => false,
    };
    if !trusted {
        host.notice(Notice::Untrusted);
    }
    Ok(trusted.then_some(root))
}

/// `git status` runs only for a project the user has trusted, or with
/// `--trust` for this run. Reading `.git` does not.
fn git_status_allowed(home: &Path, cwd: &Path, options: &Options) -> bool {
    if options.trust {
        return true;
    }
    let root = settings::project_root(cwd);
    settings::Trust::load(home).decision(&root) == settings::Decision::Trusted
}

/// Where configuration comes from: `~/.axio/agent`, then a trusted project,
/// with plugins limited to those the profile allows.
pub struct Sources {
    home: PathBuf,
    project: Option<PathBuf>,
    allowed: Option<Vec<String>>,
    /// Accepted items from other harnesses, used in place.
    imported: Vec<import::Item>,
}

impl Sources {
    fn imported_plugins(&self) -> impl Iterator<Item = (&str, &std::path::Path, bool)> {
        self.imported
            .iter()
            .filter_map(|i| match &i.kind {
                import::Kind::Plugin { root, codex } => {
                    Some((i.name.as_str(), root.as_path(), *codex))
                }
                _ => None,
            })
            .filter(|(name, _, _)| {
                self.allowed
                    .as_ref()
                    .is_none_or(|a| a.iter().any(|n| n == "*" || n == name))
            })
    }

    fn plugins(&self, dir: std::path::PathBuf) -> Vec<plugins::Plugin> {
        plugins::list(&dir, self.allowed.as_deref())
    }

    /// Hooks from global settings and plugins, then a trusted project's.
    fn hooks(&self, cwd: &std::path::Path) -> Result<hooks::Hooks, String> {
        let mut h = hooks::Hooks::new(self.project.as_deref().unwrap_or(cwd).to_path_buf());
        let mut add = |settings: std::path::PathBuf, dir: std::path::PathBuf| {
            h.add_file(&settings, None)?;
            for p in self.plugins(dir) {
                h.add_file(&p.root.join("hooks/hooks.json"), Some(&p.root))?;
            }
            Ok::<_, String>(())
        };
        add(self.home.join("settings.json"), self.home.join("plugins"))?;
        if let Some(root) = &self.project {
            add(root.join(".axio/settings.json"), root.join(".axio/plugins"))?;
        }
        // `axio import` already listed what an imported item cannot do.
        let noticed = h.skipped.len();
        for i in &self.imported {
            if let import::Kind::Hooks(file) = &i.kind {
                h.add_file(file, None)?;
            }
        }
        for (_, root, codex) in self.imported_plugins() {
            let file = if codex {
                root.join(".codex-plugin/hooks.json")
            } else {
                root.join("hooks/hooks.json")
            };
            h.add_file(&file, Some(root))?;
        }
        h.skipped.truncate(noticed);
        Ok(h)
    }

    /// Role files: plugins' (global, imported, then the project's), then
    /// `~/.axio/agent/agents`, then a trusted project's `.axio/agents`.
    fn roles(&self) -> (Vec<roles::Role>, Vec<String>) {
        let mut plugin_roots: Vec<std::path::PathBuf> = self
            .plugins(self.home.join("plugins"))
            .into_iter()
            .map(|p| p.root)
            .collect();
        plugin_roots.extend(
            self.imported_plugins()
                .map(|(_, root, _)| root.to_path_buf()),
        );
        if let Some(root) = &self.project {
            plugin_roots.extend(
                self.plugins(root.join(".axio/plugins"))
                    .into_iter()
                    .map(|p| p.root),
            );
        }
        let mut dirs = roles::dirs(&self.home, self.project.as_deref(), &plugin_roots);
        // Imported folders sit just below axio's own.
        let at = plugin_roots.len();
        for i in &self.imported {
            if let import::Kind::Agents(dir) = &i.kind {
                dirs.insert(at, dir.clone());
            }
        }
        roles::load(&dirs)
    }

    /// Every plugin that loads: name, version and folder.
    pub fn all_plugins(&self) -> Vec<(String, Option<String>, std::path::PathBuf)> {
        let mut v: Vec<(String, Option<String>, std::path::PathBuf)> = self
            .plugins(self.home.join("plugins"))
            .into_iter()
            .map(|p| (p.name, p.version, p.root))
            .collect();
        if let Some(root) = &self.project {
            v.extend(
                self.plugins(root.join(".axio/plugins"))
                    .into_iter()
                    .map(|p| (format!("{} (project)", p.name), p.version, p.root)),
            );
        }
        v.extend(
            self.imported_plugins()
                .map(|(n, root, _)| (format!("{n} (imported)"), None, root.to_path_buf())),
        );
        v
    }

    /// MCP servers from `mcp.json` and plugins, then a trusted project's.
    fn mcp(&self) -> Result<mcp::Config, String> {
        let mut c = mcp::Config::default();
        let mut add = |file: std::path::PathBuf, dir: std::path::PathBuf| {
            c.add_file(&file, None)?;
            for p in self.plugins(dir) {
                c.add_file(&p.root.join(".mcp.json"), Some(&p.root))?;
            }
            Ok::<_, String>(())
        };
        add(self.home.join("mcp.json"), self.home.join("plugins"))?;
        if let Some(root) = &self.project {
            add(root.join(".mcp.json"), root.join(".axio/plugins"))?;
        }
        let noticed = c.skipped.len();
        for i in &self.imported {
            if let import::Kind::Mcp(entry) = &i.kind {
                let source = std::path::PathBuf::from(format!("{} (imported)", i.harness));
                c.add(
                    &serde_json::json!({"mcpServers": {i.name.clone(): entry}}),
                    None,
                    &source,
                );
            }
        }
        for (_, root, codex) in self.imported_plugins() {
            let file = if codex {
                root.join(".codex-plugin/mcp.json")
            } else {
                root.join(".mcp.json")
            };
            c.add_file(&file, Some(root))?;
        }
        c.skipped.truncate(noticed);
        Ok(c)
    }

    /// Skills and commands: a trusted project's first, so it can override
    /// global ones, then `~/.axio/agent` and its plugins.
    fn library(&self) -> skills::Library {
        let mut lib = skills::Library::default();
        if let Some(root) = &self.project {
            lib.add_dir(&root.join(".axio"), None);
            for p in self.plugins(root.join(".axio/plugins")) {
                lib.add_dir(&p.root, Some(&p.name));
            }
        }
        lib.add_dir(&self.home, None);
        for p in self.plugins(self.home.join("plugins")) {
            lib.add_dir(&p.root, Some(&p.name));
        }
        // The same skill installed in several harnesses is expected.
        let noticed = lib.shadowed.len();
        for i in &self.imported {
            if let import::Kind::Skills(base) = &i.kind {
                lib.add_dir(base, None);
            }
        }
        for (name, root, _) in self.imported_plugins() {
            lib.add_dir(root, Some(name));
        }
        lib.shadowed.truncate(noticed);
        lib
    }
}

/// Items from other harnesses to use this session. Asks about new or
/// changed ones when `interactive`; `review` asks about everything again.
pub fn imports(
    home: &Path,
    interactive: bool,
    review: bool,
    host: &mut dyn SetupHost,
) -> Result<Vec<import::Item>, String> {
    let Some(user_home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return Ok(Vec::new());
    };
    let items = import::scan(&user_home);
    let mut record = import::Record::load(home);
    if review {
        record.never = false;
    }
    let pending: Vec<&import::Item> = if review {
        items.iter().collect()
    } else {
        record.pending(&items)
    };
    if interactive && !record.never && !pending.is_empty() {
        let usable = |i: &import::Item| !matches!(i.support, import::Support::No(_));
        let decision = host.review_imports(ImportReview {
            pending: &pending,
            user_home: &user_home,
            settings: home.join("settings.json"),
        })?;
        match decision {
            ImportDecision::All => pending.iter().for_each(|i| record.answer(i, usable(i))),
            ImportDecision::Choose => {
                for i in &pending {
                    let yes = usable(i) && host.choose_import(i)?;
                    record.answer(i, yes);
                }
            }
            ImportDecision::Never => record.never = true,
            ImportDecision::Later => host.notice(Notice::ImportLater),
        }
        record.save(home)?;
    }
    Ok(record.accepted(&items).into_iter().cloned().collect())
}

/// An agent configured from settings, the profile, plugins and imports,
/// with what a front end shows about where it came from.
pub struct Prepared {
    pub agent: Agent,
    pub library: skills::Library,
    pub sources: Sources,
    pub project: Option<PathBuf>,
    pub profile: profile::Profile,
    pub status_line: settings::StatusLine,
    /// The `theme` setting, for the terminal's code blocks.
    pub theme: Option<String>,
    pub notify: settings::Notify,
    pub servers: mcp::Config,
    pub mcp_failed: Vec<String>,
    pub role_list: Vec<roles::Role>,
    /// Messages loaded from a continued session.
    pub resumed: usize,
    /// `startup` or `resume`, for the SessionStart hooks.
    pub source: &'static str,
    /// Skills, instructions, hooks, roles and MCP, loaded after the first
    /// frame when this is set.
    pending: Option<Later>,
}

/// What [`prepare`] built: an agent, or the listing [`Options::inspect`]
/// asked for.
pub enum Opened {
    Ready(Box<Prepared>),
    /// The configured MCP servers, none started.
    Mcp(mcp::Config),
    Roles(Vec<roles::Role>),
    /// [`Options::require_key`] and the model's provider has no key: the
    /// model and the line naming what to run.
    NotSignedIn {
        model: String,
        hint: String,
    },
}

/// The model a session takes: the option, `AXIO_MODEL`, settings, the
/// profile, then axio's default.
fn model_spec(options: &Options, configured: Option<String>, profile: Option<String>) -> String {
    options
        .model
        .clone()
        .or_else(|| std::env::var("AXIO_MODEL").ok())
        .or(configured)
        .or(profile)
        .unwrap_or_else(|| provider::DEFAULT_MODEL.into())
}

/// The model a new session here would take, from the user's settings alone
/// (no project, which needs trust first). For deciding on setup before the
/// workspace opens.
pub fn configured_model(home: &Path, options: &Options) -> Model {
    let config = settings::Settings::load(home, None).unwrap_or_default();
    let name = options
        .profile
        .clone()
        .or_else(|| std::env::var("AXIO_PROFILE").ok())
        .or(config.profile.clone())
        .unwrap_or_else(|| profile::DEFAULT.into());
    let profile = profile::load(home, &name).ok().and_then(|p| p.model);
    Model::parse(&model_spec(options, config.model, profile))
}

/// Builds the agent for `cwd`.
pub fn prepare(
    home: &Path,
    cwd: &Path,
    options: &Options,
    host: &mut dyn SetupHost,
) -> Result<Opened, String> {
    prepare_with_session(home, cwd, options, host, None)
}

pub(crate) fn prepare_with_session(
    home: &Path,
    cwd: &Path,
    options: &Options,
    host: &mut dyn SetupHost,
    saved: Option<(
        session::Session,
        Vec<crate::message::Message>,
        crate::changes::Log,
    )>,
) -> Result<Opened, String> {
    let project = trusted_project(home, cwd, options, host)?;
    let config = settings::Settings::load(home, project.as_deref())?;
    if config.subagents.parallel.is_some() {
        host.notice(Notice::DeprecatedSetting("subagents.parallel"));
    }
    let profile_name = options
        .profile
        .clone()
        .or_else(|| std::env::var("AXIO_PROFILE").ok())
        .or(config.profile.clone())
        .unwrap_or_else(|| profile::DEFAULT.into());
    let profile = profile::load(home, &profile_name)?;
    // Off unless the user opted in with `axio import` or the setting.
    let imported =
        if options.no_import || config.import_from_other_harnesses.as_deref() != Some("ask") {
            Vec::new()
        } else {
            imports(home, options.interactive, false, host)?
        };
    let sources = Sources {
        home: home.to_path_buf(),
        project: project.clone(),
        allowed: profile.plugins.clone(),
        imported,
    };
    let spec = model_spec(options, config.model.clone(), profile.model.clone());
    if options.require_key
        && options.inspect.is_none()
        && let Some(hint) = crate::first_run::hint(&Model::parse(&spec).provider)
    {
        return Ok(Opened::NotSignedIn { model: spec, hint });
    }
    // Listings don't use a prompt. Interactive sessions load it after the first frame.
    let prompt = |flag: &Option<String>, setting: Option<String>| {
        flag.clone()
            .or(setting)
            .filter(|_| options.inspect.is_none())
    };
    let base = prompt(&options.system_prompt, config.system_prompt);
    let append = prompt(&options.append_system_prompt, config.append_system_prompt);
    let defer = options.interactive && options.inspect.is_none();
    let (library, system) = if defer {
        (skills::Library::default(), String::new())
    } else {
        load_prompt(&sources, cwd, host, base.as_deref(), append.as_deref())?
    };
    let mut agent = Agent::new(Model::parse(&spec), cwd.to_path_buf(), system);
    if options.git_context || config.git_context == Some(true) {
        agent.git_context = Some((git_status_allowed(home, cwd, options), agent.system.len()));
    }
    agent.effort = options
        .effort
        .clone()
        .or_else(|| std::env::var("AXIO_EFFORT").ok())
        .or(config.effort)
        .or(profile.effort.clone());
    // Ultra saved or passed as an effort level, as it was before it became
    // a switch, turns the switch on.
    if agent.effort.as_deref() == Some(provider::ULTRA) {
        agent.effort = None;
        agent.ultra = true;
    }
    agent.ultra |= options.ultra;
    agent.compact_ratio = profile.compact_at;
    agent.compact_model = config.compact_model.clone();
    agent.fast = config.fast_mode.unwrap_or(false);
    let mode_name = options
        .permission_mode
        .clone()
        .or_else(|| std::env::var("AXIO_PERMISSION_MODE").ok())
        .or(config.permissions.default_mode.clone())
        .unwrap_or_else(|| "default".into());
    let mode = permissions::Mode::parse(&mode_name).ok_or_else(|| {
        format!(
            "unknown permission mode {mode_name}: default, acceptEdits, plan or bypassPermissions"
        )
    })?;
    let mut parse_rules = |list: &[String]| -> Vec<permissions::Rule> {
        list.iter()
            .filter_map(|r| {
                let parsed = permissions::Rule::parse(r);
                if parsed.is_none() {
                    host.notice(Notice::InvalidRule(r));
                }
                parsed
            })
            .collect()
    };
    let root = settings::project_root(cwd);
    let mut allow = parse_rules(&config.permissions.allow);
    allow.extend(permissions::project_rules(home, &root));
    agent.set_permissions(permissions::Permissions {
        mode,
        allow,
        deny: parse_rules(&config.permissions.deny),
    });
    agent.rules_home = Some((home.to_path_buf(), root));
    let status_line = config.status_line.clone();
    let theme = config.theme.clone();
    agent.fast_model = config.subagents.fast_model.clone();

    let sessions = session::dir_for(home, cwd);
    let resume = match &options.resume {
        Resume::Named(p) => Some(session::named(home, p)?),
        Resume::Latest => Some(session::latest(&sessions).ok_or("no session to continue here")?),
        Resume::Pick => Some(pick_session(&sessions, host)?),
        Resume::New => None,
    };
    let source = if resume.is_some() || saved.is_some() {
        "resume"
    } else {
        "startup"
    };
    let mut resumed = 0;
    if let Some((file, messages, log)) = saved {
        resumed = messages.len();
        agent.messages = messages;
        agent.changes = std::sync::Mutex::new(log);
        agent.session = Some(file);
    } else if let Some(path) = resume {
        agent.resume(path)?;
        resumed = agent.messages.len();
    } else if !options.no_session {
        agent.session = Some(session::Session::create(&sessions, cwd)?);
    }
    if let Some(name) = &options.name {
        let Some(session) = agent.session.as_mut() else {
            return Err("--name needs a saved session; leave off --no-session".into());
        };
        session.set_title(name)?;
    }
    let startup = Later {
        base,
        append,
        preview: options.preview,
        interactive: defer,
        client_mcp: options.client_mcp.clone(),
        subagents: config.subagents,
        sandbox_network: config.sandbox_network.unwrap_or(false),
    };
    let mut prepared = Prepared {
        agent,
        library,
        sources,
        project,
        profile,
        status_line,
        theme,
        notify: config.notify.unwrap_or_default(),
        servers: mcp::Config::default(),
        mcp_failed: Vec::new(),
        role_list: Vec::new(),
        resumed,
        source,
        pending: None,
    };
    if defer {
        prepared.activate_sandbox(&startup)?;
        prepared.pending = Some(startup);
    } else if let Some(listing) = prepared.finish_startup(startup, options.inspect, host)? {
        return Ok(listing);
    }
    Ok(Opened::Ready(Box::new(prepared)))
}

fn load_prompt(
    sources: &Sources,
    cwd: &Path,
    host: &mut dyn SetupHost,
    base: Option<&str>,
    append: Option<&str>,
) -> Result<(skills::Library, String), String> {
    let library = sources.library();
    for shadowed in &library.shadowed {
        host.notice(Notice::Duplicate(shadowed));
    }
    let read = |v: &str| context::prompt_text(v, cwd);
    let system = context::system_prompt(
        cwd,
        library.prompt_section().as_deref(),
        base.map(read).transpose()?.as_deref(),
        append.map(read).transpose()?.as_deref(),
    );
    Ok((library, system))
}

/// What an interactive open still has to load after the prompt is drawn.
struct Later {
    base: Option<String>,
    append: Option<String>,
    preview: bool,
    interactive: bool,
    client_mcp: Option<Value>,
    subagents: settings::Subagents,
    sandbox_network: bool,
}

impl Prepared {
    /// Whether to echo input on the terminal while startup runs in a worker.
    pub fn background_startup(&self) -> bool {
        let Some(later) = &self.pending else {
            return false;
        };
        // A worker leaves its stack and allocator pages resident after it exits.
        // Keep the plain case on this thread, still after the first paint.
        self.sources.project.is_some()
            || !self.sources.imported.is_empty()
            || later.client_mcp.is_some()
            || [later.base.as_ref(), later.append.as_ref()]
                .into_iter()
                .flatten()
                .any(|value| value.starts_with('@'))
            || [
                "skills",
                "commands",
                "plugins",
                "agents",
                "mcp.json",
                "AGENTS.md",
            ]
            .iter()
            .any(|path| self.sources.home.join(path).exists())
            || self
                .agent
                .cwd
                .ancestors()
                .any(|dir| dir.join("AGENTS.md").exists() || dir.join("CLAUDE.md").exists())
    }

    /// Loads the deferred startup context before accepting a prompt.
    pub fn finish(&mut self, host: &mut dyn SetupHost) -> Result<(), String> {
        if let Some(later) = self.pending.take() {
            self.finish_startup(later, None, host)?;
        }
        Ok(())
    }

    fn activate_sandbox(&self, startup: &Later) -> Result<(), String> {
        if self.profile.modules.sandbox && !startup.preview {
            sandbox::activate(sandbox::Sandbox::for_project(
                &settings::project_root(&self.agent.cwd),
                startup.sandbox_network,
            ))?;
        }
        Ok(())
    }

    fn finish_startup(
        &mut self,
        later: Later,
        inspect: Option<Inspect>,
        host: &mut dyn SetupHost,
    ) -> Result<Option<Opened>, String> {
        let cwd = &self.agent.cwd;
        if later.interactive {
            (self.library, self.agent.system) = load_prompt(
                &self.sources,
                cwd,
                host,
                later.base.as_deref(),
                later.append.as_deref(),
            )?;
            if let Some((_, offset)) = &mut self.agent.git_context {
                *offset = self.agent.system.len();
            }
        }
        self.agent.hooks = self.sources.hooks(cwd)?;
        for skipped in &self.agent.hooks.skipped {
            host.notice(Notice::SkippedHook(skipped));
        }
        let mut servers = self.sources.mcp()?;
        if let Some(doc) = &later.client_mcp {
            servers.add(doc, None, Path::new("the ACP client"));
        }
        if inspect == Some(Inspect::Mcp) {
            return Ok(Some(Opened::Mcp(servers)));
        }
        for skipped in &servers.skipped {
            host.notice(Notice::SkippedMcp(skipped));
        }
        let (started, connecting) = if later.preview || servers.servers.is_empty() {
            (mcp::Mcp::rooted(cwd), None)
        } else {
            let mut connecting = mcp::Connecting::spawn(&servers.servers, cwd);
            if later.interactive {
                (mcp::Mcp::rooted(cwd), Some(connecting))
            } else {
                let mut mcp = mcp::Mcp::rooted(cwd);
                let waiting = connecting.take(&mut mcp, Some(mcp::join_cap()), &mut || {});
                for line in &waiting {
                    host.notice(Notice::McpPending(line));
                }
                let keep = if connecting.pending() {
                    Some(connecting)
                } else {
                    None
                };
                (mcp, keep)
            }
        };
        self.mcp_failed = started.failed.clone();
        for failed in &self.mcp_failed {
            host.notice(Notice::McpFailed(failed));
        }
        if !later.interactive {
            self.activate_sandbox(&later)?;
        }
        self.agent.set_tools(self.profile.modules, started);
        if !later.interactive {
            self.agent.note_mcp_waited();
        }
        if let Some(connecting) = connecting {
            self.agent.defer_mcp(connecting);
        }
        let (roles, role_errors) = self.sources.roles();
        for e in &role_errors {
            host.notice(Notice::SkippedRole(e));
        }
        if inspect == Some(Inspect::Roles) {
            return Ok(Some(Opened::Roles(roles)));
        }
        self.role_list = roles.clone();
        if self.profile.modules.agents && subagent::depth() == 0 {
            self.agent.set_subagents(subagent::Host::new(
                host.executable()?,
                roles,
                later.subagents,
                0,
            ));
        }
        self.servers = servers;
        if !self.agent.messages.is_empty() {
            // The estimate before finish ran without the system prompt or tools.
            self.agent.context = self.agent.estimated_context();
        }
        Ok(None)
    }
}

/// This directory's recent sessions, and the one the host picks.
fn pick_session(dir: &Path, host: &mut dyn SetupHost) -> Result<PathBuf, String> {
    let recent = session::list_recent(dir, 10, true);
    if recent.is_empty() {
        return Err("no saved sessions in this directory".into());
    }
    let n = host.pick_session(&recent)?;
    recent
        .into_iter()
        .nth(n)
        .map(|s| s.path)
        // Counted from 1, as the list shows them.
        .ok_or_else(|| format!("there is no session {}", n.wrapping_add(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what startup tells and asks, and answers from a script.
    #[derive(Default)]
    struct Script {
        said: Vec<String>,
        trust: Option<bool>,
        pick: Option<usize>,
        decision: Option<ImportDecision>,
        chosen: Vec<String>,
        executable_asked: bool,
    }

    impl SetupHost for Script {
        fn notice(&mut self, notice: Notice<'_>) {
            self.said.push(format!("{notice:?}"));
        }

        fn trust_project(&mut self, root: &Path, files: &[PathBuf]) -> Result<bool, String> {
            self.said
                .push(format!("trust? {} {}", root.display(), files.len()));
            self.trust.ok_or_else(|| "no answer".to_string())
        }

        fn pick_session(&mut self, sessions: &[session::Summary]) -> Result<usize, String> {
            self.said.push(format!("pick of {}", sessions.len()));
            self.pick.ok_or_else(|| "no answer".to_string())
        }

        fn review_imports(&mut self, review: ImportReview<'_>) -> Result<ImportDecision, String> {
            self.said.push(format!("imports {}", review.pending.len()));
            self.decision.ok_or_else(|| "no answer".to_string())
        }

        fn choose_import(&mut self, item: &import::Item) -> Result<bool, String> {
            self.chosen.push(item.name.clone());
            Ok(true)
        }

        fn executable(&mut self) -> Result<PathBuf, String> {
            self.executable_asked = true;
            Ok(PathBuf::from("axio"))
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let root =
                std::env::temp_dir().join(format!("axio-workspace-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Dir(root)
        }

        fn write(&self, path: &str, text: &str) {
            let p = self.0.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn imported_items_load_without_repeating_import_notices() {
        let root = std::env::temp_dir().join(format!("axio-quiet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |p: &str, t: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        write(
            "home/mcp.json",
            r#"{"mcpServers": {"browse": {"command": "browse"}}}"#,
        );
        write("home/skills/pdf/SKILL.md", "---\nname: pdf\n---\nmine");
        write(
            "codex/hooks.json",
            r#"{"hooks": {"Notification": [{"hooks": [{"type": "command", "command": "true"}]}],
                "Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}}"#,
        );
        write("pi/skills/pdf/SKILL.md", "---\nname: pdf\n---\ntheirs");
        let item = |kind, label: &'static str| import::Item {
            harness: "Codex",
            kind,
            label,
            name: if label == "mcp" { "browse" } else { "x" }.into(),
            version: None,
            support: import::Support::Works,
            fingerprint: String::new(),
        };
        let sources = Sources {
            home: root.join("home"),
            project: None,
            allowed: None,
            imported: vec![
                item(import::Kind::Hooks(root.join("codex/hooks.json")), "hooks"),
                item(
                    import::Kind::Mcp(serde_json::json!({"command": "other"})),
                    "mcp",
                ),
                item(import::Kind::Skills(root.join("pi")), "skills"),
            ],
        };
        let hooks = sources.hooks(&root).unwrap();
        assert!(hooks.skipped.is_empty(), "{:?}", hooks.skipped);
        assert!(hooks.has(hooks::Event::Stop), "the Stop hook still loads");
        let mcp = sources.mcp().unwrap();
        assert!(mcp.skipped.is_empty(), "{:?}", mcp.skipped);
        assert_eq!(mcp.servers.len(), 1);
        assert!(sources.library().shadowed.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn trust_flag_decides_one_run_only() {
        let root = std::env::temp_dir().join(format!("axio-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, project) = (root.join("home"), root.join("project"));
        std::fs::create_dir_all(project.join(".axio")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(project.join(".axio/settings.json"), "{}").unwrap();
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let trusting = Options {
            trust: true,
            ..Options::default()
        };
        assert!(
            trusted_project(&home, &project, &trusting, &mut Script::default())
                .unwrap()
                .is_some()
        );
        assert_eq!(
            settings::Trust::load(&home).decision(&project.canonicalize().unwrap()),
            settings::Decision::Unknown,
            "--trust is not remembered"
        );
        assert!(
            trusted_project(&home, &project, &Options::default(), &mut Script::default())
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn opening_a_trusted_workspace_does_not_spawn_git() {
        let d = Dir::new("git-startup");
        d.write("project/.git/HEAD", "ref: refs/heads/main\n");
        std::fs::create_dir_all(d.0.join("home")).unwrap();
        context::reset_git_spawns();
        let Opened::Ready(mut ready) = prepare(
            &d.0.join("home"),
            &d.0.join("project"),
            &Options {
                trust: true,
                git_context: true,
                no_session: true,
                model: Some("stub/test".into()),
                ..Options::default()
            },
            &mut Script::default(),
        )
        .unwrap() else {
            panic!("expected an agent");
        };
        assert_eq!(
            context::git_spawns(),
            0,
            "git must wait for the first prompt"
        );

        struct Quiet;
        impl crate::front_end::FrontEnd for Quiet {
            fn event(&mut self, _: crate::front_end::Event<'_>) {}
        }
        ready.agent.set_complete(|request, _| {
            assert_eq!(request.system.matches("\n\nGit: main").count(), 1);
            Ok(provider::Reply {
                content: Vec::new(),
                stop: provider::Stop::EndTurn,
                usage: provider::Usage::default(),
            })
        });
        ready.agent.prompt("first", &mut Quiet).unwrap();
        ready.agent.prompt("second", &mut Quiet).unwrap();
        assert_eq!(context::git_spawns(), 1, "snapshot Git once per agent");
    }

    #[test]
    fn git_status_runs_only_when_the_project_is_trusted() {
        let root = std::env::temp_dir().join(format!("axio-git-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, project) = (root.join("home"), root.join("project"));
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        assert!(
            !git_status_allowed(&home, &project, &Options::default()),
            "an untrusted project does not run git"
        );
        assert!(git_status_allowed(
            &home,
            &project,
            &Options {
                trust: true,
                ..Options::default()
            }
        ));
        let mut trust = settings::Trust::load(&home);
        trust
            .record(&home, &settings::project_root(&project), true)
            .unwrap();
        assert!(git_status_allowed(&home, &project, &Options::default()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_an_interactive_host_is_asked_to_trust_and_its_answer_is_kept() {
        let d = Dir::new("trust-ask");
        let (home, project) = (d.0.join("home"), d.0.join("project"));
        d.write("home/settings.json", "{}");
        d.write("project/.axio/settings.json", "{}");
        std::fs::create_dir_all(project.join(".git")).unwrap();

        let mut quiet = Script::default();
        let found = trusted_project(&home, &project, &Options::default(), &mut quiet).unwrap();
        assert_eq!((found, quiet.said), (None, vec!["Untrusted".to_string()]));

        let asking = Options {
            interactive: true,
            ..Options::default()
        };
        let mut yes = Script {
            trust: Some(true),
            ..Script::default()
        };
        let found = trusted_project(&home, &project, &asking, &mut yes).unwrap();
        assert!(found.is_some());
        assert_eq!(yes.said.len(), 1, "{:?}", yes.said);
        assert!(yes.said[0].starts_with("trust? ") && yes.said[0].ends_with(" 1"));
        // Remembered: asked no more, even by a host that could.
        let mut again = Script::default();
        assert!(
            trusted_project(&home, &project, &asking, &mut again)
                .unwrap()
                .is_some()
        );
        assert!(again.said.is_empty(), "{:?}", again.said);
    }

    #[test]
    fn a_preview_creates_no_session_and_starts_nothing() {
        let d = Dir::new("preview");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(work.join(".git")).unwrap();
        let mark = d.0.join("started");
        d.write(
            "home/mcp.json",
            &serde_json::json!({"mcpServers": {
                "mark": {"command": "sh", "args": ["-c", format!("touch '{}'; cat", mark.display())]},
                "nowhere": {"type": "http"},
            }})
            .to_string(),
        );
        let options = Options {
            no_session: true,
            preview: true,
            profile: Some("minimal".into()),
            ..Options::default()
        };
        let mut host = Script::default();
        let Opened::Ready(p) = prepare(&home, &work, &options, &mut host).unwrap() else {
            panic!("a preview builds an agent");
        };
        assert!(p.agent.session.is_none());
        assert!(p.mcp_failed.is_empty());
        assert!(!home.join("sessions").exists());
        assert_eq!(host.said.len(), 1, "{:?}", host.said);
        assert!(
            host.said[0].starts_with("SkippedMcp(")
                && host.said[0].ends_with("nowhere: it has no url\")"),
            "{:?}",
            host.said
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!mark.exists(), "no MCP server started");
    }

    fn system_of(home: &Path, cwd: &Path, options: &Options) -> Result<String, String> {
        match prepare(home, cwd, options, &mut Script::default())? {
            Opened::Ready(p) => Ok(p.agent.system),
            _ => Err("no agent".into()),
        }
    }

    #[test]
    fn a_settings_prompt_file_is_read_beside_its_settings() {
        let d = Dir::new("prompt-files");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(work.join(".git")).unwrap();
        std::fs::create_dir_all(work.join("sub")).unwrap();
        d.write(
            "home/settings.json",
            r#"{"appendSystemPrompt": "@extra.md"}"#,
        );
        d.write("home/extra.md", "From the user's settings.");
        d.write("work/extra.md", "From the checkout.");
        d.write("work/sub/extra.md", "From the folder.");
        d.write("work/sub/role.md", "From the folder.");
        d.write(
            "work/.axio/settings.json",
            r#"{"systemPrompt": "@role.md"}"#,
        );
        d.write("work/role.md", "From the project.");
        let options = Options {
            no_session: true,
            profile: Some("minimal".into()),
            ..Options::default()
        };
        let sub = work.join("sub");
        // Untrusted: the project's setting is left out, and the user's
        // relative file is read from the settings folder, not the checkout.
        let untrusted = system_of(&home, &sub, &options).unwrap();
        assert!(
            untrusted.contains("From the user's settings."),
            "{untrusted}"
        );
        assert!(!untrusted.contains("From the checkout."), "{untrusted}");
        assert!(!untrusted.contains("From the folder."), "{untrusted}");
        assert!(
            untrusted.starts_with("You are a coding agent"),
            "{untrusted}"
        );
        let ignored = Options {
            no_project_config: true,
            ..options.clone()
        };
        assert_eq!(system_of(&home, &sub, &ignored).unwrap(), untrusted);
        // Trusted: the project's file is read from the project root.
        let trusted = Options {
            trust: true,
            ..options.clone()
        };
        let system = system_of(&home, &sub, &trusted).unwrap();
        assert!(system.starts_with("From the project."), "{system}");
        assert!(system.contains("From the user's settings."), "{system}");
        // A flag stays relative to the working directory.
        let flag = Options {
            system_prompt: Some("@role.md".into()),
            ..options
        };
        let system = system_of(&home, &sub, &flag).unwrap();
        assert!(system.starts_with("From the folder."), "{system}");
    }

    #[test]
    fn a_listing_needs_no_prompt_file() {
        let d = Dir::new("listing-prompt");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(work.join(".git")).unwrap();
        d.write("home/settings.json", r#"{"systemPrompt": "@missing.md"}"#);
        for inspect in [Inspect::Mcp, Inspect::Roles] {
            let options = Options {
                no_session: true,
                append_system_prompt: Some("@gone.md".into()),
                inspect: Some(inspect),
                ..Options::default()
            };
            assert!(prepare(&home, &work, &options, &mut Script::default()).is_ok());
        }
    }

    #[test]
    fn inspecting_mcp_stops_before_servers_and_roles() {
        let d = Dir::new("inspect");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(work.join(".git")).unwrap();
        d.write(
            "home/mcp.json",
            r#"{"mcpServers": {"absent": {"command": "axio-no-such-program"}, "nowhere": {"type": "http"}}}"#,
        );
        d.write("home/agents/odd.md", "---\nmaxTurns: lots\n---\nbody");
        let mut host = Script::default();
        let options = Options {
            no_session: true,
            profile: Some("standard".into()),
            inspect: Some(Inspect::Mcp),
            ..Options::default()
        };
        let Opened::Mcp(servers) = prepare(&home, &work, &options, &mut host).unwrap() else {
            panic!("the MCP listing");
        };
        assert_eq!(servers.servers.len(), 1);
        assert_eq!(servers.skipped.len(), 1);
        assert!(host.said.is_empty(), "{:?}", host.said);

        let mut host = Script::default();
        let options = Options {
            inspect: Some(Inspect::Roles),
            ..options
        };
        let Opened::Roles(roles) = prepare(&home, &work, &options, &mut host).unwrap() else {
            panic!("the role listing");
        };
        assert_eq!(roles.len(), 4, "the built-in roles");
        let kinds: Vec<&str> = host
            .said
            .iter()
            .map(|s| s.split('(').next().unwrap())
            .collect();
        assert_eq!(kinds, ["SkippedMcp", "McpFailed", "SkippedRole"]);
        assert!(!host.executable_asked, "a listing starts no sub-agents");
        assert!(!home.join("sessions").exists());
    }

    #[test]
    fn the_picked_session_is_counted_from_one_in_errors() {
        let d = Dir::new("pick");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(work.join(".git")).unwrap();
        let options = Options {
            resume: Resume::Pick,
            profile: Some("minimal".into()),
            ..Options::default()
        };
        let mut host = Script {
            pick: Some(0),
            ..Script::default()
        };
        let err = prepare(&home, &work, &options, &mut host).err();
        assert_eq!(err.as_deref(), Some("no saved sessions in this directory"));
        assert!(host.said.is_empty(), "nothing to pick from: not asked");

        let mut s = session::Session::create(&session::dir_for(&home, &work), &work).unwrap();
        s.append(&crate::message::Message::user_text("first"))
            .unwrap();
        for (pick, want) in [
            (Some(1), Err("there is no session 2".to_string())),
            (Some(usize::MAX), Err("there is no session 0".to_string())),
            (Some(0), Ok(1)),
        ] {
            let mut host = Script {
                pick,
                ..Script::default()
            };
            let got = prepare(&home, &work, &options, &mut host).map(|o| match o {
                Opened::Ready(p) => {
                    assert_eq!(p.source, "resume");
                    p.resumed
                }
                _ => unreachable!(),
            });
            assert_eq!(got, want);
            assert_eq!(host.said, ["pick of 1"]);
        }
    }

    fn undated(system: &str) -> String {
        system
            .lines()
            .filter(|l| !l.starts_with("Date:"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_plain_prompt_does_not_need_a_startup_worker() {
        let d = Dir::new("plain-prompt");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        let open = |system_prompt| {
            let options = Options {
                interactive: true,
                no_session: true,
                system_prompt,
                ..Options::default()
            };
            let Opened::Ready(p) = prepare(&home, &work, &options, &mut Script::default()).unwrap()
            else {
                panic!("ready");
            };
            p
        };
        let mut plain = open(Some("Keep it short.".into()));
        assert!(!plain.background_startup());
        assert!(plain.agent.system.is_empty());
        plain.finish(&mut Script::default()).unwrap();
        assert!(plain.agent.system.starts_with("Keep it short."));

        assert!(open(Some("@prompt.md".into())).background_startup());
        d.write("home/mcp.json", "{}");
        assert!(open(None).background_startup());
    }

    #[test]
    fn an_interactive_open_leaves_instructions_and_skills_for_after_the_frame() {
        let d = Dir::new("defer-frame");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        d.write("work/AGENTS.md", "MARKER-INSTRUCTION-xyz\n");
        d.write(
            "home/skills/demo/SKILL.md",
            "---\nname: demo\ndescription: Demo skill.\n---\nFollow it.\n",
        );
        d.write(
            "home/agents/helper.md",
            "---\nname: helper\ndescription: Helps.\n---\nDo the thing.\n",
        );
        d.write(
            "home/settings.json",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
        );
        d.write(
            "home/mcp.json",
            r#"{"mcpServers":{"absent":{"command":"axio-setup-no-such-program"}}}"#,
        );
        d.write("home/profiles/std.json", r#"{"extends":"standard"}"#);
        let mut session = session::Session::create(&session::dir_for(&home, &work), &work).unwrap();
        session
            .append(&crate::message::Message::user_text("remember this"))
            .unwrap();
        let path = session.path.clone();
        let options = |interactive| Options {
            interactive,
            git_context: true,
            append_system_prompt: Some("Prioritise tests.".into()),
            resume: Resume::Named(path.clone()),
            profile: Some("std".into()),
            ..Options::default()
        };
        let Opened::Ready(p) =
            prepare(&home, &work, &options(true), &mut Script::default()).unwrap()
        else {
            panic!("ready");
        };
        assert!(
            !p.agent.system.contains("MARKER-INSTRUCTION-xyz"),
            "project instructions wait until after the first frame"
        );
        assert!(
            p.library.skills.is_empty(),
            "skills wait until after the first frame"
        );
        assert!(p.background_startup());
        let mut interactive = p;
        interactive.finish(&mut Script::default()).unwrap();
        assert!(interactive.agent.system.contains("Prioritise tests."));
        assert_eq!(
            interactive.agent.git_context,
            Some((false, interactive.agent.system.len())),
            "git belongs after the loaded prompt"
        );
        let Opened::Ready(sync) =
            prepare(&home, &work, &options(false), &mut Script::default()).unwrap()
        else {
            panic!("ready");
        };
        assert_eq!(
            undated(&interactive.agent.system),
            undated(&sync.agent.system)
        );
        assert_eq!(interactive.agent.tool_names(), sync.agent.tool_names());
        assert!(interactive.agent.tool_names().contains(&"Agent"));
        assert_eq!(interactive.agent.context, sync.agent.context);
        assert_eq!(
            interactive
                .library
                .skills
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            sync.library
                .skills
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            interactive
                .role_list
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            sync.role_list
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>()
        );
        assert!(interactive.role_list.iter().any(|r| r.name == "helper"));
        assert_eq!(interactive.agent.hooks.list(), sync.agent.hooks.list());
        assert_eq!(
            interactive
                .servers
                .servers
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            sync.servers
                .servers
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
        );
        assert!(interactive.agent.system.contains("MARKER-INSTRUCTION-xyz"));
        assert!(interactive.library.skills.iter().any(|s| s.name == "demo"));
    }

    #[test]
    fn a_resumed_session_counts_instructions_before_the_first_prompt() {
        let d = Dir::new("defer-compact");
        let (home, work) = (d.0.join("home"), d.0.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        d.write(
            "home/profiles/tight.json",
            r#"{"extends":"minimal","compactAt":0.1}"#,
        );
        d.write("work/AGENTS.md", &"Project rule. ".repeat(12_000));
        let mut session = session::Session::create(&session::dir_for(&home, &work), &work).unwrap();
        session
            .append(&crate::message::Message::user_text("x".repeat(70_000)))
            .unwrap();
        let options = Options {
            interactive: true,
            resume: Resume::Named(session.path.clone()),
            profile: Some("tight".into()),
            model: Some("anthropic/claude-haiku-4-5".into()),
            ..Options::default()
        };
        let Opened::Ready(mut p) = prepare(&home, &work, &options, &mut Script::default()).unwrap()
        else {
            panic!("ready");
        };
        let early = p.agent.context;
        p.finish(&mut Script::default()).unwrap();
        assert!(
            p.agent.context > early,
            "the system prompt was missing from the estimate, early {early} finished {}",
            p.agent.context
        );
        assert!(
            p.agent.context >= p.agent.compact_at(),
            "a long resume with a large AGENTS.md should reach compact_at, context {} at {}",
            p.agent.context,
            p.agent.compact_at()
        );
    }
}
