//! Density and the text-size scale.
//!
//! Size is a rem multiplier on a 16px root, from 85% to 130% in steps of
//! 5%, so the larger and smaller keys (command-= and command-minus) and
//! command-0 have one place to land. Density is a second multiplier, and
//! it applies to rows and gaps only.
//!
//! The design names two densities: comfortable, which is the app's own
//! 30px row, and compact, which is 26px. This slice was asked for three,
//! so default is 1 (today's spacing, the design's comfortable row) and
//! comfortable is the roomier step at 6/5. Compact is 26/30.

/// How tight rows and gaps are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Density {
    Compact,
    Default,
    Comfortable,
}

impl Density {
    /// Rem multiplier for rows and gaps. Type does not use this.
    pub fn rem(self) -> f32 {
        match self {
            Density::Compact => 26.0 / 30.0,
            Density::Default => 1.0,
            Density::Comfortable => 6.0 / 5.0,
        }
    }
}

/// A numeric density clamped to compact..=comfortable.
/// A non-finite value is default.
pub fn clamp_density_rem(value: f32) -> f32 {
    if !value.is_finite() {
        return Density::Default.rem();
    }
    value.clamp(Density::Compact.rem(), Density::Comfortable.rem())
}

/// One step of the size keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    /// Command-=.
    In,
    /// Command-minus.
    Out,
    /// Command-0.
    Reset,
}

/// Text size as a step from 85% to 130%.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextScale(u8);

impl TextScale {
    /// 100%. Index 3 of the 85%..=130% steps.
    pub const fn standard() -> TextScale {
        TextScale(3)
    }

    pub const fn minimum() -> TextScale {
        TextScale(0)
    }

    pub const fn maximum() -> TextScale {
        TextScale(9)
    }

    /// Clamp into range and snap to the nearest 5% step.
    /// A non-finite value is 100%.
    pub fn from_rem(value: f32) -> TextScale {
        if !value.is_finite() {
            return TextScale::standard();
        }
        let milli = (value * 1000.0).round().clamp(850.0, 1300.0);
        let index = ((milli - 850.0) / 50.0).round();
        TextScale(index as u8)
    }

    pub fn rem(self) -> f32 {
        (850 + i32::from(self.0) * 50) as f32 / 1000.0
    }

    pub const fn larger(self) -> TextScale {
        if self.0 >= 9 {
            self
        } else {
            TextScale(self.0 + 1)
        }
    }

    pub const fn smaller(self) -> TextScale {
        if self.0 == 0 {
            self
        } else {
            TextScale(self.0 - 1)
        }
    }

    pub const fn apply(self, zoom: Zoom) -> TextScale {
        match zoom {
            Zoom::In => self.larger(),
            Zoom::Out => self.smaller(),
            Zoom::Reset => TextScale::standard(),
        }
    }

    /// WCAG large text, in CSS pixels: 18 pt is 24 px, and 14 pt bold is
    /// 14 × 4/3 px (about 18.67). `base_px` is the size at 100%.
    pub fn makes_large(self, base_px: f32, bold: bool) -> bool {
        let px = base_px * self.rem();
        px >= 24.0 || (bold && px >= 14.0 * 4.0 / 3.0)
    }
}

/// Row and gap rem: density, then the text size, because size scales
/// everything and density only rows and gaps.
pub fn row_rem(density: Density, text: TextScale) -> f32 {
    density.rem() * text.rem()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn densities_are_ordered_and_clamped() {
        assert!(Density::Compact.rem() < Density::Default.rem());
        assert!(Density::Default.rem() < Density::Comfortable.rem());
        assert_eq!(Density::Compact.rem(), 26.0 / 30.0);
        assert_eq!(Density::Comfortable.rem(), 6.0 / 5.0);
        assert_eq!(clamp_density_rem(0.1), Density::Compact.rem());
        assert_eq!(clamp_density_rem(1.0), 1.0);
        assert_eq!(clamp_density_rem(4.0), Density::Comfortable.rem());
        assert_eq!(clamp_density_rem(f32::NAN), 1.0);
        assert_eq!(clamp_density_rem(f32::INFINITY), 1.0);
    }

    #[test]
    fn text_scale_steps_clamp_and_the_size_keys() {
        let standard = TextScale::standard();
        assert_eq!(standard.rem(), 1.0);
        assert_eq!(standard.apply(Zoom::In).rem(), 1.05);
        assert_eq!(standard.apply(Zoom::Out).rem(), 0.95);
        assert_eq!(standard.apply(Zoom::In).apply(Zoom::Reset).rem(), 1.0);
        assert_eq!(TextScale::from_rem(0.5).rem(), 0.85);
        assert_eq!(TextScale::from_rem(2.0).rem(), 1.30);
        assert_eq!(TextScale::from_rem(1.02).rem(), 1.0);
        assert_eq!(TextScale::from_rem(1.03).rem(), 1.05);
        assert_eq!(TextScale::from_rem(f32::NAN).rem(), 1.0);
        assert_eq!(TextScale::minimum().smaller().rem(), 0.85);
        assert_eq!(TextScale::maximum().larger().rem(), 1.30);

        let mut scale = TextScale::minimum();
        for _ in 0..9 {
            scale = scale.larger();
        }
        assert_eq!(scale, TextScale::maximum());
        assert_eq!(scale.rem(), 1.30);
    }

    #[test]
    fn large_text_is_24px_or_bold_14pt() {
        let standard = TextScale::standard();
        let bold = 14.0 * 4.0 / 3.0;
        assert!(!standard.makes_large(14.0, false));
        assert!(!standard.makes_large(14.0, true));
        assert!(standard.makes_large(24.0, false));
        assert!(standard.makes_large(bold, true));
        assert!(!standard.makes_large(bold - 0.05, true));
        assert!(!TextScale::minimum().makes_large(16.0, false));
        assert!(!TextScale::from_rem(1.25).makes_large(14.0, false));
        assert!(!TextScale::maximum().makes_large(14.0, false));
        assert!(!TextScale::maximum().makes_large(14.0, true));
    }

    #[test]
    fn rows_take_density_and_size_together() {
        let rows = row_rem(Density::Compact, TextScale::from_rem(1.30));
        assert_eq!(rows, Density::Compact.rem() * 1.30);
        assert_eq!(row_rem(Density::Default, TextScale::standard()), 1.0);
    }
}
