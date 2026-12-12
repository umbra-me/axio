//! `~/.axio/keybindings.json`: the person's own keys, merged over the
//! defaults. Pure: no GPUI app, so it runs on the background executor and
//! in plain unit tests.
//!
//! # The format
//!
//! A JSON array of objects, one binding each:
//!
//! ```json
//! [
//!   { "key": "cmd-shift-p", "command": "palette" },
//!   { "key": "secondary-t", "command": "toggle-theme", "when": "!Composer" },
//!   { "key": "cmd-w", "command": null }
//! ]
//! ```
//!
//! - `key`: GPUI's keystroke syntax. Modifiers `cmd` (also `super`, `win`),
//!   `ctrl`, `alt`, `shift` and `fn` joined to the key by `-`; `secondary`
//!   is `cmd` on macOS and `ctrl` elsewhere, for a file shared between
//!   systems. Several keystrokes separated by spaces make a sequence.
//! - `command`: a command's id (the palette's ids, such as `palette` or
//!   `toggle-theme`), or `null` to free the key: the defaults that had it
//!   in the same `when` lose it.
//! - `when` (optional): a key context predicate, as GPUI's keymap takes
//!   it: context names (`List`, `Thread`, `Composer`, `Asking`,
//!   `Workspace`, `Pane`, `Terminal`, `Palette`, `Dialog`), `!`, `&&`,
//!   `||`, `>` (inside) and `os == macos`. Without one the key works
//!   everywhere.
//!
//! A command keeps its default keys when given another; free them with
//! `null`. A key without a modifier needs a `when`, so it is never taken
//! from typing everywhere.
//!
//! # What is reported
//!
//! Nothing is silently dropped or overridden. A broken file, an entry that
//! is not an object, an unknown field or command, a key or `when` that does
//! not parse, an unknown context, a command not in this version or not on
//! this system: each is an error with the file and line, and that entry is
//! left out. A key given twice in the same `when` is a conflict: the later
//! entry wins and both lines are named. A key that takes a default's key is
//! also a conflict, naming the command that lost it.

use super::commands::{self, CONTEXT_KEYS, CONTEXTS, Command, Status};
use gpui::{KeyBindingContextPredicate, Keystroke, OperatingSystem};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};

/// Where a binding came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    /// The user file, at this line.
    User(usize),
}

/// One key for one command, parsed for one system.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    /// As written (a default's, or the file's).
    pub keys: String,
    pub parsed: Vec<Keystroke>,
    pub command: &'static Command,
    pub when: Option<KeyBindingContextPredicate>,
    pub source: Source,
}

impl Binding {
    fn same_place(&self, keys: &[Keystroke], when: &Option<KeyBindingContextPredicate>) -> bool {
        self.parsed == keys && same_when(&self.when, when)
    }
}

/// Whether two `when` clauses say the same, however their `&&` and `||`
/// operands are ordered.
pub fn same_when(
    a: &Option<KeyBindingContextPredicate>,
    b: &Option<KeyBindingContextPredicate>,
) -> bool {
    a.as_ref().map(normal) == b.as_ref().map(normal)
}

/// A predicate written one way: the operands of each run of `&&` or `||`
/// flattened and sorted.
pub fn normal(predicate: &KeyBindingContextPredicate) -> String {
    use KeyBindingContextPredicate as P;
    fn operands<'a>(
        p: &'a KeyBindingContextPredicate,
        and: bool,
        out: &mut Vec<&'a KeyBindingContextPredicate>,
    ) {
        match (p, and) {
            (P::And(a, b), true) | (P::Or(a, b), false) => {
                operands(a, and, out);
                operands(b, and, out);
            }
            _ => out.push(p),
        }
    }
    match predicate {
        P::Identifier(name) => name.to_string(),
        P::Equal(k, v) => format!("{k} == {v}"),
        P::NotEqual(k, v) => format!("{k} != {v}"),
        P::Not(inner) => format!("!({})", normal(inner)),
        P::Descendant(a, b) => format!("({} > {})", normal(a), normal(b)),
        P::And(..) | P::Or(..) => {
            let and = matches!(predicate, P::And(..));
            let mut parts = Vec::new();
            operands(predicate, and, &mut parts);
            let mut parts: Vec<String> = parts.into_iter().map(normal).collect();
            parts.sort();
            format!("({})", parts.join(if and { " && " } else { " || " }))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The entry was left out.
    Error,
    /// Two bindings wanted one key; the message says which won.
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub path: PathBuf,
    pub line: Option<usize>,
    pub kind: Kind,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.path.display())?;
        if let Some(line) = self.line {
            write!(f, ":{line}")?;
        }
        write!(f, ": {}", self.message)
    }
}

/// The keys in effect, and what the user file said about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Merged {
    /// Defaults first, then the user's, in file order; later wins.
    pub bindings: Vec<Binding>,
    /// Defaults the user file took a key from or freed.
    pub unbound: Vec<Binding>,
    pub problems: Vec<Problem>,
}

/// The default bindings of every command available on `os`.
pub fn defaults(os: OperatingSystem) -> Vec<Binding> {
    let mut out = Vec::new();
    for command in commands::COMMANDS.iter().filter(|c| c.available(os)) {
        for keys in command.default_keys(os) {
            let parsed = parse_keys(keys, os).unwrap_or_else(|e| panic!("{}: {e}", command.id));
            let when = command.when.map(|w| {
                KeyBindingContextPredicate::parse(w)
                    .unwrap_or_else(|e| panic!("{}: {e}", command.id))
            });
            out.push(Binding {
                keys: keys.to_string(),
                parsed,
                command,
                when,
                source: Source::Default,
            });
        }
    }
    out
}

/// Reads and merges the user file. A missing file is no problem.
pub fn load(path: &Path, os: OperatingSystem) -> Merged {
    match std::fs::read_to_string(path) {
        Ok(text) => merge(defaults(os), path, &text, os),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Merged {
            bindings: defaults(os),
            ..Merged::default()
        },
        Err(e) => Merged {
            bindings: defaults(os),
            unbound: Vec::new(),
            problems: vec![Problem {
                path: path.to_path_buf(),
                line: None,
                kind: Kind::Error,
                message: format!("could not be read ({e}); using the default keys"),
            }],
        },
    }
}

/// The user file's `text` over `defaults`.
pub fn merge(defaults: Vec<Binding>, path: &Path, text: &str, os: OperatingSystem) -> Merged {
    let mut merged = Merged {
        bindings: defaults,
        ..Merged::default()
    };
    let problem = |line: Option<usize>, kind: Kind, message: String| Problem {
        path: path.to_path_buf(),
        line,
        kind,
        message,
    };
    if text.trim().is_empty() {
        return merged;
    }
    let entries = match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(entries)) => entries,
        Ok(_) => {
            merged.problems.push(problem(
                Some(1),
                Kind::Error,
                "expected an array of bindings; using the default keys".into(),
            ));
            return merged;
        }
        Err(e) => {
            merged.problems.push(problem(
                Some(e.line()),
                Kind::Error,
                format!("not valid JSON ({e}); using the default keys"),
            ));
            return merged;
        }
    };
    let lines = element_lines(text);
    for (ix, entry) in entries.iter().enumerate() {
        let line = lines.get(ix).copied().unwrap_or(1);
        match entry_of(entry, os) {
            Err(message) => merged
                .problems
                .push(problem(Some(line), Kind::Error, message)),
            Ok(Entry {
                keys,
                parsed,
                command,
                when,
            }) => {
                let mut freed = false;
                let mut kept = Vec::with_capacity(merged.bindings.len());
                // A `null` with no `when` frees the key in every context.
                let everywhere = command.is_none() && when.is_none();
                for old in std::mem::take(&mut merged.bindings) {
                    let here = if everywhere {
                        old.parsed == parsed
                    } else {
                        old.same_place(&parsed, &when)
                    };
                    if !here {
                        kept.push(old);
                        continue;
                    }
                    freed = true;
                    if command == Some(old.command) {
                        // The same binding again: nothing changes.
                        kept.push(old);
                        continue;
                    }
                    let place = place(&keys, &when);
                    match (old.source, command) {
                        (Source::User(at), Some(new)) => merged.problems.push(problem(
                            Some(line),
                            Kind::Conflict,
                            format!(
                                "{place} is also bound at line {at} (to “{}”); this line wins, so it runs “{}”",
                                old.command.title, new.title
                            ),
                        )),
                        (Source::Default, Some(new)) => merged.problems.push(problem(
                            Some(line),
                            Kind::Conflict,
                            format!(
                                "{place} was the key for “{}”; it now runs “{}”",
                                old.command.title, new.title
                            ),
                        )),
                        (_, None) => {}
                    }
                    if old.source == Source::Default {
                        merged.unbound.push(old);
                    }
                }
                merged.bindings = kept;
                match command {
                    Some(command) => {
                        if !merged
                            .bindings
                            .iter()
                            .any(|b| b.command == command && b.same_place(&parsed, &when))
                        {
                            merged.bindings.push(Binding {
                                keys,
                                parsed,
                                command,
                                when,
                                source: Source::User(line),
                            });
                        }
                    }
                    None if !freed => merged.problems.push(problem(
                        Some(line),
                        Kind::Error,
                        format!("{} has no command to free", place(&keys, &when)),
                    )),
                    None => {}
                }
            }
        }
    }
    merged
}

fn place(keys: &str, when: &Option<KeyBindingContextPredicate>) -> String {
    match when {
        Some(when) => format!("{keys} (when {when})"),
        None => keys.to_string(),
    }
}

struct Entry {
    keys: String,
    parsed: Vec<Keystroke>,
    command: Option<&'static Command>,
    when: Option<KeyBindingContextPredicate>,
}

fn entry_of(value: &Value, os: OperatingSystem) -> Result<Entry, String> {
    let Value::Object(fields) = value else {
        return Err("expected an object with \"key\" and \"command\"".into());
    };
    if let Some(unknown) = fields
        .keys()
        .find(|k| !matches!(k.as_str(), "key" | "command" | "when"))
    {
        return Err(format!(
            "unknown field \"{unknown}\"; a binding has \"key\", \"command\" and \"when\""
        ));
    }
    let keys = match fields.get("key") {
        Some(Value::String(keys)) if !keys.trim().is_empty() => keys.trim().to_string(),
        _ => return Err("\"key\" must be a keystroke, such as \"cmd-k\"".into()),
    };
    let parsed = parse_keys(&keys, os)?;
    let command = match fields.get("command") {
        Some(Value::Null) => None,
        Some(Value::String(id)) => {
            let Some(command) = commands::find(id) else {
                return Err(format!("no command is called \"{id}\""));
            };
            match command.status {
                Status::Later(_) => {
                    return Err(format!("“{}” is not in this version yet", command.title));
                }
                Status::MacOnly if os != OperatingSystem::Mac => {
                    return Err(format!("“{}” is only on macOS", command.title));
                }
                _ => {}
            }
            Some(command)
        }
        _ => {
            return Err("\"command\" must be a command's id, or null to free the key".into());
        }
    };
    let when = match fields.get("when") {
        None | Some(Value::Null) => None,
        Some(Value::String(when)) => Some(parse_when(when)?),
        Some(_) => return Err("\"when\" must be a string, such as \"Composer\"".into()),
    };
    if when.is_none() && command.is_some() && types(&parsed[0]) {
        return Err(format!(
            "{keys} alone would be taken from typing everywhere; add a modifier or a \"when\""
        ));
    }
    Ok(Entry {
        keys,
        parsed,
        command,
        when,
    })
}

/// A key sequence in GPUI's syntax, for `os`.
pub fn parse_keys(keys: &str, os: OperatingSystem) -> Result<Vec<Keystroke>, String> {
    let parsed = keys
        .split_whitespace()
        .map(|one| Keystroke::parse_with_os(one, os).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    if parsed.is_empty() {
        return Err("\"key\" is empty".into());
    }
    // GPUI reads `cmd-` as Command with an empty key.
    if parsed.iter().any(|k| k.key.is_empty()) {
        return Err(format!("\"{keys}\" has no key after its modifiers"));
    }
    Ok(parsed)
}

/// A `when` clause, refusing contexts no view sets and values a context
/// key never has.
pub fn parse_when(when: &str) -> Result<KeyBindingContextPredicate, String> {
    let predicate = KeyBindingContextPredicate::parse(when)
        .map_err(|e| format!("\"when\" does not parse: {e}"))?;
    let mut wrong = Vec::new();
    check(&predicate, &mut wrong);
    match wrong.into_iter().next() {
        Some(message) => Err(message),
        None => Ok(predicate),
    }
}

fn check(predicate: &KeyBindingContextPredicate, wrong: &mut Vec<String>) {
    use KeyBindingContextPredicate as P;
    match predicate {
        P::Identifier(name) if !CONTEXTS.contains(&name.as_ref()) => wrong.push(format!(
            "\"when\" names \"{name}\", which no view sets; the contexts are {}",
            CONTEXTS.join(", ")
        )),
        P::Identifier(_) => {}
        P::Equal(key, value) | P::NotEqual(key, value) => {
            match CONTEXT_KEYS.iter().find(|(k, _)| *k == key.as_ref()) {
                None => wrong.push(format!(
                    "\"when\" compares \"{key}\", which no view sets; only os has a value"
                )),
                Some((_, values)) if !values.contains(&value.as_ref()) => wrong.push(format!(
                    "{key} is never \"{value}\"; it is one of {}",
                    values.join(", ")
                )),
                Some(_) => {}
            }
        }
        P::Not(inner) => check(inner, wrong),
        P::Descendant(a, b) | P::And(a, b) | P::Or(a, b) => {
            check(a, wrong);
            check(b, wrong);
        }
    }
}

/// Whether a keystroke would be typed, or move through typing, with no
/// modifier held: anything but the function keys.
pub fn types(keystroke: &Keystroke) -> bool {
    let m = keystroke.modifiers;
    if m.control || m.alt || m.platform || m.function {
        return false;
    }
    let key = keystroke.key.as_str();
    !(key.len() >= 2 && key.starts_with('f') && key[1..].parse::<u8>().is_ok())
}

/// The line each element of the top-level array starts on, from a text
/// that is already known to be valid JSON (serde_json keeps no positions
/// for values).
fn element_lines(text: &str) -> Vec<usize> {
    let (mut lines, mut line, mut depth) = (Vec::new(), 1, 0usize);
    let (mut in_string, mut escaped, mut in_value) = (false, false, false);
    for ch in text.chars() {
        if ch == '\n' {
            line += 1;
        }
        if in_string {
            match (escaped, ch) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        if depth == 1 && !in_value && !ch.is_whitespace() && ch != ',' && ch != ']' {
            lines.push(line);
            in_value = true;
        }
        match ch {
            '"' => in_string = true,
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 1 => in_value = false,
            _ => {}
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use OperatingSystem::{Linux, Mac, Windows};
    use gpui::KeyContext;

    fn run(text: &str, os: OperatingSystem) -> Merged {
        merge(
            defaults(os),
            Path::new("/u/.axio/keybindings.json"),
            text,
            os,
        )
    }

    fn bound_to(merged: &Merged, keys: &str, os: OperatingSystem) -> Vec<&'static str> {
        let parsed = parse_keys(keys, os).unwrap();
        merged
            .bindings
            .iter()
            .filter(|b| b.parsed == parsed)
            .map(|b| b.command.id)
            .collect()
    }

    fn lines(merged: &Merged) -> Vec<(Option<usize>, Kind)> {
        merged.problems.iter().map(|p| (p.line, p.kind)).collect()
    }

    #[test]
    fn defaults_follow_the_system() {
        assert_eq!(bound_to(&run("", Mac), "cmd-k", Mac), ["palette"]);
        assert_eq!(bound_to(&run("", Linux), "ctrl-k", Linux), ["palette"]);
        assert_eq!(bound_to(&run("", Windows), "ctrl-k", Windows), ["palette"]);
        assert_eq!(bound_to(&run("", Mac), "ctrl-k", Mac), Vec::<&str>::new());
        // `secondary` is the system's main modifier.
        assert_eq!(
            parse_keys("secondary-k", Mac).unwrap(),
            parse_keys("cmd-k", Mac).unwrap()
        );
        assert_eq!(
            parse_keys("secondary-k", Linux).unwrap(),
            parse_keys("ctrl-k", Linux).unwrap()
        );
        // Hiding the app is macOS's alone.
        assert_eq!(bound_to(&run("", Mac), "cmd-h", Mac), ["hide"]);
        assert!(!defaults(Linux).iter().any(|b| b.command.id == "hide"));
    }

    #[test]
    fn only_commands_that_work_today_get_keys() {
        for os in [Mac, Linux, Windows] {
            for binding in defaults(os) {
                assert!(binding.command.available(os), "{}", binding.command.id);
            }
        }
        assert!(!defaults(Mac).iter().any(|b| b.command.id == "new-chat"));
    }

    #[test]
    fn the_default_table_has_no_conflicts_on_any_system() {
        for os in [Mac, Linux, Windows] {
            // Every command, available or not, so a later slice that turns
            // one on cannot bring a clash with it.
            let mut seen: Vec<(Vec<Keystroke>, Option<KeyBindingContextPredicate>, &str)> =
                Vec::new();
            for command in commands::COMMANDS {
                for keys in command.default_keys(os) {
                    let parsed = parse_keys(keys, os).unwrap();
                    let when = command.when.map(|w| parse_when(w).unwrap());
                    if let Some((_, _, other)) = seen
                        .iter()
                        .find(|(k, w, _)| k == &parsed && same_when(w, &when))
                    {
                        panic!("{os:?}: {keys} is both {other} and {}", command.id);
                    }
                    // A key that types needs a context.
                    assert!(
                        when.is_some() || !types(&parsed[0]),
                        "{os:?}: {} takes {keys} from typing",
                        command.id
                    );
                    seen.push((parsed, when, command.id));
                }
            }
        }
    }

    type Planned = (
        Vec<Keystroke>,
        Option<KeyBindingContextPredicate>,
        &'static str,
    );

    /// The command a key runs today with focus in `stack`: only the
    /// defaults that are bound, so a command waiting for its slice can
    /// never be the answer.
    fn resolve(keys: &str, stack: &[&str], os: OperatingSystem) -> Option<&'static str> {
        let bound = defaults(os)
            .into_iter()
            .map(|b| (b.parsed, b.when, b.command.id))
            .collect();
        resolve_in(keys, stack, os, bound)
    }

    /// The same over the whole table, commands for later slices included,
    /// to check that the planned keys will not fight when they arrive.
    fn resolve_planned(keys: &str, stack: &[&str], os: OperatingSystem) -> Option<&'static str> {
        let planned = commands::COMMANDS
            .iter()
            .flat_map(|c| {
                c.default_keys(os).iter().map(move |keys| {
                    let when = c.when.map(|w| parse_when(w).unwrap());
                    (parse_keys(keys, os).unwrap(), when, c.id)
                })
            })
            .collect();
        resolve_in(keys, stack, os, planned)
    }

    /// GPUI's rule, with focus in `stack` (outermost first; each level's
    /// names separated by spaces): the deepest matching context wins, a
    /// binding with no `when` counts as the deepest, and among equals the
    /// later one wins.
    fn resolve_in(
        keys: &str,
        stack: &[&str],
        os: OperatingSystem,
        bindings: Vec<Planned>,
    ) -> Option<&'static str> {
        let contexts: Vec<KeyContext> = stack
            .iter()
            .map(|names| {
                let mut context = KeyContext::new_with_defaults(os);
                for name in names.split_whitespace() {
                    context.add(name.to_string());
                }
                context
            })
            .collect();
        let parsed = parse_keys(keys, os).unwrap();
        let mut best: Option<(usize, &'static str)> = None;
        for (keys, when, id) in bindings {
            if keys != parsed {
                continue;
            }
            let depth = match when {
                None => Some(contexts.len()),
                Some(when) => when.depth_of(&contexts),
            };
            if let Some(depth) = depth
                && best.is_none_or(|(at, _)| depth >= at)
            {
                best = Some((depth, id));
            }
        }
        best.map(|(_, id)| id)
    }

    #[test]
    fn close_window_never_fires_inside_a_pane() {
        let pane = ["Workspace", "Pane", "Terminal"];
        for (os, keys) in [(Mac, "cmd-w"), (Linux, "ctrl-w"), (Windows, "ctrl-w")] {
            assert_eq!(resolve(keys, &["Workspace"], os), Some("close-window"));
            // Nothing is bound there yet: panes come in U9.
            assert_eq!(resolve(keys, &pane, os), None);
            // TODO(U9): close-pane is bound then, and takes the key here.
            assert_eq!(resolve_planned(keys, &pane, os), Some("close-pane"));
        }
    }

    #[test]
    fn answers_and_stop_follow_whether_an_agent_asks() {
        let asking = ["Workspace Asking", "Thread", "Composer"];
        let not = ["Workspace", "Thread", "Composer"];
        // All four come in later slices; this checks the plan.
        assert_eq!(resolve_planned("cmd-enter", &asking, Mac), Some("allow"));
        assert_eq!(
            resolve_planned("cmd-enter", &not, Mac),
            Some("send-and-next")
        );
        assert_eq!(resolve_planned("ctrl-.", &asking, Linux), Some("reject"));
        assert_eq!(resolve_planned("ctrl-.", &not, Linux), Some("stop"));
    }

    #[test]
    fn enter_and_escape_belong_to_an_input_method_while_it_composes() {
        let composing = ["", "Palette", "TextField composing"];
        let typing = ["", "Palette", "TextField"];
        assert_eq!(resolve("enter", &composing, Mac), Some("field-commit"));
        assert_eq!(resolve("enter", &typing, Mac), Some("palette-run"));
        assert_eq!(resolve("escape", &composing, Linux), Some("field-cancel"));
        assert_eq!(resolve("escape", &typing, Linux), Some("palette-close"));
    }

    #[test]
    fn no_key_is_both_unscoped_and_scoped() {
        // A key with no `when` counts as the deepest context, so it would
        // beat every scoped use of the same key.
        for os in [Mac, Linux, Windows] {
            let all: Vec<(Vec<Keystroke>, &Command)> = commands::COMMANDS
                .iter()
                .flat_map(|c| {
                    c.default_keys(os)
                        .iter()
                        .map(move |k| (parse_keys(k, os).unwrap(), c))
                })
                .collect();
            for (keys, a) in all.iter().filter(|(_, c)| c.when.is_none()) {
                if let Some((_, b)) = all.iter().find(|(k, c)| k == keys && c.when.is_some()) {
                    panic!(
                        "{os:?}: {} has no context but {} scopes the same key",
                        a.id, b.id
                    );
                }
            }
        }
    }

    #[test]
    fn os_is_compared_on_every_context_and_only_with_real_values() {
        let with_os = |names: &[&str]| -> Vec<KeyContext> {
            names
                .iter()
                .map(|n| {
                    let mut c = KeyContext::new_with_defaults(Linux);
                    c.add(n.to_string());
                    c
                })
                .collect()
        };
        let not_linux = parse_when("os != linux").unwrap();
        let linux = parse_when("os == linux").unwrap();
        let stack = with_os(&["Workspace", "Thread"]);
        assert_eq!(not_linux.depth_of(&stack), None);
        assert!(linux.depth_of(&stack).is_some());
        // Why every context must carry it: one without `os` reads as "not
        // linux".
        let bare = vec![KeyContext::parse("Workspace").unwrap()];
        assert!(not_linux.depth_of(&bare).is_some());
        let wrong = parse_when("os == mac").unwrap_err();
        assert!(wrong.contains("macos"), "{wrong}");
        assert!(parse_when("os == windows && Thread").is_ok());
        assert!(parse_when("theme == dark").is_err());
    }

    #[test]
    fn null_without_when_frees_the_key_everywhere() {
        let text = r#"[
  { "key": "cmd-y", "command": "quit", "when": "Thread" },
  { "key": "cmd-y", "command": "toggle-theme", "when": "List" },
  { "key": "cmd-y", "command": null },
  { "key": "escape", "command": null }
]"#;
        let merged = run(text, Mac);
        assert_eq!(merged.problems, []);
        assert_eq!(bound_to(&merged, "cmd-y", Mac), Vec::<&str>::new());
        assert_eq!(bound_to(&merged, "escape", Mac), Vec::<&str>::new());
        let freed: Vec<_> = merged.unbound.iter().map(|b| b.command.id).collect();
        assert_eq!(freed, ["palette-close", "field-cancel"]);
    }

    #[test]
    fn the_order_inside_a_when_does_not_matter() {
        let text = r#"[
  { "key": "cmd-y", "command": "quit", "when": "Thread && Composer" },
  { "key": "cmd-y", "command": null, "when": "Composer && Thread" },
  { "key": "cmd-u", "command": "quit", "when": "List || (Thread && Composer)" },
  { "key": "cmd-u", "command": "toggle-theme", "when": "Composer && Thread || List" }
]"#;
        let merged = run(text, Mac);
        assert_eq!(bound_to(&merged, "cmd-y", Mac), Vec::<&str>::new());
        assert_eq!(bound_to(&merged, "cmd-u", Mac), ["toggle-theme"]);
        assert_eq!(lines(&merged), [(Some(5), Kind::Conflict)]);
        assert_eq!(
            normal(&parse_when("Thread && (List || Composer) && !Asking").unwrap()),
            normal(&parse_when("!Asking && (Composer || List) && Thread").unwrap())
        );
    }

    #[test]
    fn a_user_key_is_added_and_a_command_keeps_its_default() {
        let merged = run(r#"[{ "key": "cmd-shift-p", "command": "palette" }]"#, Mac);
        assert_eq!(merged.problems, []);
        assert_eq!(bound_to(&merged, "cmd-shift-p", Mac), ["palette"]);
        assert_eq!(bound_to(&merged, "cmd-k", Mac), ["palette"]);
        let user = merged.bindings.last().unwrap();
        assert_eq!(user.source, Source::User(1));
    }

    #[test]
    fn taking_a_defaults_key_is_reported_and_the_user_wins() {
        let text = "[\n  {\"key\": \"cmd-k\", \"command\": \"toggle-theme\"}\n]";
        let merged = run(text, Mac);
        assert_eq!(bound_to(&merged, "cmd-k", Mac), ["toggle-theme"]);
        assert_eq!(lines(&merged), [(Some(2), Kind::Conflict)]);
        let message = &merged.problems[0].message;
        assert!(message.contains("Open the command palette"), "{message}");
        assert_eq!(merged.unbound.len(), 1);
        assert_eq!(merged.unbound[0].command.id, "palette");
        assert_eq!(
            merged.problems[0].to_string(),
            format!("/u/.axio/keybindings.json:2: {message}")
        );
    }

    #[test]
    fn two_user_entries_on_one_key_name_both_lines() {
        let text = r#"[
  { "key": "cmd-y", "command": "toggle-theme" },
  { "key": "cmd-y", "command": "quit" }
]"#;
        let merged = run(text, Mac);
        assert_eq!(bound_to(&merged, "cmd-y", Mac), ["quit"]);
        assert_eq!(lines(&merged), [(Some(3), Kind::Conflict)]);
        assert!(merged.problems[0].message.contains("line 2"));
        // In different contexts they do not clash: GPUI picks by depth.
        let text = r#"[
  { "key": "cmd-y", "command": "toggle-theme", "when": "Thread" },
  { "key": "cmd-y", "command": "quit" }
]"#;
        let merged = run(text, Mac);
        assert_eq!(merged.problems, []);
        assert_eq!(bound_to(&merged, "cmd-y", Mac), ["toggle-theme", "quit"]);
    }

    #[test]
    fn null_frees_a_key_and_says_when_there_was_nothing_to_free() {
        let text = r#"[
  { "key": "cmd-w", "command": null },
  { "key": "cmd-y", "command": null }
]"#;
        let merged = run(text, Mac);
        assert_eq!(bound_to(&merged, "cmd-w", Mac), Vec::<&str>::new());
        assert_eq!(merged.unbound[0].command.id, "close-window");
        assert_eq!(lines(&merged), [(Some(3), Kind::Error)]);
    }

    #[test]
    fn bad_entries_are_reported_by_line_and_left_out() {
        let text = r#"[
  { "key": "cmd-1", "command": "toggle-theme" },
  "cmd-2",
  { "key": "cmd-3", "command": "no-such-thing" },
  { "key": "cmd-4", "command": "new-chat" },
  { "key": "cmd-", "command": "quit" },
  { "key": "cmd-6", "command": "quit", "when": "Nowhere" },
  { "key": "cmd-7", "command": "quit", "when": "Thread &&" },
  { "key": "cmd-8", "command": "quit", "wen": "Thread" },
  { "key": "x", "command": "quit" },
  { "key": "x", "command": "quit", "when": "List" },
  {
    "key": "cmd-9",
    "command": 4
  }
]"#;
        let merged = run(text, Mac);
        let errors: Vec<_> = lines(&merged)
            .into_iter()
            .map(|(l, _)| l.unwrap())
            .collect();
        assert_eq!(errors, [3, 4, 5, 6, 7, 8, 9, 10, 12]);
        assert!(merged.problems.iter().all(|p| p.kind == Kind::Error));
        assert_eq!(bound_to(&merged, "cmd-1", Mac), ["toggle-theme"]);
        assert_eq!(bound_to(&merged, "x", Mac), ["quit"]);
        assert_eq!(bound_to(&merged, "cmd-3", Mac), Vec::<&str>::new());
        let said = |line| {
            merged
                .problems
                .iter()
                .find(|p| p.line == Some(line))
                .unwrap()
                .message
                .clone()
        };
        assert!(said(4).contains("no-such-thing"));
        assert!(said(5).contains("not in this version"));
        assert!(said(7).contains("Nowhere"));
        assert!(said(9).contains("wen"));
        assert!(said(10).contains("typing"));
    }

    #[test]
    fn a_mac_only_command_is_refused_elsewhere() {
        let merged = run(r#"[{ "key": "ctrl-h", "command": "hide" }]"#, Linux);
        assert_eq!(lines(&merged), [(Some(1), Kind::Error)]);
        assert!(merged.problems[0].message.contains("macOS"));
    }

    #[test]
    fn a_broken_file_keeps_the_defaults_and_says_where() {
        let merged = run(
            "[\n  { \"key\": \"cmd-1\",\n    \"command\" \"quit\" }\n]",
            Mac,
        );
        assert_eq!(lines(&merged), [(Some(3), Kind::Error)]);
        assert_eq!(merged.bindings, defaults(Mac));
        let merged = run(r#"{ "key": "cmd-1" }"#, Mac);
        assert_eq!(lines(&merged), [(Some(1), Kind::Error)]);
        assert_eq!(run("  \n", Mac), run("", Mac));
    }

    #[test]
    fn a_missing_file_is_the_defaults_and_no_problem() {
        let merged = load(Path::new("/nowhere/at/all/keybindings.json"), Mac);
        assert_eq!(merged.problems, []);
        assert_eq!(merged.bindings, defaults(Mac));
    }

    #[test]
    fn element_lines_skip_strings_and_nesting() {
        let text = "[ {\"a\": \"[,\\\"{\"},\n 2,\n\n [1,\n 2], \"x\" ]";
        assert_eq!(element_lines(text), [1, 2, 4, 5]);
    }
}
