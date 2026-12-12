//! Markup and patches: Markdown (with its fences in their own languages),
//! HTML (with `<script>` and `<style>` bodies), CSS and unified diffs.

use super::lexer::{Lx, Mode, comment_body, is_ident, is_space, push, string_body, top};
use super::{Kind, Lang};

/// Inline code runs longer than this are left as they are, which keeps the
/// search for a closing run bounded.
const MAX_TICKS: usize = 8;
/// Markdown fences nest in Markdown this deep; a deeper one is plain.
const MAX_FENCES: usize = 4;

pub(super) fn markdown(lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    if let Some(&Mode::Fence { ch, len, lang }) = st.get(base) {
        if fence_close(lx, ch, len) {
            st.truncate(base);
        } else {
            super::lex(lang, lx, st, base + 1);
        }
        return;
    }
    if let Some(Mode::HtmlComment) = top(st, base) {
        if html_comment(lx, st, false) {
            inline(lx, st);
        }
        return;
    }
    let line = lx.i;
    lx.skip_space();
    let start = lx.i;
    let b = lx.peek();
    // Four spaces of indent make a code line, which opens no fence.
    let fenceable = indent_ok(&lx.s[line..start]);
    if (b == b'`' || b == b'~') && fenceable && fence_open(lx, st, b) {
        return;
    }
    if b == b'#' {
        let hashes = lx.rest().iter().take_while(|b| **b == b'#').count();
        lx.count(hashes);
        if hashes <= 6 && matches!(lx.rest().get(hashes), None | Some(b' ' | b'\t')) {
            lx.finish(start, Kind::Keyword);
            return;
        }
    }
    if matches!(b, b'-' | b'*' | b'_' | b'=') {
        let rest = lx.rest();
        lx.count(rest.len());
        if rest.iter().filter(|c| **c == b).count() >= 3
            && rest.iter().all(|c| *c == b || is_space(*c))
        {
            lx.finish(start, Kind::Punctuation);
            return;
        }
    }
    while lx.peek() == b'>' {
        let quote = lx.i;
        lx.bump();
        lx.tok(quote, Kind::Punctuation);
        lx.skip_space();
    }
    list_marker(lx);
    inline(lx, st);
}

/// A fence's opening line: its run, then its info string. Returns whether
/// the line was one.
fn fence_open(lx: &mut Lx, st: &mut Vec<Mode>, ch: u8) -> bool {
    let rest = lx.rest();
    let len = rest.iter().take_while(|b| **b == ch).count();
    lx.count(rest.len());
    if len < 3 || (ch == b'`' && rest[len..].contains(&b'`')) {
        return false;
    }
    let start = lx.i;
    lx.i += len;
    lx.tok(start, Kind::Punctuation);
    lx.skip_space();
    let info = lx.i;
    let text = std::str::from_utf8(lx.rest()).unwrap_or("").trim_end();
    lx.i += text.len();
    lx.tok(info, Kind::Attribute);
    lx.i = lx.end;
    let fences = st
        .iter()
        .filter(|m| matches!(m, Mode::Fence { .. }))
        .count();
    let lang = match Lang::from_fence(text) {
        Lang::Markdown if fences >= MAX_FENCES => Lang::Plain,
        lang => lang,
    };
    push(
        st,
        Mode::Fence {
            ch,
            len: len.min(u16::MAX as usize) as u16,
            lang,
        },
    );
    true
}

/// A fence's closing line, marked, with every frame of its body dropped.
fn fence_close(lx: &mut Lx, ch: u8, len: u16) -> bool {
    let rest = lx.rest();
    lx.count(rest.len());
    let indent = rest.iter().take_while(|b| is_space(**b)).count();
    let run = rest[indent..].iter().take_while(|b| **b == ch).count();
    if !indent_ok(&rest[..indent])
        || run < len as usize
        || !rest[indent + run..].iter().all(|b| is_space(*b))
    {
        return false;
    }
    let start = lx.i + indent;
    lx.i = start + run;
    lx.tok(start, Kind::Punctuation);
    lx.i = lx.end;
    true
}

/// Whether a fence may sit behind this indent: at most three spaces.
fn indent_ok(indent: &[u8]) -> bool {
    indent.len() <= 3 && indent.iter().all(|b| *b == b' ')
}

/// `-`, `*`, `+`, `1.` or `1)` and a space.
fn list_marker(lx: &mut Lx) {
    let start = lx.i;
    let rest = lx.rest();
    let digits = rest
        .iter()
        .take(9)
        .take_while(|b| b.is_ascii_digit())
        .count();
    let len = match rest.get(digits) {
        Some(b'-' | b'*' | b'+') if digits == 0 => 1,
        Some(b'.' | b')') if digits > 0 => digits + 1,
        _ => return,
    };
    lx.count(len + 1);
    if matches!(rest.get(len), None | Some(b' ' | b'\t')) {
        lx.i += len;
        lx.tok(start, Kind::Punctuation);
    }
}

fn inline(lx: &mut Lx, st: &mut Vec<Mode>) {
    // Backtick run lengths that found no closer on this line.
    let mut unclosed = 0u16;
    while !lx.eof() {
        let start = lx.i;
        match lx.peek() {
            b'\\' => lx.bump_n(2),
            b'`' => {
                lx.eat_while(|b| b == b'`');
                let n = lx.i - start;
                if n <= MAX_TICKS && unclosed & (1 << n) == 0 {
                    if close_ticks(lx, n) {
                        lx.tok(start, Kind::String);
                    } else {
                        unclosed |= 1 << n;
                    }
                }
            }
            b'[' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
            }
            b'!' if lx.peek_at(1) == b'[' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
            }
            b']' => {
                lx.bump();
                if lx.eat(b'(') {
                    lx.tok(start, Kind::Punctuation);
                    let url = lx.i;
                    lx.eat_while(|b| b != b')' && !is_space(b));
                    lx.tok(url, Kind::String);
                    let close = lx.i;
                    if lx.eat(b')') {
                        lx.tok(close, Kind::Punctuation);
                    }
                } else {
                    lx.tok(start, Kind::Punctuation);
                }
            }
            b'<' if lx.at("<!--") => {
                lx.bump_n(4);
                html_comment(lx, st, true);
            }
            b'<' if lx.at("<http") => {
                lx.eat_while(|b| b != b'>' && !is_space(b));
                lx.eat(b'>');
                lx.tok(start, Kind::String);
            }
            _ => {
                lx.bump();
                lx.eat_while(|b| !b"\\`[]!<".contains(&b));
            }
        }
    }
}

/// Moves past the closing run of exactly `n` backticks, if the line has one.
fn close_ticks(lx: &mut Lx, n: usize) -> bool {
    let rest = lx.rest();
    let mut k = 0;
    while k < rest.len() {
        if rest[k] == b'`' {
            let run = rest[k..].iter().take_while(|b| **b == b'`').count();
            if run == n {
                lx.count(k + run);
                lx.i += k + run;
                return true;
            }
            k += run;
        } else {
            k += 1;
        }
    }
    lx.count(k);
    false
}

/// An HTML comment's body up to and past `-->`, marked; opens or closes the
/// frame that carries it over lines. Returns whether it closed.
fn html_comment(lx: &mut Lx, st: &mut Vec<Mode>, opened: bool) -> bool {
    let start = if opened { lx.i - 4 } else { lx.i };
    while !lx.eof() {
        if lx.peek() == b'-' && lx.at("-->") {
            lx.bump_n(3);
            lx.tok(start, Kind::Comment);
            if !opened {
                st.pop();
            }
            return true;
        }
        lx.bump();
    }
    lx.tok(start, Kind::Comment);
    if opened {
        push(st, Mode::HtmlComment);
    }
    false
}

fn tag_name(b: u8) -> bool {
    is_ident(b) || matches!(b, b'-' | b':' | b'.')
}

pub(super) fn html(lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    while !lx.eof() {
        let start = lx.i;
        // An attribute's quote left open by an earlier line.
        if let (Some(Mode::HtmlTag(_)), Some(&Mode::Str { q, .. })) =
            (st.get(base), top(st, base + 1))
        {
            if string_body(lx, q, false, false, 0) {
                st.pop();
            }
            lx.tok(start, Kind::String);
            continue;
        }
        match st.get(base) {
            Some(Mode::HtmlComment) => {
                html_comment(lx, st, false);
            }
            Some(&Mode::HtmlTag(embed)) => html_tag(lx, st, base, embed),
            Some(&Mode::Embed(lang)) => {
                let end = end_tag(lx, lang).unwrap_or(lx.end);
                lx.within(end, |lx| super::lex(lang, lx, st, base + 1));
                if end < lx.end {
                    st.truncate(base);
                }
                lx.i = end;
            }
            None => html_text(lx, st),
            Some(_) => lx.i = lx.end,
        }
        if lx.i == start && !lx.eof() && !matches!(st.get(base), Some(Mode::Embed(_)) | None) {
            lx.bump();
        }
    }
}

/// Where `</script` or `</style` (in any case) starts, from the cursor.
fn end_tag(lx: &mut Lx, lang: Lang) -> Option<usize> {
    let name: &[u8] = if lang == Lang::Css {
        b"style"
    } else {
        b"script"
    };
    let rest = lx.rest();
    let mut k = 0;
    while k + 1 < rest.len() {
        if rest[k] == b'<' && rest[k + 1] == b'/' {
            let tail = &rest[k + 2..];
            // `</scripture>` is not `</script>`: the name must end there.
            if tail.len() >= name.len()
                && tail[..name.len()].eq_ignore_ascii_case(name)
                && tail
                    .get(name.len())
                    .is_none_or(|b| is_space(*b) || *b == b'>' || *b == b'/')
            {
                lx.count(k + 2 + name.len());
                return Some(lx.i + k);
            }
        }
        k += 1;
    }
    lx.count(k + 1);
    None
}

fn html_text(lx: &mut Lx, st: &mut Vec<Mode>) {
    let start = lx.i;
    match lx.peek() {
        b'<' if lx.at("<!--") => {
            lx.bump_n(4);
            html_comment(lx, st, true);
        }
        b'<' if matches!(lx.peek_at(1), b'!' | b'?') => {
            lx.eat_while(|b| b != b'>');
            lx.eat(b'>');
            lx.tok(start, Kind::Keyword);
        }
        b'<' if lx.peek_at(1) == b'/' => {
            lx.bump_n(2);
            lx.tok(start, Kind::Punctuation);
            let name = lx.i;
            lx.eat_while(tag_name);
            lx.tok(name, Kind::Tag);
            lx.skip_space();
            let close = lx.i;
            if lx.eat(b'>') {
                lx.tok(close, Kind::Punctuation);
            }
        }
        b'<' if lx.peek_at(1).is_ascii_alphabetic() => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            let name = lx.i;
            lx.eat_while(tag_name);
            lx.tok(name, Kind::Tag);
            let embed = match lx.text(name).to_ascii_lowercase().as_str() {
                "script" => Some(Lang::JavaScript),
                "style" => Some(Lang::Css),
                _ => None,
            };
            push(st, Mode::HtmlTag(embed));
        }
        b'&' => {
            lx.bump();
            lx.eat_while(|b| b.is_ascii_alphanumeric() || b == b'#');
            if lx.eat(b';') {
                lx.tok(start, Kind::Constant);
            }
        }
        _ => {
            lx.bump();
            lx.eat_while(|b| b != b'<' && b != b'&');
        }
    }
}

fn html_tag(lx: &mut Lx, st: &mut Vec<Mode>, base: usize, embed: Option<Lang>) {
    let start = lx.i;
    match lx.peek() {
        b if is_space(b) => lx.skip_space(),
        b'/' if lx.peek_at(1) == b'>' => {
            lx.bump_n(2);
            lx.tok(start, Kind::Punctuation);
            st.truncate(base);
        }
        b'>' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            st.truncate(base);
            if let Some(lang) = embed {
                push(st, Mode::Embed(lang));
            }
        }
        b'=' => {
            lx.bump();
            lx.tok(start, Kind::Operator);
        }
        q @ (b'"' | b'\'') => {
            lx.bump();
            let closed = string_body(lx, q, false, false, 0);
            lx.tok(start, Kind::String);
            if !closed {
                push(
                    st,
                    Mode::Str {
                        q,
                        triple: false,
                        esc: false,
                        hashes: 0,
                    },
                );
            }
        }
        _ => {
            lx.bump();
            lx.eat_while(|b| !is_space(b) && !b"=>/\"'".contains(&b));
            lx.tok(start, Kind::Attribute);
        }
    }
}

fn css_ident(b: u8) -> bool {
    is_ident(b) || b == b'-'
}

/// Whether the statement at the cursor is a selector: a `{` comes before
/// any `;` or `}`.
fn selector_ahead(lx: &mut Lx, depth: u32) -> bool {
    let rest = lx.rest();
    let at = rest.iter().position(|b| b"{;}".contains(b));
    lx.count(at.map_or(rest.len(), |k| k + 1));
    match at {
        Some(k) => rest[k] == b'{',
        None => depth == 0,
    }
}

pub(super) fn css(lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    let mut comment = false;
    if let Some(Mode::Comment(_)) = top(st, base) {
        st.pop();
        comment = true;
    }
    let mut depth = 0u32;
    if let Some(Mode::Nest(d)) = top(st, base) {
        depth = *d;
        st.pop();
    }
    // At a statement's start; in a selector; at a property's name.
    let (mut stmt, mut sel, mut prop) = (true, false, false);
    let mut parens = 0u32;
    while !lx.eof() {
        let start = lx.i;
        if comment {
            comment = comment_body(lx, false, 1) > 0;
            lx.tok(start, Kind::Comment);
            continue;
        }
        let b = lx.peek();
        if is_space(b) {
            lx.skip_space();
            continue;
        }
        if stmt && b != b'/' {
            sel = selector_ahead(lx, depth);
            prop = !sel;
            stmt = false;
        }
        let next = lx.peek_at(1);
        match b {
            b'/' if next == b'*' => {
                lx.bump_n(2);
                comment = comment_body(lx, false, 1) > 0;
                lx.tok(start, Kind::Comment);
            }
            b'/' if next == b'/' => lx.finish(start, Kind::Comment),
            b'{' | b'}' | b';' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                match b {
                    b'{' => depth = depth.saturating_add(1),
                    b'}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                stmt = true;
            }
            q @ (b'"' | b'\'') => {
                lx.bump();
                string_body(lx, q, false, true, 0);
                lx.tok(start, Kind::String);
            }
            b'@' | b'!' => {
                lx.bump();
                lx.eat_while(css_ident);
                lx.tok(start, Kind::Keyword);
            }
            b'#' => {
                lx.bump();
                lx.eat_while(css_ident);
                lx.tok(start, if sel { Kind::Type } else { Kind::Number });
            }
            b'.' if sel && (css_ident(next) && !next.is_ascii_digit()) => {
                lx.bump();
                lx.eat_while(css_ident);
                lx.tok(start, Kind::Type);
            }
            b':' if sel && parens == 0 && (next == b':' || css_ident(next)) => {
                lx.eat_while(|b| b == b':');
                lx.eat_while(css_ident);
                lx.tok(start, Kind::Keyword);
            }
            b'(' | b')' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                parens = if b == b'(' {
                    parens + 1
                } else {
                    parens.saturating_sub(1)
                };
            }
            _ if b.is_ascii_digit()
                || (b == b'.' && next.is_ascii_digit())
                || (matches!(b, b'-' | b'+') && (next.is_ascii_digit() || next == b'.')) =>
            {
                lx.bump();
                lx.eat_while(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'%');
                lx.tok(start, Kind::Number);
            }
            _ if css_ident(b) && !(b == b'-' && !css_ident(next)) => {
                lx.eat_while(css_ident);
                let colon = {
                    let rest = lx.rest();
                    let spaces = rest.iter().take_while(|b| is_space(**b)).count();
                    lx.count(spaces + 1);
                    rest.get(spaces) == Some(&b':')
                };
                let kind = if lx.peek() == b'(' {
                    Kind::Function
                } else if (prop || (sel && parens > 0)) && colon {
                    Kind::Attribute
                } else if sel && parens == 0 {
                    Kind::Tag
                } else {
                    Kind::Plain
                };
                prop = false;
                lx.tok(start, kind);
            }
            b':' | b',' | b'[' | b']' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
            }
            b'>' | b'+' | b'~' | b'*' | b'=' | b'/' | b'-' | b'&' | b'|' | b'^' | b'$' => {
                lx.bump();
                lx.tok(start, Kind::Operator);
            }
            _ => lx.bump(),
        }
    }
    if depth > 0 {
        push(st, Mode::Nest(depth));
    }
    if comment {
        push(st, Mode::Comment(1));
    }
}

/// `@@ -1,3 +1,4 @@`: the old and new line counts, when it gives them.
fn hunk_counts(line: &[u8]) -> Option<(u32, u32)> {
    let text = std::str::from_utf8(line).ok()?;
    let rest = text.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let count = |range: &str| -> Option<u32> {
        match range.split_once(',') {
            Some((start, n)) => {
                start.parse::<u32>().ok()?;
                n.parse().ok()
            }
            None => range.parse::<u32>().ok().map(|_| 1),
        }
    };
    Some((count(old)?, count(new)?))
}

const DIFF_HEADERS: &[&str] = &[
    "diff ",
    "index ",
    "--- ",
    "+++ ",
    "new file mode",
    "deleted file mode",
    "old mode",
    "new mode",
    "similarity index",
    "dissimilarity index",
    "rename from",
    "rename to",
    "copy from",
    "copy to",
    "Binary files",
    "Only in ",
];

pub(super) fn diff(lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    let start = lx.i;
    let line = lx.rest();
    lx.count(line.len());
    let first = line.first().copied();
    if let Some(&Mode::Hunk { old, new, counted }) = top(st, base) {
        let (kind, old_left, new_left) = match first {
            Some(b'+') => (Kind::DiffAdd, old, new.saturating_sub(1)),
            Some(b'-') => (Kind::DiffRemove, old.saturating_sub(1), new),
            Some(b' ') | None => (Kind::Plain, old.saturating_sub(1), new.saturating_sub(1)),
            Some(b'\\') => (Kind::Comment, old, new),
            Some(_) => (Kind::Plain, 0, 0),
        };
        let inside = !matches!(first, Some(b) if !b"+- \\".contains(&b));
        if inside {
            if counted {
                st.pop();
                if old_left > 0 || new_left > 0 {
                    push(
                        st,
                        Mode::Hunk {
                            old: old_left,
                            new: new_left,
                            counted,
                        },
                    );
                }
            }
            lx.finish(start, kind);
            return;
        }
        st.pop();
    }
    if line.starts_with(b"@@") {
        let mode = match hunk_counts(line) {
            Some((0, 0)) => None,
            Some((old, new)) => Some(Mode::Hunk {
                old,
                new,
                counted: true,
            }),
            None => Some(Mode::Hunk {
                old: 0,
                new: 0,
                counted: false,
            }),
        };
        if let Some(mode) = mode {
            push(st, mode);
        }
        lx.finish(start, Kind::DiffHunk);
        return;
    }
    let kind = if DIFF_HEADERS.iter().any(|h| line.starts_with(h.as_bytes())) {
        Kind::Keyword
    } else {
        match first {
            Some(b'+') => Kind::DiffAdd,
            Some(b'-') => Kind::DiffRemove,
            Some(b'\\') => Kind::Comment,
            _ => Kind::Plain,
        }
    };
    lx.finish(start, kind);
}
