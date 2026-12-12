//! Text from outside axio, made safe to print.

use std::path::Path;

pub mod turn;

/// Text from outside axio (the model, tools, MCP servers, error bodies)
/// made safe to print: every escape sequence goes, whether CSI, OSC, DCS,
/// SOS, PM, APC or two-byte, in 7- or 8-bit form, as do control characters
/// other than newline and tab and the bidirectional overrides. Otherwise such
/// text could set the clipboard (OSC 52), hide or forge output, or move the
/// cursor. axio's own colours are added after cleaning.
pub fn clean(s: &str) -> String {
    if s.bytes().all(|b| matches!(b, b' '..=b'~' | b'\n' | b'\t')) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' | '\t' => out.push(c),
            '\x1b' => match it.next() {
                Some('[') => skip_csi(&mut it),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut it),
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut it),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => skip_string(&mut it),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Text without terminal colour and cursor sequences, under the name the
/// tools use.
pub fn strip_ansi(s: &str) -> String {
    clean(s)
}

/// Parameters and intermediates (0x20-0x3F), then one final byte.
fn skip_csi(it: &mut std::iter::Peekable<std::str::Chars>) {
    while let Some(&c) = it.peek() {
        match c {
            '\x20'..='\x3f' => {
                it.next();
            }
            '\x40'..='\x7e' => {
                it.next();
                return;
            }
            _ => return,
        }
    }
}

/// Up to BEL, ST (ESC \\ or 0x9C), or the end of the text.
fn skip_string(it: &mut std::iter::Peekable<std::str::Chars>) {
    while let Some(c) = it.next() {
        match c {
            '\x07' | '\u{9c}' => return,
            '\x1b' => {
                if it.peek() == Some(&'\\') {
                    it.next();
                }
                return;
            }
            _ => {}
        }
    }
}

/// Columns a character takes in a terminal: 2 for wide East Asian
/// characters and most emoji, 0 for combining marks, else 1.
pub fn char_width(c: char) -> usize {
    match c as u32 {
        0x0300..=0x036F | 0x200B..=0x200F | 0xFE00..=0xFE0F => 0,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F6FF
        | 0x1F900..=0x1F9FF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// Columns `s` takes in a terminal. CSI and OSC sequences, including OSC 8
/// hyperlinks, add nothing: only the characters that stay on screen count.
pub fn text_width(s: &str) -> usize {
    let mut width = 0;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            match it.next() {
                Some('[') => {
                    for n in it.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let mut esc = false;
                    for n in it.by_ref() {
                        if n == '\u{7}' || (esc && n == '\\') {
                            break;
                        }
                        esc = n == '\u{1b}';
                    }
                }
                _ => {}
            }
            continue;
        }
        if c == '\u{9b}' {
            for n in it.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&n) {
                    break;
                }
            }
            continue;
        }
        width += char_width(c);
    }
    width
}

/// `clean` applied to every string inside a JSON value.
pub fn clean_value(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::String(s) => Value::String(clean(s)),
        Value::Array(a) => Value::Array(a.iter().map(clean_value).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (clean(k), clean_value(v))).collect())
        }
        other => other.clone(),
    }
}

/// Token counts as people write them: `999.9k`, `1.0M`.
pub fn tokens(n: u64) -> String {
    // Bands end where one decimal would round up into the next unit.
    match n {
        0..1_000 => n.to_string(),
        1_000..999_950 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// A path relative to the working directory when it is inside it, with
/// `~` for home, and the middle cut from very long ones.
pub fn short_path(p: &str, cwd: &Path) -> String {
    let short = relative_path(p, cwd);
    let parts: Vec<&str> = short.split('/').collect();
    if text_width(&short) > 48 && parts.len() > 3 {
        return format!("…/{}", parts[parts.len() - 2..].join("/"));
    }
    short
}

fn relative_path(p: &str, cwd: &Path) -> String {
    let path = Path::new(p);
    match path.strip_prefix(cwd) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => match std::env::var_os("HOME").map(std::path::PathBuf::from) {
            Some(home) if path.starts_with(&home) => match path.strip_prefix(&home) {
                Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
                Ok(rest) => format!("~/{}", rest.display()),
                Err(_) => p.to_string(),
            },
            _ => p.to_string(),
        },
    }
}

/// Drops a leading `cd <working directory> &&`, which says nothing new.
pub fn without_cd<'a>(command: &'a str, cwd: &Path) -> &'a str {
    let dir = cwd.display().to_string();
    let Some(rest) = command.trim_start().strip_prefix("cd ") else {
        return command;
    };
    let rest = rest.trim_start();
    let rest = [format!("'{dir}'"), format!("\"{dir}\""), dir]
        .iter()
        .find_map(|d| rest.strip_prefix(d.as_str()))
        .map(str::trim_start);
    match rest.and_then(|r| r.strip_prefix("&&").or_else(|| r.strip_prefix(';'))) {
        Some(r) => r.trim_start(),
        None => command,
    }
}

/// The first line of `s`, cut to `n` characters with an ellipsis when
/// there is more.
pub fn clip(s: &str, n: usize) -> String {
    let first = s.lines().next().unwrap_or("");
    if first.chars().count() > n || s.lines().count() > 1 {
        format!("{}…", first.chars().take(n).collect::<String>())
    } else {
        first.to_string()
    }
}

/// The name and detail shown when a tool starts.
pub fn tool_title(name: &str, input: &serde_json::Value, cwd: &Path) -> (String, String) {
    let s = |k: &str| input[k].as_str().unwrap_or("");
    let detail = match name {
        "Bash" => {
            let command = without_cd(s("command"), cwd);
            let more = command.trim_end().lines().count().saturating_sub(1);
            let first = command.lines().next().unwrap_or("");
            match more {
                0 => clip(first, 90),
                n => format!(
                    "{} (+{n} line{})",
                    clip(first, 70),
                    if n == 1 { "" } else { "s" }
                ),
            }
        }
        "Read" | "Write" | "Edit" => short_path(s("file_path"), cwd),
        "Grep" => format!(
            "{}{}",
            s("pattern"),
            match s("path") {
                "" => String::new(),
                p => format!(" in {}", short_path(p, cwd)),
            }
        ),
        "Glob" => s("pattern").to_string(),
        "WebFetch" => s("url").to_string(),
        "WebSearch" => s("query").to_string(),
        "TaskStop" => s("task_id").to_string(),
        "TodoWrite" => String::new(),
        "Agent" => s("description").to_string(),
        crate::tool_types::ASK_USER => clip(s("question").lines().next().unwrap_or(""), 90),
        _ => String::new(),
    };
    let title = match name.strip_prefix("mcp__").and_then(|r| r.split_once("__")) {
        Some((server, tool)) => format!("{server} · {tool}"),
        None if name == "TodoWrite" => "Plan".into(),
        None if name == "Agent" => match s("subagent_type") {
            "" => "Agent".into(),
            role => format!("Agent {role}"),
        },
        None => name.to_string(),
    };
    (title, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_drops_every_escape_and_control() {
        let cases = [
            ("a\x1b]52;c;SGVsbG8=\x07b", "ab"), // OSC 52 clipboard, BEL
            ("a\x1b]8;;https://x\x1b\\link\x1b]8;;\x1b\\b", "alinkb"), // OSC 8, ST
            ("a\x1bP1$qm\x1b\\b", "ab"),        // DCS
            ("a\x1b_hidden\x1b\\b", "ab"),      // APC
            ("a\x1b[2J\x1b[1;1Hb", "ab"),       // clear, move
            ("a\x1b[38;5;196mred\x1b[0mb", "aredb"), // colour
            ("a\u{9b}2Jb", "ab"),               // 8-bit CSI
            ("a\u{9d}52;c;x\u{9c}b", "ab"),     // 8-bit OSC and ST
            ("a\x1b7\x1bcb", "ab"),             // two-byte escapes
            ("a\rb\x08c\x00d\x7fe", "abcde"),   // CR, BS, NUL, DEL
            ("one\n\ttwo", "one\n\ttwo"),       // kept
            ("a\u{202e}b\u{2066}c", "abc"),     // bidi overrides
            ("héllo ✓", "héllo ✓"),
            ("cut\x1b]52;c;abc", "cut"), // unterminated
        ];
        for (input, want) in cases {
            assert_eq!(clean(input), want, "{input:?}");
        }
    }
}
