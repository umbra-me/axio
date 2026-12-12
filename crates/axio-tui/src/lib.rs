//! The terminal front end of axio: raw keys, the prompt editor and its
//! menus, pickers, markdown, and the drawing of turns, over axio-core.
//!
//! The binary calls one of two entry points. [`interactive`] runs a session
//! at the terminal in raw mode. [`text`] draws one prompt's turn the default
//! way, for `-p` and a piped stdin. Everything else is private: the binary
//! keeps the arguments, the startup questions and reading stdin.

use axio_core::agent::Agent;
use axio_core::workspace::Prepared;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

// The modules call core by the paths they had in the binary: `crate::agent`
// here is `axio_core::agent`.
use axio_core::{
    agent, auth, authlog, background, chatgpt, child, compact, context, cost, mcp, message, oauth,
    permissions, private, profile, provider, roles, session, settings, skills, subagent, tools,
    workspace,
};

mod editor;
mod interactive;
mod markdown;
mod menu;
mod panels;
mod queue;
mod run;

pub use run::builtin_slash_commands;
mod term;
mod ui;

/// What the binary hands [`interactive`]: the opened workspace and the
/// prompt from the command line, sent first when it is not empty.
pub struct Launch {
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub prompt: String,
    pub prepared: Prepared,
}

/// A session at the terminal until the user leaves it. The terminal is in
/// raw mode for the whole session and is restored on return or panic.
pub fn interactive(launch: Launch) -> Result<(), String> {
    run::run(launch)
}

/// `axio settings` at a terminal: the `/settings` list until Esc, each
/// change saved as it is made. No session, model or network.
pub fn settings(home: &Path, cwd: &Path) -> Result<(), String> {
    let mut term = term_for(cwd);
    let _raw = term::RawMode::enter().ok_or("could not configure the terminal")?;
    term.keys = Some(term::Keys::spawn());
    let mut models = interactive::ModelCache::new();
    while interactive::settings(None, &mut term, home, &mut models) {}
    Ok(())
}

/// One turn drawn the default way: the answer on stdout, tool calls and
/// notices on stderr. `prompt` gives the text to send once the session has
/// started; an error from it ends the run before the turn.
pub fn text(
    agent: &mut Agent,
    source: &str,
    cwd: &Path,
    prompt: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    let mut term = term_for(cwd);
    agent.start(source, &mut term)?;
    let prompt = prompt()?;
    let result = agent.prompt(&prompt, &mut term);
    agent.end("other", &mut term);
    background::stop_all();
    result
}

/// The front end for `cwd`, in colour on each stream that is a terminal
/// unless `NO_COLOR` is set.
fn term_for(cwd: &Path) -> ui::Term {
    let no_color = std::env::var_os("NO_COLOR").is_some();
    ui::Term::new(
        cwd,
        io::stderr().is_terminal() && !no_color,
        io::stdout().is_terminal() && !no_color,
    )
}
