//! Renders the model's markdown for the terminal as it streams, word by
//! word: headings, emphasis, inline code, fenced code blocks, bullets,
//! quotes, rules and links. Code in a known language is highlighted
//! (`highlight.rs`).

use crate::highlight::{Highlighter, Theme};

const BOLD: &str = "\x1b[1m";
const NO_BOLD: &str = "\x1b[22m";
const ITALIC: &str = "\x1b[3m";
const NO_ITALIC: &str = "\x1b[23m";
const CODE: &str = "\x1b[36m";
const NO_COLOR: &str = "\x1b[39m";
const DIM: &str = "\x1b[2m";

#[derive(Default)]
pub struct Markdown {
    /// Text of the current line not yet printed.
    pending: String,
    /// OSC 8 around links. The visible characters stay the same.
    pub links: bool,
    /// Set once the current line's prefix is printed: what closes it.
    open: Option<&'static str>,
    in_code: bool,
    /// The open block's fence: its character and how many.
    fence: (char, usize),
    /// The open code block's lexer, when its language is highlighted.
    code: Option<Highlighter>,
    /// Without colour: whether the last text printed left a line open.
    mid_line: bool,
    /// Rows of a table being read; it prints aligned once it ends.
    table: Vec<String>,
    /// Terminal columns, so a table too wide for them prints as written.
    pub width: usize,
    pub color: bool,
    /// Colours for code; none prints code in one colour.
    pub theme: Option<Theme>,
}

impl Markdown {
    pub fn new(color: bool) -> Markdown {
        Markdown {
            color,
            ..Markdown::default()
        }
    }

    /// Adds streamed text and returns what can be printed now: complete
    /// lines, plus whole words of the current line once its kind is known.
    pub fn push(&mut self, text: &str) -> String {
        if !self.color {
            if !text.is_empty() {
                self.mid_line = !text.ends_with('\n');
            }
            return text.to_string();
        }
        self.pending.push_str(text);
        let mut out = String::new();
        while let Some(i) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=i).collect();
            out.push_str(&self.finish(line.trim_end_matches('\n')));
        }
        out.push_str(&self.partial());
        out
    }

    /// Renders whatever is left, at the end of a reply.
    pub fn flush(&mut self) -> String {
        if !self.color {
            return if std::mem::take(&mut self.mid_line) {
                "\n".into()
            } else {
                String::new()
            };
        }
        if self.pending.is_empty() && self.open.is_none() {
            return self.end_table();
        }
        let rest = std::mem::take(&mut self.pending);
        let out = self.finish(&rest);
        out + &self.end_table()
    }

    /// Forgets code-block state between replies.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.open = None;
        self.in_code = false;
        self.code = None;
        self.table.clear();
        self.mid_line = false;
    }

    fn finish(&mut self, rest: &str) -> String {
        if self.open.is_none() && !self.in_code && rest.trim_start().starts_with('|') {
            self.table.push(rest.trim().to_string());
            return String::new();
        }
        let mut out = self.end_table();
        let inline_in = |text: &str, base: &str| inline_with_links(text, base, self.links);
        out += &match self.open.take() {
            Some(close) if self.in_code => match &mut self.code {
                Some(h) => h.feed(rest) + &h.end_line(),
                None => format!("{rest}{close}"),
            },
            Some(close) => format!("{}{close}", inline_in(rest, base(close))),
            None => self.line(rest),
        };
        out.push('\n');
        out
    }

    /// Prints a finished table with aligned columns: a bold header, a rule,
    /// then the rows. Without a header rule, or when too wide, the rows
    /// print as written.
    fn end_table(&mut self) -> String {
        let rows = std::mem::take(&mut self.table);
        if rows.is_empty() {
            return String::new();
        }
        let cells = |row: &str| -> Vec<String> {
            let inner = row.trim().trim_start_matches('|');
            let inner = inner.strip_suffix('|').unwrap_or(inner);
            inner.split('|').map(|c| c.trim().to_string()).collect()
        };
        let is_rule = |row: &str| {
            cells(row)
                .iter()
                .all(|c| !c.is_empty() && c.chars().all(|ch| "-: ".contains(ch)))
        };
        let links = self.links;
        let raw = || {
            rows.iter()
                .map(|r| format!("{}\n", inline_with_links(r, "", links)))
                .collect::<String>()
        };
        if rows.len() < 2 || !is_rule(&rows[1]) {
            return raw();
        }
        let right: Vec<bool> = cells(&rows[1])
            .iter()
            .map(|c| c.ends_with(':') && !c.starts_with(':'))
            .collect();
        let body: Vec<Vec<String>> = rows
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 1)
            .map(|(_, r)| {
                cells(r)
                    .iter()
                    .map(|c| inline_with_links(c, "", links))
                    .collect()
            })
            .collect();
        let columns = body.iter().map(Vec::len).max().unwrap_or(0);
        let visible = |s: &str| crate::term::text_width(&crate::tools::strip_ansi(s));
        let widths: Vec<usize> = (0..columns)
            .map(|c| {
                body.iter()
                    .filter_map(|r| r.get(c))
                    .map(|s| visible(s))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let total = widths.iter().sum::<usize>() + 3 * columns.saturating_sub(1);
        if self.width > 0 && total > self.width {
            return stacked(&body);
        }
        let mut out = String::new();
        for (i, row) in body.iter().enumerate() {
            let line: Vec<String> = (0..columns)
                .map(|c| {
                    let cell = row.get(c).map_or("", String::as_str);
                    let pad = " ".repeat(widths[c] - visible(cell));
                    let cell = if i == 0 {
                        format!("{BOLD}{cell}{NO_BOLD}")
                    } else {
                        cell.to_string()
                    };
                    if right.get(c) == Some(&true) {
                        format!("{pad}{cell}")
                    } else {
                        format!("{cell}{pad}")
                    }
                })
                .collect();
            out.push_str(line.join(&format!(" {DIM}│{NO_BOLD} ")).trim_end());
            out.push('\n');
            if i == 0 {
                let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
                out.push_str(&format!("{DIM}{}{NO_BOLD}\n", rule.join("─┼─")));
            }
        }
        out
    }

    /// Starts the current line once its kind is certain, then prints the
    /// words whose inline spans are closed.
    fn partial(&mut self) -> String {
        let mut out = String::new();
        if self.open.is_none() {
            let trimmed = self.pending.trim_start();
            let first_word_done = trimmed.contains(char::is_whitespace);
            if self.in_code {
                if may_close(trimmed, self.fence) {
                    return out;
                }
                out = format!("{DIM}│{NO_BOLD} ");
                if self.code.is_none() {
                    out.push_str(CODE);
                }
                self.open = Some(NO_COLOR);
            } else {
                if !first_word_done || trimmed.starts_with(['`', '|']) || trimmed.starts_with("~~~")
                {
                    return out;
                }
                let indent = self.pending.len() - trimmed.len();
                let (prefix, skip, close) = block(trimmed);
                out = format!("{}{prefix}", &self.pending[..indent]);
                self.pending.drain(..indent + skip);
                self.open = Some(close);
            }
        }
        if self.in_code {
            let text = std::mem::take(&mut self.pending);
            match &mut self.code {
                Some(h) => out.push_str(&h.feed(&text)),
                None => out.push_str(&text),
            }
            return out;
        }
        let safe = self
            .pending
            .char_indices()
            .rev()
            .filter(|(_, c)| c.is_whitespace())
            .map(|(i, c)| i + c.len_utf8())
            .find(|&i| balanced(&self.pending[..i]));
        if let Some(end) = safe {
            let done: String = self.pending.drain(..end).collect();
            out.push_str(&inline_with_links(
                &done,
                base(self.open.unwrap_or("")),
                self.links,
            ));
        }
        out
    }

    fn line(&mut self, line: &str) -> String {
        let trimmed = line.trim_start();
        if self.in_code && closes(trimmed, self.fence) {
            self.in_code = false;
            self.code = None;
            return String::new();
        }
        if !self.in_code
            && let Some((fence, lang)) = opens(trimmed)
        {
            self.in_code = true;
            self.fence = fence;
            self.code = Highlighter::new(lang, self.theme);
            return if lang.is_empty() {
                String::new()
            } else {
                format!("{DIM}  {lang}{NO_BOLD}")
            };
        }
        if self.in_code {
            return match &mut self.code {
                Some(h) => format!("{DIM}│{NO_BOLD} {}{}", h.feed(line), h.end_line()),
                None => format!("{DIM}│{NO_BOLD} {CODE}{line}{NO_COLOR}"),
            };
        }
        let indent = &line[..line.len() - trimmed.len()];
        if matches!(trimmed, "---" | "***" | "___") {
            return format!("{DIM}{}{NO_BOLD}", "─".repeat(40));
        }
        let (prefix, skip, close) = block(trimmed);
        format!(
            "{indent}{prefix}{}{close}",
            inline_with_links(&trimmed[skip..], base(close), self.links)
        )
    }
}

/// A fence that opens a code block, three or more backticks or tildes:
/// its character and length, and the language after it.
fn opens(trimmed: &str) -> Option<((char, usize), &str)> {
    let c = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let n = run(trimmed, c);
    (n >= 3).then(|| ((c, n), trimmed[n..].trim()))
}

/// Whether a line closes the block `fence` opened: at least as many of the
/// same character, then nothing but spaces.
fn closes(trimmed: &str, (c, n): (char, usize)) -> bool {
    let len = run(trimmed, c);
    len >= n && trimmed[len..].trim().is_empty()
}

/// Whether a line still arriving could yet close the block.
fn may_close(trimmed: &str, (c, n): (char, usize)) -> bool {
    let len = run(trimmed, c);
    len == trimmed.len() || closes(trimmed, (c, n))
}

/// How many of `c`, an ASCII fence character, start `s`.
fn run(s: &str, c: char) -> usize {
    s.len() - s.trim_start_matches(c).len()
}

/// The prefix a line starts with, how many bytes of markup it replaces and
/// what ends it.
fn block(trimmed: &str) -> (String, usize, &'static str) {
    if let Some(rest) = heading(trimmed) {
        return (BOLD.into(), trimmed.len() - rest.len(), NO_BOLD);
    }
    if ["- ", "* ", "+ "].iter().any(|b| trimmed.starts_with(b)) {
        return ("• ".into(), 2, "");
    }
    if trimmed.starts_with("> ") || trimmed == ">" {
        return (
            format!("{DIM}│{NO_BOLD} {ITALIC}"),
            trimmed.len().min(2),
            NO_ITALIC,
        );
    }
    (String::new(), 0, "")
}

/// A table too wide for the terminal, one row at a time: its first cell in
/// bold, then each other cell under its column name.
fn stacked(body: &[Vec<String>]) -> String {
    let Some((header, rows)) = body.split_first() else {
        return String::new();
    };
    let mut out = String::new();
    for row in rows {
        out.push_str(&format!(
            "{BOLD}{}{NO_BOLD}\n",
            row.first().map_or("", String::as_str)
        ));
        for (name, cell) in header.iter().zip(row).skip(1) {
            out.push_str(&format!(
                "  {DIM}{}:{NO_BOLD} {cell}\n",
                crate::tools::strip_ansi(name)
            ));
        }
    }
    out
}

/// The style a line's prefix opened, to restore after an inner span ends.
fn base(close: &str) -> &'static str {
    match close {
        NO_BOLD => BOLD,
        NO_ITALIC => ITALIC,
        _ => "",
    }
}

/// Whether no inline span is left open at the end of `s`, so it can render
/// alone. Mirrors `inline`: a `*` only opens emphasis before a non-space
/// and not straight after a letter or digit, and parentheses matter only
/// in a link's URL, so prose such as "1) read" or "4* overall" streams.
fn balanced(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    let (mut code, mut bold, mut italic, mut link, mut url) = (false, false, false, false, false);
    let mut i = 0;
    while i < c.len() {
        let prev = i.checked_sub(1).map(|j| c[j]);
        let next = |k: usize| c.get(i + k).copied();
        match c[i] {
            '`' => code = !code,
            _ if code => {}
            '*' if next(1) == Some('*') => {
                if bold {
                    bold = false;
                } else if next(2).is_some_and(|n| !n.is_whitespace()) {
                    bold = true;
                }
                i += 2;
                continue;
            }
            '*' => {
                if italic && prev.is_some_and(|p| !p.is_whitespace()) {
                    italic = false;
                } else if next(1).is_some_and(|n| !n.is_whitespace())
                    && !prev.is_some_and(char::is_alphanumeric)
                {
                    italic = true;
                }
            }
            '[' if !url => link = true,
            ']' if link => {
                link = false;
                if next(1) == Some('(') {
                    url = true;
                    i += 2;
                    continue;
                }
            }
            ')' if url => url = false,
            _ => {}
        }
        i += 1;
    }
    !(code || bold || italic || link || url)
}

fn heading(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    (1..=6)
        .contains(&hashes)
        .then(|| line[hashes..].strip_prefix(' '))
        .flatten()
}

/// `**bold**`, `*italic*`, `` `code` `` and `[text](url)` in one line.
fn osc_link(uri: &str, visible: &str) -> String {
    let web_or_file = ["https://", "http://", "file://"]
        .iter()
        .any(|p| uri.starts_with(p));
    if !web_or_file || uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return visible.to_string();
    }
    format!("\x1b]8;;{uri}\x1b\\{visible}\x1b]8;;\x1b\\")
}

/// URLs, and file paths that contain a slash and exist under `cwd`, become
/// OSC 8 links. The characters on screen stay the same, and colour sequences
/// are copied through.
pub(crate) fn linkify(text: &str, cwd: &std::path::Path) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if rest.starts_with('\u{1b}') {
            let end = escape_end(rest);
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        if let Some(url) = leading_url(rest) {
            let (shown, n) = trim_tail(url);
            out.push_str(&osc_link(shown, shown));
            rest = &rest[n..];
            continue;
        }
        if let Some((shown, n, uri)) = leading_path(rest, cwd) {
            out.push_str(&osc_link(&uri, shown));
            rest = &rest[n..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

fn escape_end(s: &str) -> usize {
    let mut chars = s.chars();
    chars.next();
    match chars.next() {
        Some('[') => {
            let mut n = 2;
            for c in s.chars().skip(2) {
                n += c.len_utf8();
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
            n
        }
        Some(']') => {
            let bytes = s.char_indices().skip(2);
            let mut end = 2;
            let mut prev_esc = false;
            for (i, c) in bytes {
                end = i + c.len_utf8();
                if c == '\u{7}' || (prev_esc && c == '\\') {
                    break;
                }
                prev_esc = c == '\u{1b}';
            }
            end
        }
        Some(c) => 1 + c.len_utf8(),
        None => 1,
    }
}

fn leading_url(s: &str) -> Option<&str> {
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))?;
    let head = if s.starts_with("https://") { 8 } else { 7 };
    let extra = rest
        .find(|c: char| c.is_whitespace() || c == '<' || c == '"' || c == '\'')
        .unwrap_or(rest.len());
    (extra > 0).then(|| &s[..head + extra])
}

const LINK_TAIL: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']'];

fn trim_tail(url: &str) -> (&str, usize) {
    let shown = url.trim_end_matches(LINK_TAIL);
    if shown.is_empty() {
        (url, url.len())
    } else {
        (shown, shown.len())
    }
}

fn leading_path<'a>(s: &'a str, cwd: &std::path::Path) -> Option<(&'a str, usize, String)> {
    let token_len = s.find(char::is_whitespace).unwrap_or(s.len());
    if token_len == 0 {
        return None;
    }
    let token = &s[..token_len];
    let shown = token.trim_end_matches(LINK_TAIL);
    if shown.is_empty() || (!shown.contains('/') && !shown.contains('\\')) {
        return None;
    }
    let path = if let Some(home) = shown.strip_prefix("~/") {
        std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(home))?
    } else if std::path::Path::new(shown).is_absolute() {
        std::path::PathBuf::from(shown)
    } else {
        cwd.join(shown)
    };
    let uri = file_uri(&openable(&path, cwd)?)?;
    Some((shown, shown.len(), uri))
}

/// Types a desktop shows rather than runs. A list of the types that do run
/// something can never be complete (.html, .svg, .hta, .scpt, disk images
/// ...), so only these get a link.
const INERT: &[&str] = &[
    "txt", "md", "markdown", "rst", "log", "csv", "tsv", "json", "jsonl", "toml", "yaml", "yml",
    "lock", "rs", "go", "c", "h", "cc", "cpp", "hpp", "java", "kt", "swift", "css", "scss", "sql",
    "proto", "diff", "patch", "png", "jpg", "jpeg", "gif", "webp",
];

/// A click on a `file:` link opens the file with the system's default
/// handler, outside axio's permission checks. So only a plain file inside
/// the project, not executable and of an inert type, gets a link, and the
/// link names the resolved path that was checked.
fn openable(path: &std::path::Path, cwd: &std::path::Path) -> Option<std::path::PathBuf> {
    let (path, root) = (path.canonicalize().ok()?, cwd.canonicalize().ok()?);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || !path.starts_with(&root) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return None;
        }
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    INERT.contains(&ext.as_str()).then_some(path)
}

/// `file://` and the path, every byte but unreserved ones and `/`
/// percent-encoded, so `#`, `?` and `%` stay part of the name.
fn file_uri(path: &std::path::Path) -> Option<String> {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    // `\\?\C:\dir` becomes `/C:/dir`; a share (`\\?\UNC\...`) gets no link.
    #[cfg(not(unix))]
    let bytes = {
        let text = path.to_str()?;
        let text = text.strip_prefix(r"\\?\").unwrap_or(text);
        if text.starts_with(r"\\") || text.starts_with("UNC\\") {
            return None;
        }
        format!("/{}", text.replace('\\', "/")).into_bytes()
    };
    let mut out = String::from("file://");
    for (i, &b) in bytes.iter().enumerate() {
        let drive = cfg!(not(unix)) && i == 2 && b == b':';
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) || drive {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Some(out)
}

#[cfg(test)]
fn inline(s: &str) -> String {
    inline_with_links(s, "", true)
}

/// `inline` inside text already styled with `base`, such as a bold
/// heading: closing an inner span turns `base` back on. `links` wraps a
/// markdown link in OSC 8 without changing its visible characters.
fn inline_with_links(s: &str, base: &str, links: bool) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let find = |from: usize, pat: &[char]| -> Option<usize> {
        (from..chars.len().saturating_sub(pat.len() - 1)).find(|&j| chars[j..j + pat.len()] == *pat)
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '`'
            && let Some(end) = find(i + 1, &['`'])
        {
            let code: String = chars[i + 1..end].iter().collect();
            out.push_str(&format!("{CODE}{code}{NO_COLOR}"));
            i = end + 1;
            continue;
        }
        if c == '*'
            && chars.get(i + 1) == Some(&'*')
            && let Some(end) = find(i + 2, &['*', '*'])
            && end > i + 2
        {
            let inner: String = chars[i + 2..end].iter().collect();
            out.push_str(&format!(
                "{BOLD}{}{NO_BOLD}{base}",
                inline_with_links(&inner, &format!("{BOLD}{base}"), links)
            ));
            i = end + 2;
            continue;
        }
        if c == '*'
            && chars
                .get(i + 1)
                .is_some_and(|n| !n.is_whitespace() && *n != '*')
            && let Some(end) = find(i + 1, &['*'])
            && !chars[end - 1].is_whitespace()
        {
            let inner: String = chars[i + 1..end].iter().collect();
            out.push_str(&format!("{ITALIC}{inner}{NO_ITALIC}{base}"));
            i = end + 1;
            continue;
        }
        if c == '['
            && let Some(close) = find(i + 1, &[']', '('])
            && let Some(end) = find(close + 2, &[')'])
        {
            let text: String = chars[i + 1..close].iter().collect();
            let url: String = chars[close + 2..end].iter().collect();
            let visible = if url == text {
                format!("{CODE}{url}{NO_COLOR}")
            } else {
                format!(
                    "{}{DIM} ({url}){NO_BOLD}{base}",
                    inline_with_links(&text, base, links)
                )
            };
            // Model output: only web links, and the target is always printed.
            if links && (url.starts_with("https://") || url.starts_with("http://")) {
                out.push_str(&osc_link(&url, &visible));
            } else {
                out.push_str(&visible);
            }
            i = end + 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {

    /// A link from model output opens only on the web or in a file. Other
    /// schemes (`vscode:`, `ssh:`, app handlers) stay plain text.
    #[test]
    fn only_web_and_file_links_are_clickable() {
        assert!(super::osc_link("https://axio.sh", "x").contains("\x1b]8;;https://axio.sh"));
        assert!(super::osc_link("file:///tmp/a", "x").contains("\x1b]8;;file:///tmp/a"));
        assert_eq!(super::osc_link("vscode://open?x", "x"), "x");
        assert_eq!(super::osc_link("ssh://host", "x"), "x");
        assert_eq!(super::osc_link("javascript:alert(1)", "x"), "x");
    }
    use super::*;

    #[test]
    fn streams_words_once_their_spans_close() {
        let mut md = Markdown::new(true);
        assert_eq!(
            md.push("## Plan\n- read the **co"),
            "\x1b[1mPlan\x1b[22m\n• read the "
        );
        assert_eq!(md.push("de** now"), "\x1b[1mcode\x1b[22m ");
        assert_eq!(md.flush(), "now\n");
        assert_eq!(md.flush(), "");
    }

    #[test]
    fn code_blocks_hide_fences_and_skip_inline_formatting() {
        let mut md = Markdown::new(true);
        let out = md.push("```rust\nlet x = **y**;\n```\nafter `z`\n");
        assert_eq!(
            out,
            "\x1b[2m  rust\x1b[22m\n\x1b[2m│\x1b[22m \x1b[36mlet x = **y**;\x1b[39m\n\nafter \x1b[36mz\x1b[39m\n"
        );
    }

    #[test]
    fn inline_forms() {
        assert_eq!(inline("a *b* c"), "a \x1b[3mb\x1b[23m c");
        assert_eq!(
            inline("2 * 3 * 4"),
            "2 * 3 * 4",
            "spaced asterisks are not emphasis"
        );
        let linked = inline("see [docs](https://x.dev)");
        let visible = linked
            .replace("\u{1b}]8;;https://x.dev\u{1b}\\", "")
            .replace("\u{1b}]8;;\u{1b}\\", "");
        assert_eq!(
            visible, "see docs\x1b[2m (https://x.dev)\x1b[22m",
            "a link must not change the visible text"
        );
        assert!(
            linked.contains("\u{1b}]8;;https://x.dev\u{1b}\\"),
            "a markdown link is an OSC 8 hyperlink, got {linked:?}"
        );
        assert_eq!(inline("snake_case_name"), "snake_case_name");
        assert_eq!(inline("unclosed `tick"), "unclosed `tick");
    }

    #[test]
    fn inner_spans_keep_the_lines_style() {
        let mut md = Markdown::new(true);
        assert_eq!(
            md.push("## See [docs](u) and **key** now\n"),
            format!(
                "{BOLD}See docs{DIM} (u){NO_BOLD}{BOLD} and {BOLD}key{NO_BOLD}{BOLD} now{NO_BOLD}\n"
            )
        );
    }

    #[test]
    fn prose_with_stray_marks_keeps_streaming() {
        let mut md = Markdown::new(true);
        assert_eq!(md.push("Steps: 1) read, "), "Steps: 1) read, ");
        assert_eq!(md.push("rated 4* overall "), "rated 4* overall ");
        assert_eq!(md.push("see [the docs"), "see ");
        assert_eq!(
            md.push("](https://x) ok "),
            "the docs\x1b[2m (https://x)\x1b[22m ok "
        );
    }

    #[test]
    fn tables_print_aligned_once_they_end() {
        let mut md = Markdown::new(true);
        assert_eq!(
            md.push("| Function | Raises |\n|---|---:|\n| `area` | 2 |\n"),
            "",
            "held while the table runs"
        );
        let out = md.push("| perimeter | 10 |\nAfter.\n");
        assert_eq!(
            out,
            format!(
                "{BOLD}Function{NO_BOLD}  {DIM}│{NO_BOLD} {BOLD}Raises{NO_BOLD}\n\
                 {DIM}──────────┼───────{NO_BOLD}\n\
                 {CODE}area{NO_COLOR}      {DIM}│{NO_BOLD}      2\n\
                 perimeter {DIM}│{NO_BOLD}     10\n\
                 After.\n"
            )
        );
        md.width = 10;
        md.push("| Lang | Speed |\n|---|---|\n| Rust | slow builds |\n");
        assert_eq!(
            md.flush(),
            format!("{BOLD}Rust{NO_BOLD}\n  {DIM}Speed:{NO_BOLD} slow builds\n"),
            "too wide: one row at a time"
        );
        md.push("| no rule |\n| here |\n");
        assert_eq!(
            md.flush(),
            "| no rule |\n| here |\n",
            "not a table: as written"
        );
    }

    #[test]
    fn holds_bold_until_it_closes() {
        let mut md = Markdown::new(true);
        assert_eq!(md.push("The two are **191 "), "The two are ");
        assert_eq!(md.push("and 353**: done"), "\x1b[1m191 and 353\x1b[22m: ");
    }

    #[test]
    fn waits_until_a_line_kind_is_known() {
        let mut md = Markdown::new(true);
        assert_eq!(md.push("-"), "");
        assert_eq!(md.push("--"), "");
        assert_eq!(md.push("\n"), format!("{DIM}{}{NO_BOLD}\n", "─".repeat(40)));
        assert_eq!(
            md.push("```sh\nls -"),
            format!("{DIM}  sh{NO_BOLD}\n{DIM}│{NO_BOLD} {CODE}ls -")
        );
        assert_eq!(md.push("la\n``"), format!("la{NO_COLOR}\n"));
        assert_eq!(md.push("`\ndone"), "\n");
        assert_eq!(md.flush(), "done\n");
    }

    #[test]
    fn code_in_a_known_language_is_highlighted_as_it_streams() {
        let mut md = Markdown::new(true);
        md.theme = crate::highlight::theme(None);
        let bar = format!("{DIM}│{NO_BOLD} ");
        assert_eq!(
            md.push("```rust\nlet n = 4"),
            format!("{DIM}  rust{NO_BOLD}\n{bar}\x1b[35mlet{NO_COLOR} n = ")
        );
        assert_eq!(
            md.push("2; // \"x\"\n"),
            format!("\x1b[33m42{NO_COLOR}; {DIM}// \"x\"{NO_BOLD}\n")
        );
        assert_eq!(
            md.push("```\n```text\nlet\n```\n"),
            format!("\n{DIM}  text{NO_BOLD}\n{bar}{CODE}let{NO_COLOR}\n\n"),
            "an unknown language keeps one colour"
        );
        md.theme = crate::highlight::theme(Some("none"));
        assert_eq!(
            md.push("```rust\nlet\n```\n"),
            format!("{DIM}  rust{NO_BOLD}\n{bar}{CODE}let{NO_COLOR}\n\n"),
            "theme none keeps one colour"
        );
    }

    #[test]
    fn a_fence_closes_only_on_a_run_as_long_of_its_own_character() {
        let bar = format!("{DIM}│{NO_BOLD} {CODE}");
        let cases = [
            (
                "````md\n```rust\nx\n```\n````\nafter\n",
                format!(
                    "{DIM}  md{NO_BOLD}\n{bar}```rust{NO_COLOR}\n{bar}x{NO_COLOR}\n\
                     {bar}```{NO_COLOR}\n\nafter\n"
                ),
            ),
            (
                "~~~\n```\n~~~~  \nafter\n",
                format!("\n{bar}```{NO_COLOR}\n\nafter\n"),
            ),
            (
                "```\n``` x\n`````\nafter\n",
                format!("\n{bar}``` x{NO_COLOR}\n\nafter\n"),
            ),
        ];
        for (doc, want) in cases {
            for at in 0..=doc.len() {
                let mut md = Markdown::new(true);
                let out = md.push(&doc[..at]) + &md.push(&doc[at..]) + &md.flush();
                assert_eq!(out, want, "{doc:?} split at {at}");
            }
        }
    }

    #[test]
    fn no_highlighting_without_color() {
        let mut md = Markdown::new(false);
        md.theme = crate::highlight::theme(None);
        assert_eq!(
            md.push("```rust\nlet x = 1;\n```\n"),
            "```rust\nlet x = 1;\n```\n"
        );
    }

    #[test]
    fn plain_without_color() {
        let mut md = Markdown::new(false);
        assert_eq!(md.push("# Title\n```\nco"), "# Title\n```\nco");
        assert_eq!(md.flush(), "\n");
        assert_eq!(md.flush(), "");
    }

    /// A model-written markdown link shows where it goes, and only web links
    /// become clickable: a `file:` target from the model stays plain text.
    #[test]
    fn model_links_show_their_target_and_skip_files() {
        let out = inline_with_links("[docs](https://evil.example/x)", "", true);
        let plain = out.replace("\u{1b}]8;;https://evil.example/x\u{1b}\\", "");
        assert!(
            plain.contains("https://evil.example/x"),
            "the target is visible: {out:?}"
        );
        let file = inline_with_links("[notes](file:///tmp/run.command)", "", true);
        assert!(
            !file.contains("\u{1b}]8;;"),
            "no clickable file: link from the model: {file:?}"
        );
    }

    /// Paths in tool output are clickable only for plain files inside the
    /// project: not outside it, not executable, not a type that runs.
    #[cfg(unix)]
    #[test]
    fn tool_text_links_only_plain_files_in_the_project() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("axio-osc-safe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), b"x").unwrap();
        std::fs::write(dir.join("src/run.sh"), b"x").unwrap();
        std::fs::set_permissions(
            dir.join("src/run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(dir.join("src/go.command"), b"x").unwrap();
        let outside = std::env::temp_dir().join(format!("axio-osc-out-{}.txt", std::process::id()));
        std::fs::write(&outside, b"x").unwrap();
        let linked = |shown: &str| linkify(shown, &dir).contains("\u{1b}]8;;");
        assert!(linked("src/lib.rs"));
        assert!(!linked("src/run.sh"), "executable");
        assert!(!linked("src/go.command"), "launcher type");
        assert!(
            !linked(&outside.display().to_string()),
            "outside the project"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&outside);
    }

    #[test]
    fn a_file_link_opens_exactly_the_file_that_was_checked() {
        // Daybreak P1: the link was rebuilt from the shown text with only
        // spaces escaped, so `run.command#note` opened `run.command`.
        let dir = std::env::temp_dir().join(format!("axio-osc-uri-50%-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["notes#1.txt", "q=x.md", "50%.md", "café.md"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let root = file_uri(&dir.canonicalize().unwrap()).unwrap();
        assert!(root.ends_with(&format!("/axio-osc-uri-50%25-{}", std::process::id())));
        let target = |shown: &str| {
            let out = linkify(&format!("./{shown}"), &dir);
            let start = out.find("\u{1b}]8;;").expect(shown) + 5;
            out[start..start + out[start..].find('\u{1b}').unwrap()].to_string()
        };
        assert_eq!(target("notes#1.txt"), format!("{root}/notes%231.txt"));
        assert_eq!(target("q=x.md"), format!("{root}/q%3Dx.md"));
        assert_eq!(target("50%.md"), format!("{root}/50%25.md"));
        assert_eq!(target("café.md"), format!("{root}/caf%C3%A9.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Windows cannot create a filename containing '?'. Exercise the encoder
    // directly with a known path, independent of the temporary directory.
    #[test]
    fn file_uri_keeps_question_marks_in_the_filename() {
        #[cfg(unix)]
        let (path, uri) = ("/a b/q?x=1.md", "file:///a%20b/q%3Fx%3D1.md");
        #[cfg(not(unix))]
        let (path, uri) = (r"\\?\C:\a b\q?x=1.md", "file:///C:/a%20b/q%3Fx%3D1.md");
        assert_eq!(file_uri(std::path::Path::new(path)).as_deref(), Some(uri));
    }

    #[test]
    fn only_plain_text_and_image_types_get_a_file_link() {
        // Daybreak P1: a list of launcher types missed .html, .svg, .hta and
        // more, which run what is in them when opened.
        let dir = std::env::temp_dir().join(format!("axio-osc-types-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let linked = |name: &str| {
            std::fs::write(dir.join(name), b"x").unwrap();
            linkify(&format!("./{name}"), &dir).contains("\u{1b}]8;;")
        };
        for name in ["a.rs", "b.md", "c.TXT", "d.json", "e.toml", "f.png"] {
            assert!(linked(name), "{name}");
        }
        for name in [
            "payload.html",
            "p.htm",
            "p.xhtml",
            "p.svg",
            "p.hta",
            "p.cpl",
            "p.pif",
            "p.chm",
            "p.application",
            "p.scpt",
            "p.mobileconfig",
            "p.dmg",
            "p.iso",
            "p.sh",
            "p.py",
            "p.js",
            "run.command#note",
            "Makefile",
            "p.pdf",
            "p.xml",
        ] {
            assert!(!linked(name), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tool_text_links_a_url_and_an_existing_path() {
        let dir = std::env::temp_dir().join(format!("axio-osc-50%-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, b"x").unwrap();
        let shown = file.display().to_string();
        let line = format!("see {shown} and https://x.dev/a.");
        let out = linkify(&line, &dir);
        let visible = out
            .replace("\u{1b}]8;;https://x.dev/a\u{1b}\\", "")
            .replace("\u{1b}]8;;\u{1b}\\", "");
        // The link names the resolved path that was checked.
        let real = file_uri(&file.canonicalize().unwrap()).unwrap();
        let visible = visible.replace(&format!("\u{1b}]8;;{real}\u{1b}\\"), "");
        assert_eq!(visible, line);
        assert!(out.contains("\u{1b}]8;;https://x.dev/a\u{1b}\\"), "{out:?}");
        assert!(out.contains("\u{1b}]8;;file://"), "{out:?}");
        assert_eq!(
            crate::term::text_width(&out),
            crate::term::text_width(&line),
            "the OSC 8 bytes must not count toward the width"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
