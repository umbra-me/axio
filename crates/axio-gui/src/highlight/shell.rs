//! bash, zsh and POSIX sh, and console transcripts: shell after a prompt,
//! output plain.

use super::Kind;
use super::lexer::{Lx, Mode, deep_body, is_space, push, string_body, top};

const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do",
    "done", "function", "time", "coproc", "[[", "]]",
];

/// Keywords after which a command starts.
const LEAD: &[&str] = &[
    "if", "then", "else", "elif", "do", "while", "until", "time", "coproc",
];

/// What the lexer knows within one line.
struct Sh {
    /// The next word is a command.
    cmd: bool,
    /// Words left in which `in` is a keyword (`for x in`, `case $x in`).
    expect_in: u8,
    /// The next word names a function.
    next_fn: bool,
    /// Subshell parentheses open on this line; a `)` past them ends a
    /// `case` pattern.
    parens: u32,
    /// The heredocs whose bodies start on the next line, in order.
    heredocs: Vec<Mode>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Code,
    Double,
    Heredoc,
}

pub(super) fn lex(lx: &mut Lx, st: &mut Vec<Mode>, base: usize, console: bool) {
    if let Some(Mode::Heredoc {
        word,
        tabs,
        literal,
    }) = top(st, base)
    {
        let (tabs, literal) = (*tabs, *literal);
        let body = lx.i;
        let at = if tabs {
            body + lx.rest().iter().take_while(|b| **b == b'\t').count()
        } else {
            body
        };
        lx.count(lx.end - body);
        if &lx.s[at..lx.end] == word.as_bytes() {
            lx.i = lx.end;
            lx.tok(at, Kind::Constant);
            st.pop();
        } else if literal {
            lx.finish(body, Kind::String);
        } else {
            heredoc_line(lx);
        }
        return;
    }
    // A line that starts inside quotes goes on with the command's words.
    let quoted = matches!(top(st, base), Some(Mode::Str { .. } | Mode::ShDouble));
    let mut sh = Sh {
        cmd: !quoted,
        expect_in: 0,
        next_fn: false,
        parens: 0,
        heredocs: Vec::new(),
    };
    if console {
        let cont = matches!(top(st, base), Some(Mode::Cont));
        if cont {
            st.pop();
        }
        if st.len() == base {
            let prompted = prompt(lx);
            if !prompted && !cont {
                lx.i = lx.end;
                return;
            }
            sh.cmd = !cont;
        }
    }
    while !lx.eof() {
        let start = lx.i;
        match top(st, base) {
            Some(&Mode::Str { q, esc, .. }) => {
                let closed = string_body(lx, q, false, esc, 0);
                lx.tok(start, Kind::String);
                if closed {
                    st.pop();
                }
            }
            Some(Mode::ShDouble) => double(lx, st, &mut sh),
            Some(Mode::ShArith(_)) => arith(lx, st),
            Some(Mode::Deep { .. }) => deep_body(lx, st),
            None | Some(Mode::ShSubst(_) | Mode::ShBacktick) => code(lx, st, base, &mut sh),
            Some(_) => lx.i = lx.end,
        }
        debug_assert!(lx.i > start || lx.eof(), "no progress at {start}");
        if lx.i == start {
            lx.bump();
        }
    }
    // The first heredoc's body comes first, so it goes on top.
    for heredoc in sh.heredocs.into_iter().rev() {
        push(st, heredoc);
    }
    if console && st.len() == base && lx.s[..lx.end].ends_with(b"\\") {
        push(st, Mode::Cont);
    }
}

/// A console prompt at the line's start: `$`, `%`, `#`, `>`, `❯`, or a
/// word ending in `$` or `#` such as `~/src$`. Marks it and says whether
/// there was one.
fn prompt(lx: &mut Lx) -> bool {
    let rest = lx.rest();
    let len = rest.iter().position(|b| is_space(*b)).unwrap_or(rest.len());
    lx.count(len);
    let word = &rest[..len];
    let alone = matches!(word, b"$" | b"%" | b"#" | b">")
        || word == "❯".as_bytes()
        || word == "➜".as_bytes();
    let ends = len > 1 && len <= 64 && matches!(word[len - 1], b'$' | b'#');
    if !(alone || ends) {
        return false;
    }
    let start = lx.i;
    lx.i += len;
    lx.tok(start, Kind::Punctuation);
    true
}

fn word_byte(b: u8) -> bool {
    !is_space(b) && !b"|&;()<>\"'`$\\".contains(&b)
}

fn code(lx: &mut Lx, st: &mut Vec<Mode>, base: usize, sh: &mut Sh) {
    let start = lx.i;
    let b = lx.peek();
    match b {
        _ if is_space(b) => lx.skip_space(),
        b'#' if start == 0 || is_space(lx.prev()) || b";&|(){}".contains(&lx.prev()) => {
            lx.finish(start, Kind::Comment);
        }
        b'\\' => {
            lx.bump_n(2);
            sh.cmd = false;
        }
        b'\'' => {
            lx.bump();
            let closed = string_body(lx, b'\'', false, false, 0);
            lx.tok(start, Kind::String);
            if !closed {
                push(
                    st,
                    Mode::Str {
                        q: b'\'',
                        triple: false,
                        esc: false,
                        hashes: 0,
                    },
                );
            }
            sh.cmd = false;
        }
        b'"' => {
            lx.bump();
            lx.tok(start, Kind::String);
            push(st, Mode::ShDouble);
            sh.cmd = false;
        }
        b'`' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            if matches!(top(st, base), Some(Mode::ShBacktick)) {
                st.pop();
                sh.cmd = false;
            } else {
                push(st, Mode::ShBacktick);
                sh.cmd = true;
            }
        }
        b'$' => {
            let depth = st.len();
            if dollar(lx, st, Ctx::Code) {
                sh.cmd = st.len() > depth && matches!(st.last(), Some(Mode::ShSubst(_)));
            } else {
                lx.bump();
                sh.cmd = false;
            }
        }
        b'(' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            match top(st, base) {
                Some(Mode::ShSubst(_)) => {
                    if let Some(Mode::ShSubst(depth)) = st.last_mut() {
                        *depth = depth.saturating_add(1);
                    }
                }
                _ => sh.parens += 1,
            }
            sh.cmd = true;
        }
        b')' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            match top(st, base) {
                Some(Mode::ShSubst(0)) => {
                    st.pop();
                }
                Some(Mode::ShSubst(_)) => {
                    if let Some(Mode::ShSubst(depth)) = st.last_mut() {
                        *depth -= 1;
                    }
                }
                _ if sh.parens == 0 => {
                    sh.cmd = true;
                    return;
                }
                _ => sh.parens -= 1,
            }
            sh.cmd = false;
        }
        b'<' if lx.at("<<") && !lx.at("<<<") => heredoc_start(lx, sh),
        b'<' | b'>' if lx.peek_at(1) == b'(' => {
            lx.bump_n(2);
            lx.tok(start, Kind::Punctuation);
            push(st, Mode::ShSubst(0));
            sh.cmd = true;
        }
        b'|' | b'&' | b';' => {
            lx.eat_while(|b| matches!(b, b'|' | b'&' | b';'));
            lx.tok(start, Kind::Operator);
            sh.cmd = true;
        }
        b'<' | b'>' => {
            lx.eat_while(|b| matches!(b, b'<' | b'>' | b'&'));
            lx.tok(start, Kind::Operator);
        }
        _ => {
            let subst = matches!(top(st, base), Some(Mode::ShSubst(_)));
            word(lx, sh, subst);
        }
    }
}

/// Whether a `case` pattern's `)` ends the words from the cursor, as in
/// `a|b)`; looks a short way only.
fn pattern_end(lx: &mut Lx) -> bool {
    let rest = lx.rest();
    let look = &rest[..rest.len().min(64)];
    lx.count(look.len());
    for &b in look {
        if b == b')' {
            return true;
        }
        if b != b'|' && !word_byte(b) {
            return false;
        }
    }
    false
}

fn word(lx: &mut Lx, sh: &mut Sh, subst: bool) {
    let start = lx.i;
    lx.eat_while(word_byte);
    if lx.i == start {
        lx.bump();
        return;
    }
    let w = lx.text(start);
    if sh.cmd
        && let Some(eq) = w.find('=')
        && eq > 0
        && !w.starts_with(|c: char| c.is_ascii_digit())
        && w[..eq]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        lx.mark(start, start + eq, Kind::Constant);
        lx.mark(start + eq, start + eq + 1, Kind::Operator);
        return;
    }
    if sh.cmd && !subst && sh.parens == 0 && pattern_end(lx) {
        return;
    }
    let expecting_in = sh.expect_in > 0;
    sh.expect_in = sh.expect_in.saturating_sub(1);
    let kind = if sh.next_fn {
        sh.next_fn = false;
        sh.cmd = false;
        Kind::Function
    } else if w == "{" || w == "}" {
        sh.cmd = w == "{";
        Kind::Punctuation
    } else if w == "]]" {
        Kind::Keyword
    } else if w == "!" && sh.cmd {
        Kind::Operator
    } else if sh.cmd && KEYWORDS.contains(&w) {
        sh.cmd = LEAD.contains(&w);
        match w {
            "for" | "select" | "case" => sh.expect_in = 2,
            "function" => sh.next_fn = true,
            _ => {}
        }
        Kind::Keyword
    } else if w == "in" && expecting_in {
        sh.expect_in = 0;
        Kind::Keyword
    } else if sh.cmd {
        sh.cmd = false;
        Kind::Function
    } else if w.bytes().all(|b| b.is_ascii_digit()) {
        Kind::Number
    } else {
        Kind::Plain
    };
    lx.tok(start, kind);
}

/// `$…` at the cursor: `$(…)`, `$((…))`, `${…}`, `$'…'`, `$name`, `$1`,
/// `$?`. Returns false, having moved nowhere, for a lone `$`.
fn dollar(lx: &mut Lx, st: &mut Vec<Mode>, ctx: Ctx) -> bool {
    let start = lx.i;
    match lx.peek_at(1) {
        b'(' if ctx != Ctx::Heredoc => {
            let arith = lx.peek_at(2) == b'(';
            lx.bump_n(if arith { 3 } else { 2 });
            lx.tok(start, Kind::Punctuation);
            push(
                st,
                if arith {
                    Mode::ShArith(0)
                } else {
                    Mode::ShSubst(0)
                },
            );
        }
        b'{' => {
            lx.bump_n(2);
            let mut depth = 1u32;
            while !lx.eof() {
                match lx.peek() {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            lx.bump();
                            break;
                        }
                    }
                    _ => {}
                }
                lx.bump();
            }
            lx.tok(start, Kind::Constant);
        }
        b'\'' if ctx == Ctx::Code => {
            lx.bump_n(2);
            let closed = string_body(lx, b'\'', false, true, 0);
            lx.tok(start, Kind::String);
            if !closed {
                push(
                    st,
                    Mode::Str {
                        q: b'\'',
                        triple: false,
                        esc: true,
                        hashes: 0,
                    },
                );
            }
        }
        b if b.is_ascii_alphabetic() || b == b'_' => {
            lx.bump();
            lx.eat_while(|b| b.is_ascii_alphanumeric() || b == b'_');
            lx.tok(start, Kind::Constant);
        }
        b if b.is_ascii_digit() || b"@*#?$!-".contains(&b) => {
            lx.bump_n(2);
            lx.tok(start, Kind::Constant);
        }
        _ => return false,
    }
    true
}

/// Inside double quotes: text, escapes, expansions, and the closing quote.
fn double(lx: &mut Lx, st: &mut Vec<Mode>, sh: &mut Sh) {
    let start = lx.i;
    match lx.peek() {
        b'"' => {
            lx.bump();
            lx.tok(start, Kind::String);
            st.pop();
        }
        b'$' if dollar(lx, st, Ctx::Double) => sh.cmd = matches!(st.last(), Some(Mode::ShSubst(_))),
        b'\\' => {
            lx.bump_n(2);
            lx.tok(start, Kind::String);
        }
        b'`' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            push(st, Mode::ShBacktick);
            sh.cmd = true;
        }
        _ => {
            lx.bump();
            while !lx.eof() {
                match lx.peek() {
                    b'\\' => lx.bump_n(2),
                    b'"' | b'$' | b'`' => break,
                    _ => lx.bump(),
                }
            }
            lx.tok(start, Kind::String);
        }
    }
}

/// `<<WORD`, `<<-WORD`, `<<'WORD'`, `<<E'OF'`: the body starts on the
/// next line. Quoting any part of the word makes the body literal, and the
/// quotes are not part of the word.
fn heredoc_start(lx: &mut Lx, sh: &mut Sh) {
    let start = lx.i;
    lx.bump_n(2);
    let tabs = lx.eat(b'-');
    lx.tok(start, Kind::Operator);
    lx.eat_while(|b| b == b' ' || b == b'\t');
    let at = lx.i;
    let mut word = Vec::new();
    let mut literal = false;
    while !lx.eof() {
        let b = lx.peek();
        if b == b'\'' || b == b'"' {
            literal = true;
            lx.bump();
            let from = lx.i;
            lx.eat_while(|c| c != b);
            word.extend_from_slice(&lx.s[from..lx.i]);
            lx.eat(b);
        } else if b == b'\\' {
            literal = true;
            lx.bump();
            let from = lx.i;
            lx.bump();
            word.extend_from_slice(&lx.s[from..lx.i]);
        } else if word_byte(b) {
            let from = lx.i;
            lx.bump();
            word.extend_from_slice(&lx.s[from..lx.i]);
        } else {
            break;
        }
    }
    if lx.i == at {
        return;
    }
    lx.tok(at, Kind::Constant);
    let word = String::from_utf8_lossy(&word);
    sh.heredocs.push(Mode::Heredoc {
        word: word.as_ref().into(),
        tabs,
        literal,
    });
}

/// Inside `$((…))`: numbers, names, operators and parentheses, where `<<`
/// is a shift.
fn arith(lx: &mut Lx, st: &mut Vec<Mode>) {
    let start = lx.i;
    let b = lx.peek();
    match b {
        _ if is_space(b) => lx.skip_space(),
        b'(' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            if let Some(Mode::ShArith(depth)) = st.last_mut() {
                *depth = depth.saturating_add(1);
            }
        }
        b')' => {
            match st.last_mut() {
                Some(Mode::ShArith(0)) => {
                    lx.bump();
                    lx.eat(b')');
                    st.pop();
                }
                Some(Mode::ShArith(depth)) => {
                    lx.bump();
                    *depth -= 1;
                }
                _ => lx.bump(),
            }
            lx.tok(start, Kind::Punctuation);
        }
        b'0'..=b'9' => {
            lx.eat_while(|b| b.is_ascii_alphanumeric() || b == b'#' || b == b'_');
            lx.tok(start, Kind::Number);
        }
        b'$' => {
            if !dollar(lx, st, Ctx::Double) {
                lx.bump();
            }
        }
        b'\\' => lx.bump_n(2),
        _ if b.is_ascii_alphabetic() || b == b'_' => {
            lx.eat_while(|b| b.is_ascii_alphanumeric() || b == b'_');
        }
        _ if b"+-*/%<>=!&|^~?:,".contains(&b) => {
            lx.eat_while(|b| b"+-*/%<>=!&|^~?:,".contains(&b));
            lx.tok(start, Kind::Operator);
        }
        _ => lx.bump(),
    }
}

/// A heredoc body line that expands `$name` and `${…}`.
fn heredoc_line(lx: &mut Lx) {
    let mut none = Vec::new();
    while !lx.eof() {
        let start = lx.i;
        match lx.peek() {
            b'$' if dollar(lx, &mut none, Ctx::Heredoc) => {}
            b'\\' => {
                lx.bump_n(2);
                lx.tok(start, Kind::String);
            }
            _ => {
                lx.bump();
                lx.eat_while(|b| b != b'$' && b != b'\\');
                lx.tok(start, Kind::String);
            }
        }
    }
}
