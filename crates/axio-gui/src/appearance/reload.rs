//! What changed when a theme file is read again.
//!
//! A file means the same theme every time: it is imported onto the
//! built-in colours, then compared with the previous theme. An invalid
//! file leaves the previous theme in place and reports only the
//! rejection. This does not watch the disk.

use super::color::{Rgba, Token};
use super::file::{self, FileMode, ThemeFile};
use crate::theme::Mode;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Rejected(String),
    Name {
        from: String,
        to: String,
    },
    Modes {
        from: FileMode,
        to: FileMode,
    },
    Color {
        mode: Mode,
        token: Token,
        from: Rgba,
        to: Rgba,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reloaded {
    pub theme: ThemeFile,
    pub changes: Vec<Change>,
}

/// `bytes` against `previous`. A valid file is [`file::import`], then
/// the difference from `previous`. An invalid file returns `previous`
/// unchanged and a single rejection.
pub fn reload(bytes: &[u8], previous: &ThemeFile) -> Reloaded {
    let theme = file::import(bytes);
    if let Some(error) = &theme.error {
        return Reloaded {
            theme: previous.clone(),
            changes: vec![Change::Rejected(error.clone())],
        };
    }
    let mut changes = Vec::new();
    if theme.name != previous.name {
        changes.push(Change::Name {
            from: previous.name.clone(),
            to: theme.name.clone(),
        });
    }
    if theme.modes != previous.modes {
        changes.push(Change::Modes {
            from: previous.modes,
            to: theme.modes,
        });
    }
    for mode in [Mode::Light, Mode::Dark] {
        for token in Token::ALL {
            let from = previous.palette(mode).get(token);
            let to = theme.palette(mode).get(token);
            if from != to {
                changes.push(Change::Color {
                    mode,
                    token,
                    from,
                    to,
                });
            }
        }
    }
    Reloaded { theme, changes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::color::Palette;

    fn spot() -> ThemeFile {
        let theme = file::import(
            br##"{"name":"Spot","modes":"both","colors":{"light":{"text":"#123456"}}}"##,
        );
        assert!(theme.error.is_none(), "{:?}", theme.error);
        theme
    }

    #[test]
    fn a_second_read_of_the_same_file_changes_nothing() {
        let previous = spot();
        let again = reload(
            br##"{"name":"Spot","modes":"both","colors":{"light":{"text":"#123456"}}}"##,
            &previous,
        );
        assert!(again.changes.is_empty());
        assert_eq!(
            again.theme.light.get(Token::Text),
            Rgba::parse("#123456").unwrap()
        );
    }

    #[test]
    fn deleting_a_colour_reloads_the_builtin_and_records_the_change() {
        let previous = spot();
        let bytes = br#"{"name":"Spot","modes":"both"}"#;
        let reloaded = reload(bytes, &previous);
        let builtin_text = Palette::light().get(Token::Text);
        assert_eq!(reloaded.theme, file::import(bytes));
        assert_eq!(reloaded.theme.light.get(Token::Text), builtin_text);
        assert_eq!(
            reloaded.changes,
            vec![Change::Color {
                mode: Mode::Light,
                token: Token::Text,
                from: Rgba::parse("#123456").unwrap(),
                to: builtin_text,
            }]
        );
    }

    #[test]
    fn a_truncated_file_keeps_the_working_theme() {
        let previous = spot();
        let reloaded = reload(br#"{"name":"Spot""#, &previous);
        assert_eq!(reloaded.theme, previous);
        assert!(matches!(
            reloaded.changes.as_slice(),
            [Change::Rejected(error)] if error.contains("not valid JSON")
        ));
    }
}
