//! Colours as bytes, and the nine tokens [`crate::theme`] already has.
//!
//! No GPUI types live here. Hex in this file is only that built-in set.

/// One colour. Alpha `255` is opaque.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const BLACK: Rgba = Rgba {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };

    /// `0xRRGGBB`, opaque. The same layout as GPUI's `rgb`.
    pub const fn rgb(value: u32) -> Rgba {
        let [_, r, g, b] = value.to_be_bytes();
        Rgba { r, g, b, a: 255 }
    }

    /// `#rgb`, `#rrggbb` or `#rrggbbaa`. Anything else is rejected.
    pub fn parse(text: &str) -> Option<Rgba> {
        let hex = text.strip_prefix('#')?;
        let bytes = hex.as_bytes();
        match bytes.len() {
            3 => Some(Rgba {
                r: nibble(bytes[0])? * 17,
                g: nibble(bytes[1])? * 17,
                b: nibble(bytes[2])? * 17,
                a: 255,
            }),
            6 => Some(Rgba {
                r: byte(&bytes[0..2])?,
                g: byte(&bytes[2..4])?,
                b: byte(&bytes[4..6])?,
                a: 255,
            }),
            8 => Some(Rgba {
                r: byte(&bytes[0..2])?,
                g: byte(&bytes[2..4])?,
                b: byte(&bytes[4..6])?,
                a: byte(&bytes[6..8])?,
            }),
            _ => None,
        }
    }

    /// `#rrggbb`, or `#rrggbbaa` when the colour is translucent.
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }
}

fn nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

fn byte(digits: &[u8]) -> Option<u8> {
    Some(nibble(digits[0])? << 4 | nibble(digits[1])?)
}

/// Source-over onto an opaque colour, rounded to 8 bits.
///
/// `255 * alpha + 127` then divide by 255, so opaque and clear stay exact.
pub fn composite_over(foreground: Rgba, background: Rgba) -> Rgba {
    let mix = |fg: u8, bg: u8| -> u8 {
        let a = u32::from(foreground.a);
        let mixed = u32::from(fg) * a + u32::from(bg) * (255 - a) + 127;
        (mixed / 255) as u8
    };
    Rgba {
        r: mix(foreground.r, background.r),
        g: mix(foreground.g, background.g),
        b: mix(foreground.b, background.b),
        a: 255,
    }
}

/// `foreground` over `background`. A translucent background is flattened
/// over black first, so the result is opaque and contrast is defined.
pub fn over(foreground: Rgba, background: Rgba) -> Rgba {
    let background = if background.a == 255 {
        background
    } else {
        composite_over(background, Rgba::BLACK)
    };
    composite_over(foreground, background)
}

/// Flatten `color` over `behind`. `behind` itself is flattened over black
/// when it is translucent.
pub fn flatten(color: Rgba, behind: Rgba) -> Rgba {
    let behind = if behind.a == 255 {
        behind
    } else {
        composite_over(behind, Rgba::BLACK)
    };
    if color.a == 255 {
        color
    } else {
        composite_over(color, behind)
    }
}

/// Hue, saturation and lightness, each 0 to 1. Hue is 0 when the colour is grey.
pub fn hsl(color: Rgba) -> (f32, f32, f32) {
    let r = color.r as f32 / 255.0;
    let g = color.g as f32 / 255.0;
    let b = color.b as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let l = (max + min) / 2.0;
    let s = if delta == 0.0 {
        0.0
    } else if l < 0.5 {
        delta / (max + min)
    } else {
        delta / (2.0 - max - min)
    };
    let h = if delta == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    (h, s, l)
}

pub fn lightness(color: Rgba) -> f32 {
    hsl(color).2
}

/// Same hue, saturation and alpha, with lightness moved to `lightness`.
pub fn with_lightness(color: Rgba, lightness: f32) -> Rgba {
    let (h, s, _) = hsl(color);
    from_hsl(h, s, lightness, color.a)
}

pub fn from_hsl(h: f32, s: f32, l: f32, a: u8) -> Rgba {
    let l = l.clamp(0.0, 1.0);
    let s = s.clamp(0.0, 1.0);
    let h = h.rem_euclid(1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h * 6.0;
    let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = if hp < 1.0 {
        (c, x, 0.0)
    } else if hp < 2.0 {
        (x, c, 0.0)
    } else if hp < 3.0 {
        (0.0, c, x)
    } else if hp < 4.0 {
        (0.0, x, c)
    } else if hp < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c / 2.0;
    let channel = |v: f32| -> u8 {
        let scaled = (v + m).clamp(0.0, 1.0) * 255.0;
        scaled.round().clamp(0.0, 255.0) as u8
    };
    Rgba {
        r: channel(r),
        g: channel(g),
        b: channel(b),
        a,
    }
}

/// A field of [`crate::theme::Colors`], in the same order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Background,
    Surface,
    Raised,
    Hover,
    Border,
    Text,
    Muted,
    Accent,
    Error,
}

impl Token {
    pub const COUNT: usize = 9;

    pub const ALL: [Token; Self::COUNT] = [
        Token::Background,
        Token::Surface,
        Token::Raised,
        Token::Hover,
        Token::Border,
        Token::Text,
        Token::Muted,
        Token::Accent,
        Token::Error,
    ];

    pub const fn index(self) -> usize {
        match self {
            Token::Background => 0,
            Token::Surface => 1,
            Token::Raised => 2,
            Token::Hover => 3,
            Token::Border => 4,
            Token::Text => 5,
            Token::Muted => 6,
            Token::Accent => 7,
            Token::Error => 8,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Token::Background => "background",
            Token::Surface => "surface",
            Token::Raised => "raised",
            Token::Hover => "hover",
            Token::Border => "border",
            Token::Text => "text",
            Token::Muted => "muted",
            Token::Accent => "accent",
            Token::Error => "error",
        }
    }

    pub fn parse(name: &str) -> Option<Token> {
        Some(match name {
            "background" => Token::Background,
            "surface" => Token::Surface,
            "raised" => Token::Raised,
            "hover" => Token::Hover,
            "border" => Token::Border,
            "text" => Token::Text,
            "muted" => Token::Muted,
            "accent" => Token::Accent,
            "error" => Token::Error,
            _ => return None,
        })
    }
}

/// The nine colours for one mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    colors: [Rgba; Token::COUNT],
}

impl Palette {
    /// The light colours in `theme.rs`.
    pub const fn light() -> Palette {
        Palette {
            colors: [
                Rgba::rgb(0xfafaf9),
                Rgba::rgb(0xffffff),
                Rgba::rgb(0xf0f0ee),
                Rgba::rgb(0xe6e6e3),
                Rgba::rgb(0xe0e0dc),
                Rgba::rgb(0x1c1c1a),
                Rgba::rgb(0x6a6a64),
                Rgba::rgb(0x3b5bdb),
                Rgba::rgb(0xc92a2a),
            ],
        }
    }

    /// The dark colours in `theme.rs`.
    pub const fn dark() -> Palette {
        Palette {
            colors: [
                Rgba::rgb(0x161615),
                Rgba::rgb(0x1e1e1d),
                Rgba::rgb(0x2a2a28),
                Rgba::rgb(0x353532),
                Rgba::rgb(0x34342f),
                Rgba::rgb(0xecece8),
                Rgba::rgb(0x9b9b94),
                Rgba::rgb(0x91a7ff),
                Rgba::rgb(0xff8787),
            ],
        }
    }

    pub fn get(self, token: Token) -> Rgba {
        self.colors[token.index()]
    }

    pub fn set(&mut self, token: Token, color: Rgba) {
        self.colors[token.index()] = color;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_forms_round_trip() {
        assert_eq!(Rgba::parse("#abc"), Rgba::parse("#aabbcc"));
        assert_eq!(Rgba::parse("#ABC"), Some(Rgba::rgb(0xaabbcc)));
        let translucent = Rgba::parse("#12345680").unwrap();
        assert_eq!(translucent.a, 0x80);
        assert_eq!(translucent.to_hex(), "#12345680");
        assert_eq!(Rgba::rgb(0xfafaf9).to_hex(), "#fafaf9");
        for bad in ["123456", "#ab", "#abcd", "#gg0000", "#1234567", ""] {
            assert_eq!(Rgba::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn half_black_over_white_is_127() {
        // 128/255 of black over white: 255 * (255 - 128) / 255 = 127.
        let flat = over(Rgba::parse("#00000080").unwrap(), Rgba::rgb(0xffffff));
        assert_eq!(
            flat,
            Rgba {
                r: 127,
                g: 127,
                b: 127,
                a: 255,
            }
        );
        let opaque = Rgba::rgb(0x112233);
        assert_eq!(composite_over(opaque, Rgba::BLACK), opaque);
    }

    #[test]
    fn translucent_background_uses_the_canvas() {
        let veil = Rgba::parse("#ffffff80").unwrap();
        let on_white = flatten(veil, Rgba::rgb(0xffffff));
        let on_black = flatten(veil, Rgba::BLACK);
        assert_eq!(on_white, Rgba::rgb(0xffffff));
        assert_ne!(on_black, on_white);
    }

    #[test]
    fn token_names_round_trip() {
        for (index, token) in Token::ALL.iter().copied().enumerate() {
            assert_eq!(token.index(), index);
            assert_eq!(Token::parse(token.name()), Some(token));
        }
        assert_eq!(Token::parse("vendor_tint"), None);
        assert_ne!(Palette::light(), Palette::dark());
    }

    #[test]
    fn grey_lightness_round_trips() {
        let grey = Rgba::rgb(0x888888);
        assert_eq!(with_lightness(grey, lightness(grey)), grey);
    }
}
