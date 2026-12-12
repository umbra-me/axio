//! The cursor every lexer reads a line with, the frames a line leaves open,
//! and the scans several languages share.

use super::{Kind, Lang, Token};
use std::sync::Arc;

/// The most frames a state holds. The last one is kept for a [`Mode::Deep`],
/// so a construct nested past the limit is skipped by its brackets and the
/// frames around it stay as they were. A state is cloned for each line
/// [`super::highlight_line`] lexes, so the stack stays small.
const STACK_CAP: usize = 64;

/// One frame of what a line leaves open. Frames stack: a string inside a
/// `${…}` inside a template literal, or a fence's language over Markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// A block comment, nested this deep.
    Comment(u32),
    /// A string closed by `q` (three of them when `triple`) and `hashes` `#`.
    Str {
        q: u8,
        triple: bool,
        esc: bool,
        hashes: u8,
    },
    /// A C++ raw string, closed by this text.
    RawDelim(Arc<str>),
    /// A JavaScript template literal's text.
    Template,
    /// Code inside `${…}` or a JSX `{…}`, with this many braces open.
    Interp(u32),
    /// Inside a JSX tag, among its attributes.
    JsxTag,
    /// A JSX element's children.
    JsxText,
    /// A shell double-quoted string.
    ShDouble,
    /// Shell `$(…)`, with this many parentheses open.
    ShSubst(u32),
    /// Shell `$((…))`, with this many parentheses open inside it.
    ShArith(u32),
    /// Shell backticks.
    ShBacktick,
    /// A heredoc's body, up to the line that is `word`. Shared, as every
    /// line of the body carries it.
    Heredoc {
        word: Arc<str>,
        tabs: bool,
        literal: bool,
    },
    /// A console command continued with a backslash.
    Cont,
    /// Open brackets: a TOML array or a CSS block.
    Nest(u32),
    /// A YAML block scalar under a node at column `parent`, its content
    /// indented `indent` (0 until the first content line sets it).
    YamlBlock { parent: u32, indent: u32 },
    /// A Markdown code fence of `len` `ch`, its body in `lang`.
    Fence { ch: u8, len: u16, lang: Lang },
    /// An HTML comment.
    HtmlComment,
    /// Inside an HTML tag; a `<script>` or `<style>` tag names its body's language.
    HtmlTag(Option<Lang>),
    /// The body of `<script>` or `<style>`.
    Embed(Lang),
    /// A diff hunk with lines still to come; `counted` when its header gave counts.
    Hunk { old: u32, new: u32, counted: bool },
    /// JavaScript: the line ended after a value, so a `/` divides.
    Value,
    /// A construct opened past the stack's limit, skipped until `n` of
    /// `close` balance the `open` it nests.
    Deep { open: u8, close: u8, n: u32 },
}

/// The frame on top of `stack`, if it belongs to the language at `base`.
pub(super) fn top(stack: &[Mode], base: usize) -> Option<&Mode> {
    if stack.len() > base {
        stack.last()
    } else {
        None
    }
}

pub(super) fn push(stack: &mut Vec<Mode>, mode: Mode) {
    if stack.len() + 1 < STACK_CAP {
        stack.push(mode);
    } else if stack.len() + 1 == STACK_CAP
        && let Some(deep) = deep_for(&mode)
    {
        stack.push(deep);
    }
}

/// What skips `mode`'s construct when it opens past the limit.
fn deep_for(mode: &Mode) -> Option<Mode> {
    let (open, close, n) = match mode {
        Mode::Interp(_) => (b'{', b'}', 1),
        Mode::ShSubst(_) => (b'(', b')', 1),
        Mode::ShArith(_) => (b'(', b')', 2),
        Mode::JsxTag => (b'<', b'>', 1),
        Mode::JsxText => (0, b'<', 1),
        Mode::Template | Mode::ShBacktick => (0, b'`', 1),
        Mode::ShDouble => (0, b'"', 1),
        Mode::Str { q, .. } => (0, *q, 1),
        _ => return None,
    };
    Some(Mode::Deep { open, close, n })
}

/// A [`Mode::Deep`] frame's body, plain, up to where it balances.
pub(super) fn deep_body(lx: &mut Lx, stack: &mut Vec<Mode>) {
    let Some(&Mode::Deep { open, close, mut n }) = stack.last() else {
        return;
    };
    while !lx.eof() {
        let b = lx.peek();
        lx.bump();
        if b == b'\\' {
            lx.bump();
        } else if b == close {
            n -= 1;
            if n == 0 {
                stack.pop();
                return;
            }
        } else if b == open && open != 0 {
            n = n.saturating_add(1);
        }
    }
    if let Some(Mode::Deep { n: left, .. }) = stack.last_mut() {
        *left = n;
    }
}

/// A cursor over one line, and the tokens found so far.
#[derive(Default)]
pub(super) struct Lx<'a> {
    pub s: &'a [u8],
    pub i: usize,
    /// Where this lexer stops: the line's end, or an embedded body's.
    pub end: usize,
    off: usize,
    cap: usize,
    pub out: Vec<Token>,
    /// Bytes looked at, for the throughput tests.
    pub steps: u64,
}

impl<'a> Lx<'a> {
    pub fn start_line(&mut self, line: &'a str, off: usize, cap: usize) {
        self.s = line.as_bytes();
        self.i = 0;
        self.end = line.len();
        self.off = off;
        self.cap = cap;
    }

    pub fn eof(&self) -> bool {
        self.i >= self.end
    }

    /// The byte under the cursor, or 0 at the end.
    pub fn peek(&self) -> u8 {
        if self.i < self.end { self.s[self.i] } else { 0 }
    }

    /// The byte `k` past the cursor, or 0 past the end.
    pub fn peek_at(&mut self, k: usize) -> u8 {
        self.steps += 1;
        let at = self.i + k;
        if at < self.end { self.s[at] } else { 0 }
    }

    /// The byte before the cursor, or 0 at the line's start.
    pub fn prev(&self) -> u8 {
        if self.i > 0 { self.s[self.i - 1] } else { 0 }
    }

    pub fn count(&mut self, n: usize) {
        self.steps += n as u64;
    }

    /// Moves past one whole character.
    pub fn bump(&mut self) {
        self.steps += 1;
        if self.i < self.end {
            self.i += 1;
            while self.i < self.end && self.s[self.i] & 0xC0 == 0x80 {
                self.i += 1;
            }
        }
    }

    pub fn bump_n(&mut self, n: usize) {
        for _ in 0..n {
            self.bump();
        }
    }

    pub fn eat(&mut self, b: u8) -> bool {
        if self.peek() == b && !self.eof() {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Whether the text at the cursor starts with `pat`.
    pub fn at(&mut self, pat: &str) -> bool {
        self.steps += pat.len() as u64;
        self.s[self.i.min(self.end)..self.end].starts_with(pat.as_bytes())
    }

    /// Moves past bytes that `f` takes. `f` takes all bytes from 0x80 up or
    /// none, so a character is never split.
    pub fn eat_while(&mut self, f: impl Fn(u8) -> bool) {
        while self.i < self.end {
            self.steps += 1;
            if !f(self.s[self.i]) {
                break;
            }
            self.i += 1;
        }
    }

    pub fn skip_space(&mut self) {
        self.eat_while(is_space);
    }

    /// The text from `start` to the cursor.
    pub fn text(&self, start: usize) -> &'a str {
        std::str::from_utf8(&self.s[start..self.i]).unwrap_or("")
    }

    /// The rest of this lexer's span.
    pub fn rest(&self) -> &'a [u8] {
        &self.s[self.i.min(self.end)..self.end]
    }

    /// Marks `start` to the cursor as `kind`, up to the line cap.
    pub fn tok(&mut self, start: usize, kind: Kind) {
        let end = self.i.min(self.cap);
        if start < end && kind != Kind::Plain {
            self.out.push((self.off + start..self.off + end, kind));
        }
    }

    /// Marks `start..end` as `kind`, wherever the cursor is.
    pub fn mark(&mut self, start: usize, end: usize, kind: Kind) {
        let i = self.i;
        self.i = end;
        self.tok(start, kind);
        self.i = i;
    }

    /// Moves to the end and marks what it passed as `kind`.
    pub fn finish(&mut self, start: usize, kind: Kind) {
        self.count(self.end.saturating_sub(self.i));
        self.i = self.end;
        self.tok(start, kind);
    }

    /// Runs `f` with the end moved in to `end`, for an embedded body.
    pub fn within(&mut self, end: usize, f: impl FnOnce(&mut Self)) {
        let outer = self.end;
        self.end = end.min(outer);
        f(self);
        self.i = self.i.min(self.end);
        self.end = outer;
    }
}

pub(super) fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)
}

pub(super) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

pub(super) fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// `FOO_BAR`, `X2`: two or more characters, a capital, no small letter.
pub(super) fn all_caps(w: &str) -> bool {
    w.len() >= 2
        && w.bytes().any(|b| b.is_ascii_uppercase())
        && w.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// A block comment's body from the cursor: the depth still open at the
/// line's end, or 0 once it closes.
pub(super) fn comment_body(lx: &mut Lx, nested: bool, mut depth: u32) -> u32 {
    while !lx.eof() {
        let b = lx.peek();
        if b == b'*' && lx.peek_at(1) == b'/' {
            lx.bump_n(2);
            depth -= 1;
            if depth == 0 {
                return 0;
            }
        } else if nested && b == b'/' && lx.peek_at(1) == b'*' {
            lx.bump_n(2);
            depth = depth.saturating_add(1);
        } else {
            lx.bump();
        }
    }
    depth
}

/// A string's body from the cursor, past its closing quote: whether it
/// closed on this line.
pub(super) fn string_body(lx: &mut Lx, q: u8, triple: bool, esc: bool, hashes: u8) -> bool {
    while !lx.eof() {
        let b = lx.peek();
        if esc && b == b'\\' {
            lx.bump_n(2);
        } else if b == q && (!triple || (lx.peek_at(1) == q && lx.peek_at(2) == q)) {
            lx.bump_n(if triple { 3 } else { 1 });
            // The hashes after the quote, scanned once: too few are text.
            let mut run = 0;
            while run < hashes && lx.peek() == b'#' {
                lx.bump();
                run += 1;
            }
            if run == hashes {
                return true;
            }
        } else {
            lx.bump();
        }
    }
    false
}

/// Numbers in the C family: `0x1F`, `1_000u32`, `1.5e-3`, `.5f`.
pub(super) fn number(lx: &mut Lx) {
    let hex = lx.peek() == b'0' && matches!(lx.peek_at(1), b'x' | b'X');
    let mut dot = false;
    loop {
        let b = lx.peek();
        if b.is_ascii_alphanumeric() || b == b'_' {
            lx.bump();
        } else if b == b'.' && !dot && lx.peek_at(1).is_ascii_digit() {
            dot = true;
            lx.bump();
        } else if matches!(b, b'+' | b'-')
            && !hex
            && matches!(lx.prev(), b'e' | b'E')
            && lx.peek_at(1).is_ascii_digit()
        {
            lx.bump();
        } else {
            break;
        }
    }
}
