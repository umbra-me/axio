//! The command table: every command the app has or will have, with its
//! title, where it shows, its default keys on each system and the key
//! context it works in. The palette, the keymap and (later) the menus and
//! the shortcut sheet all read this one table.
//!
//! A command whose slice has not landed is here as data, marked
//! [`Status::Later`]: it gets no key and no palette row until that slice
//! declares its action and flips it to [`Status::Available`].

use gpui::OperatingSystem;

/// Which part of the app a command belongs to, as the shortcut sheet groups
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Anywhere,
    List,
    Thread,
    Composer,
    Asking,
    Workspace,
    Palette,
    Field,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Anywhere => "Anywhere",
            Category::List => "In the list",
            Category::Thread => "In a thread",
            Category::Composer => "In the composer",
            Category::Asking => "When an agent asks",
            Category::Workspace => "In the workspace",
            Category::Palette => "In the palette",
            Category::Field => "In a text field",
        }
    }
}

/// The palette's groups, in the order it shows them. Threads ("Go to") and
/// files join when their slices land.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    ThisThread,
    /// Threads by title; filled by the threads slice (U3).
    GoTo,
    New,
    Commands,
    Settings,
    /// Keys that only make sense inside something else, such as the
    /// palette's own; never listed.
    Hidden,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::ThisThread => "This thread",
            Group::GoTo => "Go to",
            Group::New => "New",
            Group::Commands => "Commands",
            Group::Settings => "Settings",
            Group::Hidden => "",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Does something today, on every system.
    Available,
    /// Does something today on macOS only.
    MacOnly,
    /// Comes with a later slice, named here.
    Later(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Command {
    /// Stable, kebab-case; what `keybindings.json` names.
    pub id: &'static str,
    /// Sentence case, naming the action.
    pub title: &'static str,
    pub category: Category,
    pub group: Group,
    /// The GPUI action it dispatches, by its registered name.
    pub action: &'static str,
    /// Default keys on macOS, in GPUI's keystroke syntax.
    pub mac: &'static [&'static str],
    /// Default keys on Windows and Linux.
    pub other: &'static [&'static str],
    /// The key context predicate it works in; `None` is everywhere.
    pub when: Option<&'static str>,
    pub status: Status,
}

impl Command {
    pub fn available(&self, os: OperatingSystem) -> bool {
        match self.status {
            Status::Available => true,
            Status::MacOnly => os == OperatingSystem::Mac,
            Status::Later(_) => false,
        }
    }

    pub fn default_keys(&self, os: OperatingSystem) -> &'static [&'static str] {
        if os == OperatingSystem::Mac {
            self.mac
        } else {
            self.other
        }
    }
}

/// The key contexts views set with `key_context` (through
/// [`crate::keys::key_context`], which adds `os`), for checking `when`
/// clauses. `Asking` sits on the window's root while an agent waits for an
/// answer, so its keys work wherever focus is. A text field adds
/// `composing` while an input method has marked text.
pub const CONTEXTS: &[&str] = &[
    "List",
    "Thread",
    "Composer",
    "Asking",
    "Workspace",
    "Pane",
    "Terminal",
    "Palette",
    "Dialog",
    "TextField",
    "composing",
];

/// Context keys with a value, and the values each may have.
pub const CONTEXT_KEYS: &[(&str, &[&str])] = &[("os", &["macos", "linux", "windows"])];

pub fn find(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

// One row of the table; positional so the table reads as one.
#[allow(clippy::too_many_arguments)]
const fn command(
    id: &'static str,
    title: &'static str,
    category: Category,
    group: Group,
    action: &'static str,
    keys: (&'static [&'static str], &'static [&'static str]),
    when: Option<&'static str>,
    status: Status,
) -> Command {
    Command {
        id,
        title,
        category,
        group,
        action,
        mac: keys.0,
        other: keys.1,
        when,
        status,
    }
}

use Category as C;
use Group as G;
use Status::{Available, Later, MacOnly};

const NONE: (&[&str], &[&str]) = (&[], &[]);
const COMPOSER_ONLY: Option<&str> = Some("Composer && !Asking");
const TRANSCRIPT: Option<&str> = Some("Thread && !Composer");
const FIELD: &str = "TextField";
const COMPOSING: &str = "TextField && composing";

#[rustfmt::skip]
pub static COMMANDS: &[Command] = &[
    // What works today.
    command("palette", "Open the command palette", C::Anywhere, G::Hidden, "axio::OpenPalette",
        (&["cmd-k"], &["ctrl-k"]), None, Available),
    command("toggle-theme", "Switch between light and dark", C::Anywhere, G::Settings, "axio::ToggleTheme",
        NONE, None, Available),
    // Not in a pane: a key with no context would beat the pane's own ⌘W at
    // any depth.
    command("close-window", "Close the window", C::Anywhere, G::Commands, "axio::CloseWindow",
        (&["cmd-w"], &["ctrl-w"]), Some("!Pane"), Available),
    command("minimise", "Minimise the window", C::Anywhere, G::Commands, "axio::Minimise",
        (&["cmd-m"], &[]), None, Available),
    command("full-screen", "Enter or leave full screen", C::Anywhere, G::Commands, "axio::ToggleFullScreen",
        (&["ctrl-cmd-f"], &["f11"]), None, Available),
    command("hide", "Hide axio", C::Anywhere, G::Commands, "axio::Hide",
        (&["cmd-h"], &[]), None, MacOnly),
    command("hide-others", "Hide other apps", C::Anywhere, G::Commands, "axio::HideOthers",
        (&["alt-cmd-h"], &[]), None, MacOnly),
    command("quit", "Quit axio", C::Anywhere, G::Commands, "axio::Quit",
        (&["cmd-q"], &["ctrl-q"]), None, Available),
    // The palette's own keys.
    command("palette-next", "Next result", C::Palette, G::Hidden, "palette::SelectNext",
        (&["down", "ctrl-n"], &["down"]), Some("Palette"), Available),
    command("palette-previous", "Previous result", C::Palette, G::Hidden, "palette::SelectPrevious",
        (&["up", "ctrl-p"], &["up"]), Some("Palette"), Available),
    command("palette-run", "Run the highlighted command", C::Palette, G::Hidden, "palette::Confirm",
        (&["enter"], &["enter"]), Some("Palette"), Available),
    command("palette-close", "Close the palette", C::Palette, G::Hidden, "palette::Dismiss",
        (&["escape"], &["escape"]), Some("Palette"), Available),

    // In a text field (the palette's, and the list's search later).
    command("field-left", "Move left", C::Field, G::Hidden, "text_field::Left",
        (&["left", "ctrl-b"], &["left"]), Some(FIELD), Available),
    command("field-right", "Move right", C::Field, G::Hidden, "text_field::Right",
        (&["right", "ctrl-f"], &["right"]), Some(FIELD), Available),
    command("field-select-left", "Select left", C::Field, G::Hidden, "text_field::SelectLeft",
        (&["shift-left"], &["shift-left"]), Some(FIELD), Available),
    command("field-select-right", "Select right", C::Field, G::Hidden, "text_field::SelectRight",
        (&["shift-right"], &["shift-right"]), Some(FIELD), Available),
    command("field-word-left", "Move to the previous word", C::Field, G::Hidden, "text_field::WordLeft",
        (&["alt-left"], &["ctrl-left"]), Some(FIELD), Available),
    command("field-word-right", "Move to the next word", C::Field, G::Hidden, "text_field::WordRight",
        (&["alt-right"], &["ctrl-right"]), Some(FIELD), Available),
    command("field-select-word-left", "Select to the previous word", C::Field, G::Hidden, "text_field::SelectWordLeft",
        (&["alt-shift-left"], &["ctrl-shift-left"]), Some(FIELD), Available),
    command("field-select-word-right", "Select to the next word", C::Field, G::Hidden, "text_field::SelectWordRight",
        (&["alt-shift-right"], &["ctrl-shift-right"]), Some(FIELD), Available),
    command("field-home", "Move to the start", C::Field, G::Hidden, "text_field::Home",
        (&["cmd-left", "home", "ctrl-a"], &["home"]), Some(FIELD), Available),
    command("field-end", "Move to the end", C::Field, G::Hidden, "text_field::End",
        (&["cmd-right", "end", "ctrl-e"], &["end"]), Some(FIELD), Available),
    command("field-select-home", "Select to the start", C::Field, G::Hidden, "text_field::SelectHome",
        (&["cmd-shift-left", "shift-home"], &["shift-home"]), Some(FIELD), Available),
    command("field-select-end", "Select to the end", C::Field, G::Hidden, "text_field::SelectEnd",
        (&["cmd-shift-right", "shift-end"], &["shift-end"]), Some(FIELD), Available),
    command("field-select-all", "Select all", C::Field, G::Hidden, "text_field::SelectAll",
        (&["cmd-a"], &["ctrl-a"]), Some(FIELD), Available),
    command("field-backspace", "Delete back", C::Field, G::Hidden, "text_field::Backspace",
        (&["backspace", "shift-backspace"], &["backspace", "shift-backspace"]), Some(FIELD), Available),
    command("field-delete", "Delete forward", C::Field, G::Hidden, "text_field::Delete",
        (&["delete"], &["delete"]), Some(FIELD), Available),
    command("field-delete-word", "Delete the previous word", C::Field, G::Hidden, "text_field::DeleteWordBack",
        (&["alt-backspace"], &["ctrl-backspace"]), Some(FIELD), Available),
    command("field-delete-to-start", "Delete to the start", C::Field, G::Hidden, "text_field::DeleteToStart",
        (&["cmd-backspace"], &[]), Some(FIELD), Available),
    command("field-copy", "Copy", C::Field, G::Hidden, "text_field::Copy",
        (&["cmd-c"], &["ctrl-c"]), Some(FIELD), Available),
    command("field-cut", "Cut", C::Field, G::Hidden, "text_field::Cut",
        (&["cmd-x"], &["ctrl-x"]), Some(FIELD), Available),
    command("field-paste", "Paste", C::Field, G::Hidden, "text_field::Paste",
        (&["cmd-v"], &["ctrl-v"]), Some(FIELD), Available),
    // While an input method composes, Enter and Escape belong to it: deeper
    // than the palette's own, so they never run or close anything.
    command("field-commit", "Finish composing", C::Field, G::Hidden, "text_field::CommitComposition",
        (&["enter"], &["enter"]), Some(COMPOSING), Available),
    command("field-cancel", "Cancel composing", C::Field, G::Hidden, "text_field::CancelComposition",
        (&["escape"], &["escape"]), Some(COMPOSING), Available),

    // Anywhere, later.
    command("focus-next-area", "Move to the next area", C::Anywhere, G::Commands, "axio::FocusNextArea",
        (&["f6"], &["f6"]), None, Later("U1")),
    command("focus-previous-area", "Move to the previous area", C::Anywhere, G::Commands, "axio::FocusPreviousArea",
        (&["shift-f6"], &["shift-f6"]), None, Later("U1")),
    command("new-chat", "Start a new chat", C::Anywhere, G::New, "axio::NewChat",
        (&["cmd-n"], &["ctrl-n"]), None, Later("U3")),
    command("add-project", "Add a project folder", C::Anywhere, G::New, "axio::AddProject",
        (&["cmd-o"], &["ctrl-o"]), None, Later("U3")),
    command("needs-you", "Jump to what needs you", C::Anywhere, G::Commands, "axio::JumpToNeedsYou",
        (&["cmd-j"], &["ctrl-j"]), None, Later("U3")),
    command("search-threads", "Search threads", C::Anywhere, G::Commands, "axio::SearchThreads",
        (&["cmd-shift-k"], &["ctrl-shift-k"]), None, Later("U3")),
    command("next-thread", "Go to the next thread", C::Anywhere, G::Commands, "axio::NextThread",
        (&["ctrl-tab"], &["ctrl-tab"]), None, Later("U3")),
    command("previous-thread", "Go to the previous thread", C::Anywhere, G::Commands, "axio::PreviousThread",
        (&["ctrl-shift-tab"], &["ctrl-shift-tab"]), None, Later("U3")),
    command("list", "Show or hide the list", C::Anywhere, G::Commands, "axio::ToggleList",
        NONE, None, Later("U3")),
    command("settings", "Open settings", C::Anywhere, G::Commands, "axio::OpenSettings",
        (&["cmd-,"], &["ctrl-,"]), None, Later("U4")),
    command("shortcuts", "Show the keyboard shortcuts", C::Anywhere, G::Commands, "axio::ShowShortcuts",
        (&["shift-/"], &["shift-/"]), Some("!Composer && !Terminal && !Palette && !Dialog"), Later("U4")),
    command("scale-up", "Make everything larger", C::Anywhere, G::Settings, "axio::ScaleUp",
        (&["cmd-=", "cmd-+"], &["ctrl-=", "ctrl-+"]), None, Later("U4")),
    command("scale-down", "Make everything smaller", C::Anywhere, G::Settings, "axio::ScaleDown",
        (&["cmd--"], &["ctrl--"]), None, Later("U4")),
    command("scale-reset", "Reset the size", C::Anywhere, G::Settings, "axio::ScaleReset",
        (&["cmd-0"], &["ctrl-0"]), None, Later("U4")),
    command("find", "Find in the conversation or terminal", C::Anywhere, G::Commands, "axio::Find",
        (&["cmd-f"], &["ctrl-f"]), Some("Thread || Terminal"), Later("unscheduled")),

    // In the list.
    command("rename", "Rename the thread", C::List, G::ThisThread, "axio::Rename",
        (&["f2"], &["f2"]), Some("List"), Later("U3")),

    // In a thread.
    command("details", "Show the thread's details", C::Thread, G::ThisThread, "axio::ShowDetails",
        (&["cmd-i"], &["ctrl-i"]), Some("Thread"), Later("U3")),
    command("review", "Review changes", C::Thread, G::ThisThread, "axio::ReviewChanges",
        (&["cmd-shift-r"], &["ctrl-shift-r"]), Some("Thread"), Later("U8")),
    command("stop", "Stop the turn", C::Thread, G::ThisThread, "axio::Stop",
        (&["cmd-."], &["ctrl-."]), Some("Thread && !Asking"), Later("U1")),
    command("latest", "Go back to the latest output", C::Thread, G::ThisThread, "axio::ScrollToLatest",
        (&["end"], &["end"]), TRANSCRIPT, Later("U1")),
    command("previous-prompt", "Go to the previous message you sent", C::Thread, G::ThisThread, "axio::PreviousPrompt",
        (&["alt-up"], &["alt-up"]), TRANSCRIPT, Later("U1")),
    command("next-prompt", "Go to the next message you sent", C::Thread, G::ThisThread, "axio::NextPrompt",
        (&["alt-down"], &["alt-down"]), TRANSCRIPT, Later("U1")),
    command("find-next", "Find the next match", C::Thread, G::ThisThread, "axio::FindNext",
        (&["cmd-g"], &["ctrl-g"]), Some("Thread"), Later("unscheduled")),
    command("find-previous", "Find the previous match", C::Thread, G::ThisThread, "axio::FindPrevious",
        (&["cmd-shift-g"], &["ctrl-shift-g"]), Some("Thread"), Later("unscheduled")),
    command("cycle-effort", "Change the effort", C::Thread, G::ThisThread, "axio::CycleEffort",
        (&["cmd-shift-e"], &["ctrl-shift-e"]), Some("Thread"), Later("U4")),
    command("cycle-mode", "Change the permission mode", C::Thread, G::ThisThread, "axio::CycleMode",
        (&["alt-cmd-m"], &["ctrl-alt-m"]), Some("Thread"), Later("U2")),
    command("quote", "Quote the selection in the message", C::Thread, G::ThisThread, "axio::Quote",
        (&["cmd-shift-."], &["ctrl-shift-."]), Some("Thread"), Later("U1")),

    // In the composer.
    command("send", "Send the message", C::Composer, G::Hidden, "axio::Send",
        (&["enter"], &["enter"]), Some("Composer"), Later("U1")),
    command("new-line", "Start a new line", C::Composer, G::Hidden, "axio::NewLine",
        (&["shift-enter"], &["shift-enter"]), Some("Composer"), Later("U1")),
    command("send-and-next", "Send and go to the next thread", C::Composer, G::ThisThread, "axio::SendAndNext",
        (&["cmd-enter"], &["ctrl-enter"]), COMPOSER_ONLY, Later("G22")),
    command("stash", "Stash the draft or bring it back", C::Composer, G::ThisThread, "axio::Stash",
        (&["cmd-s"], &["ctrl-s"]), Some("Composer"), Later("U1")),
    command("pick-model", "Choose the agent and model", C::Composer, G::ThisThread, "axio::PickModel",
        (&["cmd-shift-a"], &["ctrl-shift-a"]), Some("Composer"), Later("U4")),

    // When an agent asks.
    command("allow", "Allow", C::Asking, G::ThisThread, "axio::Allow",
        (&["cmd-enter"], &["ctrl-enter"]), Some("Asking"), Later("U2")),
    command("allow-always", "Allow always", C::Asking, G::ThisThread, "axio::AllowAlways",
        (&["cmd-shift-enter"], &["ctrl-shift-enter"]), Some("Asking"), Later("U2")),
    command("reject", "Reject", C::Asking, G::ThisThread, "axio::Reject",
        (&["cmd-."], &["ctrl-."]), Some("Asking"), Later("U2")),

    // In the workspace.
    command("view-agents", "Show the agents view", C::Workspace, G::Commands, "axio::ViewAgents",
        (&["cmd-1"], &["ctrl-1"]), None, Later("U9")),
    command("view-workspace", "Show the workspace", C::Workspace, G::Commands, "axio::ViewWorkspace",
        (&["cmd-2"], &["ctrl-2"]), None, Later("U9")),
    command("terminals", "Show or hide the terminal", C::Workspace, G::ThisThread, "axio::ToggleTerminal",
        (&["ctrl-`"], &["ctrl-`"]), None, Later("U9")),
    command("quick-open", "Go to a file", C::Workspace, G::Commands, "axio::QuickOpen",
        (&["cmd-p"], &["ctrl-p"]), None, Later("U9")),
    command("new-tab", "Open a new terminal", C::Workspace, G::New, "axio::NewTerminal",
        (&["cmd-t"], &["ctrl-t"]), Some("Workspace"), Later("U9")),
    command("split-right", "Split the pane to the right", C::Workspace, G::Commands, "axio::SplitRight",
        (&["cmd-d"], &["ctrl-d"]), Some("Workspace"), Later("U9")),
    command("split-down", "Split the pane down", C::Workspace, G::Commands, "axio::SplitDown",
        (&["cmd-shift-d"], &["ctrl-shift-d"]), Some("Workspace"), Later("U9")),
    command("close-pane", "Close the pane", C::Workspace, G::Commands, "axio::ClosePane",
        (&["cmd-w"], &["ctrl-w"]), Some("Pane"), Later("U9")),
    command("maximise-pane", "Maximise or restore the pane", C::Workspace, G::Commands, "axio::MaximisePane",
        (&["cmd-shift-m"], &["ctrl-shift-m"]), Some("Pane"), Later("U9")),
    command("next-tab", "Go to the next tab", C::Workspace, G::Commands, "axio::NextTab",
        (&["cmd-shift-]"], &["ctrl-shift-]"]), Some("Workspace"), Later("U9")),
    command("previous-tab", "Go to the previous tab", C::Workspace, G::Commands, "axio::PreviousTab",
        (&["cmd-shift-["], &["ctrl-shift-["]), Some("Workspace"), Later("U9")),
];
