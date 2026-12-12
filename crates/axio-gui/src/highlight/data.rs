//! Data formats: JSON (with comments), TOML and YAML.

use super::Kind;
use super::lexer::{Lx, Mode, comment_body, is_ident, is_space, number, push, string_body, top};

/// Whether `:` comes next, past spaces: the string before it is a key.
fn colon_next(lx: &mut Lx) -> bool {
    let rest = lx.rest();
    let spaces = rest.iter().take_while(|b| is_space(**b)).count();
    lx.count(spaces + 1);
    rest.get(spaces) == Some(&b':')
}

pub(super) fn json(lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    while !lx.eof() {
        let start = lx.i;
        if let Some(Mode::Comment(_)) = top(st, base) {
            let depth = comment_body(lx, false, 1);
            lx.tok(start, Kind::Comment);
            if depth == 0 {
                st.pop();
            }
            continue;
        }
        match lx.peek() {
            b if is_space(b) => lx.skip_space(),
            b'/' if lx.peek_at(1) == b'/' => lx.finish(start, Kind::Comment),
            b'/' if lx.peek_at(1) == b'*' => {
                lx.bump_n(2);
                let depth = comment_body(lx, false, 1);
                lx.tok(start, Kind::Comment);
                if depth > 0 {
                    push(st, Mode::Comment(depth));
                }
            }
            q @ (b'"' | b'\'') => {
                lx.bump();
                string_body(lx, q, false, true, 0);
                let kind = if colon_next(lx) {
                    Kind::Attribute
                } else {
                    Kind::String
                };
                lx.tok(start, kind);
            }
            b'-' | b'+' | b'0'..=b'9' => {
                lx.bump();
                number(lx);
                lx.tok(start, Kind::Number);
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
            }
            b if is_ident(b) => {
                lx.eat_while(is_ident);
                let kind = match lx.text(start) {
                    "true" | "false" | "null" | "NaN" | "Infinity" => Kind::Constant,
                    _ => Kind::Plain,
                };
                lx.tok(start, kind);
            }
            _ => lx.bump(),
        }
    }
}

fn bare_key(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

pub(super) fn toml(lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    let mut in_value = false;
    if let Some(&Mode::Str {
        q,
        triple,
        esc,
        hashes,
    }) = top(st, base)
    {
        let start = lx.i;
        let closed = string_body(lx, q, triple, esc, hashes);
        lx.tok(start, Kind::String);
        if !closed {
            return;
        }
        st.pop();
        in_value = true;
    }
    let mut arrays = 0u32;
    if let Some(Mode::Nest(depth)) = top(st, base) {
        arrays = *depth;
        st.pop();
    }
    let mut key = arrays == 0 && !in_value;
    // Brackets opened on this line, innermost last.
    let mut open: Vec<u8> = Vec::new();
    let mut pending = None;
    lx.skip_space();
    if key && lx.peek() == b'[' {
        let start = lx.i;
        lx.eat_while(|b| b == b'[');
        lx.tok(start, Kind::Punctuation);
        let name = lx.i;
        lx.eat_while(|b| b != b']');
        lx.tok(name, Kind::Type);
        let close = lx.i;
        lx.eat_while(|b| b == b']');
        lx.tok(close, Kind::Punctuation);
        key = false;
    }
    while !lx.eof() {
        let start = lx.i;
        match lx.peek() {
            b if is_space(b) => lx.skip_space(),
            b'#' => lx.finish(start, Kind::Comment),
            q @ (b'"' | b'\'') => {
                let triple = !key && lx.peek_at(1) == q && lx.peek_at(2) == q;
                let esc = q == b'"';
                lx.bump_n(if triple { 3 } else { 1 });
                let closed = string_body(lx, q, triple, esc, 0);
                lx.tok(start, if key { Kind::Attribute } else { Kind::String });
                if !closed && triple {
                    pending = Some(Mode::Str {
                        q,
                        triple,
                        esc,
                        hashes: 0,
                    });
                }
            }
            b'=' => {
                lx.bump();
                lx.tok(start, Kind::Operator);
                key = false;
            }
            b @ (b'[' | b'{') => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                open.push(b);
                key = b == b'{';
            }
            b']' | b'}' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                if open.pop().is_none() {
                    arrays = arrays.saturating_sub(1);
                }
            }
            b',' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                key = open.last() == Some(&b'{');
            }
            b if key && bare_key(b) => {
                lx.eat_while(bare_key);
                lx.tok(start, Kind::Attribute);
            }
            b if is_ident(b) || b == b'+' || b == b'-' => {
                lx.eat_while(|b| is_ident(b) || matches!(b, b'.' | b':' | b'+' | b'-'));
                let word = lx.text(start);
                let kind = match word.trim_start_matches(['+', '-']) {
                    "true" | "false" | "inf" | "nan" => Kind::Constant,
                    w if w.starts_with(|c: char| c.is_ascii_digit()) => Kind::Number,
                    _ => Kind::Plain,
                };
                lx.tok(start, kind);
            }
            _ => lx.bump(),
        }
    }
    let arrays = arrays.saturating_add(open.iter().filter(|b| **b == b'[').count() as u32);
    if arrays > 0 {
        push(st, Mode::Nest(arrays));
    }
    if let Some(string) = pending {
        push(st, string);
    }
}

/// Where a plain YAML scalar from the cursor ends, before trailing spaces,
/// and whether a `:` ends it, making it a key.
fn plain_end(lx: &mut Lx, flow: bool) -> (usize, bool) {
    let rest = lx.rest();
    let mut k = 0;
    let mut key = false;
    while k < rest.len() {
        let b = rest[k];
        let next = rest.get(k + 1).copied().unwrap_or(b' ');
        if b == b':' && (is_space(next) || (flow && b",]}".contains(&next))) {
            key = true;
            break;
        }
        if b == b'#' && k > 0 && is_space(rest[k - 1]) {
            break;
        }
        if flow && b",[]{}".contains(&b) {
            break;
        }
        k += 1;
    }
    lx.count(k + 1);
    while k > 0 && is_space(rest[k - 1]) {
        k -= 1;
    }
    (lx.i + k, key)
}

fn yaml_number(w: &str) -> bool {
    let t = w.trim_start_matches(['+', '-']);
    if matches!(t, ".inf" | ".Inf" | ".INF" | ".nan" | ".NaN" | ".NAN") {
        return true;
    }
    if let Some(hex) = t.strip_prefix("0x") {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some(oct) = t.strip_prefix("0o") {
        return !oct.is_empty() && oct.bytes().all(|b| (b'0'..=b'7').contains(&b));
    }
    t.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && t.bytes().any(|b| b.is_ascii_digit())
        && t.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'e' | b'E' | b'+' | b'-'))
}

pub(super) fn yaml(lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    let line = lx.i;
    let indent = lx.rest().iter().take_while(|b| **b == b' ').count();
    if let Some(&Mode::YamlBlock {
        parent,
        indent: want,
    }) = top(st, base)
    {
        if lx.rest().iter().all(|b| is_space(*b)) {
            lx.finish(line, Kind::Plain);
            return;
        }
        let indent = u32::try_from(indent).unwrap_or(u32::MAX);
        // The first content line sets the indent the rest keep to, unless
        // the indicator gave it.
        let inside = if want == 0 {
            indent > parent
        } else {
            indent >= want
        };
        if inside {
            if let Some(Mode::YamlBlock {
                indent: want @ 0, ..
            }) = st.last_mut()
            {
                *want = indent;
            }
            lx.finish(line, Kind::String);
            return;
        }
        st.pop();
    }
    if (lx.at("---") || lx.at("...")) && matches!(lx.peek_at(3), 0 | b' ' | b'\t') {
        lx.bump_n(3);
        lx.tok(line, Kind::Punctuation);
    } else if lx.peek() == b'%' {
        lx.finish(line, Kind::Attribute);
        return;
    }
    // At a node's start, where a key, an anchor or a block scalar may come.
    let mut node = true;
    let mut flow = 0u32;
    let mut parent = indent;
    while !lx.eof() {
        let start = lx.i;
        let b = lx.peek();
        let spaced = matches!(lx.peek_at(1), 0 | b' ' | b'\t');
        match b {
            _ if is_space(b) => lx.skip_space(),
            b'#' if start == line || is_space(lx.prev()) => lx.finish(start, Kind::Comment),
            b'-' | b'?' if node && flow == 0 && spaced => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                parent = start - line;
            }
            b'{' | b'[' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                flow += 1;
                node = true;
            }
            b'}' | b']' => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                flow = flow.saturating_sub(1);
                node = false;
            }
            b',' if flow > 0 => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                node = true;
            }
            b':' if spaced || flow > 0 => {
                lx.bump();
                lx.tok(start, Kind::Punctuation);
                node = true;
            }
            b'|' | b'>' if node && flow == 0 => {
                lx.bump();
                lx.eat_while(|b| b.is_ascii_digit() || b == b'+' || b == b'-');
                lx.tok(start, Kind::Punctuation);
                let explicit = lx.s[start..lx.i].iter().find(|b| b.is_ascii_digit());
                let parent = u32::try_from(parent).unwrap_or(u32::MAX);
                let indent = explicit.map_or(0, |d| parent.saturating_add(u32::from(d - b'0')));
                let rest = lx.rest();
                let blank = rest.iter().take_while(|b| is_space(**b)).count();
                lx.count(blank + 1);
                if matches!(rest.get(blank), None | Some(b'#')) {
                    push(st, Mode::YamlBlock { parent, indent });
                }
                node = false;
            }
            b'&' | b'*' | b'!' if node => {
                lx.eat_while(|b| !is_space(b) && !(flow > 0 && b",[]{}".contains(&b)));
                lx.tok(
                    start,
                    if b == b'!' {
                        Kind::Type
                    } else {
                        Kind::Constant
                    },
                );
            }
            q @ (b'"' | b'\'') => {
                lx.bump();
                string_body(lx, q, false, q == b'"', 0);
                let key = lx.peek() == b':' && matches!(lx.peek_at(1), 0 | b' ' | b'\t' | b',');
                lx.tok(start, if key { Kind::Attribute } else { Kind::String });
                if key {
                    parent = start - line;
                }
                node = false;
            }
            _ if node => {
                let (end, key) = plain_end(lx, flow > 0);
                if end == start {
                    lx.bump();
                    continue;
                }
                lx.i = end;
                let kind = if key {
                    parent = start - line;
                    Kind::Attribute
                } else {
                    match lx.text(start) {
                        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" | "null"
                        | "Null" | "NULL" | "~" => Kind::Constant,
                        w if yaml_number(w) => Kind::Number,
                        _ => Kind::String,
                    }
                };
                lx.tok(start, kind);
                node = false;
            }
            _ => lx.bump(),
        }
    }
}
