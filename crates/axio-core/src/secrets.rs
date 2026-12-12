//! Best-effort credential matching for text being exported or stored.

mod patterns;
mod view;

use std::ops::Range;

use patterns::{credential_at, pem_marker};
use view::View;

const CHUNK: usize = 4 * 1024 * 1024;
const OVERLAP: usize = 64 * 1024;

/// A pattern label suitable for diagnostics without exposing the matched text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    ApiKey,
    /// Compact JWTs and encrypted JWE tokens.
    Jwt,
    Authorization,
    Assignment,
    UrlCredentials,
    PrivateKey,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKey => "API key",
            Self::Jwt => "JWT",
            Self::Authorization => "authorization credential",
            Self::Assignment => "credential assignment",
            Self::UrlCredentials => "URL credentials",
            Self::PrivateKey => "private key",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Match {
    /// Half-open UTF-8 byte range in the original input.
    pub range: Range<usize>,
    pub kind: Kind,
}

/// Return nonoverlapping matches in source order. Decode one layer of JSON
/// escapes and ignore invisible format characters for matching. The ranges
/// still refer to the original text, including escapes and wraps inside them.
/// Assignment syntax is inferred from nearby text, so a bare assignment that
/// resembles a configuration field can still match in a code sample.
///
/// Each 4 MiB window owns the candidates that start there and can look up
/// to 64 KiB outside it. Exceptionally long non-PEM candidates crossing
/// that lookahead may be incomplete. An open PEM block carries across windows.
pub fn find(text: &str) -> Vec<Match> {
    let mut scan = Scan::default();
    let mut start = 0;
    while start < text.len() {
        let end = text.floor_char_boundary(start.saturating_add(CHUNK));
        let left = text.floor_char_boundary(start.saturating_sub(OVERLAP));
        let right = text.ceil_char_boundary(end.saturating_add(OVERLAP));
        let view = View::new(&text[left..right]);
        scan.window(&view, left, start..end);
        start = end;
    }
    if let Some((start, _)) = scan.pem {
        scan.matches.push(Match {
            range: start..text.len(),
            kind: Kind::PrivateKey,
        });
    }
    scan.matches
}

/// Replace each matched span with `[redacted <kind>]` and preserve other bytes.
pub fn redact(text: &str) -> String {
    let matches = find(text);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for Match { range, kind } in matches {
        out.push_str(&text[at..range.start]);
        out.push_str("[redacted ");
        out.push_str(kind.label());
        out.push(']');
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

#[derive(Default)]
struct Scan {
    matches: Vec<Match>,
    next: usize,
    pem: Option<(usize, Vec<u8>)>,
}

impl Scan {
    fn window(&mut self, view: &View<'_>, origin: usize, owned: Range<usize>) {
        let bytes = view.text.as_bytes();
        let mut at = view.at_source(self.next.max(owned.start) - origin);
        let limit = view.at_source(owned.end - origin);
        while at < limit {
            if let Some((start, label)) = &self.pem {
                if let Some((end_label, width)) = pem_marker(&bytes[at..], b"-----END ")
                    && end_label.eq_ignore_ascii_case(label)
                {
                    let end = origin + view.range(at..at + width).end;
                    self.matches.push(Match {
                        range: *start..end,
                        kind: Kind::PrivateKey,
                    });
                    self.pem = None;
                    self.next = end;
                    at += width;
                    continue;
                }
                // A truncated private block should not swallow the next PEM block.
                if pem_marker(&bytes[at..], b"-----BEGIN ").is_some() {
                    let end = view.text[..at].trim_end_matches(['\r', '\n']).len();
                    let end = if end == 0 {
                        origin
                    } else {
                        origin + view.range(0..end).end
                    };
                    self.matches.push(Match {
                        range: *start..end,
                        kind: Kind::PrivateKey,
                    });
                    self.pem = None;
                    continue;
                }
            } else if let Some((label, width)) = pem_marker(&bytes[at..], b"-----BEGIN ")
                && (label.eq_ignore_ascii_case(b"PRIVATE KEY")
                    || label.len() > 12
                        && label[label.len() - 12..].eq_ignore_ascii_case(b" PRIVATE KEY"))
            {
                let range = view.range(at..at + width);
                self.pem = Some((origin + range.start, label.to_vec()));
                self.next = origin + range.end;
                at += width;
                continue;
            } else if let Some((range, kind)) = credential_at(view, at) {
                at = range.end;
                let range = view.range(range);
                self.next = origin + range.end;
                self.matches.push(Match {
                    range: origin + range.start..origin + range.end,
                    kind,
                });
                continue;
            }
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests;
