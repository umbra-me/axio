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
mod highlight;
mod interactive;
mod markdown;
mod menu;
mod panels;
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
    let theme = settings::Settings::load(home, None)
        .ok()
        .and_then(|s| s.theme);
    let mut term = term_for(cwd, theme.as_deref());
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
    theme: Option<&str>,
    prompt: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    let mut term = term_for(cwd, theme);
    agent.start(source, &mut term)?;
    let prompt = prompt()?;
    let result = agent.prompt(&prompt, &mut term);
    agent.end("other", &mut term);
    background::stop_all();
    result
}

/// The front end for `cwd`, in colour on each stream that is a terminal
/// unless `NO_COLOR` is set or the terminal takes none, with code coloured
/// as `theme` names.
fn term_for(cwd: &Path, theme: Option<&str>) -> ui::Term {
    let allowed = color_allowed(
        std::env::var_os("NO_COLOR").is_some(),
        std::env::var("TERM").ok().as_deref(),
    );
    let mut term = ui::Term::new(
        cwd,
        io::stderr().is_terminal() && allowed,
        io::stdout().is_terminal() && allowed,
    );
    term.set_theme(theme);
    term
}

/// Whether colour may be used: not under `NO_COLOR`, nor `TERM=dumb`. An
/// unset or empty `TERM` means an unknown terminal on Unix, but is how
/// Windows consoles run.
fn color_allowed(no_color: bool, term: Option<&str>) -> bool {
    !no_color
        && match term {
            Some("dumb") => false,
            None | Some("") => cfg!(windows),
            Some(_) => true,
        }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dumb_or_unknown_terminals_get_no_colour() {
        assert!(super::color_allowed(false, Some("xterm-256color")));
        assert!(!super::color_allowed(true, Some("xterm")), "NO_COLOR");
        assert!(!super::color_allowed(false, Some("dumb")));
        // Windows consoles set no TERM and still take colour.
        assert_eq!(super::color_allowed(false, None), cfg!(windows));
        assert_eq!(super::color_allowed(false, Some("")), cfg!(windows));
    }
}
