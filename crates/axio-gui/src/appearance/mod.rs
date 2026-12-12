//! Appearance model: theme files, contrast, density and text size.
//!
//! Use [`read_capped`] to read a theme from an open stream. This module
//! leaves opening and watching paths to the caller. [`to_theme`] converts
//! the resulting palette and scales to a GPUI theme.

mod color;
mod contrast;
mod file;
mod reload;
mod scale;

// Re-exported for the settings screen. Nothing in the app calls them yet.
#[allow(unused_imports)]
pub use color::{Palette, Rgba, Token};
#[allow(unused_imports)]
pub use contrast::{
    LARGE, Outcome, PairResult, TEXT, UI, check, contrast_ratio, fix_palette, nudge,
};
#[allow(unused_imports)]
pub use file::{
    FileMode, MAX_THEME_BYTES, Notice, ThemeFile, Unknown, fix, import, load, read_capped,
};
#[allow(unused_imports)]
pub use reload::{Change, Reloaded, reload};
#[allow(unused_imports)]
pub use scale::{Density, TextScale, Zoom, clamp_density_rem, row_rem};

/// The GPUI theme for one mode, with density on the gaps and the text
/// scale on type, radius and the gutter.
///
/// Gaps take `density × text`. Radius and the gutter take the text scale
/// only: density is rows and gaps, and the gutter is a column width.
/// This is the only function in this module that names a GPUI type.
pub fn to_theme(
    mode: crate::theme::Mode,
    palette: &Palette,
    density: Density,
    text: TextScale,
) -> crate::theme::Theme {
    let mut theme = crate::theme::Theme::new(mode);
    let color = |token: Token| -> gpui::Hsla {
        let rgba = palette.get(token);
        let hex = u32::from(rgba.r) << 24
            | u32::from(rgba.g) << 16
            | u32::from(rgba.b) << 8
            | u32::from(rgba.a);
        gpui::rgba(hex).into()
    };
    theme.colors.background = color(Token::Background);
    theme.colors.surface = color(Token::Surface);
    theme.colors.raised = color(Token::Raised);
    theme.colors.hover = color(Token::Hover);
    theme.colors.border = color(Token::Border);
    theme.colors.text = color(Token::Text);
    theme.colors.muted = color(Token::Muted);
    theme.colors.accent = color(Token::Accent);
    theme.colors.error = color(Token::Error);

    let scale = text.rem();
    let gap = density.rem() * scale;
    theme.font.small = gpui::px(12. * scale);
    theme.font.body = gpui::px(14. * scale);
    theme.font.title = gpui::px(16. * scale);
    theme.space.xs = gpui::px(4. * gap);
    theme.space.sm = gpui::px(8. * gap);
    theme.space.md = gpui::px(12. * gap);
    theme.space.lg = gpui::px(16. * gap);
    theme.space.xl = gpui::px(24. * gap);
    theme.space.radius = gpui::px(6. * scale);
    theme.space.gutter = gpui::px(52. * scale);
    theme
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Mode as ThemeMode, Theme};

    #[test]
    fn default_scale_matches_the_builtin_theme() {
        for (mode, palette) in [
            (ThemeMode::Light, Palette::light()),
            (ThemeMode::Dark, Palette::dark()),
        ] {
            let got = to_theme(mode, &palette, Density::Default, TextScale::standard());
            assert_eq!(got, Theme::new(mode));
        }
    }

    #[test]
    fn density_scales_gaps_and_text_scale_scales_type() {
        let theme = to_theme(
            ThemeMode::Dark,
            &Palette::dark(),
            Density::Compact,
            TextScale::from_rem(1.30),
        );
        let builtin = Theme::new(ThemeMode::Dark);
        let scale = TextScale::from_rem(1.30).rem();
        let gap = Density::Compact.rem() * scale;
        let close = |got: f32, expect: f32| assert!((got - expect).abs() < 1e-4, "{got} {expect}");
        close(theme.font.body.as_f32(), builtin.font.body.as_f32() * scale);
        close(
            theme.font.small.as_f32(),
            builtin.font.small.as_f32() * scale,
        );
        close(
            theme.font.title.as_f32(),
            builtin.font.title.as_f32() * scale,
        );
        close(theme.space.md.as_f32(), builtin.space.md.as_f32() * gap);
        close(theme.space.xs.as_f32(), builtin.space.xs.as_f32() * gap);
        close(
            theme.space.radius.as_f32(),
            builtin.space.radius.as_f32() * scale,
        );
        close(
            theme.space.gutter.as_f32(),
            builtin.space.gutter.as_f32() * scale,
        );
        let unscaled = to_theme(
            ThemeMode::Dark,
            &Palette::dark(),
            Density::Default,
            TextScale::standard(),
        );
        assert_eq!(theme.colors, unscaled.colors);
    }
}
