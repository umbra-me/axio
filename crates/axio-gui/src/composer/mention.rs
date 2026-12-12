//! `@` mentions in draft text: `@path/to/file`, `@"a path with spaces"` and
//! `@thread:<id>`. Parsing and writing only; the caller resolves them.

use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mention {
    File(String),
    Thread(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Bytes of the text the mention spans, `@` included.
    pub range: Range<usize>,
    pub mention: Mention,
}

const THREAD: &str = "thread:";
/// Left off the end of an unquoted mention, so `see @a.rs.` names `a.rs`.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"'];

pub fn parse(text: &str) -> Vec<Found> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find('@') {
        let at = from + offset;
        from = at + 1;
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| !c.is_whitespace() && !"([{".contains(c)) {
            continue;
        }
        let rest = &text[at + 1..];
        let (mention, len) = if let Some(quoted) = rest.strip_prefix('"') {
            match unquote(quoted) {
                Some((path, len)) if !path.is_empty() => (Mention::File(path), len + 1),
                _ => continue,
            }
        } else {
            let raw = &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())];
            if let Some(id) = raw.strip_prefix(THREAD) {
                let id = id.trim_end_matches(TRAILING);
                if id.is_empty() || !id.chars().all(|c| c.is_alphanumeric() || "-_".contains(c)) {
                    continue;
                }
                (Mention::Thread(id.into()), THREAD.len() + id.len())
            } else {
                let path = raw.trim_end_matches(TRAILING);
                if path.is_empty() {
                    continue;
                }
                (Mention::File(path.into()), path.len())
            }
        };
        let range = at..at + 1 + len;
        from = range.end;
        out.push(Found { range, mention });
    }
    out
}

/// The path inside quotes up to the closing one, and the bytes read
/// including it. `\"` and `\\` are escapes.
fn unquote(text: &str) -> Option<(String, usize)> {
    let mut path = String::new();
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        match c {
            _ if escaped => {
                path.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => return Some((path, at + 1)),
            _ => path.push(c),
        }
    }
    None
}

impl Mention {
    /// The mention as typed, quoted when the path needs it.
    pub fn to_text(&self) -> String {
        match self {
            Self::Thread(id) => format!("@{THREAD}{id}"),
            Self::File(path) => {
                let plain = !path.is_empty()
                    && !path.starts_with(THREAD)
                    && !path.starts_with('"')
                    && !path.ends_with(TRAILING)
                    && !path.contains(char::is_whitespace);
                if plain {
                    format!("@{path}")
                } else {
                    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
                    format!("@\"{escaped}\"")
                }
            }
        }
    }
}

/// The `@` word the caret is in, for a completion list: its range and the
/// text typed after `@` so far.
pub fn typing(text: &str, caret: usize) -> Option<(Range<usize>, &str)> {
    let head = text.get(..caret)?;
    let start = head
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(at, c)| at + c.len_utf8());
    let typed = head[start..].strip_prefix('@')?;
    Some((start..caret, typed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(&str, Mention)> {
        parse(text)
            .into_iter()
            .map(|f| (&text[f.range], f.mention))
            .collect()
    }

    fn file(p: &str) -> Mention {
        Mention::File(p.into())
    }

    #[test]
    fn finds_files_and_threads() {
        assert_eq!(
            found("look at @src/main.rs and @thread:T-42, please"),
            [
                ("@src/main.rs", file("src/main.rs")),
                ("@thread:T-42", Mention::Thread("T-42".into()))
            ]
        );
        assert_eq!(found("@a.rs."), [("@a.rs", file("a.rs"))]);
        assert_eq!(
            found("(see @docs/x.md)"),
            [("@docs/x.md", file("docs/x.md"))]
        );
        assert_eq!(
            found("@\"my notes/a \\\"b\\\".txt\" next"),
            [(
                "@\"my notes/a \\\"b\\\".txt\"",
                file("my notes/a \"b\".txt")
            )]
        );
    }

    #[test]
    fn ignores_what_is_not_a_mention() {
        assert!(found("mail me@example.com").is_empty());
        assert!(found("a lone @ sign").is_empty());
        assert!(found("@").is_empty());
        assert!(found("@thread: no id").is_empty());
        assert!(found("@\"unclosed quote").is_empty());
        assert!(found("@,").is_empty());
    }

    #[test]
    fn writing_then_reading_gives_the_same_mention() {
        let cases = [
            file("src/main.rs"),
            file("a b/c.txt"),
            file("quote\"d"),
            file("back\\slash name"),
            file("ends."),
            file("thread:not-a-thread"),
            file("é/ü.md"),
            Mention::Thread("T-1_x".into()),
        ];
        for mention in cases {
            let text = format!("x {} y", mention.to_text());
            assert_eq!(
                parse(&text)
                    .into_iter()
                    .map(|f| f.mention)
                    .collect::<Vec<_>>(),
                std::slice::from_ref(&mention),
                "{text}"
            );
        }
        assert_eq!(file("src/a.rs").to_text(), "@src/a.rs");
        assert_eq!(file("a b").to_text(), "@\"a b\"");
    }

    #[test]
    fn the_word_being_typed() {
        let text = "fix @src/ma now";
        assert_eq!(typing(text, 11), Some((4..11, "src/ma")));
        assert_eq!(typing(text, 5), Some((4..5, "")));
        assert_eq!(typing(text, 15), None);
        assert_eq!(typing("me@x", 4), None);
        assert_eq!(typing("é@", 3), None);
        assert_eq!(typing("é @", 4), Some((3..4, "")));
    }
}
