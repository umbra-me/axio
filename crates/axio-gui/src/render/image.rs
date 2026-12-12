//! Image format and size from the first bytes of a file, without decoding
//! it: PNG, JPEG, GIF, WebP, BMP and ICO. Sizes past [`MAX_SIDE`] a side or
//! [`MAX_PIXELS`] in all are refused before any decoder sees the file.
//!
//! SVG is recognised and never parsed: it can carry scripts and fetch
//! remote resources, so it is shown as source.

use std::io::{self, Read};

/// Bytes [`read`] takes; a JPEG frame header past this is reported missing.
pub const HEADER_CAP: usize = 512 * 1024;
/// Image files larger than this are not rendered.
pub const FILE_CAP: u64 = 64 * 1024 * 1024;
pub const MAX_SIDE: u32 = 16_384;
pub const MAX_PIXELS: u64 = 100_000_000;
/// How far into a file the SVG root element is looked for.
const SVG_PROLOG: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Gif,
    WebP,
    Bmp,
    Ico,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sniffed {
    Raster {
        format: Format,
        width: u32,
        height: u32,
    },
    Svg,
}

impl Sniffed {
    /// Why the image is not drawn, when it is not.
    pub fn note(&self) -> Option<&'static str> {
        match self {
            Sniffed::Raster { .. } => None,
            Sniffed::Svg => Some(super::SVG_NOTE),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    Unknown,
    /// The header stops before the size.
    Truncated(Format),
    Malformed(Format),
    ZeroSize(Format),
    TooLarge {
        format: Format,
        width: u32,
        height: u32,
    },
}

/// Sniffs at most [`HEADER_CAP`] bytes of `reader`.
pub fn read<R: Read>(reader: R) -> io::Result<Result<Sniffed, ImageError>> {
    let mut header = Vec::new();
    reader.take(HEADER_CAP as u64).read_to_end(&mut header)?;
    Ok(sniff(&header))
}

pub fn sniff(h: &[u8]) -> Result<Sniffed, ImageError> {
    let (width, height, format) = if h.starts_with(b"\x89PNG") {
        png(h)?
    } else if h.starts_with(b"\xFF\xD8") {
        jpeg(h)?
    } else if h.starts_with(b"GIF8") {
        gif(h)?
    } else if h.starts_with(b"RIFF") {
        webp(h)?
    } else if h.starts_with(b"BM") {
        bmp(h)?
    } else if h.starts_with(b"\0\0\x01\0") {
        ico(h)?
    } else if is_svg(h) {
        return Ok(Sniffed::Svg);
    } else {
        return Err(ImageError::Unknown);
    };
    if width == 0 || height == 0 {
        return Err(ImageError::ZeroSize(format));
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ImageError::TooLarge {
            format,
            width,
            height,
        });
    }
    Ok(Sniffed::Raster {
        format,
        width,
        height,
    })
}

type Size = Result<(u32, u32, Format), ImageError>;

fn need(h: &[u8], len: usize, format: Format) -> Result<(), ImageError> {
    if h.len() < len {
        return Err(ImageError::Truncated(format));
    }
    Ok(())
}

fn u16_be(h: &[u8], at: usize) -> u32 {
    u32::from(u16::from_be_bytes([h[at], h[at + 1]]))
}

fn u16_le(h: &[u8], at: usize) -> u32 {
    u32::from(u16::from_le_bytes([h[at], h[at + 1]]))
}

fn u24_le(h: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([h[at], h[at + 1], h[at + 2], 0])
}

fn u32_le(h: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]])
}

fn png(h: &[u8]) -> Size {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    let shared = h.len().min(SIGNATURE.len());
    if h[..shared] != SIGNATURE[..shared] {
        return Err(ImageError::Unknown);
    }
    need(h, 24, Format::Png)?;
    if &h[12..16] != b"IHDR" {
        return Err(ImageError::Malformed(Format::Png));
    }
    let width = u32::from_be_bytes([h[16], h[17], h[18], h[19]]);
    let height = u32::from_be_bytes([h[20], h[21], h[22], h[23]]);
    Ok((width, height, Format::Png))
}

fn gif(h: &[u8]) -> Size {
    need(h, 6, Format::Gif)?;
    if &h[4..6] != b"7a" && &h[4..6] != b"9a" {
        return Err(ImageError::Unknown);
    }
    need(h, 10, Format::Gif)?;
    Ok((u16_le(h, 6), u16_le(h, 8), Format::Gif))
}

/// Walks the segments to the first frame header (SOFn).
fn jpeg(h: &[u8]) -> Size {
    let (truncated, malformed) = (
        ImageError::Truncated(Format::Jpeg),
        ImageError::Malformed(Format::Jpeg),
    );
    let mut pos = 2;
    loop {
        match h.get(pos) {
            None => return Err(truncated),
            Some(0xFF) => {}
            Some(_) => return Err(malformed),
        }
        while h.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let marker = *h.get(pos).ok_or(truncated)?;
        pos += 1;
        match marker {
            // Markers with no segment after them.
            0x01 | 0xD0..=0xD8 => continue,
            // The image ends, or its scan starts, before any frame header.
            0x00 | 0xD9 | 0xDA => return Err(malformed),
            _ => {}
        }
        need(h, pos + 2, Format::Jpeg)?;
        let len = u16_be(h, pos) as usize;
        if len < 2 {
            return Err(malformed);
        }
        // Every SOFn but DHT (C4), JPG (C8) and DAC (CC) carries the size.
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            need(h, pos + 7, Format::Jpeg)?;
            return Ok((u16_be(h, pos + 5), u16_be(h, pos + 3), Format::Jpeg));
        }
        pos += len;
    }
}

fn webp(h: &[u8]) -> Size {
    if h.len() >= 12 && &h[8..12] != b"WEBP" {
        return Err(ImageError::Unknown);
    }
    need(h, 16, Format::WebP)?;
    let malformed = ImageError::Malformed(Format::WebP);
    match &h[12..16] {
        b"VP8 " => {
            need(h, 30, Format::WebP)?;
            if h[23..26] != [0x9D, 0x01, 0x2A] {
                return Err(malformed);
            }
            Ok((u16_le(h, 26) & 0x3FFF, u16_le(h, 28) & 0x3FFF, Format::WebP))
        }
        b"VP8L" => {
            need(h, 25, Format::WebP)?;
            if h[20] != 0x2F {
                return Err(malformed);
            }
            let bits = u32_le(h, 21);
            Ok((
                (bits & 0x3FFF) + 1,
                ((bits >> 14) & 0x3FFF) + 1,
                Format::WebP,
            ))
        }
        b"VP8X" => {
            need(h, 30, Format::WebP)?;
            Ok((u24_le(h, 24) + 1, u24_le(h, 27) + 1, Format::WebP))
        }
        _ => Err(malformed),
    }
}

fn bmp(h: &[u8]) -> Size {
    need(h, 18, Format::Bmp)?;
    match u32_le(h, 14) {
        12 => {
            need(h, 22, Format::Bmp)?;
            Ok((u16_le(h, 18), u16_le(h, 20), Format::Bmp))
        }
        40 | 52 | 56 | 64 | 108 | 124 => {
            need(h, 26, Format::Bmp)?;
            let width = u32_le(h, 18) as i32;
            // A negative height is a top-down bitmap; a negative width is
            // never valid.
            let height = (u32_le(h, 22) as i32).unsigned_abs();
            let width = u32::try_from(width).map_err(|_| ImageError::Malformed(Format::Bmp))?;
            Ok((width, height, Format::Bmp))
        }
        // Text that happens to start with "BM".
        _ => Err(ImageError::Unknown),
    }
}

/// The largest of the icon's images; a stored 0 means 256.
fn ico(h: &[u8]) -> Size {
    need(h, 6, Format::Ico)?;
    let count = u16_le(h, 4) as usize;
    if count == 0 {
        return Err(ImageError::Malformed(Format::Ico));
    }
    need(h, 6 + 16 * count, Format::Ico)?;
    let side = |byte: u8| if byte == 0 { 256 } else { u32::from(byte) };
    let largest = h[6..6 + 16 * count]
        .as_chunks::<16>()
        .0
        .iter()
        .map(|entry| (side(entry[0]), side(entry[1])))
        .max_by_key(|(x, y)| x * y)
        .unwrap_or((0, 0));
    Ok((largest.0, largest.1, Format::Ico))
}

/// Whether the first element, after any XML declaration, comments and
/// doctype, is `<svg`.
pub fn is_svg(h: &[u8]) -> bool {
    let h = h.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(h);
    let mut h = &h[..h.len().min(SVG_PROLOG)];
    loop {
        h = h.trim_ascii_start();
        let close: &[u8] = if h.starts_with(b"<?") {
            b"?>"
        } else if h.starts_with(b"<!--") {
            b"-->"
        } else if h.starts_with(b"<!") {
            b">"
        } else {
            break;
        };
        match h.windows(close.len()).position(|w| w == close) {
            Some(at) => h = &h[at + close.len()..],
            None => return false,
        }
    }
    h.len() > 4
        && h[..4].eq_ignore_ascii_case(b"<svg")
        && matches!(h[4], b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
}
