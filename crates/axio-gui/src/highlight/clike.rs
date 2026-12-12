//! The C family and its neighbours: Rust, JavaScript and TypeScript (with
//! JSX), Python, Go, C and C++, Swift and Kotlin. One lexer, a word list per
//! language, and a few turns each language takes of its own.

use super::Kind;
use super::lexer::{
    Lx, Mode, all_caps, comment_body, deep_body, is_ident, is_ident_start, is_space, number, push,
    string_body, top,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Flavor {
    Rust,
    /// JavaScript and JSX.
    Js,
    /// TypeScript, where `<` never opens JSX.
    Ts,
    /// TSX: JSX, but `<T,>` and `<T extends U>` start a generic arrow.
    Tsx,
    Python,
    Go,
    C,
    Swift,
    Kotlin,
}

pub(super) struct Spec {
    flavor: Flavor,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    constants: &'static [&'static str],
    /// Keywords whose next word is a function's name, and a type's.
    fn_words: &'static [&'static str],
    type_words: &'static [&'static str],
    line_comment: &'static str,
    block_comments: bool,
    nested_comments: bool,
    /// Whether a capitalised word is a type.
    caps_types: bool,
}

#[rustfmt::skip]
pub(super) const RUST: Spec = Spec {
    flavor: Flavor::Rust,
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
        "pub", "ref", "return", "self", "static", "struct", "super", "trait", "type", "unsafe",
        "use", "where", "while", "yield", "union", "macro_rules",
    ],
    types: &[
        "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
        "f32", "f64", "bool", "char", "str",
    ],
    constants: &["true", "false"],
    fn_words: &["fn"],
    type_words: &["struct", "enum", "trait", "type", "union"],
    line_comment: "//",
    block_comments: true,
    nested_comments: true,
    caps_types: true,
};

#[rustfmt::skip]
pub(super) const JS: Spec = Spec {
    flavor: Flavor::Js,
    keywords: &[
        "abstract", "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
        "debugger", "declare", "default", "delete", "do", "else", "enum", "export", "extends",
        "finally", "for", "from", "function", "if", "implements", "import", "in", "instanceof",
        "interface", "keyof", "let", "namespace", "new", "of", "private", "protected", "public",
        "readonly", "return", "satisfies", "static", "super", "switch", "this", "throw", "try",
        "type", "typeof", "var", "void", "while", "with", "yield",
    ],
    types: &[
        "any", "bigint", "boolean", "never", "number", "object", "string", "symbol", "unknown",
    ],
    constants: &["true", "false", "null", "undefined", "NaN", "Infinity"],
    fn_words: &["function"],
    type_words: &["class", "interface", "type", "enum"],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
    caps_types: true,
};

pub(super) const TS: Spec = Spec {
    flavor: Flavor::Ts,
    ..JS
};
pub(super) const TSX: Spec = Spec {
    flavor: Flavor::Tsx,
    ..JS
};

fn is_js(spec: &Spec) -> bool {
    matches!(spec.flavor, Flavor::Js | Flavor::Ts | Flavor::Tsx)
}

#[rustfmt::skip]
pub(super) const PYTHON: Spec = Spec {
    flavor: Flavor::Python,
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is",
        "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
        "yield",
    ],
    types: &[
        "int", "float", "str", "bytes", "bool", "list", "dict", "set", "tuple", "object", "complex",
        "frozenset", "bytearray",
    ],
    constants: &["True", "False", "None", "NotImplemented", "Ellipsis"],
    fn_words: &["def"],
    type_words: &["class"],
    line_comment: "#",
    block_comments: false,
    nested_comments: false,
    caps_types: true,
};

#[rustfmt::skip]
pub(super) const GO: Spec = Spec {
    flavor: Flavor::Go,
    keywords: &[
        "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough",
        "for", "func", "go", "goto", "if", "import", "interface", "map", "package", "range",
        "return", "select", "struct", "switch", "type", "var",
    ],
    types: &[
        "bool", "byte", "complex64", "complex128", "error", "float32", "float64", "int", "int8",
        "int16", "int32", "int64", "rune", "string", "uint", "uint8", "uint16", "uint32", "uint64",
        "uintptr", "any", "comparable",
    ],
    constants: &["true", "false", "nil", "iota"],
    fn_words: &["func"],
    type_words: &["type"],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
    caps_types: false,
};

#[rustfmt::skip]
pub(super) const C: Spec = Spec {
    flavor: Flavor::C,
    keywords: &[
        "alignas", "alignof", "asm", "auto", "break", "case", "catch", "class", "concept", "const",
        "consteval", "constexpr", "constinit", "const_cast", "continue", "co_await", "co_return",
        "co_yield", "decltype", "default", "delete", "do", "dynamic_cast", "else", "enum",
        "explicit", "export", "extern", "final", "for", "friend", "goto", "if", "inline", "mutable",
        "namespace", "new", "noexcept", "operator", "override", "private", "protected", "public",
        "register", "reinterpret_cast", "requires", "restrict", "return", "sizeof", "static",
        "static_assert", "static_cast", "struct", "switch", "template", "this", "thread_local",
        "throw", "try", "typedef", "typeid", "typename", "union", "using", "virtual", "volatile",
        "while",
    ],
    types: &[
        "void", "bool", "char", "short", "int", "long", "float", "double", "signed", "unsigned",
        "size_t", "ssize_t", "ptrdiff_t", "intptr_t", "uintptr_t", "int8_t", "int16_t", "int32_t",
        "int64_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "wchar_t", "char8_t", "char16_t",
        "char32_t",
    ],
    constants: &["true", "false", "NULL", "nullptr"],
    fn_words: &[],
    type_words: &["struct", "class", "enum", "union", "typename"],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
    caps_types: true,
};

#[rustfmt::skip]
pub(super) const SWIFT: Spec = Spec {
    flavor: Flavor::Swift,
    keywords: &[
        "actor", "any", "as", "associatedtype", "async", "await", "break", "case", "catch", "class",
        "continue", "convenience", "default", "defer", "deinit", "do", "dynamic", "else", "enum",
        "extension", "fallthrough", "fileprivate", "final", "for", "func", "guard", "if", "import",
        "in", "indirect", "init", "inout", "internal", "is", "lazy", "let", "mutating",
        "nonisolated", "nonmutating", "open", "operator", "override", "precedencegroup", "private",
        "protocol", "public", "repeat", "required", "rethrows", "return", "self", "some", "static",
        "struct", "subscript", "super", "switch", "throw", "throws", "try", "typealias", "unowned",
        "var", "weak", "where", "while",
    ],
    types: &[],
    constants: &["true", "false", "nil"],
    fn_words: &["func"],
    type_words: &[
        "class", "struct", "enum", "protocol", "extension", "actor", "typealias",
    ],
    line_comment: "//",
    block_comments: true,
    nested_comments: true,
    caps_types: true,
};

#[rustfmt::skip]
pub(super) const KOTLIN: Spec = Spec {
    flavor: Flavor::Kotlin,
    keywords: &[
        "abstract", "actual", "annotation", "as", "break", "by", "catch", "class", "companion",
        "const", "constructor", "continue", "crossinline", "data", "do", "else", "enum", "expect",
        "external", "final", "finally", "for", "fun", "if", "import", "in", "infix", "init",
        "inline", "inner", "interface", "internal", "is", "lateinit", "noinline", "object", "open",
        "operator", "out", "override", "package", "private", "protected", "public", "reified",
        "return", "sealed", "super", "suspend", "tailrec", "this", "throw", "try", "typealias",
        "val", "var", "vararg", "when", "where", "while",
    ],
    types: &[],
    constants: &["true", "false", "null"],
    fn_words: &["fun"],
    type_words: &["class", "interface", "object", "typealias"],
    line_comment: "//",
    block_comments: true,
    nested_comments: true,
    caps_types: true,
};

/// What the lexer knows within one line.
struct Cx {
    /// The kind the next word takes, after `fn`, `class` and the like.
    next: Option<Kind>,
    /// Whether an expression may start here: a `/` is a regex and a `<` a
    /// JSX tag.
    expr: bool,
    /// A regex already failed to close on this line, so none will.
    no_regex: bool,
    /// Where the line's text starts, for C's `#` directives.
    first: usize,
    /// The last word was `if`, `while`, `for` or `with`, whose `(…)` is a
    /// header that a statement, and so a regex, may follow.
    ctl: bool,
    /// For each `(` open on this line, whether it starts such a header.
    parens: Vec<bool>,
}

pub(super) fn lex(spec: &Spec, lx: &mut Lx, st: &mut Vec<Mode>, base: usize) {
    let first = lx.i + lx.rest().iter().take_while(|b| is_space(**b)).count();
    let mut cx = Cx {
        next: None,
        expr: true,
        no_regex: false,
        first,
        ctl: false,
        parens: Vec::new(),
    };
    if let Some(Mode::Value) = top(st, base) {
        st.pop();
        cx.expr = false;
    }
    while !lx.eof() {
        let start = lx.i;
        let depth = st.len();
        match top(st, base) {
            Some(Mode::Comment(depth)) => {
                let depth = comment_body(lx, spec.nested_comments, *depth);
                lx.tok(start, Kind::Comment);
                match st.last_mut() {
                    _ if depth == 0 => {
                        st.pop();
                    }
                    Some(Mode::Comment(d)) => *d = depth,
                    _ => {}
                }
            }
            Some(&Mode::Str {
                q,
                triple,
                esc,
                hashes,
            }) => {
                let closed = string_body(lx, q, triple, esc, hashes);
                lx.tok(start, Kind::String);
                if closed {
                    st.pop();
                }
            }
            Some(Mode::RawDelim(close)) => {
                let closed = raw_body(lx, close);
                lx.tok(start, Kind::String);
                if closed {
                    st.pop();
                }
            }
            Some(Mode::Template) => template(lx, st),
            Some(Mode::JsxTag) => jsx_tag(lx, st),
            Some(Mode::JsxText) => jsx_text(lx, st),
            None | Some(Mode::Interp(_)) => code(spec, lx, st, base, &mut cx),
            Some(Mode::Deep { .. }) => deep_body(lx, st),
            // A frame another language left; not expected, so go plain.
            Some(_) => lx.i = lx.end,
        }
        if st.len() > depth && matches!(st.last(), Some(Mode::Interp(_))) {
            cx.expr = true;
        }
        debug_assert!(lx.i > start || lx.eof(), "no progress at {start}");
        if lx.i == start {
            lx.bump();
        }
    }
    // Whether the next line's `/` divides depends on how this one ended.
    if is_js(spec) && !cx.expr && matches!(top(st, base), None | Some(Mode::Interp(_))) {
        push(st, Mode::Value);
    }
}

fn code(spec: &Spec, lx: &mut Lx, st: &mut Vec<Mode>, base: usize, cx: &mut Cx) {
    let start = lx.i;
    let b = lx.peek();
    if is_space(b) {
        lx.skip_space();
        return;
    }
    let next = cx.next.take();
    let ctl = std::mem::take(&mut cx.ctl);
    let js = is_js(spec);
    if lx.at(spec.line_comment) {
        lx.finish(start, Kind::Comment);
        return;
    }
    if spec.block_comments && lx.at("/*") {
        lx.bump_n(2);
        let depth = comment_body(lx, spec.nested_comments, 1);
        lx.tok(start, Kind::Comment);
        if depth > 0 {
            push(st, Mode::Comment(depth));
        }
        return;
    }
    let mut expr = true;
    match b {
        b'"' => {
            quoted(spec, lx, st, b);
            expr = false;
        }
        b'\'' if spec.flavor == Flavor::Rust => {
            lifetime_or_char(lx);
            expr = false;
        }
        b'\'' if matches!(spec.flavor, Flavor::Go | Flavor::C | Flavor::Kotlin) => {
            char_literal(lx);
            expr = false;
        }
        b'\'' => {
            quoted(spec, lx, st, b);
            expr = false;
        }
        b'`' if js => {
            lx.bump();
            lx.tok(start, Kind::String);
            push(st, Mode::Template);
            expr = false;
        }
        b'`' if spec.flavor == Flavor::Go => {
            lx.bump();
            let closed = string_body(lx, b'`', false, false, 0);
            lx.tok(start, Kind::String);
            if !closed {
                push(
                    st,
                    Mode::Str {
                        q: b'`',
                        triple: false,
                        esc: false,
                        hashes: 0,
                    },
                );
            }
            expr = false;
        }
        b'0'..=b'9' => {
            number(lx);
            lx.tok(start, Kind::Number);
            expr = false;
        }
        b'.' if lx.peek_at(1).is_ascii_digit() && !is_ident(lx.prev()) && lx.prev() != b'.' => {
            number(lx);
            lx.tok(start, Kind::Number);
            expr = false;
        }
        _ if is_ident_start(b) || (b == b'$' && js) => {
            expr = word(spec, lx, st, cx, next);
        }
        b'@' if !matches!(spec.flavor, Flavor::Rust | Flavor::Go | Flavor::C)
            && is_ident_start(lx.peek_at(1)) =>
        {
            lx.bump();
            lx.eat_while(|b| is_ident(b) || b == b'.');
            lx.tok(start, Kind::Attribute);
        }
        b'#' => hash(spec, lx, st, cx),
        b'{' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            if let Some(Mode::Interp(depth)) = st.last_mut() {
                *depth = depth.saturating_add(1);
            }
        }
        b'}' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            match top(st, base) {
                Some(Mode::Interp(0)) => {
                    st.pop();
                }
                Some(Mode::Interp(_)) => {
                    if let Some(Mode::Interp(depth)) = st.last_mut() {
                        *depth -= 1;
                    }
                }
                _ => {}
            }
            expr = false;
        }
        b')' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            expr = cx.parens.pop() == Some(true);
        }
        b'(' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            cx.parens.push(ctl);
        }
        b']' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            expr = false;
        }
        b'[' | b',' | b';' | b'.' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            expr = b != b'.';
        }
        b':' => {
            lx.bump();
            let kind = if lx.eat(b'=') {
                Kind::Operator
            } else {
                Kind::Punctuation
            };
            lx.tok(start, kind);
        }
        b'<' if matches!(spec.flavor, Flavor::Js | Flavor::Tsx)
            && cx.expr
            && (lx.peek_at(1).is_ascii_alphabetic() || lx.peek_at(1) == b'>')
            && !(spec.flavor == Flavor::Tsx && generic_head(lx)) =>
        {
            jsx_open(lx, st);
            expr = false;
        }
        b'/' if js && cx.expr && !cx.no_regex => {
            if regex(lx) {
                lx.tok(start, Kind::String);
                expr = false;
            } else {
                cx.no_regex = true;
                lx.bump();
                lx.tok(start, Kind::Operator);
            }
        }
        b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'<' | b'>' | b'!' | b'&' | b'|' | b'^'
        | b'~' | b'?' | b'@' => {
            lx.bump();
            lx.tok(start, Kind::Operator);
        }
        _ => {
            lx.bump();
            expr = false;
        }
    }
    cx.expr = expr;
}

/// A word: a keyword, a name, or a string's prefix. Returns whether an
/// expression may follow it.
fn word(spec: &Spec, lx: &mut Lx, st: &mut Vec<Mode>, cx: &mut Cx, next: Option<Kind>) -> bool {
    let start = lx.i;
    lx.bump();
    lx.eat_while(|b| is_ident(b) || (b == b'$' && is_js(spec)));
    let w = lx.text(start);
    if string_prefix(spec, lx, st, w, start) {
        return false;
    }
    let kind = if spec.keywords.contains(&w) {
        cx.ctl = matches!(w, "if" | "while" | "for" | "with");
        if spec.fn_words.contains(&w) {
            cx.next = Some(Kind::Function);
        } else if spec.type_words.contains(&w) {
            cx.next = Some(Kind::Type);
        }
        Kind::Keyword
    } else if spec.constants.contains(&w) {
        Kind::Constant
    } else if spec.types.contains(&w) {
        Kind::Type
    } else if let Some(kind) = next {
        kind
    } else if all_caps(w) {
        Kind::Constant
    } else if spec.caps_types && w.starts_with(|c: char| c.is_ascii_uppercase()) {
        Kind::Type
    } else if lx.peek() == b'(' {
        Kind::Function
    } else if spec.flavor == Flavor::Rust
        && lx.peek() == b'!'
        && matches!(lx.peek_at(1), b'(' | b'[' | b'{')
    {
        lx.bump();
        Kind::Function
    } else {
        Kind::Plain
    };
    lx.tok(start, kind);
    kind == Kind::Keyword && !matches!(w, "this" | "super" | "self")
}

/// Strings that start with a word: Rust's `r#"…"#` and `b"…"`, Python's
/// `f"…"`, C's `L"…"` and `R"(…)"`. Returns whether it was one.
fn string_prefix(spec: &Spec, lx: &mut Lx, st: &mut Vec<Mode>, w: &str, start: usize) -> bool {
    let q = lx.peek();
    match spec.flavor {
        Flavor::Rust => {
            if matches!(w, "r" | "br" | "cr") && matches!(q, b'"' | b'#') {
                return raw_hashed(lx, st, start, true);
            }
            if matches!(w, "b" | "c") && q == b'"' {
                lx.tok(start, Kind::String);
                quoted(spec, lx, st, q);
                return true;
            }
            if w == "b" && q == b'\'' {
                lx.tok(start, Kind::String);
                char_literal(lx);
                return true;
            }
            false
        }
        Flavor::Python => {
            let prefix = w.len() <= 2 && w.bytes().all(|b| b"rRbBuUfFtT".contains(&b));
            if prefix && matches!(q, b'"' | b'\'') {
                lx.tok(start, Kind::String);
                quoted(spec, lx, st, q);
                return true;
            }
            false
        }
        Flavor::C => {
            if matches!(w, "R" | "LR" | "uR" | "UR" | "u8R") && q == b'"' && cpp_raw(lx, st) {
                lx.tok(start, Kind::String);
                return true;
            }
            if matches!(w, "L" | "u" | "U" | "u8") && matches!(q, b'"' | b'\'') {
                lx.tok(start, Kind::String);
                if q == b'"' {
                    quoted(spec, lx, st, q);
                } else {
                    char_literal(lx);
                }
                return true;
            }
            false
        }
        _ => false,
    }
}

/// A quoted string from its opening quote at the cursor, as the language
/// has it: triple quotes, escapes, and whether it may run on past the line.
fn quoted(spec: &Spec, lx: &mut Lx, st: &mut Vec<Mode>, q: u8) {
    let start = lx.i;
    let tripled = matches!(spec.flavor, Flavor::Python | Flavor::Swift | Flavor::Kotlin)
        && lx.peek_at(1) == q
        && lx.peek_at(2) == q;
    let (triple, esc, multi) = match spec.flavor {
        Flavor::Rust => (false, true, true),
        Flavor::Kotlin if tripled => (true, false, true),
        _ if tripled => (true, true, true),
        _ => (false, true, false),
    };
    lx.bump_n(if triple { 3 } else { 1 });
    let closed = string_body(lx, q, triple, esc, 0);
    lx.tok(start, Kind::String);
    if !closed && multi {
        push(
            st,
            Mode::Str {
                q,
                triple,
                esc,
                hashes: 0,
            },
        );
    }
}

/// Rust's `r#"…"#` and Swift's `#"…"#`, from the hashes at the cursor.
/// Returns false, having moved nowhere, when no quote follows them.
fn raw_hashed(lx: &mut Lx, st: &mut Vec<Mode>, start: usize, rust: bool) -> bool {
    let mut hashes = 0usize;
    while hashes <= u8::MAX as usize && lx.peek_at(hashes) == b'#' {
        hashes += 1;
    }
    if hashes > u8::MAX as usize || lx.peek_at(hashes) != b'"' {
        return false;
    }
    let triple = !rust && lx.peek_at(hashes + 1) == b'"' && lx.peek_at(hashes + 2) == b'"';
    lx.bump_n(hashes + if triple { 3 } else { 1 });
    let hashes = hashes as u8;
    // Rust's raw strings take no escapes; Swift's take `\#(…)` only.
    let esc = false;
    let closed = string_body(lx, b'"', triple, esc, hashes);
    lx.tok(start, Kind::String);
    if !closed && (rust || triple) {
        push(
            st,
            Mode::Str {
                q: b'"',
                triple,
                esc,
                hashes,
            },
        );
    }
    true
}

/// C++'s `R"delim(…)delim"`, from the quote at the cursor.
fn cpp_raw(lx: &mut Lx, st: &mut Vec<Mode>) -> bool {
    let rest = lx.rest();
    let delim_len = rest[1..]
        .iter()
        .take(17)
        .position(|b| *b == b'(')
        .filter(|n| {
            rest[1..1 + n]
                .iter()
                .all(|b| !is_space(*b) && !b"()\\\"".contains(b))
        });
    let Some(n) = delim_len else {
        return false;
    };
    lx.count(n + 1);
    let delim = std::str::from_utf8(&rest[1..1 + n]).unwrap_or("");
    let close: std::sync::Arc<str> = format!("){delim}\"").into();
    lx.i += n + 2;
    if !raw_body(lx, &close) {
        push(st, Mode::RawDelim(close));
    }
    true
}

/// A C++ raw string's body up to and past `close`: whether it closed.
fn raw_body(lx: &mut Lx, close: &str) -> bool {
    while !lx.eof() {
        if lx.peek() == b')' && lx.at(close) {
            lx.i += close.len();
            return true;
        }
        lx.bump();
    }
    false
}

/// `'a'`, `'\n'`, `'\u{1F600}'`, `'é'`; a lone quote is punctuation.
fn char_literal(lx: &mut Lx) {
    let start = lx.i;
    lx.bump();
    let mut n = 0;
    while !lx.eof() && n < 12 {
        match lx.peek() {
            b'\\' => lx.bump_n(2),
            b'\'' => {
                lx.bump();
                lx.tok(start, Kind::String);
                return;
            }
            _ => lx.bump(),
        }
        n += 1;
    }
    lx.i = start + 1;
    lx.tok(start, Kind::Punctuation);
}

/// Rust: `'a'` is a char, `'a` a lifetime or a label.
fn lifetime_or_char(lx: &mut Lx) {
    let start = lx.i;
    let one = lx.peek_at(1);
    if one == b'\\' {
        return char_literal(lx);
    }
    if one != b'\'' && one != 0 {
        // The character after the quote, however many bytes it takes.
        lx.bump();
        lx.bump();
        if lx.peek() == b'\'' {
            lx.bump();
            lx.tok(start, Kind::String);
            return;
        }
        if is_ident_start(one) {
            lx.eat_while(is_ident);
            lx.tok(start, Kind::Type);
            return;
        }
        lx.i = start;
    }
    lx.bump();
    lx.tok(start, Kind::Punctuation);
}

/// `#`: Rust's attributes, C's directives, Swift's raw strings and
/// directives.
fn hash(spec: &Spec, lx: &mut Lx, st: &mut Vec<Mode>, cx: &Cx) {
    let start = lx.i;
    match spec.flavor {
        Flavor::Rust
            if lx.peek_at(1) == b'[' || (lx.peek_at(1) == b'!' && lx.peek_at(2) == b'[') =>
        {
            let mut depth = 0u32;
            while !lx.eof() {
                match lx.peek() {
                    b'[' => depth += 1,
                    b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            lx.bump();
                            break;
                        }
                    }
                    _ => {}
                }
                lx.bump();
            }
            lx.tok(start, Kind::Attribute);
        }
        Flavor::C if start == cx.first => {
            lx.bump();
            lx.skip_space();
            let word = lx.i;
            lx.eat_while(is_ident);
            lx.tok(start, Kind::Attribute);
            if matches!(lx.text(word), "include" | "import" | "include_next") {
                lx.skip_space();
                if lx.peek() == b'<' {
                    let open = lx.i;
                    lx.eat_while(|b| b != b'>');
                    lx.eat(b'>');
                    lx.tok(open, Kind::String);
                }
            }
        }
        Flavor::Swift if matches!(lx.peek_at(1), b'"' | b'#') => {
            if !raw_hashed(lx, st, start, false) {
                // No later `#` of this run opens a raw string either.
                lx.eat_while(|b| b == b'#');
                lx.tok(start, Kind::Punctuation);
            }
        }
        Flavor::Swift if is_ident_start(lx.peek_at(1)) => {
            lx.bump();
            lx.eat_while(is_ident);
            lx.tok(start, Kind::Keyword);
        }
        _ => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
        }
    }
}

/// A template literal's text, up to its end or a `${`.
fn template(lx: &mut Lx, st: &mut Vec<Mode>) {
    let start = lx.i;
    while !lx.eof() {
        match lx.peek() {
            b'\\' => lx.bump_n(2),
            b'`' => {
                lx.bump();
                lx.tok(start, Kind::String);
                st.pop();
                return;
            }
            b'$' if lx.peek_at(1) == b'{' => {
                lx.tok(start, Kind::String);
                let open = lx.i;
                lx.bump_n(2);
                lx.tok(open, Kind::Punctuation);
                push(st, Mode::Interp(0));
                return;
            }
            _ => lx.bump(),
        }
    }
    lx.tok(start, Kind::String);
}

/// A regex literal from the `/` at the cursor, with its flags: whether one
/// closes on this line. The cursor moves only when it does.
fn regex(lx: &mut Lx) -> bool {
    let rest = lx.rest();
    let mut k = 1;
    let mut class = false;
    while k < rest.len() {
        match rest[k] {
            b'\\' => k += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => {
                lx.count(k + 1);
                lx.i += k + 1;
                lx.eat_while(|b| b.is_ascii_alphabetic());
                return true;
            }
            _ => {}
        }
        k += 1;
    }
    lx.count(rest.len());
    false
}

fn tag_name(b: u8) -> bool {
    is_ident(b) || matches!(b, b'.' | b':' | b'-' | b'$')
}

/// TSX: whether the `<` at the cursor opens a generic arrow's type
/// parameters, `<T,>` or `<T extends U>`, rather than a tag.
fn generic_head(lx: &mut Lx) -> bool {
    let rest = lx.rest();
    let look = &rest[..rest.len().min(64)];
    lx.count(look.len());
    let mut k = 1;
    let skip = |k: &mut usize| {
        while *k < look.len() && is_space(look[*k]) {
            *k += 1;
        }
    };
    skip(&mut k);
    let name = k;
    while k < look.len() && is_ident(look[k]) {
        k += 1;
    }
    if k == name {
        return false;
    }
    skip(&mut k);
    look.get(k) == Some(&b',')
        || (look[k.min(look.len())..].starts_with(b"extends")
            && !look.get(k + 7).is_some_and(|b| is_ident(*b)))
}

/// A JSX tag or fragment opening at the `<` under the cursor.
fn jsx_open(lx: &mut Lx, st: &mut Vec<Mode>) {
    let start = lx.i;
    lx.bump();
    if lx.eat(b'>') {
        lx.tok(start, Kind::Punctuation);
        push(st, Mode::JsxText);
        return;
    }
    lx.tok(start, Kind::Punctuation);
    let name = lx.i;
    lx.eat_while(tag_name);
    lx.tok(name, Kind::Tag);
    push(st, Mode::JsxTag);
}

/// Inside a JSX tag: attributes, their values, and its end.
fn jsx_tag(lx: &mut Lx, st: &mut Vec<Mode>) {
    let start = lx.i;
    match lx.peek() {
        b if is_space(b) => lx.skip_space(),
        b'/' if lx.peek_at(1) == b'>' => {
            lx.bump_n(2);
            lx.tok(start, Kind::Punctuation);
            st.pop();
        }
        b'>' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            if let Some(top) = st.last_mut() {
                *top = Mode::JsxText;
            }
        }
        b'{' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            push(st, Mode::Interp(0));
        }
        b'=' => {
            lx.bump();
            lx.tok(start, Kind::Operator);
        }
        q @ (b'"' | b'\'') => {
            lx.bump();
            lx.eat_while(|b| b != q);
            lx.eat(q);
            lx.tok(start, Kind::String);
        }
        b if is_ident_start(b) => {
            lx.eat_while(tag_name);
            lx.tok(start, Kind::Attribute);
        }
        _ => lx.bump(),
    }
}

/// A JSX element's children: plain text, `{…}`, child tags, and the
/// closing tag.
fn jsx_text(lx: &mut Lx, st: &mut Vec<Mode>) {
    let start = lx.i;
    match lx.peek() {
        b'{' => {
            lx.bump();
            lx.tok(start, Kind::Punctuation);
            push(st, Mode::Interp(0));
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
            st.pop();
        }
        b'<' if lx.peek_at(1).is_ascii_alphabetic() || lx.peek_at(1) == b'>' => jsx_open(lx, st),
        _ => {
            lx.bump();
            lx.eat_while(|b| b != b'{' && b != b'<');
        }
    }
}
