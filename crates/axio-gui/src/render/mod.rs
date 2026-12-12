//! Models for read-only rendered files: which way to show a file
//! ([`decide`]), GFM tables ([`table`]), CSV and TSV ([`csv`]) and image
//! headers ([`image`]). Pure data, no GPUI, so they test without a window.
//!
//! Nothing here opens a file or a connection: callers pass a reader or the
//! bytes they already hold, and every reader is bounded. Remote links in a
//! Markdown or SVG file are listed by [`remote_urls`] so the view can say
//! they were not fetched.

pub mod csv;
pub mod image;
pub mod table;
#[cfg(test)]
mod tests;

/// How much of a file's start [`decide`] looks at.
pub const SNIFF_LEN: usize = 8 * 1024;
/// Text files larger than this are shown raw.
pub const RICH_CAP: u64 = 2 * 1024 * 1024;
/// At most this many remote links are listed.
pub const MAX_REMOTE: usize = 256;
/// The label a listed remote link carries.
pub const NOT_FETCHED: &str = "not fetched";
/// Why an SVG file is shown as source.
pub const SVG_NOTE: &str = "not rendered (scripted format)";
const TOO_LARGE: &str = "too large to render";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    Rich,
    Raw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Markdown,
    /// CSV or TSV; `None` sniffs the delimiter.
    Table {
        delimiter: Option<u8>,
    },
    Image,
    Svg,
    /// Other text, coloured by the highlighter's language for the path.
    Code,
    Binary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub kind: Kind,
    pub mode: RenderMode,
    /// Why the file is shown raw, when it is.
    pub note: Option<&'static str>,
}

/// How to show the file at `path`, of `size` bytes, from its extension and
/// `head`, its first bytes (only the first [`SNIFF_LEN`] are read).
pub fn decide(path: &str, size: u64, head: &[u8]) -> Decision {
    let head = &head[..head.len().min(SNIFF_LEN)];
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let extension = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => extension.to_ascii_lowercase(),
        _ => String::new(),
    };
    let shown = |kind, cap: Option<u64>, note: Option<&'static str>| match cap {
        Some(cap) if size > cap => Decision {
            kind,
            mode: RenderMode::Raw,
            note: Some(TOO_LARGE),
        },
        _ => Decision {
            kind,
            mode: if note.is_some() {
                RenderMode::Raw
            } else {
                RenderMode::Rich
            },
            note,
        },
    };
    let image_extension = matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "webp" | "bmp" | "ico"
    );
    // The bytes decide, so a renamed file is shown as what it is.
    match image::sniff(head) {
        Ok(image::Sniffed::Svg) => return shown(Kind::Svg, None, Some(SVG_NOTE)),
        Ok(image::Sniffed::Raster { .. })
        | Err(image::ImageError::ZeroSize(_) | image::ImageError::TooLarge { .. }) => {
            return shown(Kind::Image, Some(image::FILE_CAP), None);
        }
        Err(image::ImageError::Truncated(_) | image::ImageError::Malformed(_))
            if image_extension =>
        {
            return shown(Kind::Image, Some(image::FILE_CAP), None);
        }
        Err(_) => {}
    }
    if matches!(extension.as_str(), "svg" | "svgz") {
        return shown(Kind::Svg, None, Some(SVG_NOTE));
    }
    if head.contains(&0) {
        return shown(Kind::Binary, None, Some("binary"));
    }
    match extension.as_str() {
        "md" | "markdown" | "mdx" | "mkd" => shown(Kind::Markdown, Some(RICH_CAP), None),
        // The CSV reader stops at its own cap and says so.
        "csv" => shown(Kind::Table { delimiter: None }, None, None),
        "tsv" | "tab" => shown(
            Kind::Table {
                delimiter: Some(b'\t'),
            },
            None,
            None,
        ),
        _ => shown(Kind::Code, Some(RICH_CAP), None),
    }
}

/// The remote links in Markdown or SVG text, in order and once each, for
/// the view to list as [`NOT_FETCHED`]: `http`, `https`, `ftp`, `ftps`, `ws`
/// and `wss` URLs, and `//host` references in quotes or `url(...)`.
pub fn remote_urls(text: &str) -> Vec<String> {
    const SCHEMES: [&str; 6] = ["http", "https", "ftp", "ftps", "ws", "wss"];
    let bytes = text.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut after = 0;
    for (slashes, _) in text.match_indices("//") {
        if slashes < after || out.len() == MAX_REMOTE {
            continue;
        }
        if !bytes
            .get(slashes + 2)
            .is_some_and(u8::is_ascii_alphanumeric)
        {
            continue;
        }
        let start = if slashes > 0 && bytes[slashes - 1] == b':' {
            let scheme = bytes[..slashes - 1]
                .iter()
                .rev()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                .count();
            let start = slashes - 1 - scheme;
            if !SCHEMES
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&text[start..slashes - 1]))
            {
                continue;
            }
            start
        } else if slashes > 0 && matches!(bytes[slashes - 1], b'"' | b'\'' | b'(' | b'=') {
            slashes
        } else {
            continue;
        };
        let len = bytes[start..]
            .iter()
            .position(|b| {
                b.is_ascii_whitespace()
                    || matches!(b, b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'`')
            })
            .unwrap_or(bytes.len() - start);
        after = start + len;
        let url = text[start..after].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if !out.iter().any(|seen| seen == url) {
            out.push(url.to_string());
        }
    }
    out
}
