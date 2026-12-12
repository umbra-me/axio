//! A theme file: a name, light, dark or both, and token colours.
//!
//! [`read_capped`] is how a stream becomes bytes: it takes at most 64 KiB
//! plus one byte, and a longer stream is rejected before those bytes are
//! parsed. [`import`] does the same length check for a buffer that is
//! already in memory. A missing token keeps the built-in colour. A key
//! this crate does not know is kept and reported; it does not reject the
//! file. A known token on a side `modes` does not include is ignored.
//!
//! A number `serde_json` cannot represent, such as `1e999`, rejects the
//! whole file. This crate does not enable `arbitrary_precision`.
//!
//! A malformed file becomes the built-in theme and carries the error, and
//! does not panic. Contrast failures are warnings on the sides the file
//! covers. They are not a reason to fall back.

use super::color::{Palette, Rgba, Token};
use super::contrast::{self, Outcome};
use crate::theme::Mode;
use serde_json::Value;
use std::io::Read;

/// 64 KiB. Longer files are rejected before parsing.
pub const MAX_THEME_BYTES: usize = 64 * 1024;

/// Which sides of the file carry colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMode {
    Light,
    Dark,
    Both,
}

/// A key the file used that is not part of the theme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unknown {
    pub path: String,
    /// The value as JSON, so a later writer can put it back.
    pub json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// A known token on a side `modes` does not use.
    Ignored { path: String, reason: String },
    Contrast {
        mode: Mode,
        foreground: Token,
        background: Token,
        ratio: f32,
        needs: f32,
    },
}

/// A theme resolved to two palettes. `error` is set only when the file
/// was rejected and these palettes are the built-in ones.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeFile {
    pub name: String,
    pub modes: FileMode,
    pub light: Palette,
    pub dark: Palette,
    pub notices: Vec<Notice>,
    pub error: Option<String>,
    pub unknown: Vec<Unknown>,
    /// Applied file overrides, light then dark. A token without an override
    /// is `None`. The values describe the import even after a contrast fix.
    pub overrides: [[Option<Rgba>; Token::COUNT]; 2],
}

impl ThemeFile {
    pub fn builtin() -> ThemeFile {
        ThemeFile {
            name: "Built-in".into(),
            modes: FileMode::Both,
            light: Palette::light(),
            dark: Palette::dark(),
            notices: Vec::new(),
            error: None,
            unknown: Vec::new(),
            overrides: [[None; Token::COUNT]; 2],
        }
    }

    pub fn palette(&self, mode: Mode) -> Palette {
        match mode {
            Mode::Light => self.light,
            Mode::Dark => self.dark,
        }
    }
}

/// Read a theme from a stream. At most 64 KiB + 1 byte is taken; anything
/// longer is rejected here, before parsing.
pub fn read_capped(reader: impl Read) -> Result<Vec<u8>, String> {
    let mut limited = reader.take(MAX_THEME_BYTES as u64 + 1);
    let mut buf = Vec::new();
    limited
        .read_to_end(&mut buf)
        .map_err(|error| format!("theme file could not be read: {error}"))?;
    if buf.len() > MAX_THEME_BYTES {
        return Err("theme file is over the 64 KiB limit".into());
    }
    Ok(buf)
}

/// Read a theme file onto the built-in palettes.
pub fn import(bytes: &[u8]) -> ThemeFile {
    load(bytes, Palette::light(), Palette::dark())
}

/// Read a theme file onto `light` and `dark`.
/// An invalid file ignores those bases and returns the built-in theme.
pub fn load(bytes: &[u8], light: Palette, dark: Palette) -> ThemeFile {
    if bytes.len() > MAX_THEME_BYTES {
        let len = bytes.len();
        return reject(format!("theme file is {len} bytes, over the 64 KiB limit"));
    }
    let value = match serde_json::from_slice::<Value>(bytes) {
        Ok(value) => value,
        Err(error) => return reject(format!("theme file is not valid JSON: {error}")),
    };
    let Some(object) = value.as_object() else {
        return reject("theme file must be a JSON object".into());
    };

    let mut name = None;
    let mut modes = None;
    let mut colors = None;
    let mut unknown = Vec::new();
    for (key, value) in object {
        match key.as_str() {
            "name" => name = Some(value),
            "modes" => modes = Some(value),
            "colors" => colors = Some(value),
            _ => unknown.push(kept(key, value)),
        }
    }

    let name = match name {
        None => return reject("theme file needs a name".into()),
        Some(value) => match value.as_str() {
            Some(text) => match clean_name(text) {
                Ok(name) => name,
                Err(message) => return reject(message),
            },
            None => return reject("theme file name must be a string".into()),
        },
    };
    let modes = match modes {
        Some(value) => match value.as_str() {
            Some("light") => FileMode::Light,
            Some("dark") => FileMode::Dark,
            Some("both") => FileMode::Both,
            _ => return reject("theme file modes must be light, dark or both".into()),
        },
        None => return reject("theme file needs light, dark or both".into()),
    };

    let mut theme = ThemeFile {
        name,
        modes,
        light,
        dark,
        notices: Vec::new(),
        error: None,
        unknown,
        overrides: [[None; Token::COUNT]; 2],
    };
    if let Some(colors) = colors {
        let Some(colors) = colors.as_object() else {
            return reject("theme file colors must be an object".into());
        };
        if let Err(message) = apply_colors(colors, &mut theme) {
            return reject(message);
        }
    }
    theme
        .unknown
        .sort_by(|left, right| left.path.cmp(&right.path));
    theme
        .notices
        .extend(contrast_for(modes, &theme.light, &theme.dark));
    theme
}

fn clean_name(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !is_bidi(*c))
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return Err("theme file needs a name".into());
    }
    if cleaned.chars().count() > 64 {
        return Err("theme file name is longer than 64 characters".into());
    }
    Ok(cleaned.to_string())
}

fn is_bidi(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

fn reject(message: String) -> ThemeFile {
    let mut theme = ThemeFile::builtin();
    theme.error = Some(message);
    theme
}

fn kept(path: &str, value: &Value) -> Unknown {
    Unknown {
        path: path.to_string(),
        json: serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()),
    }
}

fn apply_colors(
    colors: &serde_json::Map<String, Value>,
    theme: &mut ThemeFile,
) -> Result<(), String> {
    for (key, value) in colors {
        let (palette, overrides, unused) = match key.as_str() {
            "light" => (
                &mut theme.light,
                &mut theme.overrides[0],
                (theme.modes == FileMode::Dark).then_some("modes only includes dark"),
            ),
            "dark" => (
                &mut theme.dark,
                &mut theme.overrides[1],
                (theme.modes == FileMode::Light).then_some("modes only includes light"),
            ),
            _ => {
                theme.unknown.push(kept(&format!("colors.{key}"), value));
                continue;
            }
        };
        let Some(tokens) = value.as_object() else {
            return Err(format!("theme file colors.{key} must be an object"));
        };
        for (name, value) in tokens {
            let path = format!("colors.{key}.{name}");
            match (Token::parse(name), unused) {
                (Some(_), Some(reason)) => theme.notices.push(Notice::Ignored {
                    path,
                    reason: reason.into(),
                }),
                (Some(token), None) => {
                    let color = color_at(&path, value)?;
                    palette.set(token, color);
                    overrides[token.index()] = Some(color);
                }
                (None, _) => theme.unknown.push(kept(&path, value)),
            }
        }
    }
    Ok(())
}

fn color_at(path: &str, value: &Value) -> Result<Rgba, String> {
    let Some(text) = value.as_str() else {
        return Err(format!(
            "theme file {path} must be a #rgb, #rrggbb or #rrggbbaa colour"
        ));
    };
    Rgba::parse(text)
        .ok_or_else(|| format!("theme file {path} is {text:?}; use #rgb, #rrggbb or #rrggbbaa"))
}

pub fn contrast_notices(mode: Mode, palette: &Palette) -> Vec<Notice> {
    contrast::check(palette)
        .into_iter()
        .filter_map(|row| match (row.outcome, row.needs) {
            (Outcome::Fail { ratio }, Some(needs)) => Some(Notice::Contrast {
                mode,
                foreground: row.foreground,
                background: row.background,
                ratio,
                needs,
            }),
            _ => None,
        })
        .collect()
}

/// Nudge failing colours, then rebuild the contrast warnings.
/// A parse error is left in place: fixing colours does not make a bad
/// file valid.
pub fn fix(theme: &ThemeFile) -> ThemeFile {
    let mut fixed = theme.clone();
    fixed.light = contrast::fix_palette(fixed.light);
    fixed.dark = contrast::fix_palette(fixed.dark);
    fixed
        .notices
        .retain(|notice| !matches!(notice, Notice::Contrast { .. }));
    fixed
        .notices
        .extend(contrast_for(fixed.modes, &fixed.light, &fixed.dark));
    fixed
}

fn contrast_for(modes: FileMode, light: &Palette, dark: &Palette) -> Vec<Notice> {
    let mut notices = Vec::new();
    if modes != FileMode::Dark {
        notices.extend(contrast_notices(Mode::Light, light));
    }
    if modes != FileMode::Light {
        notices.extend(contrast_notices(Mode::Dark, dark));
    }
    notices
}

#[cfg(test)]
mod tests {
    use super::*;

    fn must(bytes: &str) -> ThemeFile {
        let theme = import(bytes.as_bytes());
        assert!(theme.error.is_none(), "{:?}", theme.error);
        theme
    }

    fn contrast_pairs(theme: &ThemeFile) -> Vec<(Mode, Token, Token)> {
        theme
            .notices
            .iter()
            .filter_map(|notice| match notice {
                Notice::Contrast {
                    mode,
                    foreground,
                    background,
                    ..
                } => Some((*mode, *foreground, *background)),
                Notice::Ignored { .. } => None,
            })
            .collect()
    }

    #[test]
    fn partial_file_fills_from_the_builtin_theme() {
        let theme =
            must(r##"{"name":" Spot ","modes":"light","colors":{"light":{"text":"#123456"}}}"##);
        assert_eq!(theme.name, "Spot");
        assert_eq!(theme.modes, FileMode::Light);
        assert_eq!(
            theme.light.get(Token::Text),
            Rgba::parse("#123456").unwrap()
        );
        assert_eq!(
            theme.light.get(Token::Background),
            Palette::light().get(Token::Background)
        );
        assert_eq!(theme.dark, Palette::dark());
        assert_eq!(
            theme.overrides[0][Token::Text.index()],
            Some(Rgba::parse("#123456").unwrap())
        );
        assert!(theme.overrides[0][Token::Background.index()].is_none());
        assert!(theme.overrides[1].iter().all(Option::is_none));
    }

    #[test]
    fn unknown_keys_are_kept_and_a_bad_colour_rejects_the_whole_file() {
        let theme = must(
            r##"{"name":"Spot","modes":"both","vendor":true,"colors":{"light":{"vendor_tint":"#123456"}}}"##,
        );
        assert_eq!(
            theme
                .unknown
                .iter()
                .map(|item| item.path.as_str())
                .collect::<Vec<_>>(),
            vec!["colors.light.vendor_tint", "vendor"]
        );
        assert_eq!(theme.unknown[0].json, "\"#123456\"");
        assert_eq!(theme.unknown[1].json, "true");
        assert_eq!(
            theme.light.get(Token::Text),
            Palette::light().get(Token::Text)
        );

        let theme = import(
            br##"{"name":"Bad","modes":"both","vendor":1,"colors":{"light":{"text":"#123456","accent":"blue"}}}"##,
        );
        let error = theme.error.expect("bad colour");
        assert!(error.contains("colors.light.accent"), "{error}");
        assert!(error.contains("#rgb"), "{error}");
        assert_eq!(theme.light, Palette::light());
        assert!(theme.unknown.is_empty());
        assert_eq!(theme.name, "Built-in");
    }

    #[test]
    fn contrast_failure_warns_and_still_loads() {
        let theme =
            must(r##"{"name":"Wash","modes":"light","colors":{"light":{"text":"#ffffff"}}}"##);
        assert!(theme.error.is_none());
        let pairs = contrast_pairs(&theme);
        assert!(pairs.contains(&(Mode::Light, Token::Text, Token::Background)));
        assert!(pairs.contains(&(Mode::Light, Token::Muted, Token::Hover)));
        assert!(pairs.iter().all(|pair| pair.0 == Mode::Light));

        let fixed = fix(&theme);
        assert!(fixed.error.is_none());
        assert!(contrast_pairs(&fixed).is_empty());
        assert_eq!(fixed.overrides, theme.overrides);
        assert_ne!(fixed.light.get(Token::Text), Rgba::rgb(0xffffff));
        assert_eq!(
            fixed.light.get(Token::Background),
            theme.light.get(Token::Background)
        );
        assert_ne!(fixed.dark.get(Token::Muted), theme.dark.get(Token::Muted));
    }

    #[test]
    fn builtin_import_of_an_empty_overlay_warns_only_about_muted_on_hover() {
        let theme = must(r#"{"name":"Plain","modes":"both"}"#);
        assert_eq!(theme.light, Palette::light());
        assert_eq!(
            contrast_pairs(&theme),
            vec![
                (Mode::Light, Token::Muted, Token::Hover),
                (Mode::Dark, Token::Muted, Token::Hover),
            ]
        );
    }

    #[test]
    fn size_is_checked_before_parsing() {
        let mut bytes = br#"{"name":"Pad","modes":"both"}"#.to_vec();
        bytes.resize(MAX_THEME_BYTES, b' ');
        let theme = import(&bytes);
        assert!(theme.error.is_none(), "{:?}", theme.error);
        assert_eq!(theme.name, "Pad");

        bytes.push(b' ');
        let error = import(&bytes).error.expect("over the cap");
        assert!(error.contains("65537"), "{error}");
        assert!(error.contains("64 KiB"), "{error}");
        assert!(!error.to_lowercase().contains("json"), "{error}");

        let garbage = vec![b'{'; MAX_THEME_BYTES + 1];
        let error = import(&garbage).error.expect("over the cap");
        assert!(error.contains("64 KiB"), "{error}");
        assert!(!error.to_lowercase().contains("json"), "{error}");
    }

    #[test]
    fn malformed_files_fall_back_and_do_not_panic() {
        let cases: &[(&[u8], &str)] = &[
            (b"", "not valid JSON"),
            (b"{", "not valid JSON"),
            (b"[]", "JSON object"),
            (b"null", "JSON object"),
            (&[0xff, 0xfe], "not valid JSON"),
            (br#"{"modes":"both"}"#, "needs a name"),
            (br#"{"name":"","modes":"both"}"#, "needs a name"),
            (br#"{"name":1,"modes":"both"}"#, "must be a string"),
            (br#"{"name":"N"}"#, "light, dark or both"),
            (br#"{"name":"N","modes":"blue"}"#, "light, dark or both"),
            (
                br#"{"name":"N","modes":"both","colors":[]}"#,
                "colors must be an object",
            ),
            (
                br#"{"name":"N","modes":"both","colors":{"light":"nope"}}"#,
                "colors.light must be an object",
            ),
            (
                br#"{"name":"N","modes":"both","colors":{"light":{"text":1}}}"#,
                "must be a #rgb",
            ),
        ];
        for (bytes, needle) in cases {
            let theme = import(bytes);
            let error = theme.error.expect(needle);
            assert!(error.contains(needle), "{error} missing {needle}");
            assert_eq!(theme.light, Palette::light());
            assert_eq!(theme.dark, Palette::dark());
            assert!(theme.notices.is_empty());
        }
    }

    #[test]
    fn known_tokens_on_an_unused_side_are_ignored() {
        let theme = must(
            r##"{"name":"Day","modes":"light","colors":{"dark":{"text":"unused","vendor":"kept"},"light":{"accent":"#000000"}}}"##,
        );
        assert_eq!(theme.dark, Palette::dark());
        assert_eq!(theme.light.get(Token::Accent), Rgba::BLACK);
        assert!(theme.notices.iter().any(|notice| matches!(
            notice,
            Notice::Ignored { path, reason } if path == "colors.dark.text" && reason.contains("light")
        )));
        assert_eq!(theme.unknown.len(), 1);
        assert_eq!(theme.unknown[0].path, "colors.dark.vendor");
        assert!(theme.overrides[1].iter().all(Option::is_none));
    }

    #[test]
    fn a_custom_base_survives_untouched_tokens() {
        let mut base = Palette::light();
        base.set(Token::Accent, Rgba::parse("#123456").unwrap());
        let theme = load(
            br##"{"name":"N","modes":"light","colors":{"light":{"text":"#000000"}}}"##,
            base,
            Palette::dark(),
        );
        assert!(theme.error.is_none(), "{:?}", theme.error);
        assert_eq!(
            theme.light.get(Token::Accent),
            Rgba::parse("#123456").unwrap()
        );
        assert_eq!(theme.light.get(Token::Text), Rgba::BLACK);
        let rejected = load(b"nope", base, base);
        assert!(rejected.error.is_some());
        assert_eq!(rejected.light, Palette::light());
    }

    #[test]
    fn a_stream_stops_at_the_size_cap() {
        let bytes = vec![b'x'; MAX_THEME_BYTES + 2];
        let mut reader = std::io::Cursor::new(&bytes);
        let error = read_capped(&mut reader).expect_err("over the cap");
        assert!(error.contains("64 KiB"), "{error}");
        assert_eq!(reader.position(), MAX_THEME_BYTES as u64 + 1);
        assert_eq!(
            read_capped(&bytes[..MAX_THEME_BYTES]).unwrap(),
            bytes[..MAX_THEME_BYTES]
        );
    }

    #[test]
    fn deep_arrays_and_out_of_range_numbers_are_errors() {
        let brackets = vec![b'['; 10_000];
        assert!(brackets.len() < MAX_THEME_BYTES);
        assert!(import(&brackets).error.is_some());
        let huge = br#"{"name":"N","modes":"both","huge":1e999}"#;
        let error = import(huge).error.expect("out of range");
        assert!(error.contains("not valid JSON"), "{error}");
    }

    #[test]
    fn names_drop_control_and_bidi_and_stop_at_64() {
        let theme = must(r#"{"name":" Sp\u0000o\u061c\u200e\u200ft\u202a\u2069 ","modes":"both"}"#);
        assert_eq!(theme.name, "Spot");
        let valid = "é".repeat(64);
        let boundary = format!(r#"{{"name":"{valid}","modes":"both"}}"#);
        assert_eq!(must(&boundary).name, valid);
        let long = format!(r#"{{"name":"{valid}é","modes":"both"}}"#);
        let error = import(long.as_bytes()).error.expect("long name");
        assert!(error.contains("64"), "{error}");
        assert!(
            import(br#"{"name":"\u0000\u200e","modes":"both"}"#)
                .error
                .is_some()
        );
    }
}
