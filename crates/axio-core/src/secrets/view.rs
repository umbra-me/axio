use std::borrow::Cow;
use std::ops::Range;

/// Byte offsets in the source window. All bytes of a decoded character share
/// the same source range, including UTF-8 produced by a surrogate pair.
pub(super) struct View<'a> {
    pub(super) text: Cow<'a, str>,
    raw: &'a str,
    offsets: Vec<(u32, u32)>,
}

impl<'a> View<'a> {
    pub(super) fn new(raw: &'a str) -> Self {
        let mut view = Self {
            text: Cow::Borrowed(raw),
            raw,
            offsets: Vec::new(),
        };
        if raw.bytes().all(|b| b.is_ascii() && b != b'\\') {
            return view;
        }

        let mut at = 0;
        while at < raw.len() {
            let ch = raw[at..].chars().next().unwrap();
            let (decoded, width) = if ch == '\\' {
                escape(&raw.as_bytes()[at..]).unwrap_or((ch, 1))
            } else {
                (ch, ch.len_utf8())
            };
            let mapped = match decoded {
                '\u{2028}' | '\u{2029}' => Some('\n'),
                ch if format_character(ch) => None,
                ch => Some(ch),
            };
            let end = at + width;
            if matches!(view.text, Cow::Borrowed(_))
                && (width != ch.len_utf8() || mapped != Some(ch))
            {
                let mut text = String::with_capacity(raw.len());
                text.push_str(&raw[..at]);
                view.text = Cow::Owned(text);
                view.offsets.reserve(raw.len());
                view.offsets.extend((0..at as u32).map(|n| (n, n + 1)));
            }
            if let Cow::Owned(text) = &mut view.text
                && let Some(ch) = mapped
            {
                text.push(ch);
                view.offsets
                    .extend(std::iter::repeat_n((at as u32, end as u32), ch.len_utf8()));
            }
            at = end;
        }
        view
    }

    pub(super) fn at_source(&self, offset: usize) -> usize {
        match self.text {
            Cow::Borrowed(_) => offset.min(self.raw.len()),
            Cow::Owned(_) => self
                .offsets
                .partition_point(|&(start, _)| (start as usize) < offset),
        }
    }

    fn source_start(&self, at: usize) -> usize {
        match self.text {
            Cow::Borrowed(_) => at,
            Cow::Owned(_) => self
                .offsets
                .get(at)
                .map_or(self.raw.len(), |&(start, _)| start as usize),
        }
    }

    pub(super) fn range(&self, range: Range<usize>) -> Range<usize> {
        let end = match self.text {
            Cow::Borrowed(_) => range.end,
            Cow::Owned(_) => self.offsets[range.end - 1].1 as usize,
        };
        self.source_start(range.start)..end
    }

    pub(super) fn escaped(&self, at: usize) -> bool {
        matches!(self.text, Cow::Owned(_)) && self.raw.as_bytes()[self.source_start(at)] == b'\\'
    }
}

fn format_character(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00ad | 0x034f | 0x0600..=0x0605 | 0x061c | 0x06dd | 0x070f
        | 0x0890..=0x0891 | 0x08e2 | 0x115f..=0x1160 | 0x17b4..=0x17b5
        | 0x180b..=0x180f | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f
        | 0x3164 | 0xfe00..=0xfe0f | 0xfeff | 0xffa0 | 0xfff0..=0xfffb
        | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3
        | 0x1d173..=0x1d17a | 0xe0000..=0xe0fff
    )
}

fn escape(bytes: &[u8]) -> Option<(char, usize)> {
    let ch = match *bytes.get(1)? {
        b'"' => '"',
        b'\\' => '\\',
        b'/' => '/',
        b'b' => '\u{0008}',
        b'f' => '\u{000c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let high = hex_quad(bytes.get(2..6)?)?;
            if (0xd800..=0xdbff).contains(&high) {
                let low = hex_quad(bytes.get(6..12)?.strip_prefix(b"\\u")?)?;
                if !(0xdc00..=0xdfff).contains(&low) {
                    return None;
                }
                let scalar = 0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00);
                return Some((char::from_u32(scalar)?, 12));
            }
            return Some((char::from_u32(high)?, 6));
        }
        _ => return None,
    };
    Some((ch, 2))
}

fn hex_quad(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0, |value, &byte| {
        Some(value * 16 + char::from(byte).to_digit(16)?)
    })
}
