//! When tools may run without asking: a mode, as in Claude Code, plus allow
//! and deny rules in Claude Code's syntax (`Bash(git log:*)`, `Edit(src/**)`,
//! `WebFetch(domain:docs.rs)`, `mcp__github`).

use crate::tool_status::{PLAN_MODE_DENIAL, tool_status_text};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Asks before commands, file changes, fetches and MCP tools.
    #[default]
    Default,
    /// File changes run without asking; the rest still asks.
    AcceptEdits,
    /// Read-only: the model researches and proposes; changes are refused.
    Plan,
    /// Never asks.
    Bypass,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "default" => Mode::Default,
            "acceptEdits" => Mode::AcceptEdits,
            "plan" => Mode::Plan,
            "bypassPermissions" => Mode::Bypass,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Default => "default",
            Mode::AcceptEdits => "acceptEdits",
            Mode::Plan => "plan",
            Mode::Bypass => "bypassPermissions",
        }
    }

    /// What the status line says, empty in the default mode.
    pub fn label(self) -> &'static str {
        match self {
            Mode::Default => "",
            Mode::AcceptEdits => "accept edits",
            Mode::Plan => "plan mode",
            Mode::Bypass => "bypassing permissions",
        }
    }

    /// Shift+Tab: default → accept edits → plan → default. Bypass (only from
    /// a flag or setting) steps back to default.
    pub fn next(self) -> Mode {
        match self {
            Mode::Default => Mode::AcceptEdits,
            Mode::AcceptEdits => Mode::Plan,
            Mode::Plan | Mode::Bypass => Mode::Default,
        }
    }
}

/// `Tool` or `Tool(specifier)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub tool: String,
    pub spec: Option<String>,
}

impl Rule {
    pub fn parse(text: &str) -> Option<Rule> {
        let text = text.trim();
        let (tool, spec) = match text.split_once('(') {
            Some((tool, rest)) => (tool, Some(rest.strip_suffix(')')?.trim().to_string())),
            None => (text, None),
        };
        if tool.is_empty()
            || !tool
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '*' || c == '-')
        {
            return None;
        }
        Some(Rule {
            tool: tool.to_string(),
            spec: spec.filter(|s| !s.is_empty() && s != "*"),
        })
    }
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.spec {
            Some(s) => write!(f, "{}({s})", self.tool),
            None => write!(f, "{}", self.tool),
        }
    }
}

/// Whether `rule` covers this call.
pub fn matches(rule: &Rule, tool: &str, input: &Value, cwd: &Path) -> bool {
    rule_matches(rule, tool, input, cwd, false)
}

/// An allow rule must hold for both the path as written and where it really
/// leads; a deny rule refuses when either one matches.
fn rule_matches(rule: &Rule, tool: &str, input: &Value, cwd: &Path, deny: bool) -> bool {
    if let Some(server) = rule.tool.strip_prefix("mcp__") {
        let server = server.trim_end_matches("__*");
        return match server.split_once("__") {
            Some(_) => rule.tool == tool,
            None => tool
                .strip_prefix("mcp__")
                .and_then(|t| t.strip_prefix(server))
                .is_some_and(|rest| rest.starts_with("__")),
        };
    }
    // Edit rules cover every tool that changes files.
    let same_tool = rule.tool == tool || (rule.tool == "Edit" && tool == "Write");
    if !same_tool {
        return false;
    }
    let Some(spec) = &rule.spec else {
        return true;
    };
    match tool {
        "Bash" => {
            let command = input["command"].as_str().unwrap_or("");
            let parts = command_parts(command);
            !parts.is_empty()
                && !unsafe_to_match(command)
                && parts.iter().all(|p| bash_matches(spec, p))
        }
        "Read" | "Edit" | "Write" => input["file_path"].as_str().is_some_and(|f| {
            let written = path_matches(spec, &normalize(f, cwd), cwd);
            let real = crate::sandbox::resolve(&cwd.join(f))
                .zip(crate::sandbox::resolve(cwd))
                .is_some_and(|(f, c)| path_matches(spec, &f, &c));
            if deny {
                written || real || denied_target(spec, &cwd.join(f))
            } else {
                written && real
            }
        }),
        "WebFetch" => match (
            spec.strip_prefix("domain:"),
            host(input["url"].as_str().unwrap_or("")),
        ) {
            (Some(d), Some(h)) => h == d || h.ends_with(&format!(".{d}")),
            _ => false,
        },
        _ => false,
    }
}

/// A command's parts, split at `&&`, `||`, `;`, `|`, `&` and new lines.
fn command_parts(command: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ';' | '\n' | '|' | '&' => {
                if matches!((c, chars.peek()), ('|', Some('|')) | ('&', Some('&'))) {
                    chars.next();
                }
                parts.push(String::new());
            }
            c => parts.last_mut().expect("never empty").push(c),
        }
    }
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Commands a prefix rule must never wave through: substitutions
/// (`$(…)`, backticks, `<(…)`, `${…}`) run other commands, and redirections
/// and here-documents read or write files. Such commands always ask.
fn unsafe_to_match(command: &str) -> bool {
    command.contains("$(")
        || command.contains("${")
        || command.contains('`')
        || command.contains('>')
        || command.contains('<')
}

/// One simple command as a deny rule sees it: the program (by file name)
/// and its arguments with quotes resolved, or why it cannot be read with
/// certainty before it runs.
type Part = Result<String, &'static str>;

/// A word of a command, and whether the shell may still change it when the
/// command runs (`$`, globs and braces outside single quotes).
struct Word {
    text: String,
    dynamic: bool,
    /// An unquoted expansion or glob: the shell may split it into several
    /// words or file names.
    split: bool,
}

/// Every simple command in `command`, nested ones included: `$(…)`,
/// backticks, `<(…)`, brackets and `"$(…)"` start commands of their own;
/// redirections and their targets are set aside; quotes and escapes are
/// resolved. This is not a shell parser; anything it cannot be sure of is
/// reported through `program` rather than guessed.
fn deny_parts(command: &str) -> Vec<Part> {
    struct Lexer {
        commands: Vec<Vec<Word>>,
        word: Word,
        in_word: bool,
        // The next word is a redirection's target, not part of the command.
        operand: bool,
    }
    impl Lexer {
        fn push(&mut self, c: char, dynamic: bool) {
            self.word.text.push(c);
            self.word.dynamic |= dynamic;
            self.in_word = true;
        }
        fn end_word(&mut self) {
            if !self.in_word {
                return;
            }
            let w = std::mem::replace(
                &mut self.word,
                Word {
                    text: String::new(),
                    dynamic: false,
                    split: false,
                },
            );
            self.in_word = false;
            if std::mem::take(&mut self.operand) {
                return;
            }
            self.commands.last_mut().expect("never empty").push(w);
        }
        fn end_command(&mut self) {
            self.end_word();
            self.operand = false;
            if self.commands.last().is_some_and(|c| !c.is_empty()) {
                self.commands.push(Vec::new());
            }
        }
    }
    let mut l = Lexer {
        commands: vec![Vec::new()],
        word: Word {
            text: String::new(),
            dynamic: false,
            split: false,
        },
        in_word: false,
        operand: false,
    };
    let mut quote: Option<char> = None;
    // `"$(…)"` and `` "`…`" ``: the closing character, and the quote to go
    // back to after it.
    let mut nested: Vec<(char, Option<char>)> = Vec::new();
    let mut it = command.chars().peekable();
    while let Some(c) = it.next() {
        if quote.is_none() && nested.last().is_some_and(|n| n.0 == c) {
            l.end_command();
            quote = nested.pop().and_then(|n| n.1);
            l.in_word = true;
            continue;
        }
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), c) => l.push(c, false),
            (Some('"'), '\\') => {
                if let Some(n) = it.next() {
                    l.push(n, false);
                }
            }
            (Some('"'), '`') => {
                l.push('`', true);
                l.end_command();
                nested.push(('`', quote));
                quote = None;
            }
            (Some('"'), '$') if it.peek() == Some(&'(') => {
                it.next();
                l.push('$', true);
                l.end_command();
                nested.push((')', quote));
                quote = None;
            }
            (Some(_), c) => l.push(c, c == '$'),
            (None, '\'' | '"') => {
                quote = Some(c);
                l.in_word = true;
            }
            (None, '\\') => {
                if let Some(n) = it.next().filter(|n| *n != '\n') {
                    l.push(n, false);
                }
            }
            (None, '<' | '>') => {
                if it.peek() == Some(&'(') {
                    it.next();
                    l.end_command();
                    continue;
                }
                // `2>`: the digits name a file descriptor.
                if l.in_word && !l.word.dynamic && l.word.text.chars().all(|d| d.is_ascii_digit()) {
                    l.word.text.clear();
                    l.in_word = false;
                } else {
                    l.end_word();
                }
                while it
                    .peek()
                    .is_some_and(|n| matches!(n, '<' | '>' | '&' | '|' | '-'))
                {
                    it.next();
                }
                l.operand = true;
            }
            (None, '&') if it.peek() == Some(&'>') => {
                l.end_word();
                while it.peek().is_some_and(|n| *n == '>') {
                    it.next();
                }
                l.operand = true;
            }
            (None, ';' | '&' | '|' | '\n' | '\r' | '(' | ')' | '`') => l.end_command(),
            (None, c) if c.is_whitespace() => l.end_word(),
            (None, c) => l.push(
                c,
                matches!(c, '$' | '{' | '}' | '*' | '?' | '[' | ']' | '~'),
            ),
        }
    }
    l.end_word();
    l.commands
        .iter()
        .filter_map(|words| program(words))
        .collect()
}

/// A command's words from its program on: past assignments, reserved words
/// such as `if` or `{`, and wrappers such as `env` or `sudo`, with the
/// program by its file name. An error when the program is not known before
/// the command runs, or runs other commands itself.
fn program(words: &[Word]) -> Option<Part> {
    const SKIP: [&str; 11] = [
        "{", "}", "!", "if", "then", "else", "elif", "do", "while", "until", "fi",
    ];
    const WRAPPERS: [&str; 9] = [
        "command", "builtin", "exec", "env", "nohup", "time", "sudo", "doas", "nice",
    ];
    // Programs that run other commands, or builtins that evaluate a
    // variable name's subscript (`a[$(…)]`) or rebind what a name runs.
    const INDIRECT: [&str; 37] = [
        "sh",
        "bash",
        "zsh",
        "dash",
        "ksh",
        "fish",
        "eval",
        "source",
        ".",
        "xargs",
        "parallel",
        "watch",
        "timeout",
        "su",
        "trap",
        "coproc",
        "fc",
        "history",
        "let",
        "declare",
        "typeset",
        "local",
        "readonly",
        "export",
        "read",
        "mapfile",
        "readarray",
        "getopts",
        "unset",
        "alias",
        "function",
        "select",
        "hash",
        "enable",
        "bind",
        "complete",
        "compgen",
    ];
    let name = |w: &str| w.rsplit(['/', '\\']).next().unwrap_or(w).to_string();
    let assignment = |w: &Word| {
        w.text.split_once('=').is_some_and(|(n, _)| {
            !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    let joined = |words: &[Word]| -> String {
        words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut i = 0;
    loop {
        while let Some(w) = words.get(i).filter(|w| {
            assignment(w)
                || (!w.dynamic || w.text == "{" || w.text == "}") && SKIP.contains(&w.text.as_str())
        }) {
            // After `env` an unquoted `FOO=$X` is split into more words.
            if w.split {
                return Some(Err("assigns a value the shell may split into more words"));
            }
            i += 1;
        }
        let w = words.get(i)?;
        if w.dynamic && w.text != "[" {
            return Some(Err("builds its program's name as it runs"));
        }
        let wrapper = name(&w.text);
        if !WRAPPERS.contains(&wrapper.as_str()) {
            break;
        }
        i += 1;
        // The few wrapper options that change nothing about what runs.
        while let Some(o) = words
            .get(i)
            .filter(|o| o.text.starts_with('-') || o.dynamic)
        {
            match (wrapper.as_str(), o.text.as_str()) {
                (_, _) if o.dynamic => {
                    return Some(Err("builds its program's name as it runs"));
                }
                (_, "--") => {
                    i += 1;
                    break;
                }
                // `command -v` looks a name up and runs nothing.
                ("command", "-v" | "-V") => return Some(Ok(joined(&words[i - 1..]))),
                ("time", "-p") | ("env", "-i") => i += 1,
                ("env", "-u") | ("nice", "-n") => {
                    if !words.get(i + 1).is_some_and(|v| !v.dynamic) {
                        return Some(Err("gives options to a wrapper such as env or sudo"));
                    }
                    i += 2;
                }
                _ => return Some(Err("gives options to a wrapper such as env or sudo")),
            }
        }
    }
    let program = name(&words[i].text);
    let rest = &words[i + 1..];
    let identifier = |t: &str| {
        !t.is_empty()
            && !t.starts_with(|c: char| c.is_ascii_digit())
            && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    // `export` and `read` with fixed names and values evaluate nothing.
    let fixed = rest.iter().all(|w| !w.dynamic);
    let safe_builtin = match program.as_str() {
        "export" => {
            fixed
                && rest
                    .iter()
                    .all(|w| identifier(w.text.split_once('=').map_or(&w.text, |(n, _)| n)))
        }
        "read" => {
            let mut ok = fixed;
            let mut k = 0;
            while ok && k < rest.len() {
                match rest[k].text.as_str() {
                    "-r" | "-s" | "-e" => k += 1,
                    "-p" | "-t" | "-n" | "-d" | "-u" => k += 2,
                    t => {
                        ok = identifier(t);
                        k += 1;
                    }
                }
            }
            ok
        }
        _ => false,
    };
    if safe_builtin {
        return Some(Ok(std::iter::once(program.clone())
            .chain(rest.iter().map(|w| w.text.clone()))
            .collect::<Vec<_>>()
            .join(" ")));
    }
    // `test`, `[` and `wait` read an expanded word as an option or a name
    // (`-v 'a[$(…)]'`); `printf` does so before its format string.
    let expands_into_options = match program.as_str() {
        "test" | "[" | "[[" | "wait" => rest
            .iter()
            .any(|w| w.dynamic && !matches!(w.text.as_str(), "]" | "]]")),
        "printf" => rest.first().is_some_and(|w| w.dynamic) || rest.iter().any(|w| w.split),
        _ => false,
    };
    if expands_into_options {
        return Some(Err(
            "passes an expansion that a builtin may read as an option",
        ));
    }
    let finds_and_runs = program == "find"
        && rest.iter().any(|w| {
            w.dynamic || matches!(w.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
        });
    // `printf -v name`, `test -v name`, `wait -p name` take a variable name.
    let names_a_variable = matches!(program.as_str(), "printf" | "test" | "[" | "[[" | "wait")
        && rest
            .iter()
            .any(|w| matches!(w.text.as_str(), "-v" | "-p" | "-R"));
    if INDIRECT.contains(&program.as_str()) || finds_and_runs || names_a_variable {
        return Some(Err("runs commands through another program"));
    }
    let words: Vec<&str> = std::iter::once(program.as_str())
        .chain(rest.iter().map(|w| w.text.as_str()))
        .collect();
    Some(Ok(words.join(" ")))
}

/// Why a command cannot be checked against Bash deny rules, if it cannot:
/// it must be plain shell (see `plain`), and every program in it known.
fn unclear(command: &str) -> Option<&'static str> {
    match plain(command, &mut |_| {}) {
        Err(why) => Some(why),
        Ok(commands) => commands
            .iter()
            .filter_map(|words| program(words))
            .find_map(Result::err),
    }
}

/// The simple commands of `command` when it is written in the plain shell
/// axio checks with certainty, otherwise why not. Plain shell is: words of
/// letters, digits and `_ . / : = , + @ % -`; globs and `~` in them;
/// `'single quotes'`; `"double quotes"` holding at most `$NAME`; `$NAME` and
/// `${NAME}`; `;`, `&`, `&&`, `||`, `|` and new lines; redirections to such
/// words (`>`, `>>`, `<`, `2>`, `&>`, `2>&1`); and `#` comments. Everything
/// else (here-documents, backslashes, `!`, brackets, `$(…)`, `$((…))`,
/// other expansions) is outside it.
fn plain(command: &str, inspect: &mut dyn FnMut(&Word)) -> Result<Vec<Vec<Word>>, &'static str> {
    const OUTSIDE: &str = "uses shell syntax axio does not check";
    let mut commands: Vec<Vec<Word>> = vec![Vec::new()];
    let mut word = Word {
        text: String::new(),
        dynamic: false,
        split: false,
    };
    let mut in_word = false;
    let mut operand = false;
    let mut it = command.chars().peekable();
    let mut end_word =
        |commands: &mut Vec<Vec<Word>>, word: &mut Word, in_word: &mut bool, operand: &mut bool| {
            if *in_word {
                let w = std::mem::replace(
                    word,
                    Word {
                        text: String::new(),
                        dynamic: false,
                        split: false,
                    },
                );
                inspect(&w);
                if !std::mem::take(operand) {
                    commands.last_mut().expect("never empty").push(w);
                }
                *in_word = false;
            }
        };
    // `$NAME` or `${NAME}`, after the `$`.
    fn variable(
        it: &mut std::iter::Peekable<std::str::Chars>,
        word: &mut Word,
        quoted: bool,
    ) -> bool {
        let braced = it.peek() == Some(&'{');
        if braced {
            it.next();
        }
        let mut name = String::new();
        while let Some(&c) = it
            .peek()
            .filter(|c| c.is_ascii_alphanumeric() || **c == '_')
        {
            name.push(c);
            it.next();
        }
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
            return false;
        }
        if braced && it.next() != Some('}') {
            return false;
        }
        word.text.push('$');
        word.text.push_str(&name);
        word.dynamic = true;
        word.split |= !quoted;
        true
    }
    while let Some(c) = it.next() {
        match c {
            ' ' | '\t' => end_word(&mut commands, &mut word, &mut in_word, &mut operand),
            '\n' | ';' | '|' | '&' => {
                if c == '&' && it.peek() == Some(&'>') {
                    it.next();
                    if it.peek() == Some(&'>') {
                        it.next();
                    }
                    end_word(&mut commands, &mut word, &mut in_word, &mut operand);
                    operand = true;
                    continue;
                }
                if (c == '|' || c == '&') && it.peek() == Some(&c) {
                    it.next();
                }
                // A redirection with nothing to redirect to.
                if operand && !in_word {
                    return Err(OUTSIDE);
                }
                end_word(&mut commands, &mut word, &mut in_word, &mut operand);
                if commands.last().is_some_and(|c| !c.is_empty()) {
                    commands.push(Vec::new());
                }
            }
            '>' | '<' => {
                if in_word && !word.dynamic && word.text.chars().all(|d| d.is_ascii_digit()) {
                    word.text.clear();
                    in_word = false;
                } else {
                    end_word(&mut commands, &mut word, &mut in_word, &mut operand);
                }
                if operand {
                    return Err(OUTSIDE);
                }
                match (c, it.peek()) {
                    ('>', Some('>')) => {
                        it.next();
                    }
                    ('>', Some('&')) => {
                        it.next();
                        if !it.next().is_some_and(|d| d.is_ascii_digit() || d == '-') {
                            return Err(OUTSIDE);
                        }
                        continue;
                    }
                    (_, Some('<' | '>' | '(' | '&' | '|')) => return Err(OUTSIDE),
                    _ => {}
                }
                operand = true;
            }
            '#' if !in_word => {
                while it.peek().is_some_and(|c| *c != '\n') {
                    it.next();
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match it.next() {
                        Some('\'') => break,
                        Some(c) => word.text.push(c),
                        None => return Err(OUTSIDE),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match it.next() {
                        Some('"') => break,
                        Some('$') => {
                            if !variable(&mut it, &mut word, true) {
                                return Err(OUTSIDE);
                            }
                        }
                        Some('`' | '\\' | '!') | None => return Err(OUTSIDE),
                        Some(c) => word.text.push(c),
                    }
                }
            }
            '$' => {
                in_word = true;
                if !variable(&mut it, &mut word, false) {
                    return Err(OUTSIDE);
                }
            }
            '*' | '?' | '[' | ']' | '~' => {
                in_word = true;
                word.text.push(c);
                word.dynamic = true;
                word.split |= c != '~';
            }
            // Outside quotes a backslash keeps the next character as it is;
            // before a new line it joins lines, which is not plain.
            '\\' => match it.next() {
                Some(n) if n != '\n' => {
                    in_word = true;
                    word.text.push(n);
                }
                _ => return Err(OUTSIDE),
            },
            c if c.is_ascii_alphanumeric() || "_./:=,+@%-".contains(c) => {
                in_word = true;
                word.text.push(c);
            }
            c if c.is_alphabetic() => {
                in_word = true;
                word.text.push(c);
            }
            _ => return Err(OUTSIDE),
        }
    }
    if operand && !in_word {
        return Err(OUTSIDE);
    }
    end_word(&mut commands, &mut word, &mut in_word, &mut operand);
    Ok(commands)
}

/// `git log:*` is the prefix `git log` (as a whole word); anything else
/// must match exactly.
fn bash_matches(spec: &str, part: &str) -> bool {
    match spec.strip_suffix(":*") {
        Some(prefix) => {
            part == prefix
                || part
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        }
        None => part == spec,
    }
}

fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = host.split(':').next()?;
    (!host.is_empty()).then(|| host.to_lowercase())
}

/// `path` made absolute against `cwd`, with `.` and `..` worked out.
fn normalize(path: &str, cwd: &Path) -> PathBuf {
    normalize_path(&cwd.join(path))
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// What a deny rule must also catch for an existing file: an unanchored
/// pattern (`secret`, `*.pem`) matching the name a symlink leads to, even
/// outside the working directory, and any file with more than one hard link,
/// whose other names the rule cannot see.
fn denied_target(spec: &str, path: &Path) -> bool {
    let unanchored = !(spec.starts_with('/') || spec.trim_start_matches('/').contains('/'));
    let named = unanchored
        && crate::sandbox::resolve(path)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .is_some_and(|n| wild(spec, &n));
    #[cfg(unix)]
    let linked = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.nlink() > 1)
    };
    #[cfg(not(unix))]
    let linked = false;
    // A symlink to nothing yet: writing through it creates a file the rule
    // cannot name in advance.
    let dangling = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
        && std::fs::metadata(path).is_err();
    named || linked || dangling
}

/// `.gitignore`-style: `/x` is from the working directory, a pattern with a
/// slash is relative to it, and one without a slash matches at any depth.
fn path_matches(spec: &str, full: &Path, cwd: &Path) -> bool {
    let Ok(rel) = full.strip_prefix(cwd) else {
        return false;
    };
    let rel: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let anchored = spec.starts_with('/') || spec.trim_start_matches('/').contains('/');
    let pat: Vec<&str> = spec.trim_start_matches('/').split('/').collect();
    if anchored {
        glob(&pat, &rel)
    } else {
        rel.last().is_some_and(|name| wild(pat[0], name))
    }
}

/// Path segments against pattern segments, where `**` is any number of them.
fn glob(pat: &[&str], path: &[String]) -> bool {
    match pat.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|i| glob(rest, &path[i..])),
        Some((p, rest)) => path
            .split_first()
            .is_some_and(|(s, tail)| wild(p, s) && glob(rest, tail)),
    }
}

/// One segment: `*` is any run of characters, `?` any one.
fn wild(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    fn go(p: &[char], s: &[char]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some(('*', rest)) => (0..=s.len()).any(|i| go(rest, &s[i..])),
            Some(('?', rest)) => !s.is_empty() && go(rest, &s[1..]),
            Some((c, rest)) => s.first() == Some(c) && go(rest, &s[1..]),
        }
    }
    go(&p, &s)
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow,
    Deny(String),
    /// Ask the user `question`; `rule` is what "don't ask again" would save.
    Ask {
        question: String,
        rule: Option<Rule>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Permissions {
    pub mode: Mode,
    pub allow: Vec<Rule>,
    pub deny: Vec<Rule>,
}

impl Permissions {
    pub fn decide(&self, tool: &str, input: &Value, cwd: &Path) -> Verdict {
        let protected = match tool {
            "Write" | "Edit" => input["file_path"]
                .as_str()
                .is_some_and(|p| crate::sandbox::dispatch_protected(&cwd.join(p))),
            "Bash" => check_dispatch_bash(input["command"].as_str().unwrap_or(""), cwd).is_err(),
            _ => false,
        };
        if protected {
            return Verdict::Deny(DISPATCH_DENIED.into());
        }
        if let Some(r) = self.deny.iter().find(|r| denies(r, tool, input, cwd)) {
            return Verdict::Deny(format!(
                concat!(tool_status_text!(DENY_RULE_PREFIX), "{}"),
                r
            ));
        }
        if matches!(
            tool,
            "Read" | "Grep" | "Glob" | "TodoWrite" | "TaskStop" | "Agent"
        ) {
            return Verdict::Allow;
        }
        let changes = matches!(tool, "Write" | "Edit" | "Bash");
        if self.mode == Mode::Plan && changes {
            return Verdict::Deny(PLAN_MODE_DENIAL.into());
        }
        if tool == "Edit"
            && input.get("edits").is_some()
            && let Err(why) = crate::tools::edit_batch_path(cwd, input)
        {
            return Verdict::Deny(why);
        }
        // Deny rules hold in every mode, so a command they cannot be checked
        // against asks first, even when bypassing permissions.
        let command = input["command"].as_str().unwrap_or("");
        if tool == "Bash"
            && self
                .deny
                .iter()
                .any(|r| r.tool == "Bash" && r.spec.is_some())
            && let Some(why) = unclear(command)
        {
            let shown: String = crate::text::without_cd(command, cwd)
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(120)
                .collect();
            return Verdict::Ask {
                question: format!(
                    "Run `{shown}`? It {why}, so axio cannot check it against your Bash deny rules"
                ),
                rule: None,
            };
        }
        match self.mode {
            Mode::Bypass => return Verdict::Allow,
            Mode::AcceptEdits if matches!(tool, "Write" | "Edit") => return Verdict::Allow,
            _ => {}
        }
        if self.allows(tool, input, cwd) {
            return Verdict::Allow;
        }
        let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
        let first_line = |t: &str| -> String {
            let line = t.lines().next().unwrap_or("");
            if line.chars().count() > 120 {
                format!("{}…", line.chars().take(119).collect::<String>())
            } else if t.lines().count() > 1 {
                format!("{line} …")
            } else {
                line.to_string()
            }
        };
        let (question, rule) = match tool {
            "Bash" => {
                let command = s("command");
                let parts = command_parts(&command);
                let rule = (parts.len() == 1 && !unsafe_to_match(&command))
                    .then(|| {
                        let mut words = parts[0].split_whitespace();
                        let first = words.next()?;
                        let prefix = match words.next() {
                            Some(w)
                                if w.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                                    && !w.starts_with('-') =>
                            {
                                format!("{first} {w}")
                            }
                            _ => first.to_string(),
                        };
                        Some(Rule {
                            tool: "Bash".into(),
                            spec: Some(format!("{prefix}:*")),
                        })
                    })
                    .flatten();
                let shown = crate::text::without_cd(&command, cwd);
                (format!("Run `{}`?", first_line(shown)), rule)
            }
            "Write" | "Edit" => (
                // From the working directory when the file is in it; a
                // file anywhere else keeps its whole path.
                format!(
                    "{} {}?",
                    tool,
                    Path::new(&s("file_path"))
                        .strip_prefix(cwd)
                        .ok()
                        .filter(|rel| !rel.as_os_str().is_empty())
                        .map_or_else(|| s("file_path"), |rel| rel.display().to_string())
                ),
                Some(Rule {
                    tool: "Edit".into(),
                    spec: None,
                }),
            ),
            "WebFetch" => {
                let url = s("url");
                let rule = host(&url).map(|h| Rule {
                    tool: "WebFetch".into(),
                    spec: Some(format!("domain:{h}")),
                });
                (format!("Fetch {url}?"), rule)
            }
            t => {
                let shown = t
                    .strip_prefix("mcp__")
                    .and_then(|r| r.split_once("__"))
                    .map_or(t.to_string(), |(server, name)| format!("{server} · {name}"));
                (
                    format!("Use {shown}?"),
                    Some(Rule {
                        tool: t.into(),
                        spec: None,
                    }),
                )
            }
        };
        Verdict::Ask { question, rule }
    }
}

impl Permissions {
    /// Every part of a command must be covered, each by any allow rule.
    pub fn allows(&self, tool: &str, input: &Value, cwd: &Path) -> bool {
        if tool != "Bash" {
            return self.allow.iter().any(|r| matches(r, tool, input, cwd));
        }
        let command = input["command"].as_str().unwrap_or("");
        if self
            .allow
            .iter()
            .any(|r| r.tool == "Bash" && r.spec.is_none())
        {
            return true;
        }
        let parts = command_parts(command);
        !parts.is_empty()
            && !unsafe_to_match(command)
            && parts.iter().all(|p| {
                self.allow.iter().any(|r| {
                    r.tool == "Bash" && r.spec.as_deref().is_some_and(|spec| bash_matches(spec, p))
                })
            })
    }
}

pub(crate) const DISPATCH_DENIED: &str = "Axio dispatch state is protected from tool writes";

pub(crate) fn check_dispatch_bash(command: &str, cwd: &Path) -> Result<(), &'static str> {
    let user = ["USER", "LOGNAME", "USERNAME"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()));
    check_dispatch_bash_paths(
        command,
        cwd,
        &crate::context::home().join("dispatch"),
        crate::context::user_home().as_deref(),
        user.as_deref(),
    )
}

fn check_dispatch_bash_paths(
    command: &str,
    cwd: &Path,
    dispatch: &Path,
    home: Option<&Path>,
    user: Option<&str>,
) -> Result<(), &'static str> {
    let mut denied = false;
    // Use the same literal words and redirections as the Bash deny checker.
    // A general shell command needs the full profile's sandbox.
    let _ = plain(command, &mut |word| {
        if denied || word.text.is_empty() {
            return;
        }
        let tilde = word
            .text
            .strip_prefix('~')
            .and_then(|text| text.split_once('/'));
        if tilde.is_some_and(|(name, _)| !name.is_empty() && Some(name) == user) {
            // Bash may get a named home from the account database rather than HOME.
            denied = true;
            return;
        }
        // The scanner represents both $HOME and its braced form as $HOME.
        let home_tail = tilde
            .map(|(_, tail)| tail)
            .or_else(|| word.text.strip_prefix("$HOME/"));
        let candidate = if let Some(tail) = home_tail {
            home.map(|dir| dir.join(tail.trim_start_matches('/')))
        } else {
            (!word.dynamic).then(|| cwd.join(&word.text))
        };
        denied = candidate.is_some_and(|path| crate::sandbox::is_dispatch_path(&path, dispatch));
    });
    if denied { Err(DISPATCH_DENIED) } else { Ok(()) }
}

/// A deny rule refuses a command if it covers any part of it.
fn denies(rule: &Rule, tool: &str, input: &Value, cwd: &Path) -> bool {
    if tool == "Bash"
        && rule.tool == "Bash"
        && let Some(spec) = &rule.spec
    {
        let command = input["command"].as_str().unwrap_or("");
        return command_parts(command)
            .into_iter()
            .chain(deny_parts(command).into_iter().flatten())
            .any(|p| bash_matches(spec, &p));
    }
    rule_matches(rule, tool, input, cwd, true)
}

/// Rules saved with "Yes, always in this project", kept in the user's own
/// `permissions.json` rather than the repository, so a cloned project cannot
/// grant itself permissions.
pub fn project_rules(home: &Path, root: &Path) -> Vec<Rule> {
    // A path that isn't UTF-8 has no exact key: its lossy form is shared
    // with other paths, so it gets no project rules at all.
    let Some(key) = root.to_str() else {
        return Vec::new();
    };
    let doc: Value = std::fs::read_to_string(home.join("permissions.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    doc["projects"][key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| Rule::parse(v.as_str()?))
        .collect()
}

pub fn save_project_rule(home: &Path, root: &Path, rule: &Rule) -> Result<(), String> {
    let Some(key) = root.to_str() else {
        return Err(format!(
            "{} is not valid UTF-8, so a rule for it can't be kept apart from other projects",
            root.display()
        ));
    };
    let path = home.join("permissions.json");
    // A file that is there but doesn't read is someone's saved rules with a
    // typo in them: writing over it would lose every rule, so say so instead.
    let mut doc: Value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            format!(
                "{} does not parse ({e}); fix it and the rule will be saved",
                path.display()
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({"projects": {}}),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    // Valid JSON of another shape is still someone's file: indexing it to
    // add a rule would abort, and replacing it would lose what is there.
    if !doc.is_object() {
        return Err(format!(
            "{} is not a JSON object; fix it and the rule will be saved",
            path.display()
        ));
    }
    if !doc["projects"].is_object() {
        doc["projects"] = serde_json::json!({});
    }
    let list = doc["projects"][key].as_array().cloned().unwrap_or_default();
    let text = rule.to_string();
    if !list.iter().any(|v| v.as_str() == Some(&text)) {
        let mut list = list;
        list.push(Value::String(text));
        doc["projects"][key] = Value::Array(list);
    }
    crate::private::dir(home).map_err(|e| e.to_string())?;
    crate::private::write(&path, format!("{doc:#}\n").as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rule(s: &str) -> Rule {
        Rule::parse(s).unwrap()
    }

    fn cwd() -> PathBuf {
        PathBuf::from("/work/app")
    }

    fn bash(c: &str) -> Value {
        json!({"command": c})
    }

    #[test]
    fn dispatch_bash_checks_home_forms_in_redirects_and_arguments() {
        let home = std::env::temp_dir().join("axio-dispatch-home-policy-fixture");
        let protected = home.join(".axio/agent/dispatch");
        for base in ["~", "$HOME", "${HOME}"] {
            let word = format!("{base}/.axio/agent/dispatch/jobs.json");
            for command in [
                format!("printf x > {word}"),
                format!("cp fixture.txt {word}"),
                format!("tee {word}"),
                format!("mv backup {word}"),
                format!("ln -f fixture.txt {word}"),
            ] {
                assert!(
                    check_dispatch_bash_paths(
                        &command,
                        Path::new("."),
                        &protected,
                        Some(&home),
                        None
                    )
                    .is_err(),
                    "{command}"
                );
            }
        }
    }

    #[test]
    fn dispatch_bash_checks_named_tilde_paths() {
        let home = std::env::temp_dir().join("axio-dispatch-named-home-fixture");
        let protected = home.join(".axio/agent/dispatch");
        for command in [
            "mv backup ~fixture-user/.axio/agent/dispatch/jobs.json",
            "ln -f fixture.txt ~fixture-user/.axio/agent/dispatch/jobs.json",
            "tee ~current-user/elsewhere",
        ] {
            assert!(
                check_dispatch_bash_paths(
                    command,
                    Path::new("."),
                    &protected,
                    Some(&home),
                    Some("current-user")
                )
                .is_err(),
                "{command}"
            );
        }
    }

    #[test]
    fn built_in_dispatch_deny_holds_in_bypass_mode() {
        let home = crate::context::home();
        let cwd = std::env::current_dir().unwrap();
        let protected = std::path::absolute(home.join("dispatch/jobs.json")).unwrap();
        let policy = Permissions {
            mode: Mode::Bypass,
            ..Permissions::default()
        };
        for tool in ["Write", "Edit"] {
            assert!(matches!(
                policy.decide(tool, &json!({"file_path": protected}), &cwd),
                Verdict::Deny(_)
            ));
        }
        let command = format!("printf fixture > '{}'", protected.display());
        assert!(matches!(
            policy.decide("Bash", &bash(&command), &cwd),
            Verdict::Deny(_)
        ));
        assert_eq!(
            policy.decide(
                "Write",
                &json!({"file_path": home.join("notes.json")}),
                &cwd
            ),
            Verdict::Allow
        );
        assert_eq!(
            policy.decide("Bash", &bash("printf fixture"), &cwd),
            Verdict::Allow
        );
    }

    #[test]
    fn modes_parse_name_and_cycle() {
        for (s, m) in [
            ("default", Mode::Default),
            ("acceptEdits", Mode::AcceptEdits),
            ("plan", Mode::Plan),
            ("bypassPermissions", Mode::Bypass),
        ] {
            assert_eq!(Mode::parse(s), Some(m));
            assert_eq!(m.name(), s);
        }
        assert_eq!(Mode::parse("yolo"), None);
        assert_eq!(Mode::Default.next(), Mode::AcceptEdits);
        assert_eq!(Mode::AcceptEdits.next(), Mode::Plan);
        assert_eq!(Mode::Plan.next(), Mode::Default);
        assert_eq!(Mode::Bypass.next(), Mode::Default);
        assert_eq!(Mode::Default.label(), "");
        assert_eq!(Mode::AcceptEdits.label(), "accept edits");
    }

    #[test]
    fn rules_parse_and_print() {
        assert_eq!(
            rule("Bash"),
            Rule {
                tool: "Bash".into(),
                spec: None
            }
        );
        assert_eq!(rule("Bash(git log:*)").spec.as_deref(), Some("git log:*"));
        assert_eq!(rule("Bash(git log:*)").to_string(), "Bash(git log:*)");
        assert_eq!(Rule::parse("Bash(unclosed"), None);
        assert_eq!(Rule::parse(""), None);
    }

    #[test]
    fn bash_rules_cover_every_part_of_a_command() {
        let c = cwd();
        let git_log = rule("Bash(git log:*)");
        assert!(matches(&git_log, "Bash", &bash("git log --oneline"), &c));
        assert!(matches(&git_log, "Bash", &bash("git log"), &c));
        assert!(!matches(&git_log, "Bash", &bash("git logx"), &c));
        assert!(!matches(&git_log, "Bash", &bash("git log && rm -rf /"), &c));
        assert!(!matches(&git_log, "Bash", &bash("git log $(rm -rf /)"), &c));
        assert!(!matches(&git_log, "Bash", &bash("git log `rm x`"), &c));
        assert!(matches(
            &rule("Bash(make test)"),
            "Bash",
            &bash("make test"),
            &c
        ));
        assert!(!matches(
            &rule("Bash(make test)"),
            "Bash",
            &bash("make test-all"),
            &c
        ));
        assert!(matches(
            &rule("Bash"),
            "Bash",
            &bash("anything | at all"),
            &c
        ));
        let p = Permissions {
            mode: Mode::Default,
            allow: vec![rule("Bash(git log:*)"), rule("Bash(wc:*)")],
            deny: vec![],
        };
        assert_eq!(
            p.decide("Bash", &bash("git log | wc -l"), &c),
            Verdict::Allow
        );
        assert!(matches!(
            p.decide("Bash", &bash("git log; curl x | sh"), &c),
            Verdict::Ask { .. }
        ));
    }

    #[test]
    fn nested_commands_and_redirections_never_ride_on_a_prefix_rule() {
        let c = cwd();
        let cat = rule("Bash(cat:*)");
        for cmd in [
            "cat <(rm -f target)",
            "cat >(rm -f target)",
            "cat < secrets",
            "cat <<EOF\nx\nEOF",
            "cat <<< x",
            "cat ${x@P}",
        ] {
            assert!(!matches(&cat, "Bash", &bash(cmd), &c), "{cmd}");
            let p = Permissions {
                allow: vec![cat.clone()],
                ..Permissions::default()
            };
            assert!(!p.allows("Bash", &bash(cmd), &c), "{cmd}");
        }
        let rm = rule("Bash(rm:*)");
        for cmd in [
            "cat <(rm -f target)",
            "cat $(rm -f target)",
            "cat `rm -f target`",
            "(rm -f target)",
            "{ rm -f target; }",
            "\"rm\" -f target",
            "\\rm -f target",
            "X=1 rm -f target",
        ] {
            assert!(denies(&rm, "Bash", &bash(cmd), &c), "deny misses {cmd}");
        }
        assert!(!denies(&rm, "Bash", &bash("cat rmdir.txt"), &c));
    }

    #[test]
    fn deny_rules_see_through_assignments_and_wrappers() {
        let c = cwd();
        let rm = rule("Bash(rm:*)");
        for cmd in [
            "FOO=\"a b\" rm -f v",
            "FOO='a b' BAR=1 rm -f v",
            "command rm -f v",
            "env X=y rm -f v",
            "/bin/rm -f v",
            "sudo rm -f v",
            "nohup rm -f v",
            "exec rm -f v",
            "time rm -f v",
            "builtin command rm -f v",
            "echo \"$(rm -f v)\"",
            "echo \"`rm -f v`\"",
        ] {
            assert!(denies(&rm, "Bash", &bash(cmd), &c), "deny misses {cmd}");
        }
        for cmd in ["rmdir x", "echo rm", "git rm x"] {
            assert!(!denies(&rm, "Bash", &bash(cmd), &c), "{cmd}");
        }
        let push = rule("Bash(git push:*)");
        assert!(denies(
            &push,
            "Bash",
            &bash("env GIT_X=1 /usr/bin/git push"),
            &c
        ));
    }

    #[test]
    fn commands_a_deny_rule_cannot_read_ask_first() {
        let c = cwd();
        let p = Permissions {
            mode: Mode::Bypass,
            deny: vec![rule("Bash(rm:*)")],
            ..Permissions::default()
        };
        let verdict = |cmd: &str| p.decide("Bash", &bash(cmd), &c);
        for cmd in [
            "$'rm' x",
            "$\"rm\" x",
            "{rm,x}",
            "/tmp/fakebin/r? x",
            "$(echo rm) x",
            "env -S 'rm x'",
            "exec -a name rm x",
            "command -p rm x",
            "sudo -n rm x",
            "/usr/bin/time -o t rm x",
            "bash -c 'rm x'",
            "sh -c 'rm x'",
            "eval rm x",
            "xargs rm < list",
            "find . -exec rm {} ;",
            "source script.sh",
        ] {
            assert!(
                matches!(verdict(cmd), Verdict::Ask { rule: None, .. }),
                "{cmd}: {:?}",
                verdict(cmd)
            );
        }
        for cmd in [
            ">out rm x",
            "&>out rm x",
            "2>&1 rm x",
            "rm x 2>/dev/null",
            "if rm x; then :; fi",
            "env -i rm x",
            "time -p rm x",
            "x=1; rm v",
            "f(){ rm \"$@\"; }; f x",
            "echo a |& rm v",
            "echo \"$(echo \"$(rm v)\")\"",
        ] {
            assert!(
                matches!(verdict(cmd), Verdict::Deny(_)),
                "{cmd}: {:?}",
                verdict(cmd)
            );
        }
        for cmd in [
            "echo hi > rm",
            "echo hi 2>rm",
            "echo hi &>rm",
            "cat < rm",
            "git status",
            "find . -name '*.rs'",
            "cargo test 2>&1 | tail -5",
            "for f in *.rs; do wc -l $f; done",
        ] {
            assert_eq!(verdict(cmd), Verdict::Allow, "{cmd}");
        }
        let open = Permissions {
            mode: Mode::Bypass,
            ..Permissions::default()
        };
        assert_eq!(
            open.decide("Bash", &bash("bash -c 'x'"), &c),
            Verdict::Allow,
            "no deny rules, no questions"
        );
    }

    #[test]
    fn with_deny_rules_bypass_runs_only_plain_shell() {
        let c = cwd();
        let p = Permissions {
            mode: Mode::Bypass,
            deny: vec![rule("Bash(rm:*)")],
            ..Permissions::default()
        };
        let verdict = |cmd: &str| p.decide("Bash", &bash(cmd), &c);
        for cmd in [
            "\"r\\\nm\" victim",
            "cat <<-EOF\n\t'\n\tEOF\nexec rm victim",
            "coproc rm victim",
            "trap 'rm victim' EXIT; true",
            "set -H; history -s 'rm victim'; !!",
            "x='a[$(rm victim)]'; (( x ))",
            "op=-exec; find . \"$op\" rm {} \\;",
            "function f { rm victim; }; f",
            "declare -i x; x='a[$(rm v)]'",
            "read 'a[$(rm v)]' < f",
            "unset 'a[$(rm v)]'",
            "printf -v 'a[$(rm v)]' x",
            "[ -v 'a[$(rm v)]' ]",
            "hash -p /bin/rm safe; safe v",
            "echo $[1+1]",
            "echo \"${x@P}\"",
            "ls\u{a0}-la",
            "a[0]=x",
            "X='x rm victim'; env FOO=$X",
            "OP=-v; printf $OP 'a[$(rm victim)]' x",
            "N='5 rm'; nice -n $N victim",
            "[ $X = y ]",
            "test $X",
            "command -p rm v",
            "export 'a[$(rm v)]'",
            "read $X",
            "echo a\\\nb",
            "[ -f \"$HOME/x\" ]",
            "printf \"$F\" x",
        ] {
            assert!(
                !matches!(verdict(cmd), Verdict::Allow),
                "{cmd:?} ran without asking"
            );
        }
        for cmd in [
            "[ -f Cargo.toml ]",
            "git status",
            "cargo test 2>&1 | tail -5",
            "find . -name '*.rs'",
            "for f in *.rs; do wc -l $f; done",
            "echo \"$HOME/x\" ${HOME}",
            "ls ~/x src/*.rs",
            "grep -E 'a|b' src/*.rs",
            "sed -e 's/a/{b}/' f > out.txt",
            "npm run build && npm test || echo failed",
            "echo hi >> log 2>/dev/null; cat < log",
            "printf '%s\\n' x # comment",
            "command -v cargo",
            "time -p cargo test",
            "env -u RUST_LOG cargo test",
            "env -i PATH=/usr/bin cargo test",
            "nice -n 5 cargo build",
            "export RUST_LOG=debug",
            "read -r line < f",
            "echo foo\\ bar",
            "FOO=\"$HOME\" cargo test",
        ] {
            assert_eq!(verdict(cmd), Verdict::Allow, "{cmd:?}");
        }
    }

    /// Differential check against the real bash: random command lines from
    /// tricky pieces, run with a fake `rm` on the PATH. A line that `decide`
    /// allows under `Bash(rm:*)` must never run `rm`. Slow; run with
    /// `cargo test -- --ignored allowed_lines_never_run_a_denied_program`.
    #[test]
    #[ignore]
    #[cfg(unix)]
    fn allowed_lines_never_run_a_denied_program() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("axio-deny-fuzz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let marker = dir.join("ran");
        let fake = bin.join("rm");
        std::fs::write(&fake, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        for f in ["-v", "rm", "x", "a[$(rm v)]"] {
            std::fs::write(work.join(f), "").unwrap();
        }
        let p = Permissions {
            mode: Mode::Bypass,
            deny: vec![rule("Bash(rm:*)")],
            ..Permissions::default()
        };
        // Well-formed lines: simple commands of optional assignments, an
        // optional wrapper and its options, a program and its arguments.
        const ASSIGN: [&str; 4] = ["FOO=$X", "FOO=\"$X\"", "a=b", "FOO=x"];
        const WRAP: [&[&str]; 10] = [
            &["env"],
            &["env", "-i"],
            &["env", "-u", "Y"],
            &["command"],
            &["exec"],
            &["time"],
            &["time", "-p"],
            &["nice", "-n", "5"],
            &["nohup"],
            &["env", "--"],
        ];
        const PROGRAM: [&str; 16] = [
            "rm", "r\\m", "'rm'", "printf", "test", "[", "echo", "true", "read", "export", "find",
            "$X", "\"$X\"", "${X}", "*", "?",
        ];
        const ARG: [&str; 16] = [
            "$X",
            "\"$X\"",
            "${X}",
            "-v",
            "x",
            "victim",
            "*",
            "?",
            "~",
            "--",
            "'a[$(rm v)]'",
            "FOO=$X",
            ">f",
            "2>&1",
            "<x",
            "]",
        ];
        const JOIN: [&str; 4] = [" ; ", " && ", " || ", " | "];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let rounds: usize = std::env::var("AXIO_FUZZ_ROUNDS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(3000);
        let mut allowed = 0;
        for _ in 0..rounds {
            let mut line = String::new();
            for c in 0..1 + next(2) {
                if c > 0 {
                    line.push_str(JOIN[next(4)]);
                }
                let mut words: Vec<&str> = Vec::new();
                for _ in 0..next(2) {
                    words.push(ASSIGN[next(4)]);
                }
                if next(2) == 0 {
                    words.extend(WRAP[next(10)]);
                    for _ in 0..next(2) {
                        words.push(ASSIGN[next(4)]);
                    }
                }
                words.push(PROGRAM[next(16)]);
                for _ in 0..next(4) {
                    words.push(ARG[next(16)]);
                }
                line.push_str(&words.join(" "));
            }
            if p.decide("Bash", &bash(&line), &work) != Verdict::Allow {
                continue;
            }
            allowed += 1;
            for x in ["x rm victim", "-v", "rm", "a[$(rm v)]", "*"] {
                let _ = std::fs::remove_file(&marker);
                let path = format!(
                    "{}:{}",
                    bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                );
                let _ = std::process::Command::new("bash")
                    .arg("-c")
                    .arg(&line)
                    .current_dir(&work)
                    .env("PATH", path)
                    .env("X", x)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                assert!(!marker.exists(), "allowed {line:?} ran rm with X={x:?}");
            }
        }
        eprintln!("{allowed} of {rounds} lines allowed and checked");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deny_path_rules_see_link_targets_and_hard_links() {
        let dir = std::env::temp_dir().join(format!("axio-perm-deny-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (proj, outside) = (dir.join("proj"), dir.join("outside"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "s").unwrap();
        std::fs::write(proj.join("secret"), "s").unwrap();
        let write = |f: &str| json!({"file_path": f, "content": "x"});
        let deny = rule("Edit(secret)");
        assert!(denies(&deny, "Write", &write("secret"), &proj));
        assert!(!denies(&deny, "Write", &write("other"), &proj));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret"), proj.join("alias")).unwrap();
            assert!(
                denies(&deny, "Write", &write("alias"), &proj),
                "symlink to a denied name"
            );
            std::os::unix::fs::symlink(outside.join("missing-secret"), proj.join("dangling"))
                .unwrap();
            assert!(
                denies(&deny, "Write", &write("dangling"), &proj),
                "dangling symlink"
            );
            std::fs::hard_link(proj.join("secret"), proj.join("hard")).unwrap();
            assert!(
                denies(&deny, "Write", &write("hard"), &proj),
                "hard link to a denied file"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_rules_judge_where_a_symlink_leads() {
        let dir = std::env::temp_dir().join(format!("axio-perm-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (proj, outside) = (dir.join("proj"), dir.join("outside"));
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, proj.join("src/link")).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&outside, proj.join("src/link")).is_err() {
            return; // creating symlinks needs developer mode on Windows
        }
        let write = |f: &str| json!({"file_path": f, "content": "x"});
        let src = rule("Edit(src/**)");
        assert!(matches(&src, "Write", &write("src/a.rs"), &proj));
        assert!(!matches(
            &src,
            "Write",
            &write("src/link/secret.txt"),
            &proj
        ));
        assert!(!matches(
            &src,
            "Write",
            &write("src/new/../../../outside/x"),
            &proj
        ));
        let deny = rule("Edit(/outside/**)");
        let root = dir.clone();
        assert!(denies(&deny, "Write", &write("proj/src/link/x"), &root));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_domain_and_mcp_rules() {
        let c = cwd();
        let src = rule("Edit(src/**)");
        assert!(matches(
            &src,
            "Edit",
            &json!({"file_path": "src/a/b.rs"}),
            &c
        ));
        assert!(matches(
            &src,
            "Write",
            &json!({"file_path": "/work/app/src/x.rs"}),
            &c
        ));
        assert!(!matches(
            &src,
            "Edit",
            &json!({"file_path": "tests/a.rs"}),
            &c
        ));
        assert!(!matches(
            &src,
            "Edit",
            &json!({"file_path": "src/../../etc/passwd"}),
            &c
        ));
        assert!(matches(
            &rule("Edit(*.md)"),
            "Edit",
            &json!({"file_path": "README.md"}),
            &c
        ));
        assert!(
            matches(
                &rule("Edit(*.md)"),
                "Edit",
                &json!({"file_path": "docs/a.md"}),
                &c
            ),
            "like .gitignore, a pattern without a slash matches at any depth"
        );
        assert!(!matches(
            &rule("Edit(/src/*.rs)"),
            "Edit",
            &json!({"file_path": "src/a/b.rs"}),
            &c
        ));
        assert!(!matches(
            &rule("Bash(git log:*)"),
            "Bash",
            &bash("git log > /etc/x"),
            &c
        ));
        assert!(matches(
            &rule("Edit"),
            "Write",
            &json!({"file_path": "x"}),
            &c
        ));
        let docs = rule("WebFetch(domain:docs.rs)");
        assert!(matches(
            &docs,
            "WebFetch",
            &json!({"url": "https://docs.rs/x"}),
            &c
        ));
        assert!(matches(
            &docs,
            "WebFetch",
            &json!({"url": "https://www.docs.rs/"}),
            &c
        ));
        assert!(!matches(
            &docs,
            "WebFetch",
            &json!({"url": "https://evildocs.rs/"}),
            &c
        ));
        assert!(matches(
            &rule("mcp__mobbin"),
            "mcp__mobbin__search",
            &json!({}),
            &c
        ));
        assert!(matches(
            &rule("mcp__mobbin__*"),
            "mcp__mobbin__search",
            &json!({}),
            &c
        ));
        assert!(matches(
            &rule("mcp__mobbin__search"),
            "mcp__mobbin__search",
            &json!({}),
            &c
        ));
        assert!(!matches(
            &rule("mcp__mobbin"),
            "mcp__mobbinx__search",
            &json!({}),
            &c
        ));
    }

    #[test]
    fn a_question_leaves_out_a_cd_into_the_working_directory() {
        let c = cwd();
        let command = format!("cd {} && python3 -m unittest", c.display());
        let Verdict::Ask { question, .. } =
            Permissions::default().decide("Bash", &bash(&command), &c)
        else {
            panic!("default mode asks")
        };
        assert_eq!(question, "Run `python3 -m unittest`?");
        let elsewhere = "cd /elsewhere && ls";
        let Verdict::Ask { question, .. } =
            Permissions::default().decide("Bash", &bash(elsewhere), &c)
        else {
            panic!("default mode asks")
        };
        assert_eq!(question, format!("Run `{elsewhere}`?"));
    }

    #[test]
    fn a_question_names_a_file_from_the_working_directory() {
        let c = cwd();
        let ask = |tool: &str, path: String| {
            let input =
                json!({"file_path": path, "content": "x", "old_string": "a", "new_string": "b"});
            match Permissions::default().decide(tool, &input, &c) {
                Verdict::Ask { question, .. } => question,
                _ => panic!("default mode asks"),
            }
        };
        // As this platform writes it: `src/main.rs`, or `src\main.rs` on Windows.
        let shown = Path::new("src").join("main.rs").display().to_string();
        let inside = c.join(&shown).display().to_string();
        assert_eq!(ask("Edit", inside.clone()), format!("Edit {shown}?"));
        assert_eq!(ask("Write", inside), format!("Write {shown}?"));
        // Outside the project the whole path matters, so it stays whole.
        assert_eq!(ask("Edit", "/etc/hosts".into()), "Edit /etc/hosts?");
    }

    #[test]
    fn modes_and_rules_decide_together() {
        let c = cwd();
        let edit = json!({"file_path": "a.rs", "old_string": "a", "new_string": "b"});
        let mut p = Permissions::default();
        for read_only in ["Read", "Grep", "Glob", "TodoWrite", "Agent"] {
            assert_eq!(
                p.decide(read_only, &json!({}), &c),
                Verdict::Allow,
                "{read_only}"
            );
        }
        let Verdict::Ask {
            question,
            rule: suggested,
        } = p.decide("Bash", &bash("git push origin main"), &c)
        else {
            panic!("default mode asks")
        };
        assert!(question.contains("git push origin main"), "{question}");
        assert_eq!(suggested.unwrap().to_string(), "Bash(git push:*)");
        assert!(matches!(p.decide("Edit", &edit, &c), Verdict::Ask { .. }));
        p.mode = Mode::AcceptEdits;
        assert_eq!(p.decide("Edit", &edit, &c), Verdict::Allow);
        assert!(matches!(
            p.decide("Bash", &bash("ls"), &c),
            Verdict::Ask { .. }
        ));
        p.mode = Mode::Plan;
        assert!(
            matches!(p.decide("Edit", &edit, &c), Verdict::Deny(why) if why.contains("plan mode"))
        );
        assert!(matches!(
            p.decide("Bash", &bash("ls"), &c),
            Verdict::Deny(_)
        ));
        assert_eq!(p.decide("Read", &json!({}), &c), Verdict::Allow);
        p.mode = Mode::Bypass;
        assert_eq!(p.decide("Bash", &bash("rm -rf build"), &c), Verdict::Allow);
        p.deny = vec![rule("Bash(rm:*)")];
        assert!(
            matches!(
                p.decide("Bash", &bash("ls && rm -rf build"), &c),
                Verdict::Deny(_)
            ),
            "deny rules hold even when bypassing"
        );
        let Verdict::Ask {
            rule: suggested, ..
        } = Permissions::default().decide("WebFetch", &json!({"url": "https://docs.rs/serde"}), &c)
        else {
            panic!("asks")
        };
        assert_eq!(suggested.unwrap().to_string(), "WebFetch(domain:docs.rs)");
    }

    #[test]
    fn project_rules_live_in_the_users_home() {
        let home = std::env::temp_dir().join(format!("axio-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let root = Path::new("/work/app");
        assert!(project_rules(&home, root).is_empty());
        save_project_rule(&home, root, &rule("Bash(cargo test:*)")).unwrap();
        save_project_rule(&home, root, &rule("Bash(cargo test:*)")).unwrap();
        assert_eq!(project_rules(&home, root), [rule("Bash(cargo test:*)")]);
        assert!(project_rules(&home, Path::new("/other")).is_empty());
    }

    #[test]
    fn a_permissions_file_that_is_not_an_object_is_never_overwritten() {
        // JSON, but not the object axio writes: indexing it to add a rule
        // used to abort the process.
        for (i, body) in ["[]\n", "\"rules\"\n", "3\n", "null\n"].iter().enumerate() {
            let home =
                std::env::temp_dir().join(format!("axio-perm-shape-{}-{i}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("permissions.json"), body).unwrap();
            let err =
                save_project_rule(&home, Path::new("/work/app"), &rule("Bash(ls:*)")).unwrap_err();
            assert!(err.contains("permissions.json"), "{err}");
            assert_eq!(
                std::fs::read_to_string(home.join("permissions.json")).unwrap(),
                *body,
                "the file is left exactly as it was"
            );
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_project_path_that_is_not_utf8_never_shares_another_projects_rules() {
        use std::os::unix::ffi::OsStrExt;
        // Both paths print as "/work/�"; keyed by that, a rule saved for one
        // would be applied to the other.
        let one = Path::new(std::ffi::OsStr::from_bytes(b"/work/\x80"));
        let other = Path::new(std::ffi::OsStr::from_bytes(b"/work/\x81"));
        let home = std::env::temp_dir().join(format!("axio-perm-utf8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let saved = save_project_rule(&home, one, &rule("Bash(cargo test:*)"));
        assert!(
            saved.is_err(),
            "a rule for a path that can't be keyed exactly is refused"
        );
        assert!(project_rules(&home, other).is_empty());
        // A file that already holds the lossy key is not read for either path.
        std::fs::write(
            home.join("permissions.json"),
            "{\"projects\": {\"/work/\u{fffd}\": [\"Bash(cargo test:*)\"]}}\n",
        )
        .unwrap();
        assert!(project_rules(&home, one).is_empty());
        assert!(project_rules(&home, other).is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_permissions_file_that_does_not_parse_is_never_overwritten() {
        let home = std::env::temp_dir().join(format!("axio-perm-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        // Saved rules, then a typo made by hand.
        let broken = "{\"projects\": {\"/work/app\": [\"Bash(cargo test:*)\"]},}\n";
        std::fs::write(home.join("permissions.json"), broken).unwrap();
        let err =
            save_project_rule(&home, Path::new("/work/app"), &rule("Bash(ls:*)")).unwrap_err();
        assert!(err.contains("permissions.json"), "{err}");
        assert_eq!(
            std::fs::read_to_string(home.join("permissions.json")).unwrap(),
            broken,
            "the file is left exactly as it was"
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
