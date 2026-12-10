//! Touch-down press feedback: a content-derived state layer plus the small
//! launcher scale reduction (DE-INTERACTION-MOTION.md acceptance item 1).
//!
//! The timings and the scale come from [`de_design::motion`] so one edit
//! retunes every surface. The state machine is pure and time-driven: the
//! caller feeds elapsed milliseconds, so tests need no clock and the
//! compositor can advance it from its present loop.
//!
//! Reduced motion drops the optional scale and keeps the colour layer
//! (acceptance item 6).

use de_api::Rect;
use de_design::motion::{PRESS_SCALE, PRESS_SCALE_MS};

/// State-layer opacity over the content colour while pressed.
pub const STATE_LAYER_PRESSED: f32 = 0.10;
/// State-layer opacity while the pressed item is being dragged.
pub const STATE_LAYER_DRAGGED: f32 = 0.16;

/// Which interactive surface currently owns the press. Ids match the
/// painted `IconEntry.id`; search rows use their visible index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PressTarget {
    /// Home grid or dock icon (both are matched by app id).
    HomeTile(String),
    /// Drawer grid icon.
    DrawerApp(String),
    /// Search result row at this index.
    SearchRow(usize),
}

/// Sampled look of a press at one instant. Copy so render functions can take
/// it by value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressPaint {
    /// 0 at rest, 1 fully pressed.
    pub progress: f32,
    pub dragging: bool,
    pub active: bool,
    pub reduced_motion: bool,
}

impl PressPaint {
    /// Current icon scale: 1.0 at rest or under reduced motion, otherwise
    /// `PRESS_SCALE` at full progress.
    #[must_use]
    pub fn scale(self) -> f32 {
        if self.reduced_motion {
            1.0
        } else {
            1.0 - (1.0 - PRESS_SCALE) * self.progress
        }
    }

    /// `rect` scaled about its centre for the current progress.
    #[must_use]
    pub fn scaled_rect(self, rect: Rect) -> Rect {
        let s = self.scale();
        if (s - 1.0).abs() < f32::EPSILON {
            return rect;
        }
        let w = (rect.w as f32 * s).round() as i32;
        let h = (rect.h as f32 * s).round() as i32;
        Rect::new(rect.x + (rect.w - w) / 2, rect.y + (rect.h - h) / 2, w, h)
    }

    /// Straight-alpha colour for the state layer over `content`.
    #[must_use]
    pub fn layer_rgba(self, content: [u8; 4]) -> [u8; 4] {
        let base = if self.dragging {
            STATE_LAYER_DRAGGED
        } else {
            STATE_LAYER_PRESSED
        };
        // The layer appears immediately on touch-down and fades out with the
        // reversed scale after release.
        let opacity = if self.active {
            base
        } else {
            base * self.progress
        };
        let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        [content[0], content[1], content[2], alpha]
    }
}

/// Press state for the one surface under the finger. At most one press is
/// tracked at a time (Material: one pressed item owns the interaction).
#[derive(Debug, Default, Clone)]
pub struct PressAnim {
    shown: Option<PressTarget>,
    active: bool,
    dragging: bool,
    progress: f32,
}

impl PressAnim {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Begin (or retarget) a press. Retargeting restarts the scale from 0 so
    /// a new item never jumps in at the previous item's scale.
    pub fn press(&mut self, target: PressTarget) {
        if self.shown.as_ref() != Some(&target) {
            self.progress = 0.0;
        }
        self.shown = Some(target);
        self.active = true;
        self.dragging = false;
    }

    /// The item started moving: 16 % state layer instead of 10 %.
    pub fn set_dragging(&mut self, dragging: bool) {
        self.dragging = dragging && self.active;
    }

    /// Release or cancel: reverse the scale from its current position.
    pub fn release(&mut self) {
        self.active = false;
        self.dragging = false;
    }

    /// Cancel is the same reversal as release; named separately at call
    /// sites so the intent reads clearly (scroll, second finger, gesture).
    pub fn cancel(&mut self) {
        self.release();
    }

    #[must_use]
    pub fn target(&self) -> Option<&PressTarget> {
        self.shown.as_ref()
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// A press is still visible (pressing in, holding, or fading out).
    #[must_use]
    pub fn animating(&self) -> bool {
        self.shown.is_some()
    }

    /// Current paint, if anything is visible.
    #[must_use]
    pub fn paint(&self, reduced_motion: bool) -> Option<PressPaint> {
        self.shown.as_ref()?;
        Some(PressPaint {
            progress: self.progress,
            dragging: self.dragging,
            active: self.active,
            reduced_motion,
        })
    }

    /// Advance by `dt_ms`. Returns `true` when the visible value changed and
    /// a repaint is needed.
    pub fn advance(&mut self, dt_ms: f32) -> bool {
        if self.shown.is_none() || dt_ms <= 0.0 {
            return false;
        }
        let step = dt_ms / PRESS_SCALE_MS as f32;
        let before = self.progress;
        if self.active {
            self.progress = (self.progress + step).min(1.0);
        } else {
            self.progress = (self.progress - step).max(0.0);
        }
        if self.progress <= 0.0 && !self.active {
            self.shown = None;
            self.dragging = false;
        }
        (self.progress - before).abs() > f32::EPSILON
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile() -> PressTarget {
        PressTarget::HomeTile("rabbiz-files".into())
    }

    #[test]
    fn touch_down_shows_the_layer_at_once_and_scales_over_90_ms() {
        let mut a = PressAnim::new();
        a.press(tile());
        let p = a.paint(false).expect("pressed");
        assert_eq!(p.scale(), 1.0);
        assert_eq!(p.layer_rgba([0, 0, 0, 255])[3], 26); // 10 % of 255

        assert!(a.advance(45.0));
        let p = a.paint(false).unwrap();
        assert!(p.progress > 0.4 && p.progress < 0.6);
        assert!(p.scale() < 1.0 && p.scale() > PRESS_SCALE);

        assert!(a.advance(45.0));
        let p = a.paint(false).unwrap();
        assert!((p.progress - 1.0).abs() < 1e-6);
        assert!((p.scale() - PRESS_SCALE).abs() < 1e-6);
    }

    #[test]
    fn release_reverses_from_the_current_position_and_clears() {
        let mut a = PressAnim::new();
        a.press(tile());
        a.advance(45.0);
        let half = a.paint(false).unwrap().progress;
        a.release();
        assert!(a.advance(10.0));
        let p = a.paint(false).unwrap();
        assert!(p.progress < half);
        // Layer fades with the reversed progress.
        assert!(p.layer_rgba([255, 255, 255, 255])[3] < 26);
        assert!(!a.advance(200.0) || !a.animating());
        assert!(a.paint(false).is_none());
        assert!(a.target().is_none());
    }

    #[test]
    fn cancel_while_dragging_returns_to_rest() {
        let mut a = PressAnim::new();
        a.press(tile());
        a.set_dragging(true);
        a.advance(90.0);
        let p = a.paint(false).unwrap();
        assert!(p.dragging);
        assert_eq!(p.layer_rgba([0, 0, 0, 255])[3], 41); // 16 % of 255

        a.cancel();
        a.advance(90.0);
        assert!(a.paint(false).is_none());
        assert!(!a.animating());
    }

    #[test]
    fn reduced_motion_keeps_colour_and_drops_scale() {
        let mut a = PressAnim::new();
        a.press(tile());
        a.advance(90.0);
        let p = a.paint(true).unwrap();
        assert_eq!(p.scale(), 1.0);
        assert_eq!(
            p.scaled_rect(Rect::new(10, 20, 100, 100)),
            Rect::new(10, 20, 100, 100)
        );
        assert!(p.layer_rgba([0, 0, 0, 255])[3] > 0);
    }

    #[test]
    fn retargeting_restarts_the_scale() {
        let mut a = PressAnim::new();
        a.press(tile());
        a.advance(90.0);
        assert!((a.paint(false).unwrap().progress - 1.0).abs() < 1e-6);
        a.press(PressTarget::DrawerApp("rabbiz-camera".into()));
        assert_eq!(a.paint(false).unwrap().progress, 0.0);
        assert_eq!(
            a.target(),
            Some(&PressTarget::DrawerApp("rabbiz-camera".into()))
        );
    }
}
