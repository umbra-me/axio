//! WCAG 2.x contrast for the tokens in `theme.rs`.
//!
//! Relative luminance matches the check in `theme.rs`. A translucent
//! foreground is composited over the background it sits on. A translucent
//! background is composited over that pair's own underlay: hover over
//! raised, surface and raised over the window background, and the window
//! background over black.
//!
//! Body text needs 4.5:1. Large text is 3:1, at 18 pt (24 px) or 14 pt
//! bold. Both built-in themes report muted text on hover below 4.5:1.

use super::color::{Palette, Rgba, Token, composite_over, flatten, hsl, with_lightness};

/// Body text. Large text uses [`LARGE`].
pub const TEXT: f32 = 4.5;
/// 18 pt (24 px), or 14 pt bold (about 18.67 px).
pub const LARGE: f32 = 3.0;
/// Non-text that identifies a control or a state.
pub const UI: f32 = 3.0;

/// The bar for text at the given size. Large text is 3:1.
pub fn text_bar(large: bool) -> f32 {
    if large { LARGE } else { TEXT }
}

struct Pair {
    foreground: Token,
    background: Token,
    /// Layers beneath the background, ordered from the window towards the foreground.
    underlay: &'static [Token],
    needs: Option<f32>,
}

/// Text pairs checked by `theme.rs`, plus accent and error on the window,
/// muted text on hover and the decorative border.
const PAIRS: &[Pair] = &[
    Pair {
        foreground: Token::Text,
        background: Token::Background,
        underlay: &[],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Text,
        background: Token::Surface,
        underlay: &[Token::Background],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Text,
        background: Token::Raised,
        underlay: &[Token::Background],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Muted,
        background: Token::Background,
        underlay: &[],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Muted,
        background: Token::Surface,
        underlay: &[Token::Background],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Muted,
        background: Token::Raised,
        underlay: &[Token::Background],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Muted,
        background: Token::Hover,
        underlay: &[Token::Background, Token::Raised],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Accent,
        background: Token::Background,
        underlay: &[],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Error,
        background: Token::Background,
        underlay: &[],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Error,
        background: Token::Surface,
        underlay: &[Token::Background],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Error,
        background: Token::Raised,
        underlay: &[Token::Background],
        needs: Some(TEXT),
    },
    Pair {
        foreground: Token::Border,
        background: Token::Background,
        underlay: &[],
        needs: None,
    },
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Pass { ratio: f32 },
    Fail { ratio: f32 },
    Exempt { ratio: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PairResult {
    pub foreground: Token,
    pub background: Token,
    pub needs: Option<f32>,
    pub outcome: Outcome,
}

/// WCAG 2.x relative luminance of an opaque colour. Channels are 0 to 1.
pub fn relative_luminance(color: Rgba) -> f32 {
    let channel = |byte: u8| -> f32 {
        let v = byte as f32 / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

fn ratio(a: f32, b: f32) -> f32 {
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// Contrast of `foreground` over `background`.
/// A translucent background is flattened over black.
pub fn contrast_ratio(foreground: Rgba, background: Rgba) -> f32 {
    let background = flatten(background, Rgba::BLACK);
    let foreground = composite_over(foreground, background);
    ratio(
        relative_luminance(foreground),
        relative_luminance(background),
    )
}

fn shown_background(palette: &Palette, pair: &Pair) -> Rgba {
    let color = palette.get(pair.background);
    if color.a == 255 {
        return color;
    }
    let underlay = pair.underlay.iter().fold(Rgba::BLACK, |behind, &token| {
        composite_over(palette.get(token), behind)
    });
    composite_over(color, underlay)
}

/// Every pair of tokens this checker covers.
pub fn check(palette: &Palette) -> Vec<PairResult> {
    PAIRS
        .iter()
        .map(|pair| {
            let ratio = contrast_ratio(
                palette.get(pair.foreground),
                shown_background(palette, pair),
            );
            PairResult {
                foreground: pair.foreground,
                background: pair.background,
                needs: pair.needs,
                outcome: match pair.needs {
                    Some(needs) if ratio >= needs => Outcome::Pass { ratio },
                    Some(_) => Outcome::Fail { ratio },
                    None => Outcome::Exempt { ratio },
                },
            }
        })
        .collect()
}

/// Move lightness, keeping hue, saturation and alpha, until every target
/// passes. The result is the smaller change of the two directions.
/// `None` when neither direction can pass them all.
pub fn nudge(foreground: Rgba, background: Rgba, minimum: f32) -> Option<Rgba> {
    nudge_targets(foreground, &[(background, minimum)])
}

fn nudge_targets(foreground: Rgba, targets: &[(Rgba, f32)]) -> Option<Rgba> {
    if targets.iter().all(|&target| passes(foreground, target)) {
        return Some(foreground);
    }
    let toward_white = seek(foreground, targets, 1.0);
    let toward_black = seek(foreground, targets, 0.0);
    match (toward_white, toward_black) {
        (Some(lighter), Some(darker)) => {
            let origin = hsl(foreground).2;
            let lighter_step = (hsl(lighter).2 - origin).abs();
            let darker_step = (hsl(darker).2 - origin).abs();
            if lighter_step < darker_step {
                Some(lighter)
            } else {
                Some(darker)
            }
        }
        (Some(color), None) | (None, Some(color)) => Some(color),
        (None, None) => None,
    }
}

fn passes(color: Rgba, (background, minimum): (Rgba, f32)) -> bool {
    contrast_ratio(color, background) >= minimum
}

/// Closest lightness to the original, toward `end` (0 or 1), that passes.
fn seek(foreground: Rgba, targets: &[(Rgba, f32)], end: f32) -> Option<Rgba> {
    let end_color = with_lightness(foreground, end);
    let mut lightness = hsl(foreground).2;
    let mut color = foreground;
    // A failing pair has at most one passing interval in this direction.
    // Jump to its first passing shade, then check the other pairs there.
    while let Some(&target) = targets.iter().find(|&&target| !passes(color, target)) {
        if !passes(end_color, target) {
            return None;
        }
        let mut near = lightness;
        let mut far = end;
        loop {
            let mid = (near + far) / 2.0;
            if mid == near || mid == far {
                break;
            }
            if passes(with_lightness(foreground, mid), target) {
                far = mid;
            } else {
                near = mid;
            }
        }
        lightness = far;
        color = with_lightness(foreground, lightness);
    }
    Some(color)
}

/// Nudge each foreground to satisfy all of its required pairs. When it
/// already passes, or no shade can satisfy the pairs, keep its colour.
pub fn fix_palette(palette: Palette) -> Palette {
    let mut targets: [Vec<(Rgba, f32)>; Token::COUNT] = std::array::from_fn(|_| Vec::new());
    for pair in PAIRS {
        if let Some(needs) = pair.needs {
            targets[pair.foreground.index()].push((shown_background(&palette, pair), needs));
        }
    }
    let mut fixed = palette;
    for token in Token::ALL {
        if let Some(color) = nudge_targets(palette.get(token), &targets[token.index()]) {
            fixed.set(token, color);
        }
    }
    fixed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(rows: &[PairResult], foreground: Token, background: Token) -> PairResult {
        rows.iter()
            .copied()
            .find(|row| row.foreground == foreground && row.background == background)
            .unwrap_or_else(|| panic!("missing {foreground:?} on {background:?}"))
    }

    fn ratio_of(row: PairResult) -> f32 {
        match row.outcome {
            Outcome::Pass { ratio } | Outcome::Fail { ratio } | Outcome::Exempt { ratio } => ratio,
        }
    }

    #[test]
    fn builtin_pairs_fail_only_muted_on_hover() {
        assert_eq!(PAIRS.len(), 12);
        for palette in [Palette::light(), Palette::dark()] {
            let rows = check(&palette);
            let fail: Vec<_> = rows
                .iter()
                .filter(|row| matches!(row.outcome, Outcome::Fail { .. }))
                .map(|row| (row.foreground, row.background))
                .collect();
            assert_eq!(fail, vec![(Token::Muted, Token::Hover)]);
            assert!(matches!(
                row(&rows, Token::Border, Token::Background).outcome,
                Outcome::Exempt { .. }
            ));
            let muted = row(&rows, Token::Muted, Token::Hover);
            let Outcome::Fail { ratio } = muted.outcome else {
                panic!("muted on hover should fail at 4.5");
            };
            assert!(ratio < text_bar(false), "{ratio}");
            assert!(ratio >= text_bar(true), "{ratio}");
        }
    }

    #[test]
    fn builtin_ratios_match_within_a_hundredth() {
        // Measured from the colours in theme.rs.
        let light = [
            (Token::Text, Token::Background, 16.34),
            (Token::Text, Token::Surface, 17.07),
            (Token::Text, Token::Raised, 14.96),
            (Token::Muted, Token::Background, 5.21),
            (Token::Muted, Token::Surface, 5.44),
            (Token::Muted, Token::Raised, 4.77),
            (Token::Muted, Token::Hover, 4.35),
            (Token::Accent, Token::Background, 5.43),
            (Token::Error, Token::Background, 5.23),
            (Token::Error, Token::Surface, 5.46),
            (Token::Error, Token::Raised, 4.78),
            (Token::Border, Token::Background, 1.27),
        ];
        let dark = [
            (Token::Text, Token::Background, 15.29),
            (Token::Text, Token::Surface, 14.09),
            (Token::Text, Token::Raised, 12.14),
            (Token::Muted, Token::Background, 6.48),
            (Token::Muted, Token::Surface, 5.97),
            (Token::Muted, Token::Raised, 5.14),
            (Token::Muted, Token::Hover, 4.40),
            (Token::Accent, Token::Background, 7.91),
            (Token::Error, Token::Background, 7.82),
            (Token::Error, Token::Surface, 7.20),
            (Token::Error, Token::Raised, 6.21),
            (Token::Border, Token::Background, 1.45),
        ];
        for (palette, expect) in [(Palette::light(), &light[..]), (Palette::dark(), &dark[..])] {
            let rows = check(&palette);
            for (foreground, background, want) in expect {
                let got = ratio_of(row(&rows, *foreground, *background));
                assert!(
                    (got - want).abs() <= 0.01,
                    "{foreground:?} on {background:?}: {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn translucent_hover_is_measured_over_raised() {
        let mut palette = Palette::light();
        let veil = Rgba::parse("#00000080").unwrap();
        palette.set(Token::Hover, veil);
        let over_raised = flatten(veil, palette.get(Token::Raised));
        let over_background = flatten(veil, palette.get(Token::Background));
        assert_ne!(over_raised, over_background);
        let rows = check(&palette);
        let got = ratio_of(row(&rows, Token::Muted, Token::Hover));
        let expect = contrast_ratio(palette.get(Token::Muted), over_raised);
        assert!((got - expect).abs() < 0.01, "{got} {expect}");
    }

    #[test]
    fn translucent_hover_and_raised_composite_over_the_window() {
        let mut palette = Palette::light();
        let translucent_black = Rgba::parse("#00000080").unwrap();
        palette.set(Token::Background, Rgba::rgb(0xffffff));
        palette.set(Token::Raised, translucent_black);
        palette.set(Token::Hover, translucent_black);
        palette.set(Token::Muted, Rgba::rgb(0xffffff));
        let rows = check(&palette);

        // Two 50%-opaque black layers reduce white first to 127, then to 63.
        let hover = ratio_of(row(&rows, Token::Muted, Token::Hover));
        let raised = ratio_of(row(&rows, Token::Muted, Token::Raised));
        assert!((hover - 10.53).abs() <= 0.01, "{hover}");
        assert!((raised - 4.00).abs() <= 0.01, "{raised}");
    }

    #[test]
    fn black_on_white_is_twenty_one() {
        let ratio = contrast_ratio(Rgba::BLACK, Rgba::rgb(0xffffff));
        assert!((ratio - 21.0).abs() < 0.01, "{ratio}");
    }

    #[test]
    fn translucent_foreground_is_composited_before_the_ratio() {
        let veil = Rgba::parse("#00000080").unwrap();
        let white = Rgba::rgb(0xffffff);
        let grey = Rgba {
            r: 127,
            g: 127,
            b: 127,
            a: 255,
        };
        let flat = contrast_ratio(grey, white);
        let layered = contrast_ratio(veil, white);
        assert!((layered - flat).abs() < 0.05, "{layered} {flat}");
        assert!(layered < contrast_ratio(Rgba::BLACK, white));
    }

    #[test]
    fn nudge_is_the_smallest_lightness_that_passes() {
        let original = Rgba::rgb(0x777777);
        let white = Rgba::rgb(0xffffff);
        assert!(contrast_ratio(original, white) < TEXT);
        let fixed = nudge(original, white, TEXT).unwrap();
        assert!(contrast_ratio(fixed, white) >= TEXT);
        assert!(fixed.r < original.r);
        assert_eq!(fixed.r, fixed.g);
        assert_eq!(fixed.g, fixed.b);
        let step = fixed.r + 1;
        let closer = Rgba {
            r: step,
            g: step,
            b: step,
            a: 255,
        };
        assert!(contrast_ratio(closer, white) < TEXT, "{closer:?}");

        let already = Rgba::BLACK;
        assert_eq!(nudge(already, white, TEXT), Some(already));
        let clear = Rgba {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
        assert!(contrast_ratio(clear, white) < TEXT);
        assert_eq!(nudge(clear, white, TEXT), None);
    }

    #[test]
    fn nudge_keeps_the_hue_of_a_chromatic_colour() {
        let original = Rgba::parse("#123456").unwrap();
        let background = Rgba::rgb(0x102030);
        assert!(contrast_ratio(original, background) < TEXT);
        let fixed = nudge(original, background, TEXT).unwrap();
        let (before, _, _) = hsl(original);
        let (after, _, _) = hsl(fixed);
        let delta = (before - after).abs();
        assert!(delta.min(1.0 - delta) < 0.02, "{before} {after}");
    }

    #[test]
    fn fix_nudges_builtin_muted_and_nothing_else() {
        for palette in [Palette::light(), Palette::dark()] {
            let fixed = fix_palette(palette);
            assert!(
                check(&fixed)
                    .iter()
                    .all(|row| !matches!(row.outcome, Outcome::Fail { .. }))
            );
            for token in Token::ALL {
                if token == Token::Muted {
                    assert_ne!(palette.get(token), fixed.get(token));
                } else {
                    assert_eq!(palette.get(token), fixed.get(token));
                }
            }
            let before = palette.get(Token::Muted);
            let after = fixed.get(Token::Muted);
            assert!(before.r.abs_diff(after.r) <= 4);
            assert!(before.g.abs_diff(after.g) <= 4);
            assert!(before.b.abs_diff(after.b) <= 4);
        }
    }

    #[test]
    fn fix_finds_a_middle_lightness_that_passes_opposite_backgrounds() {
        let mut palette = Palette::dark();
        for background in [Token::Background, Token::Surface, Token::Raised] {
            palette.set(background, Rgba::BLACK);
        }
        palette.set(Token::Hover, Rgba::rgb(0xffffff));
        palette.set(Token::Muted, Rgba::rgb(0x999999));
        let fixed = fix_palette(palette);
        assert_eq!(fixed.get(Token::Muted), Rgba::rgb(0x767676));
        assert!(check(&fixed).iter().all(|row| {
            row.foreground != Token::Muted || matches!(row.outcome, Outcome::Pass { .. })
        }));
    }

    #[test]
    fn fix_leaves_muted_when_hover_cannot_share_a_lightness() {
        let mut palette = Palette::dark();
        palette.set(Token::Hover, Rgba::rgb(0xc0c0c0));
        let fixed = fix_palette(palette);
        assert_eq!(fixed.get(Token::Muted), palette.get(Token::Muted));
        let rows = check(&fixed);
        for background in [Token::Background, Token::Surface] {
            match row(&rows, Token::Muted, background).outcome {
                Outcome::Pass { ratio } => assert!(ratio >= TEXT, "{background:?} {ratio}"),
                outcome => panic!("{background:?} {outcome:?}"),
            }
        }
    }
}
