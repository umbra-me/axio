//! Syntax colouring for code blocks, diff hunks and read-only files: Axio's
//! own small line-based lexers, one state machine per language, with no
//! grammar crate behind them. They return token kinds only; `theme.rs`
//! picks the colours.
//!
//! Each lexer reads one line at a time and carries a [`LineState`] to the
//! next (an open block comment, a multi-line string, a heredoc, a Markdown
//! fence), so a streaming reply can extend a block line by line with
//! [`highlight_line`] instead of lexing it again from the top.
//!
//! The work is linear in the input. Past [`INPUT_CAP`] bytes the text is not
//! lexed, and tokens past [`LINE_CAP`] bytes of a line come back plain.

use std::ops::Range;

mod clike;
mod data;
mod lexer;
mod markup;
mod shell;
#[cfg(test)]
mod tests;

use lexer::{Lx, Mode};

/// Tokens past this many bytes of one line come back plain.
pub const LINE_CAP: usize = 4 * 1024;
/// Text past this many bytes of one input is not lexed and comes back plain.
pub const INPUT_CAP: usize = 1024 * 1024;

/// What a run of text is, for the theme to colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Operator,
    Punctuation,
    Constant,
    Attribute,
    /// An HTML, XML or JSX tag name (the design's `code.tag`).
    Tag,
    DiffAdd,
    DiffRemove,
    DiffHunk,
}

/// The languages Axio colours; anything else is [`Lang::Plain`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Plain,
    Rust,
    /// JavaScript; JSX is read too, as code fences often hold React.
    JavaScript,
    Jsx,
    /// TypeScript, where `<` is a generic or a cast, never JSX.
    TypeScript,
    /// TSX: JSX, and generic arrows written `<T,>` or `<T extends U>`.
    Tsx,
    Python,
    Go,
    /// bash, zsh and POSIX sh.
    Shell,
    /// A terminal transcript: shell after a prompt, the rest output.
    Console,
    Json,
    Toml,
    Yaml,
    Markdown,
    Diff,
    /// HTML and XML, with `<script>` and `<style>` bodies.
    Html,
    Css,
    /// C and C++.
    C,
    Swift,
    Kotlin,
}

impl Lang {
    /// The language a name or file extension stands for, case ignored:
    /// `rust`, `rs`, `tsx`, `py`, `zsh`, `yml` and the like.
    pub fn from_name(name: &str) -> Lang {
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "rust" | "rs" => Lang::Rust,
            "javascript" | "js" | "mjs" | "cjs" | "node" => Lang::JavaScript,
            "jsx" => Lang::Jsx,
            "typescript" | "ts" | "mts" | "cts" => Lang::TypeScript,
            "tsx" => Lang::Tsx,
            "python" | "py" | "py3" | "python3" | "pyi" | "pyw" => Lang::Python,
            "go" | "golang" => Lang::Go,
            "sh" | "bash" | "zsh" | "shell" | "ksh" | "ash" | "dash" | "shellscript" => Lang::Shell,
            "console" | "shell-session" | "sh-session" | "shellsession" | "terminal" => {
                Lang::Console
            }
            "json" | "jsonc" | "json5" | "jsonl" | "ndjson" | "geojson" => Lang::Json,
            "toml" => Lang::Toml,
            "yaml" | "yml" => Lang::Yaml,
            "markdown" | "md" | "mdx" | "mkd" => Lang::Markdown,
            "diff" | "patch" | "udiff" => Lang::Diff,
            "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" | "svelte" => Lang::Html,
            "css" | "scss" | "less" => Lang::Css,
            "c" | "h" | "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "objc"
            | "objective-c" => Lang::C,
            "swift" => Lang::Swift,
            "kotlin" | "kt" | "kts" => Lang::Kotlin,
            _ => Lang::Plain,
        }
    }

    /// The language of a Markdown fence's info string: its first word, as
    /// in ```` ```rust ````, ```` ```rust,ignore ```` or ```` ```{.py} ````.
    pub fn from_fence(info: &str) -> Lang {
        let word = info.split_whitespace().next().unwrap_or("");
        let word = word.trim_start_matches('{').trim_start_matches('.');
        let word = word.split([',', '}', '{']).next().unwrap_or("");
        Lang::from_name(word)
    }

    /// The language of a file, from its extension or a few well-known names.
    pub fn from_path(path: &str) -> Lang {
        let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
        match file {
            ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" | ".zprofile" | ".zshenv" => {
                return Lang::Shell;
            }
            "Cargo.lock" => return Lang::Toml,
            _ => {}
        }
        match file.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => Lang::from_name(ext),
            _ => Lang::Plain,
        }
    }
}

/// What one line leaves open for the next. Start a block with the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineState {
    stack: Vec<Mode>,
}

/// One token: a byte range of the input and its kind.
pub type Token = (Range<usize>, Kind);

/// Colours `text` as `lang`. The ranges cover the whole text in order, on
/// char boundaries, with no empty range and no two neighbours of one kind.
pub fn highlight(lang: Lang, text: &str) -> Vec<Token> {
    run(lang, text).0
}

/// Colours one line (without its newline) after `state`, and returns its
/// tokens, relative to the line, with the state the next line starts in.
/// The caller keeps to [`INPUT_CAP`] across a block.
pub fn highlight_line(lang: Lang, state: &LineState, line: &str) -> (Vec<Token>, LineState) {
    let mut state = state.clone();
    let mut lx = Lx::default();
    lex_line(lang, &mut state, &mut lx, line, 0);
    (normalize(lx.out, line.len()), state)
}

/// [`highlight`], with the lexers' step count for the throughput tests.
fn run(lang: Lang, text: &str) -> (Vec<Token>, u64) {
    let lexed = &text[..floor(text, INPUT_CAP)];
    let mut state = LineState::default();
    let mut lx = Lx::default();
    let mut off = 0;
    for line in lexed.split('\n') {
        lex_line(lang, &mut state, &mut lx, line, off);
        off += line.len() + 1;
    }
    let steps = lx.steps;
    (normalize(lx.out, text.len()), steps)
}

fn lex_line<'a>(lang: Lang, state: &mut LineState, lx: &mut Lx<'a>, line: &'a str, off: usize) {
    let line = line.strip_suffix('\r').unwrap_or(line);
    lx.start_line(line, off, floor(line, LINE_CAP));
    lex(lang, lx, &mut state.stack, 0);
}

/// Lexes `lx` from its cursor to its end as `lang`, using the frames of
/// `stack` from `base` up; the ones below belong to an enclosing language.
fn lex(lang: Lang, lx: &mut Lx, stack: &mut Vec<Mode>, base: usize) {
    match lang {
        Lang::Plain => lx.i = lx.end,
        Lang::Rust => clike::lex(&clike::RUST, lx, stack, base),
        Lang::JavaScript | Lang::Jsx => clike::lex(&clike::JS, lx, stack, base),
        Lang::TypeScript => clike::lex(&clike::TS, lx, stack, base),
        Lang::Tsx => clike::lex(&clike::TSX, lx, stack, base),
        Lang::Python => clike::lex(&clike::PYTHON, lx, stack, base),
        Lang::Go => clike::lex(&clike::GO, lx, stack, base),
        Lang::C => clike::lex(&clike::C, lx, stack, base),
        Lang::Swift => clike::lex(&clike::SWIFT, lx, stack, base),
        Lang::Kotlin => clike::lex(&clike::KOTLIN, lx, stack, base),
        Lang::Shell => shell::lex(lx, stack, base, false),
        Lang::Console => shell::lex(lx, stack, base, true),
        Lang::Json => data::json(lx, stack, base),
        Lang::Toml => data::toml(lx, stack, base),
        Lang::Yaml => data::yaml(lx, stack, base),
        Lang::Markdown => markup::markdown(lx, stack, base),
        Lang::Html => markup::html(lx, stack, base),
        Lang::Css => markup::css(lx, stack, base),
        Lang::Diff => markup::diff(lx, stack, base),
    }
}

/// The largest char boundary of `s` at or below `at`.
fn floor(s: &str, at: usize) -> usize {
    if at >= s.len() {
        return s.len();
    }
    let mut at = at;
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Sorted raw tokens to a full cover of `0..len`: gaps plain, overlaps
/// trimmed, empty ranges dropped, neighbours of one kind joined.
fn normalize(raw: Vec<Token>, len: usize) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::with_capacity(raw.len() * 2 + 1);
    let push = |out: &mut Vec<Token>, range: Range<usize>, kind: Kind| {
        if range.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((last, k)) if *k == kind && last.end == range.start => last.end = range.end,
            _ => out.push((range, kind)),
        }
    };
    let mut at = 0;
    for (range, kind) in raw {
        let start = range.start.max(at);
        let end = range.end.min(len);
        if start >= end {
            continue;
        }
        push(&mut out, at..start, Kind::Plain);
        push(&mut out, start..end, kind);
        at = end;
    }
    push(&mut out, at..len, Kind::Plain);
    out
}
