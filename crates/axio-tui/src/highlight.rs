//! Keywords, strings, comments and numbers in fenced code, coloured from
//! the terminal's own 16 colours so that its palette decides the look.
//! Never 24-bit colour: that would override the palette. A small lexer
//! driven by the table of languages below: it streams with the text,
//! holding back only a word that may not be finished.

const NO_COLOR: &str = "\x1b[39m";
const DIM: &str = "\x1b[2m";
const NO_DIM: &str = "\x1b[22m";

/// The colour of each kind of token. Comments are dim in every theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    keyword: &'static str,
    string: &'static str,
    number: &'static str,
}

/// Magenta keywords, green strings, yellow numbers.
const DARK: Theme = Theme {
    keyword: "\x1b[35m",
    string: "\x1b[32m",
    number: "\x1b[33m",
};

/// Blue keywords, green strings, magenta numbers: no yellow on white.
const LIGHT: Theme = Theme {
    keyword: "\x1b[34m",
    string: "\x1b[32m",
    number: "\x1b[35m",
};

/// The names the `theme` setting takes; the first is the default.
pub const THEMES: [&str; 3] = ["dark", "light", "none"];

/// The theme the `theme` setting names: `none` turns highlighting off, and
/// unset or unknown is `dark`.
pub fn theme(name: Option<&str>) -> Option<Theme> {
    match name {
        Some("none") => None,
        Some("light") => Some(LIGHT),
        _ => Some(DARK),
    }
}

struct Lang {
    /// The names a fence gives it, lower case, and its keywords, each
    /// list one string split at spaces: a slice of strings would cost a
    /// pointer and a relocation per word in the binary.
    names: &'static str,
    keywords: &'static str,
    /// What starts a comment to the end of the line: `//`, `#` or none.
    line: &'static str,
    /// Whether `/* */` comments exist.
    block: bool,
    quotes: &'static str,
}

const C_LIKE: &str = "\"'";

const LANGS: &[Lang] = &[
    Lang {
        names: "rust rs",
        keywords: "as async await break const continue crate dyn else enum extern false fn for \
            if impl in let loop match mod move mut pub ref return self Self static \
            struct super trait true type unsafe use where while",
        line: "//",
        block: true,
        // A lone quote is a lifetime as often as a char.
        quotes: "\"",
    },
    Lang {
        names: "python py python3",
        keywords: "and as assert async await break class continue def del elif else except \
            False finally for from global if import in is lambda None nonlocal not or \
            pass raise return True try while with yield",
        line: "#",
        block: false,
        quotes: C_LIKE,
    },
    Lang {
        names: "javascript js jsx mjs cjs typescript ts tsx",
        keywords: "async await break case catch class const continue default delete do else \
            enum export extends false finally for from function if implements import in \
            instanceof interface let new null of return static super switch this throw \
            true try type typeof undefined var void while yield",
        line: "//",
        block: true,
        quotes: "\"'`",
    },
    Lang {
        names: "go golang",
        keywords: "break case chan const continue default defer else fallthrough false for func \
            go goto if import interface map nil package range return select struct \
            switch true type var",
        line: "//",
        block: true,
        quotes: "\"'`",
    },
    Lang {
        names: "sh bash shell zsh console",
        keywords: "case do done elif else esac export fi for function if in local return then \
            until while",
        line: "#",
        block: false,
        quotes: C_LIKE,
    },
    Lang {
        names: "json jsonc",
        keywords: "true false null",
        line: "//",
        block: true,
        quotes: "\"",
    },
    Lang {
        names: "toml yaml yml",
        keywords: "true false null yes no",
        line: "#",
        block: false,
        quotes: C_LIKE,
    },
    Lang {
        names: "c h cpp c++ cc hpp",
        keywords: "auto break case char class const continue default do double else enum extern \
            false float for goto if int long namespace NULL nullptr return short signed \
            sizeof static struct switch true typedef union unsigned void volatile while",
        line: "//",
        block: true,
        quotes: C_LIKE,
    },
];

#[derive(Clone, Copy, PartialEq)]
enum State {
    Code,
    Str(char),
    /// After a backslash in a string.
    Escape(char),
    Line,
    Block,
}

/// One code block's lexer. Strings and line comments end with their line;
/// a block comment carries on to the next.
pub struct Highlighter {
    lang: &'static Lang,
    theme: Theme,
    state: State,
    /// An identifier or number not yet known to be whole.
    word: String,
    /// A `/` held until the next character says whether a comment starts.
    slash: bool,
    /// The character before, a space at the start of a line.
    prev: char,
    /// Whether this line has printed anything yet.
    started: bool,
}

impl Highlighter {
    /// A lexer for the language a fence's info string names, or none when
    /// the language is unknown or the theme is `none`.
    pub fn new(info: &str, theme: Option<Theme>) -> Option<Highlighter> {
        let name = info.split_whitespace().next()?.to_ascii_lowercase();
        let lang = LANGS
            .iter()
            .find(|l| l.names.split(' ').any(|n| n == name))?;
        Some(Highlighter {
            lang,
            theme: theme?,
            state: State::Code,
            word: String::new(),
            slash: false,
            prev: ' ',
            started: false,
        })
    }

    /// Colours `text`, part of one line, and returns what can print now.
    pub fn feed(&mut self, text: &str) -> String {
        let mut out = String::new();
        if !self.started && !text.is_empty() {
            self.started = true;
            match self.state {
                State::Block => out.push_str(DIM),
                State::Str(_) => out.push_str(self.theme.string),
                _ => {}
            }
        }
        for c in text.chars() {
            self.step(c, &mut out);
        }
        out
    }

    /// Ends the line: prints what was held and closes any open colour.
    pub fn end_line(&mut self) -> String {
        let mut out = String::new();
        if std::mem::take(&mut self.slash) {
            out.push('/');
        }
        self.word(&mut out);
        match self.state {
            State::Str(_) | State::Escape(_) if self.started => out.push_str(NO_COLOR),
            State::Line => out.push_str(NO_DIM),
            State::Block if self.started => out.push_str(NO_DIM),
            _ => {}
        }
        // Block comments, Go raw strings and JavaScript templates go on to
        // the next line; the colour is turned on again there.
        self.state = match self.state {
            State::Block => State::Block,
            State::Str('`') | State::Escape('`') => State::Str('`'),
            _ => State::Code,
        };
        self.prev = ' ';
        self.started = false;
        out
    }

    fn step(&mut self, c: char, out: &mut String) {
        let entering = self.state == State::Code;
        match self.state {
            State::Str(q) => {
                out.push(c);
                if c == '\\' {
                    self.state = State::Escape(q);
                } else if c == q {
                    out.push_str(NO_COLOR);
                    self.state = State::Code;
                }
            }
            State::Escape(q) => {
                out.push(c);
                self.state = State::Str(q);
            }
            State::Line => out.push(c),
            State::Block => {
                out.push(c);
                if self.prev == '*' && c == '/' {
                    out.push_str(NO_DIM);
                    self.state = State::Code;
                }
            }
            State::Code => self.code(c, out),
        }
        // The star that opens a comment does not also close it: `/*/`.
        self.prev = if entering && self.state == State::Block {
            ' '
        } else {
            c
        };
    }

    fn code(&mut self, c: char, out: &mut String) {
        let lang = self.lang;
        if std::mem::take(&mut self.slash) {
            if c == '/' && lang.line == "//" {
                out.push_str(DIM);
                out.push_str("//");
                self.state = State::Line;
                return;
            }
            if c == '*' && lang.block {
                out.push_str(DIM);
                out.push_str("/*");
                self.state = State::Block;
                return;
            }
            out.push('/');
        }
        if c.is_alphanumeric() || c == '_' {
            self.word.push(c);
            return;
        }
        self.word(out);
        if c == '/' && (lang.line == "//" || lang.block) {
            self.slash = true;
        } else if c == '#' && lang.line == "#" && self.prev.is_whitespace() {
            out.push_str(DIM);
            out.push('#');
            self.state = State::Line;
        } else if lang.quotes.contains(c) {
            out.push_str(self.theme.string);
            out.push(c);
            self.state = State::Str(c);
        } else {
            out.push(c);
        }
    }

    /// Prints the held word in its colour.
    fn word(&mut self, out: &mut String) {
        if self.word.is_empty() {
            return;
        }
        let color = if self.word.starts_with(|c: char| c.is_ascii_digit()) {
            Some(self.theme.number)
        } else if self.lang.keywords.split(' ').any(|k| k == self.word) {
            Some(self.theme.keyword)
        } else {
            None
        };
        match color {
            Some(color) => {
                out.push_str(color);
                out.push_str(&self.word);
                out.push_str(NO_COLOR);
            }
            None => out.push_str(&self.word),
        }
        self.word.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: &str = "\x1b[35m";
    const S: &str = "\x1b[32m";
    const N: &str = "\x1b[33m";
    const E: &str = NO_COLOR;

    fn line(lang: &str, text: &str) -> String {
        let mut h = Highlighter::new(lang, theme(None)).expect(lang);
        h.feed(text) + &h.end_line()
    }

    /// Each language in the table, through one of its names.
    #[test]
    fn every_language_in_the_table() {
        let cases = [
            (
                "rust",
                r#"let n = 42; // "x""#,
                format!("{K}let{E} n = {N}42{E}; {DIM}// \"x\"{NO_DIM}"),
            ),
            (
                "python",
                "def f(): return 'a' # done",
                format!("{K}def{E} f(): {K}return{E} {S}'a'{E} {DIM}# done{NO_DIM}"),
            ),
            (
                "ts",
                "const s = `t${1}`; /* c */ x",
                format!("{K}const{E} s = {S}`t${{1}}`{E}; {DIM}/* c */{NO_DIM} x"),
            ),
            (
                "go",
                "func main() { return nil }",
                format!("{K}func{E} main() {{ {K}return{E} {K}nil{E} }}"),
            ),
            (
                "bash",
                "if [ \"$a\" ]; then echo ${#a}; fi # end",
                format!(
                    "{K}if{E} [ {S}\"$a\"{E} ]; {K}then{E} echo ${{#a}}; {K}fi{E} {DIM}# end{NO_DIM}"
                ),
            ),
            (
                "json",
                r#"{"a": [1, true, null]}"#,
                format!("{{{S}\"a\"{E}: [{N}1{E}, {K}true{E}, {K}null{E}]}}"),
            ),
            (
                "toml",
                "on = true # yes",
                format!("on = {K}true{E} {DIM}# yes{NO_DIM}"),
            ),
            (
                "yaml",
                "name: 'x' # note",
                format!("name: {S}'x'{E} {DIM}# note{NO_DIM}"),
            ),
            (
                "c",
                "int x = 0x1F; // hex",
                format!("{K}int{E} x = {N}0x1F{E}; {DIM}// hex{NO_DIM}"),
            ),
        ];
        for (lang, text, want) in cases {
            assert_eq!(line(lang, text), want, "{lang}");
        }
    }

    #[test]
    fn the_tables_split_into_single_words() {
        for l in LANGS {
            for list in [l.names, l.keywords] {
                assert!(
                    list.split(' ')
                        .all(|w| !w.is_empty() && !w.contains(char::is_whitespace))
                );
            }
        }
    }

    #[test]
    fn unknown_languages_and_theme_none_are_not_highlighted() {
        assert!(Highlighter::new("brainfuck", theme(None)).is_none());
        assert!(Highlighter::new("", theme(None)).is_none());
        assert!(Highlighter::new("rust", theme(Some("none"))).is_none());
        assert!(Highlighter::new("Rust title=x", theme(None)).is_some());
    }

    #[test]
    fn light_theme_avoids_yellow() {
        let mut h = Highlighter::new("rust", theme(Some("light"))).unwrap();
        assert_eq!(
            h.feed("fn f() { 1 }") + &h.end_line(),
            format!("\x1b[34mfn{E} f() {{ \x1b[35m1{E} }}")
        );
    }

    #[test]
    fn strings_keep_escaped_quotes_and_close_at_line_end() {
        assert_eq!(
            line("js", r#"a("x\"y", 'open"#),
            format!("a({S}\"x\\\"y\"{E}, {S}'open{E}")
        );
        assert_eq!(line("rust", "f<'a>(x: &'a str)"), "f<'a>(x: &'a str)");
    }

    #[test]
    fn block_comments_carry_over_lines() {
        let mut h = Highlighter::new("c", theme(None)).unwrap();
        assert_eq!(
            h.feed("x /* a") + &h.end_line(),
            format!("x {DIM}/* a{NO_DIM}")
        );
        assert_eq!(h.end_line(), "", "an empty line opens nothing");
        assert_eq!(
            h.feed("b */ int") + &h.end_line(),
            format!("{DIM}b */{NO_DIM} {K}int{E}")
        );
        assert_eq!(line("c", "/*/ x"), format!("{DIM}/*/ x{NO_DIM}"));
        assert_eq!(
            line("c", "/* /*/ int"),
            format!("{DIM}/* /*/{NO_DIM} {K}int{E}"),
            "only the opening star is not a closing one"
        );
    }

    /// Go's raw strings and JavaScript's templates go on over lines; each
    /// line still ends with the colour off.
    #[test]
    fn backtick_strings_carry_over_lines() {
        let mut h = Highlighter::new("go", theme(None)).unwrap();
        assert_eq!(h.feed("s := `a") + &h.end_line(), format!("s := {S}`a{E}"));
        assert_eq!(h.end_line(), "", "an empty line opens nothing");
        assert_eq!(h.feed("b` + x") + &h.end_line(), format!("{S}b`{E} + x"));
    }

    #[test]
    fn division_is_not_a_comment() {
        assert_eq!(line("go", "a / b"), "a / b");
        assert_eq!(line("go", "a/"), "a/");
    }

    /// Streaming in any pieces prints the same bytes as the whole line,
    /// holding back only a word that may go on.
    #[test]
    fn same_output_however_the_text_is_split() {
        let text = r#"let s = "a b"; // c /* d */ 7"#;
        let whole = line("rust", text);
        for at in 0..=text.len() {
            let mut h = Highlighter::new("rust", theme(None)).unwrap();
            let mut out = h.feed(&text[..at]);
            out += &h.feed(&text[at..]);
            out += &h.end_line();
            assert_eq!(out, whole, "split at {at}");
        }
        let mut h = Highlighter::new("rust", theme(None)).unwrap();
        assert_eq!(h.feed("let x = 1"), format!("{K}let{E} x = "));
        assert_eq!(h.feed("0"), "");
        assert_eq!(h.end_line(), format!("{N}10{E}"));
    }
}
