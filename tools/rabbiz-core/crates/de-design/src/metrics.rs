//! Density and safe-area metrics derived from the logical display size.
//!
//! Layout tokens are authored at 720×1600. Normalize the axes before scaling
//! so portrait and landscape use the same density; device class then bounds
//! the scale to keep tablet and desktop targets practical.
//!
//! Touch sizes are real dp, not reference pixels: 48 dp is 84 px at the A21s
//! 280 dpi panel (280 / 160 = 1.75 px per dp). The scale factor above is for
//! layout tokens only and must not be applied to dp a second time.

use de_api::{EdgeInsets, Rect, Size};

use crate::{motion::FormFactor, tokens};

/// Density of the 720×1600 reference handset (280 dpi → 1.75 px per dp).
pub const REFERENCE_DENSITY_DPI: u16 = 280;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub scale: f32,
    /// Pixels per dp for this display (1.0 when the density is unknown).
    pub density: f32,
    pub status_bar: i32,
    pub gesture_bar: i32,
    pub minimum_target: i32,
    pub page_margin: i32,
}

impl Metrics {
    /// Metrics for the reference layout without a measured density.
    #[must_use]
    pub fn for_display(size: Size, form_factor: FormFactor) -> Self {
        Self::for_display_with_density(size, form_factor, 0)
    }

    /// Metrics with the panel's real density in dpi. `0` (unknown) keeps the
    /// old scale-based 48 dp target and 1 px per dp, so devices without a
    /// profile do not shrink.
    #[must_use]
    pub fn for_display_with_density(size: Size, form_factor: FormFactor, density_dpi: u16) -> Self {
        let short = size.w.min(size.h).max(1) as f32;
        let long = size.w.max(size.h).max(1) as f32;
        let raw_scale = (short / 720.0).min(long / 1600.0);
        let (min_scale, max_scale) = match form_factor {
            FormFactor::Handset => (0.75, 1.25),
            FormFactor::Tablet => (1.0, crate::type_scale::TABLET_SCALE),
            FormFactor::Desktop => (0.85, 1.25),
        };
        let scale = raw_scale.clamp(min_scale, max_scale);
        let density = px_per_dp(density_dpi);
        // Unknown density: keep the previous scale-based 48 dp target so a
        // tablet without a density profile does not shrink its touch targets.
        let minimum_target = if density_dpi == 0 {
            Self::scale_value(48, scale)
        } else {
            dp_value(48.0, density)
        };
        Self {
            scale,
            density,
            status_bar: Self::scale_value(tokens::STATUS_BAR_HEIGHT, scale),
            gesture_bar: Self::scale_value(tokens::GESTURE_BAR_HEIGHT, scale),
            minimum_target,
            page_margin: Self::scale_value(tokens::PAGE_MARGIN, scale),
        }
    }

    #[must_use]
    pub fn px(self, value: i32) -> i32 {
        Self::scale_value(value, self.scale)
    }

    #[must_use]
    pub fn text_px(self, value: f32) -> f32 {
        value * self.scale
    }

    /// Effective factor for text sizes and line heights: the reference
    /// metrics scale composed with the user's font-scale preference.
    #[must_use]
    pub fn text_scale(self, font_scale: f32) -> f32 {
        self.scale * font_scale
    }

    /// Convert a dp value to device pixels at this display's density.
    #[must_use]
    pub fn dp(self, value: f32) -> i32 {
        dp_value(value, self.density)
    }

    /// Expand a visual control into a centered, minimum-size accessible hit
    /// target, clamped to the display bounds.
    #[must_use]
    pub fn hit_target(self, visual: Rect, bounds: Size) -> Rect {
        if bounds.is_empty() {
            return Rect::new(0, 0, 0, 0);
        }
        let w = visual.w.max(self.minimum_target).min(bounds.w);
        let h = visual.h.max(self.minimum_target).min(bounds.h);
        let x = (visual.x - (w - visual.w) / 2).clamp(0, bounds.w - w);
        let y = (visual.y - (h - visual.h) / 2).clamp(0, bounds.h - h);
        Rect::new(x, y, w, h)
    }

    #[must_use]
    pub fn system_insets(self, immersive: bool) -> EdgeInsets {
        if immersive {
            EdgeInsets::ZERO
        } else {
            EdgeInsets {
                top: self.status_bar,
                right: 0,
                bottom: self.gesture_bar,
                left: 0,
            }
        }
    }

    fn scale_value(value: i32, scale: f32) -> i32 {
        (value as f32 * scale).round() as i32
    }
}

/// Pixels per dp. An unknown density (`0`) falls back to 1.0; the minimum
/// target itself keeps the scaled 48 dp value in that case.
fn px_per_dp(density_dpi: u16) -> f32 {
    if density_dpi == 0 {
        1.0
    } else {
        f32::from(density_dpi) / 160.0
    }
}

fn dp_value(value: f32, density: f32) -> i32 {
    (value * density).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handset_density_is_rotation_invariant_at_reference_size() {
        let portrait = Metrics::for_display(Size::new(720, 1600), FormFactor::Handset);
        let landscape = Metrics::for_display(Size::new(1600, 720), FormFactor::Handset);
        assert_eq!(portrait, landscape);
        assert_eq!(portrait.scale, 1.0);
        // Unknown density falls back to 1 px per dp.
        assert_eq!(portrait.density, 1.0);
        assert_eq!(portrait.minimum_target, 48);
    }

    #[test]
    fn density_280_makes_dp_targets_real_pixels() {
        let metrics = Metrics::for_display_with_density(
            Size::new(720, 1600),
            FormFactor::Handset,
            REFERENCE_DENSITY_DPI,
        );
        assert_eq!(metrics.density, 1.75);
        assert_eq!(metrics.dp(48.0), 84);
        assert_eq!(metrics.dp(56.0), 98);
        // The minimum target is dp, not scaled layout pixels.
        assert_eq!(metrics.minimum_target, 84);
    }

    #[test]
    fn tablet_and_desktop_density_are_bounded_and_safe_insets_scale() {
        let tablet = Metrics::for_display(Size::new(1600, 2560), FormFactor::Tablet);
        assert_eq!(tablet.scale, crate::type_scale::TABLET_SCALE);
        assert_eq!(tablet.minimum_target, 72);
        assert_eq!(tablet.system_insets(false).top, 84);
        assert_eq!(tablet.system_insets(false).bottom, 48);
        assert_eq!(tablet.system_insets(true), EdgeInsets::ZERO);

        let desktop = Metrics::for_display(Size::new(1920, 1080), FormFactor::Desktop);
        assert!(desktop.scale <= 1.25);
        assert!(desktop.minimum_target >= 48);
    }

    #[test]
    fn hit_targets_expand_visual_controls_and_stay_on_display() {
        let handset = Metrics::for_display(Size::new(720, 1600), FormFactor::Handset);
        let expanded = handset.hit_target(Rect::new(10, 10, 24, 24), Size::new(720, 1600));
        assert_eq!(expanded, Rect::new(0, 0, 48, 48));

        let tablet = Metrics::for_display(Size::new(1600, 2560), FormFactor::Tablet);
        let large = tablet.hit_target(Rect::new(800, 1200, 24, 24), Size::new(1600, 2560));
        assert_eq!(large.w, 72);
        assert_eq!(large.h, 72);

        // 48 dp at 280 dpi is 84 px.
        let a21s = Metrics::for_display_with_density(
            Size::new(720, 1600),
            FormFactor::Handset,
            REFERENCE_DENSITY_DPI,
        );
        let touch = a21s.hit_target(Rect::new(300, 300, 24, 24), Size::new(720, 1600));
        assert_eq!(touch.w, 84);
        assert_eq!(touch.h, 84);
    }
}
