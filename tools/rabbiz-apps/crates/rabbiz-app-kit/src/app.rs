//! Shared application traits and input/frame types across Wayland, host
//! simulator, and headless test harness.

use std::time::Duration;

use de_api::Point;
use de_design::tokens::Theme;
use de_paint::Canvas;

use crate::wayland::TextInputCtl;

/// evdev `BTN_LEFT` — primary pointer button routed through `Touch*` events.
pub const BTN_LEFT: u32 = 0x110;
/// evdev `BTN_RIGHT` — secondary pointer button.
pub const BTN_RIGHT: u32 = 0x111;
/// evdev `BTN_MIDDLE` — middle pointer button.
pub const BTN_MIDDLE: u32 = 0x112;

#[derive(Debug, Clone)]
pub enum AppEvent {
    TouchDown {
        id: i32,
        pos: Point,
    },
    TouchMove {
        id: i32,
        pos: Point,
    },
    TouchUp {
        id: i32,
        pos: Point,
    },
    /// The compositor cancelled the active touch sequence. Apps must clear
    /// transient interaction state without activating controls.
    TouchCancel {
        id: i32,
        pos: Point,
    },
    /// Mouse hover motion with no button held (touch never produces this).
    PointerMove {
        pos: Point,
    },
    /// Mouse wheel / touchpad scroll, in surface pixels (`wl_pointer` axis
    /// `absolute` values; positive dy scrolls content down).
    Scroll {
        dx: f32,
        dy: f32,
    },
    /// Non-primary mouse button edge. `button` is the evdev code
    /// (`0x110` left is routed to `Touch*` instead; right = `0x111`, middle =
    /// `0x112`, others pass through).
    PointerButton {
        button: u32,
        pressed: bool,
        pos: Point,
    },
    Key {
        keysym: u32,
        utf8: Option<String>,
    },
    /// One semantic system Back action. Distinct from keyboard Escape so
    /// apps can unwind navigation without changing keyboard editing behavior.
    Back,
    TextCommit(String),
    TextBackspace(usize),
    Tick(Duration),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AppFrame {
    pub dirty: bool,
    pub animating: bool,
    pub quit: bool,
}

pub trait AppState {
    fn app_id(&self) -> &'static str;
    fn title(&self) -> &'static str;
    fn handle_event(&mut self, event: AppEvent, ti: &TextInputCtl) -> AppFrame;
    fn render(&mut self, canvas: &mut Canvas, theme: &Theme);

    /// Optional semantic controls for accessibility adapters and contract
    /// tests. Returning `None` explicitly means this app has not yet supplied
    /// a usable accessibility tree.
    fn accessibility_snapshot(&self) -> Option<crate::accessibility::AccessibilitySnapshot> {
        None
    }

    /// Handle an action requested by an accessibility adapter. Apps opt in
    /// by validating the semantic node and mapping it to their existing
    /// control action; unsupported requests are ignored by default.
    fn handle_accessibility_action(
        &mut self,
        _target_node: u64,
        _action: crate::accessibility::AccessibleAction,
        _ti: &TextInputCtl,
    ) -> AppFrame {
        AppFrame::default()
    }

    /// Handle an accessibility request with optional action data. The default
    /// preserves compatibility for apps that only consume the action kind.
    fn handle_accessibility_request(
        &mut self,
        request: crate::accessibility::AccessibleActionRequest,
        ti: &TextInputCtl,
    ) -> AppFrame {
        self.handle_accessibility_action(request.target_node, request.action, ti)
    }

    /// Consume a pending request to minimize the app window.
    ///
    /// Apps return `true` once when Back reaches a persistent app root. The
    /// runtime performs the minimize; `AppFrame::quit` remains process
    /// termination (transient overlays may intentionally close on Back).
    fn take_minimize_request(&mut self) -> bool {
        false
    }

    /// Work started during rendering can request ticks until its result arrives.
    fn needs_tick(&self) -> bool {
        false
    }
}
