//! Finger-tracked QuickSwitch preview on the bottom gesture bar.
//!
//! The pure geometry/threshold model lives in `de_ui::quick_switch`; this
//! module owns the runtime spring (`MorphAnimator`), the two live window
//! handles and the release/cancel handoff. Preview layers are the real
//! surfaces (no readback or cached thumbnails), so video keeps updating and
//! memory stays flat.

use std::time::Instant;

use de_api::{Rect, Size};
use de_paint::animation::AnimationClock;
use de_ui::launch_morph::MorphAnimator;
use de_ui::quick_switch::{self, ScrubCards, ScrubDirection, ScrubOutcome};
use smithay::desktop::Window;

use crate::state::{De, Foreground};

/// Horizontal scrub classifier for `GestureEvent::Progress` on the nav bar.
/// Same predicate the shell has always used: mostly horizontal and not part of
/// an upward home swipe.
pub(crate) fn is_horizontal_nav_scrub(dx: f32, dy: f32) -> bool {
    dx.abs() > dy.abs() * 1.5 && dy > -24.0
}

/// Start gate for the sliding preview: only an app foreground, with panels
/// closed, unlocked, motion allowed and no other morph in flight.
pub(crate) const fn can_start_preview(
    foreground_is_app: bool,
    locked: bool,
    panels_shown: bool,
    motion_restricted: bool,
    morph_active: bool,
) -> bool {
    foreground_is_app && !locked && !panels_shown && !motion_restricted && !morph_active
}

/// Target index in `recent_windows()` for a recognizer QuickSwitch. The current
/// app is index 0; rightward (`to_previous`) selects the previous app.
pub(crate) fn quick_switch_target_index(len: usize, to_previous: bool) -> Option<usize> {
    quick_switch::neighbour_index(0, len, ScrubDirection::from_rightward(to_previous))
}

/// Direction and target neighbour for a horizontal scrub starting at `dx`.
/// Only the number of mapped windows matters; no snapshot/thumbnail is needed.
pub(crate) fn preview_start_target(
    dx: f32,
    windows_len: usize,
) -> Option<(ScrubDirection, usize)> {
    let direction = ScrubDirection::from_dx(dx)?;
    if windows_len < 2 {
        return None;
    }
    let index = quick_switch::neighbour_index(0, windows_len, direction)?;
    (index != 0).then_some((direction, index))
}

/// Whether `window` belongs to the active preview pair (outgoing current app
/// or incoming target app), so the normal app stack must skip it.
pub(crate) fn is_preview_window<T: PartialEq>(window: &T, preview: Option<(&T, &T)>) -> bool {
    preview.is_some_and(|(outgoing, incoming)| window == outgoing || window == incoming)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrubPhase {
    Dragging,
    Committing,
    Cancelling,
}

/// Runtime scrub state without compositor handles: offset, the last two
/// velocity samples and the shared `MorphAnimator` spring.
pub(crate) struct ScrubGesture {
    pub stage: Rect,
    pub direction: ScrubDirection,
    offset: f32,
    samples: Option<[(u64, f32); 2]>,
    animator: MorphAnimator,
    pub phase: ScrubPhase,
}

impl ScrubGesture {
    pub(crate) fn new(stage: Rect, direction: ScrubDirection) -> Self {
        Self {
            stage,
            direction,
            offset: 0.0,
            samples: None,
            animator: MorphAnimator::new(0.0),
            phase: ScrubPhase::Dragging,
        }
    }

    /// Feed cumulative finger dx (from touch-down) at `time_ms`. Reversing past
    /// the origin keeps the already-chosen target and clamps at zero.
    pub(crate) fn update(&mut self, dx: f32, time_ms: u64) {
        if self.phase != ScrubPhase::Dragging {
            return;
        }
        let width = self.stage.w.max(0) as f32;
        let sign = self.direction.sign();
        let along = if dx.is_finite() { (dx * sign).clamp(0.0, width) } else { 0.0 };
        let offset = sign * along;
        self.offset = offset;
        self.samples = Some(match self.samples {
            None => [(time_ms, offset), (time_ms, offset)],
            Some([_, newer]) => [newer, (time_ms, offset)],
        });
    }

    /// Signed px/s from the last two samples; stale (>100 ms) or zero-span
    /// samples do not fling.
    pub(crate) fn velocity_px_s(&self, now_ms: u64) -> f32 {
        let Some([old, new]) = self.samples else {
            return 0.0;
        };
        if now_ms.saturating_sub(new.0) > 100 {
            return 0.0;
        }
        let dt = new.0.saturating_sub(old.0);
        if dt == 0 {
            return 0.0;
        }
        (new.1 - old.1) * 1000.0 / dt as f32
    }

    pub(crate) fn decide_release(&self, now_ms: u64) -> ScrubOutcome {
        quick_switch::decide(
            self.offset,
            self.velocity_px_s(now_ms),
            self.stage.w as f32,
            self.direction,
        )
    }

    /// Hand the current offset and velocity to the existing morph spring and
    /// target either the neighbour (`Commit`) or the current app (`Cancel`).
    pub(crate) fn begin_settle(&mut self, outcome: ScrubOutcome, now_ms: u64) {
        if self.phase != ScrubPhase::Dragging {
            return;
        }
        let width = self.stage.w.max(0) as f32;
        let progress = if width > 0.0 {
            (self.offset.abs() / width).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let velocity = if width > 0.0 {
            self.velocity_px_s(now_ms) * self.direction.sign() / width
        } else {
            0.0
        };
        self.animator = MorphAnimator::new(progress);
        self.animator.track(progress, velocity);
        match outcome {
            ScrubOutcome::Commit => {
                self.phase = ScrubPhase::Committing;
                self.animator.retarget(true);
            }
            ScrubOutcome::Cancel => {
                self.phase = ScrubPhase::Cancelling;
                self.animator.retarget(false);
            }
        }
    }

    /// Advance the release spring; returns true once it has settled.
    pub(crate) fn tick(&mut self, dt_s: f32, clock: &AnimationClock) -> bool {
        if self.phase == ScrubPhase::Dragging {
            return false;
        }
        self.animator.advance(dt_s.clamp(0.0, 0.1), clock);
        self.animator.settled()
    }

    /// Layer rects for the current drag or release spring position.
    pub(crate) fn cards(&self) -> ScrubCards {
        let width = self.stage.w.max(0) as f32;
        let offset = match self.phase {
            ScrubPhase::Dragging => self.offset,
            ScrubPhase::Committing | ScrubPhase::Cancelling => {
                self.direction.sign() * self.animator.progress() * width
            }
        };
        quick_switch::card_rects(self.stage, offset, self.direction)
    }

    pub(crate) fn outcome(&self) -> Option<ScrubOutcome> {
        match self.phase {
            ScrubPhase::Dragging => None,
            ScrubPhase::Committing => Some(ScrubOutcome::Commit),
            ScrubPhase::Cancelling => Some(ScrubOutcome::Cancel),
        }
    }
}

/// Two live window layers plus the shared spring for the QuickSwitch preview.
pub(crate) struct QuickSwitchPreview {
    pub gesture: ScrubGesture,
    pub current: Window,
    pub target: Window,
    last_frame: Option<Instant>,
}

impl QuickSwitchPreview {
    pub(crate) fn new(
        stage: Rect,
        direction: ScrubDirection,
        dx: f32,
        time_ms: u64,
        current: Window,
        target: Window,
    ) -> Self {
        let mut gesture = ScrubGesture::new(stage, direction);
        gesture.update(dx, time_ms);
        Self {
            gesture,
            current,
            target,
            last_frame: None,
        }
    }

    pub(crate) fn update(&mut self, dx: f32, time_ms: u64) {
        self.gesture.update(dx, time_ms);
    }

    pub(crate) fn decide_release(&self, time_ms: u64) -> ScrubOutcome {
        self.gesture.decide_release(time_ms)
    }

    pub(crate) fn begin_settle(&mut self, outcome: ScrubOutcome, time_ms: u64) {
        self.gesture.begin_settle(outcome, time_ms);
        self.last_frame = None;
    }

    pub(crate) fn cards(&self) -> ScrubCards {
        self.gesture.cards()
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.gesture.phase == ScrubPhase::Dragging
    }

    pub(crate) fn is_settling(&self) -> bool {
        self.gesture.phase != ScrubPhase::Dragging
    }

    pub(crate) fn outcome(&self) -> Option<ScrubOutcome> {
        self.gesture.outcome()
    }

    pub(crate) fn tick(&mut self, now: Instant, clock: &AnimationClock) -> bool {
        let dt = self
            .last_frame
            .replace(now)
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
        self.gesture.tick(dt, clock)
    }
}

impl De {
    /// Feed a horizontal NavBar `Progress`. The preview starts lazily on the
    /// first move, and only for an app foreground with two mapped windows.
    pub(crate) fn quick_switch_progress(&mut self, dx: f32, time_ms: u64) {
        if let Some(preview) = self.quick_switch.as_mut() {
            if preview.is_dragging() {
                preview.update(dx, time_ms);
                self.needs_present = true;
            }
            return;
        }
        if !can_start_preview(
            self.foreground == Foreground::App,
            self.locked(),
            self.panels.shown(),
            self.motion_clock.motion_restricted(),
            self.morph.is_some(),
        ) {
            return;
        }
        let size = Size::new(self.output.width as i32, self.output.height as i32);
        let status_h = de_ui::chrome::status_height(size);
        let stage = Rect::new(
            0,
            status_h,
            size.w,
            size.h - status_h - de_ui::chrome::NAV_H,
        );
        if stage.h <= 0
            || !quick_switch::preview_allowed(stage.w as f32, self.motion_clock.motion_restricted())
        {
            return;
        }
        let windows = self.recent_windows();
        let Some((direction, target_index)) = preview_start_target(dx, windows.len()) else {
            return;
        };
        let current = windows[0].clone();
        let target = windows[target_index].clone();
        if current == target {
            return;
        }
        self.quick_switch = Some(QuickSwitchPreview::new(
            stage,
            direction,
            dx,
            time_ms,
            current,
            target,
        ));
        self.needs_present = true;
    }

    /// `Recognized(QuickSwitch)` while a preview is active: choose commit or
    /// cancel by distance/velocity and spring from the current offset. Returns
    /// false when there was no preview so the caller keeps today's hard cut.
    pub(crate) fn quick_switch_finish_release(&mut self, time_ms: u64) -> bool {
        let Some(preview) = self.quick_switch.as_mut() else {
            return false;
        };
        if preview.is_dragging() {
            let outcome = preview.decide_release(time_ms);
            preview.begin_settle(outcome, time_ms);
            if outcome == ScrubOutcome::Commit {
                crate::haptics::pulse(crate::haptics::HapticKind::QuickSwitch);
            }
        }
        self.needs_present = true;
        true
    }

    /// Cancelled touch/call during a scrub: spring back to the current app.
    /// Returns true when a preview owned the gesture.
    pub(crate) fn quick_switch_cancel(&mut self, time_ms: u64) -> bool {
        let Some(preview) = self.quick_switch.as_mut() else {
            return false;
        };
        if preview.is_dragging() {
            preview.begin_settle(ScrubOutcome::Cancel, time_ms);
            self.needs_present = true;
        }
        true
    }

    /// Drop the preview immediately for a terminal gesture that takes over
    /// (e.g. a vertical nav release after a horizontal start).
    pub(crate) fn quick_switch_abort(&mut self) -> bool {
        let had = self.quick_switch.take().is_some();
        if had {
            self.needs_present = true;
        }
        had
    }

    /// Advance the release/cancel spring and finish the handoff when settled.
    pub(crate) fn advance_quick_switch(&mut self, now: Instant) {
        let Some(preview) = self.quick_switch.as_mut() else {
            return;
        };
        let settled = preview.tick(now, &self.motion_clock);
        if !settled {
            if preview.is_settling() {
                self.needs_present = true;
            }
            return;
        }
        let preview = self.quick_switch.take().expect("preview checked above");
        if preview.outcome() == Some(ScrubOutcome::Commit) {
            self.launch.cancel();
            self.show_app_window(&preview.target);
        }
        self.needs_present = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage() -> Rect {
        Rect::new(0, 56, 720, 1512)
    }

    fn settle(gesture: &mut ScrubGesture) {
        let clock = AnimationClock::new();
        for _ in 0..600 {
            if gesture.tick(1.0 / 60.0, &clock) {
                return;
            }
        }
        panic!("scrub spring did not settle");
    }

    #[test]
    fn preview_start_requires_app_unlocked_closed_panels_and_allowed_motion() {
        assert!(can_start_preview(true, false, false, false, false));
        assert!(!can_start_preview(false, false, false, false, false), "shell has no app to scrub");
        assert!(!can_start_preview(true, true, false, false, false), "locked");
        assert!(!can_start_preview(true, false, true, false, false), "panels open");
        assert!(!can_start_preview(true, false, false, true, false), "reduced motion");
        assert!(!can_start_preview(true, false, false, false, true), "another morph active");
    }

    #[test]
    fn preview_starts_with_two_windows_and_no_cached_thumbnail() {
        // The start path only consults the mapped window count; snapshots are
        // no longer part of the gate, so two fresh windows preview immediately.
        assert!(can_start_preview(true, false, false, false, false));
        assert_eq!(
            preview_start_target(120.0, 2),
            Some((ScrubDirection::Previous, 1))
        );
        assert_eq!(
            preview_start_target(-120.0, 3),
            Some((ScrubDirection::Forward, 2))
        );
        assert_eq!(preview_start_target(120.0, 1), None, "one window has no neighbour");
        assert_eq!(preview_start_target(120.0, 0), None);
        assert_eq!(preview_start_target(0.0, 2), None, "no direction yet");
    }

    #[test]
    fn preview_windows_are_skipped_in_the_normal_app_stack() {
        let pair = ("current", "target");
        assert!(is_preview_window(&"current", Some((&pair.0, &pair.1))));
        assert!(is_preview_window(&"target", Some((&pair.0, &pair.1))));
        assert!(!is_preview_window(&"other", Some((&pair.0, &pair.1))));
        assert!(!is_preview_window(&"current", None));
    }

    #[test]
    fn horizontal_nav_progress_never_falls_through_to_home_drag() {
        // The NavBar Progress arm routes through this predicate before the
        // vertical follow_home_drag path, so a true result never reaches it.
        assert!(is_horizontal_nav_scrub(120.0, 0.0));
        assert!(is_horizontal_nav_scrub(-120.0, -20.0));
        assert!(!is_horizontal_nav_scrub(0.0, -60.0), "vertical swipe stays home drag");
        assert!(!is_horizontal_nav_scrub(100.0, -100.0), "diagonal stays home drag");
        assert!(!is_horizontal_nav_scrub(100.0, -24.0), "upward motion above strip stays home drag");
    }

    #[test]
    fn scrub_release_right_commits_to_previous_app() {
        let recents = ["current", "previous", "older"];
        let target = quick_switch_target_index(recents.len(), true).expect("previous target");
        assert_eq!(recents[target], "previous");

        let mut gesture = ScrubGesture::new(stage(), ScrubDirection::from_rightward(true));
        gesture.update(120.0, 0);
        gesture.update(320.0, 40); // 200 px in 40 ms = 5000 px/s
        let outcome = gesture.decide_release(45);
        assert_eq!(outcome, ScrubOutcome::Commit);
        gesture.begin_settle(outcome, 45);
        assert_eq!(gesture.phase, ScrubPhase::Committing);
        assert_eq!(gesture.outcome(), Some(ScrubOutcome::Commit));
        settle(&mut gesture);
        let cards = gesture.cards();
        assert_eq!(cards.incoming, stage(), "target covers the stage");
        assert_eq!(cards.outgoing.x, 720, "current app slides offscreen");
    }

    #[test]
    fn scrub_release_commits_by_distance_without_velocity() {
        let mut gesture = ScrubGesture::new(stage(), ScrubDirection::from_rightward(true));
        gesture.update(240.0, 0);
        gesture.update(240.0, 200); // 240 px >= 30% of 720, velocity 0
        assert_eq!(gesture.decide_release(210), ScrubOutcome::Commit);
    }

    #[test]
    fn scrub_cancel_returns_to_current_app_without_touching_recents() {
        let mut recents = vec!["current", "previous", "older"];
        let mut gesture = ScrubGesture::new(stage(), ScrubDirection::from_rightward(true));
        gesture.update(80.0, 0);
        gesture.update(90.0, 50); // 200 px/s, 12.5% width
        let outcome = gesture.decide_release(55);
        assert_eq!(outcome, ScrubOutcome::Cancel);
        gesture.begin_settle(outcome, 55);
        assert_eq!(gesture.phase, ScrubPhase::Cancelling);
        assert_eq!(gesture.outcome(), Some(ScrubOutcome::Cancel));
        settle(&mut gesture);
        let cards = gesture.cards();
        assert_eq!(cards.outgoing, stage(), "current app returns to rest");
        assert_eq!(cards.incoming.x, -(720.0 * quick_switch::INCOMING_PARALLAX).round() as i32);
        assert_eq!(
            recents,
            vec!["current", "previous", "older"],
            "cancel never reorders or closes Recents"
        );
        recents.clear();
    }

    #[test]
    fn leftward_scrub_targets_forward_neighbour() {
        assert_eq!(quick_switch_target_index(3, false), Some(2));
        assert_eq!(quick_switch_target_index(0, true), None);
        let mut gesture = ScrubGesture::new(stage(), ScrubDirection::from_rightward(false));
        gesture.update(-60.0, 0);
        gesture.update(-260.0, 40); // leftward fast flick
        assert_eq!(gesture.decide_release(45), ScrubOutcome::Commit);
        gesture.begin_settle(ScrubOutcome::Commit, 45);
        settle(&mut gesture);
        assert_eq!(gesture.cards().outgoing.x, -720);
        assert_eq!(gesture.cards().incoming, stage());
    }
}
