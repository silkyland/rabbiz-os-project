//! Density and safe-area metrics derived from the logical display size.
//!
//! Layout tokens are authored at 720×1600. Normalize the axes before scaling
//! so portrait and landscape use the same density; device class then bounds
//! the scale to keep tablet and desktop targets practical.

use de_api::{EdgeInsets, Rect, Size};

use crate::{motion::FormFactor, tokens};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub scale: f32,
    pub status_bar: i32,
    pub gesture_bar: i32,
    pub minimum_target: i32,
    pub page_margin: i32,
}

impl Metrics {
    #[must_use]
    pub fn for_display(size: Size, form_factor: FormFactor) -> Self {
        let short = size.w.min(size.h).max(1) as f32;
        let long = size.w.max(size.h).max(1) as f32;
        let raw_scale = (short / 720.0).min(long / 1600.0);
        let (min_scale, max_scale) = match form_factor {
            FormFactor::Handset => (0.75, 1.25),
            FormFactor::Tablet => (1.0, crate::type_scale::TABLET_SCALE),
            FormFactor::Desktop => (0.85, 1.25),
        };
        let scale = raw_scale.clamp(min_scale, max_scale);
        Self {
            scale,
            status_bar: Self::scale_value(tokens::STATUS_BAR_HEIGHT, scale),
            gesture_bar: Self::scale_value(tokens::GESTURE_BAR_HEIGHT, scale),
            minimum_target: Self::scale_value(48, scale),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handset_density_is_rotation_invariant_at_reference_size() {
        let portrait = Metrics::for_display(Size::new(720, 1600), FormFactor::Handset);
        let landscape = Metrics::for_display(Size::new(1600, 720), FormFactor::Handset);
        assert_eq!(portrait, landscape);
        assert_eq!(portrait.scale, 1.0);
        assert_eq!(portrait.minimum_target, 48);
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
    }
}
