//! The dictation module's JSON Lines protocol and local text processing.

mod cleanup;
mod protocol;

pub use cleanup::{TextRule, cleanup};
pub use protocol::{ClientMessage, DictationState, ErrorCode, Level, ModuleMessage, TakeMode};

use serde::{Deserialize, Serialize};

/// The GUI and TUI will read this from settings when they wire up dictation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DictationSettings {
    pub enabled: bool,
    pub style: Style,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Style {
    #[default]
    Plain,
    Casual,
    Code,
}

/// Append a final phrase to the draft, preserving existing whitespace.
pub fn join_spoken(draft: &str, spoken: &str) -> String {
    // The desktop composer uses ECMAScript whitespace for trim() and \s.
    let is_space = |ch: char| ch == '\u{feff}' || (ch != '\u{85}' && ch.is_whitespace());
    let spoken = spoken.trim_matches(is_space);
    if spoken.is_empty() {
        return draft.to_owned();
    }

    let mut joined = String::with_capacity(draft.len() + spoken.len() + 1);
    joined.push_str(draft);
    if draft.chars().next_back().is_some_and(|ch| !is_space(ch)) {
        joined.push(' ');
    }
    joined.push_str(spoken);
    joined
}
