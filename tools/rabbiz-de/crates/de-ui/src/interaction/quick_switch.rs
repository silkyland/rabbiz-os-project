//! Pure QuickSwitch horizontal-scrub model for the bottom gesture bar.
//!
//! No rendering or compositor types live here: the compositor feeds finger
//! distance and release velocity into these functions and draws the resulting
//! layer rects. `recent_windows()` is newest-first, so index 0 is the current
//! app, a rightward scrub (`Previous`) targets the app used before it
//! (`index 1`), and a leftward scrub (`Forward`) walks the other way.

use de_api::Rect;

/// Which way the scrub moves through `recent_windows()` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrubDirection {
    /// Rightward scrub: toward the previously used app (`windows[1]`).
    Previous,
    /// Leftward scrub: forward/older in `recent_windows()` order.
    Forward,
}

impl ScrubDirection {
    /// Rightward drag (`dx > 0`) is previous; leftward is forward.
    #[must_use]
    pub fn from_dx(dx: f32) -> Option<Self> {
        if !dx.is_finite() || dx == 0.0 {
            None
        } else if dx > 0.0 {
            Some(Self::Previous)
        } else {
            Some(Self::Forward)
        }
    }

    /// The existing recognizer's `to_previous` flag.
    #[must_use]
    pub fn from_rightward(to_previous: bool) -> Self {
        if to_previous {
            Self::Previous
        } else {
            Self::Forward
        }
    }

    /// +1 for a rightward scrub, -1 for a leftward one.
    #[must_use]
    pub fn sign(self) -> f32 {
        match self {
            Self::Previous => 1.0,
            Self::Forward => -1.0,
        }
    }
}

/// How much of the finger travel the incoming layer follows. The outgoing app
/// tracks the finger 1:1; the target app behind it moves at this fraction.
pub const INCOMING_PARALLAX: f32 = 0.35;
/// Release distance fraction of the screen width that commits the switch.
pub const COMMIT_DISTANCE_FRACTION: f32 = 0.30;
/// Release speed (px/s) in the scrub direction that commits the switch.
pub const COMMIT_VELOCITY_PX_S: f32 = 1000.0;

/// Target neighbour index around `current` in `recent_windows()` order.
/// Returns `None` for an empty list; a single window maps to itself.
#[must_use]
pub fn neighbour_index(current: usize, len: usize, direction: ScrubDirection) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let current = current.min(len - 1);
    if len == 1 {
        return Some(0);
    }
    Some(match direction {
        ScrubDirection::Previous => (current + 1) % len,
        ScrubDirection::Forward => (current + len - 1) % len,
    })
}

/// Clamp a horizontal offset to at most one screen width in either direction.
/// Degenerate widths (zero, negative, non-finite) collapse to zero.
#[must_use]
pub fn clamp_offset(offset: f32, width: f32) -> f32 {
    if !width.is_finite() || width <= 0.0 || !offset.is_finite() {
        return 0.0;
    }
    offset.clamp(-width, width)
}

/// Whether a sliding preview is allowed at all. Reduced motion keeps today's
/// immediate switch; degenerate widths have nothing to slide.
#[must_use]
pub fn preview_allowed(width: f32, reduced_motion: bool) -> bool {
    !reduced_motion && width.is_finite() && width > 0.0
}

/// Outcome of lifting the finger after a scrub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrubOutcome {
    Commit,
    Cancel,
}

/// Commit on distance (>= 30% width) or velocity (>= 1000 px/s in the drag
/// direction); otherwise cancel back to the current app. `velocity` is signed
/// px/s in screen +x, like `offset`; both must follow `direction`'s sign to
/// count toward that direction.
#[must_use]
pub fn decide(
    offset: f32,
    velocity: f32,
    width: f32,
    direction: ScrubDirection,
) -> ScrubOutcome {
    if !width.is_finite() || width <= 0.0 {
        return ScrubOutcome::Cancel;
    }
    let offset = clamp_offset(offset, width);
    let sign = direction.sign();
    let distance_ok = offset * sign >= width * COMMIT_DISTANCE_FRACTION;
    let velocity_ok = velocity.is_finite() && velocity * sign >= COMMIT_VELOCITY_PX_S;
    if distance_ok || velocity_ok {
        ScrubOutcome::Commit
    } else {
        ScrubOutcome::Cancel
    }
}

/// Card rects for the outgoing (current) and incoming (target) layers.
///
/// `offset` is signed px in screen +x (right drag positive), clamped to one
/// screen width. The outgoing layer follows the finger 1:1. The incoming layer
/// sits tucked behind it (offset by `INCOMING_PARALLAX` of the width toward the
/// incoming side) and advances at `INCOMING_PARALLAX` of the finger travel, so
/// it still covers the stage when the outgoing layer has left it at ±width.
#[must_use]
pub fn card_rects(stage: Rect, offset: f32, direction: ScrubDirection) -> ScrubCards {
    let width = stage.w as f32;
    let offset = clamp_offset(offset, width);
    let sign = direction.sign();
    let outgoing_x = stage.x as f32 + offset;
    let incoming_x =
        stage.x as f32 - sign * width * INCOMING_PARALLAX + offset * INCOMING_PARALLAX;
    ScrubCards {
        outgoing: Rect::new(outgoing_x.round() as i32, stage.y, stage.w, stage.h),
        incoming: Rect::new(incoming_x.round() as i32, stage.y, stage.w, stage.h),
    }
}

/// Rects for the two sliding layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrubCards {
    pub outgoing: Rect,
    pub incoming: Rect,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage() -> Rect {
        Rect::new(0, 56, 720, 1512)
    }

    #[test]
    fn direction_maps_right_to_previous_and_left_to_forward() {
        assert_eq!(ScrubDirection::from_dx(12.0), Some(ScrubDirection::Previous));
        assert_eq!(ScrubDirection::from_dx(-12.0), Some(ScrubDirection::Forward));
        assert_eq!(ScrubDirection::from_dx(0.0), None);
        assert_eq!(ScrubDirection::from_dx(f32::NAN), None);
        assert_eq!(ScrubDirection::from_rightward(true), ScrubDirection::Previous);
        assert_eq!(ScrubDirection::from_rightward(false), ScrubDirection::Forward);

        // recent_windows() is newest-first: current 0, previous 1, older 2.
        assert_eq!(
            neighbour_index(0, 3, ScrubDirection::Previous),
            Some(1),
            "rightward scrub selects the previous app"
        );
        assert_eq!(
            neighbour_index(0, 3, ScrubDirection::Forward),
            Some(2),
            "leftward scrub wraps forward through recent_windows()"
        );
        assert_eq!(neighbour_index(1, 3, ScrubDirection::Previous), Some(2));
        assert_eq!(neighbour_index(2, 3, ScrubDirection::Previous), Some(0));
        assert_eq!(neighbour_index(0, 1, ScrubDirection::Previous), Some(0));
        assert_eq!(neighbour_index(0, 0, ScrubDirection::Previous), None);
    }

    #[test]
    fn offset_is_clamped_to_plus_minus_one_screen_width() {
        assert_eq!(clamp_offset(200.0, 720.0), 200.0);
        assert_eq!(clamp_offset(900.0, 720.0), 720.0);
        assert_eq!(clamp_offset(-900.0, 720.0), -720.0);
        assert_eq!(clamp_offset(10.0, 0.0), 0.0);
        assert_eq!(clamp_offset(f32::INFINITY, 720.0), 0.0);

        let far = card_rects(stage(), 5000.0, ScrubDirection::Previous);
        assert_eq!(far.outgoing.x, 720);
        let far_left = card_rects(stage(), -5000.0, ScrubDirection::Forward);
        assert_eq!(far_left.outgoing.x, -720);
    }

    #[test]
    fn commit_by_distance_and_cancel_without_enough_travel() {
        let width = 720.0;
        let dir = ScrubDirection::Previous;
        // 30% of 720 is ~216 px.
        assert_eq!(decide(217.0, 0.0, width, dir), ScrubOutcome::Commit);
        assert_eq!(decide(215.0, 0.0, width, dir), ScrubOutcome::Cancel);
        // Travel in the opposite direction does not count for this direction.
        assert_eq!(decide(-300.0, 0.0, width, dir), ScrubOutcome::Cancel);
        assert_eq!(decide(80.0, 0.0, 1080.0, ScrubDirection::Forward), ScrubOutcome::Cancel);
        assert_eq!(decide(-325.0, 0.0, 1080.0, ScrubDirection::Forward), ScrubOutcome::Commit);
    }

    #[test]
    fn commit_by_velocity_in_the_drag_direction() {
        let width = 720.0;
        let dir = ScrubDirection::Previous;
        assert_eq!(decide(40.0, 1000.0, width, dir), ScrubOutcome::Commit);
        assert_eq!(decide(40.0, 999.0, width, dir), ScrubOutcome::Cancel);
        // A fast flick back against the target cancels.
        assert_eq!(decide(40.0, -1500.0, width, dir), ScrubOutcome::Cancel);
        // Leftward forward scrub uses negative velocity.
        assert_eq!(
            decide(-40.0, -1200.0, width, ScrubDirection::Forward),
            ScrubOutcome::Commit
        );
        assert_eq!(
            decide(-40.0, 1200.0, width, ScrubDirection::Forward),
            ScrubOutcome::Cancel
        );
    }

    #[test]
    fn cancel_is_the_default_for_small_slow_releases() {
        assert_eq!(
            decide(60.0, 200.0, 720.0, ScrubDirection::Previous),
            ScrubOutcome::Cancel
        );
        assert_eq!(
            decide(-60.0, -200.0, 720.0, ScrubDirection::Previous),
            ScrubOutcome::Cancel
        );
    }

    #[test]
    fn reduced_motion_and_degenerate_widths_have_no_preview() {
        assert!(!preview_allowed(720.0, true));
        assert!(preview_allowed(720.0, false));
        assert!(!preview_allowed(0.0, false));
        assert!(!preview_allowed(-10.0, false));
        assert!(!preview_allowed(f32::NAN, false));

        let zero = Rect::new(0, 56, 0, 0);
        let cards = card_rects(zero, 100.0, ScrubDirection::Previous);
        assert_eq!(cards.outgoing, zero);
        assert_eq!(cards.incoming, zero);
        assert_eq!(decide(100.0, 5000.0, 0.0, ScrubDirection::Previous), ScrubOutcome::Cancel);
    }

    #[test]
    fn card_rects_follow_finger_and_parallax_the_incoming_layer() {
        let s = stage();
        let at_zero = card_rects(s, 0.0, ScrubDirection::Previous);
        assert_eq!(at_zero.outgoing, s);
        assert_eq!(at_zero.incoming.x, -(720.0 * INCOMING_PARALLAX).round() as i32);

        let mid = card_rects(s, 360.0, ScrubDirection::Previous);
        assert_eq!(mid.outgoing.x, 360);
        // Incoming advances by 0.35 * 360 = 126 px from -252 px.
        assert_eq!(mid.incoming.x, -126);

        let full = card_rects(s, 720.0, ScrubDirection::Previous);
        assert_eq!(full.outgoing.x, 720);
        assert_eq!(full.incoming, s, "incoming lands directly behind at full travel");

        let left = card_rects(s, -360.0, ScrubDirection::Forward);
        assert_eq!(left.outgoing.x, -360);
        assert_eq!(left.incoming.x, 126);
        let left_full = card_rects(s, -720.0, ScrubDirection::Forward);
        assert_eq!(left_full.incoming, s);
    }
}
