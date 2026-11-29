//! Shared pointer/touch press tracking for controls.
//!
//! A press is armed only by a down inside a control. Moving outside cancels
//! it permanently, even if the pointer returns before release. Touch IDs are
//! matched so a second finger cannot release or cancel another finger's press.

use de_api::{Point, Rect};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PressController {
    touch_id: Option<i32>,
    control_id: Option<u32>,
    armed: bool,
}

impl PressController {
    #[must_use]
    pub fn begin(&mut self, touch_id: i32, control_id: Option<u32>) -> Option<u32> {
        self.touch_id = control_id.map(|_| touch_id);
        self.control_id = control_id;
        self.armed = control_id.is_some();
        control_id
    }

    /// Updates the active press and returns the control that should look
    /// pressed. Leaving its hit rectangle disarms the press until a new down.
    #[must_use]
    pub fn move_to(&mut self, touch_id: i32, pos: Point, hit_rect: Rect) -> Option<u32> {
        if self.touch_id != Some(touch_id) {
            return None;
        }
        if self.armed && !hit_rect.contains(pos) {
            self.armed = false;
        }
        self.pressed_control()
    }

    /// Completes only a still-armed press released inside the same control.
    #[must_use]
    pub fn release(&mut self, touch_id: i32, pos: Point, hit_rect: Rect) -> Option<u32> {
        if self.touch_id != Some(touch_id) {
            return None;
        }
        let activated = (self.armed && hit_rect.contains(pos))
            .then_some(self.control_id)
            .flatten();
        self.reset();
        activated
    }

    /// Cancels only the matching touch sequence.
    pub fn cancel(&mut self, touch_id: i32) -> bool {
        if self.touch_id != Some(touch_id) {
            return false;
        }
        self.reset();
        true
    }

    #[must_use]
    pub fn pressed_control(&self) -> Option<u32> {
        self.armed.then_some(self.control_id).flatten()
    }

    #[must_use]
    pub fn tracked_control(&self) -> Option<u32> {
        self.control_id
    }

    #[must_use]
    pub fn tracks_touch(&self, touch_id: i32) -> bool {
        self.touch_id == Some(touch_id)
    }

    fn reset(&mut self) {
        self.touch_id = None;
        self.control_id = None;
        self.armed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIT: Rect = Rect::new(10, 20, 48, 48);
    const INSIDE: Point = Point::new(20, 30);
    const OUTSIDE: Point = Point::new(100, 100);

    #[test]
    fn activates_only_matching_release_inside() {
        let mut press = PressController::default();
        assert_eq!(press.begin(3, Some(7)), Some(7));
        assert_eq!(press.release(4, INSIDE, HIT), None);
        assert_eq!(press.pressed_control(), Some(7));
        assert_eq!(press.release(3, INSIDE, HIT), Some(7));
        assert_eq!(press.pressed_control(), None);
    }

    #[test]
    fn leaving_hit_rect_permanently_disarms_until_next_down() {
        let mut press = PressController::default();
        let _ = press.begin(1, Some(9));
        assert_eq!(press.move_to(1, OUTSIDE, HIT), None);
        assert_eq!(press.move_to(1, INSIDE, HIT), None);
        assert_eq!(press.release(1, INSIDE, HIT), None);
    }

    #[test]
    fn cancel_never_activates_and_unrelated_cancel_is_ignored() {
        let mut press = PressController::default();
        let _ = press.begin(5, Some(2));
        assert!(!press.cancel(6));
        assert!(press.cancel(5));
        assert_eq!(press.release(5, INSIDE, HIT), None);
    }
}
