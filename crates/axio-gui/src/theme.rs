//! Colour, type and spacing tokens, in a light and a dark set. Screens take
//! every colour, size and gap from here through the components; none styles
//! itself.

use gpui::{App, Global, Hsla, Pixels, SharedString, WindowAppearance, px, rgb};

/// Light or dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

impl Mode {
    /// The mode the system asks for.
    pub fn of(appearance: WindowAppearance) -> Mode {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Mode::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Mode::Light,
        }
    }

    pub fn other(self) -> Mode {
        match self {
            Mode::Light => Mode::Dark,
            Mode::Dark => Mode::Light,
        }
    }

    /// `light` or `dark`, as `--theme` takes it.
    pub fn parse(name: &str) -> Option<Mode> {
        match name {
            "light" => Some(Mode::Light),
            "dark" => Some(Mode::Dark),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    /// The window behind everything.
    pub background: Hsla,
    /// Panels and bars.
    pub surface: Hsla,
    /// What stands out of a surface: a prompt, a button.
    pub raised: Hsla,
    /// A raised thing under the pointer.
    pub hover: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    /// Secondary text: labels, counts, tool output.
    pub muted: Hsla,
    pub accent: Hsla,
    pub error: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Type {
    /// The platform's interface font.
    pub sans: SharedString,
    /// A monospaced font the platform ships.
    pub mono: SharedString,
    pub small: Pixels,
    pub body: Pixels,
    pub title: Pixels,
    /// Line height, relative to the font size.
    pub line: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    pub xs: Pixels,
    pub sm: Pixels,
    pub md: Pixels,
    pub lg: Pixels,
    pub xl: Pixels,
    pub radius: Pixels,
    /// The width of a list row's leading label.
    pub gutter: Pixels,
    pub composer_width: Pixels,
    pub composer_radius: Pixels,
    pub prompt_min: Pixels,
    pub prompt_height: Pixels,
    pub dialog_width: Pixels,
    pub control: Pixels,
    pub send_size: Pixels,
}

/// The tokens in use, as a GPUI global.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub mode: Mode,
    pub colors: Colors,
    pub font: Type,
    pub space: Space,
}

impl Global for Theme {}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

impl Theme {
    pub fn new(mode: Mode) -> Theme {
        let colors = match mode {
            Mode::Light => Colors {
                background: hex(0xfafaf9),
                surface: hex(0xffffff),
                raised: hex(0xf0f0ee),
                hover: hex(0xe6e6e3),
                border: hex(0xe0e0dc),
                text: hex(0x1c1c1a),
                muted: hex(0x6a6a64),
                accent: hex(0x3b5bdb),
                error: hex(0xc92a2a),
            },
            Mode::Dark => Colors {
                background: hex(0x161615),
                surface: hex(0x1e1e1d),
                raised: hex(0x2a2a28),
                hover: hex(0x353532),
                border: hex(0x34342f),
                text: hex(0xecece8),
                muted: hex(0x9b9b94),
                accent: hex(0x91a7ff),
                error: hex(0xff8787),
            },
        };
        let mono = if cfg!(target_os = "macos") {
            "Menlo"
        } else if cfg!(target_os = "windows") {
            "Consolas"
        } else {
            "DejaVu Sans Mono"
        };
        Theme {
            mode,
            colors,
            font: Type {
                sans: ".SystemUIFont".into(),
                mono: mono.into(),
                small: px(12.),
                body: px(14.),
                title: px(16.),
                line: 1.45,
            },
            space: Space {
                xs: px(4.),
                sm: px(8.),
                md: px(12.),
                lg: px(16.),
                xl: px(24.),
                radius: px(6.),
                gutter: px(52.),
                composer_width: px(760.),
                composer_radius: px(12.),
                prompt_min: px(44.),
                prompt_height: px(224.),
                dialog_width: px(580.),
                control: px(28.),
                send_size: px(32.),
            },
        }
    }

    pub fn get(cx: &App) -> &Theme {
        cx.global::<Theme>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_and_dark_differ_only_in_colour() {
        let (light, dark) = (Theme::new(Mode::Light), Theme::new(Mode::Dark));
        assert_ne!(light.colors, dark.colors);
        assert_eq!(light.font, dark.font);
        assert_eq!(light.space, dark.space);
        assert_eq!(Mode::of(WindowAppearance::VibrantDark), Mode::Dark);
        assert_eq!(Mode::of(WindowAppearance::Light), Mode::Light);
        assert_eq!(Mode::Light.other(), Mode::Dark);
        assert_eq!(Mode::parse("dark"), Some(Mode::Dark));
        assert_eq!(Mode::parse("blue"), None);
    }

    #[test]
    fn text_stands_out_from_its_background_in_both_modes() {
        // WCAG's relative luminance; body text needs a 4.5:1 contrast.
        fn luminance(c: Hsla) -> f32 {
            let c = c.to_rgb();
            let lin = |v: f32| {
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        }
        fn contrast(a: Hsla, b: Hsla) -> f32 {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }
        for mode in [Mode::Light, Mode::Dark] {
            let c = Theme::new(mode).colors;
            for bg in [c.background, c.surface, c.raised] {
                assert!(contrast(c.text, bg) >= 4.5, "{mode:?} text");
                assert!(contrast(c.muted, bg) >= 4.5, "{mode:?} muted");
                assert!(contrast(c.error, bg) >= 4.5, "{mode:?} error");
            }
            // The diff view paints `text` (marks and line numbers) on these
            // washes: accent or error at 16% over `surface`. Body text needs
            // 4.5:1 on the composited colour, in both modes.
            for wash in [c.accent.opacity(0.16), c.error.opacity(0.16)] {
                let ground = c.surface.blend(wash);
                assert!(
                    contrast(c.text, ground) >= 4.5,
                    "{mode:?} text on diff wash"
                );
            }
        }
    }
}
