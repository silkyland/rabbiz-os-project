//! Touch-down press feedback for shell surfaces: state layer + 0.96 scale.
//!
//! [`de_ui::press`] owns the pure state machine; this file owns the
//! compositor side: which surface is under the finger, when a gesture turns
//! into a scroll (cancel) or a lift (16 % dragged layer), and the present
//! tick that advances the 90 ms reversal.

use std::time::Instant;

use de_api::Point;
use de_ui::press::{PressAnim, PressPaint, PressTarget};

use crate::state::{De, Foreground};

/// Press state plus the timestamp of the last advance.
pub(crate) struct PressFx {
    anim: PressAnim,
    last_tick: Option<Instant>,
}

impl PressFx {
    pub(crate) fn new() -> Self {
        Self {
            anim: PressAnim::new(),
            last_tick: None,
        }
    }
}

impl De {
    /// The shell surface under `pos`, if it takes press feedback.
    fn press_target_at(&mut self, pos: Point) -> Option<PressTarget> {
        match self.nav.current {
            de_ui::nav::Screen::Home => {
                if self.home_ui.paging() || self.home_ui.dragging_icon() {
                    return None;
                }
                let prefs = self.app_prefs.prefs().clone();
                let ordered: Vec<String> = self
                    .catalog
                    .home_order(&prefs)
                    .iter()
                    .map(|e| e.id.clone())
                    .collect();
                let on_page = ordered
                    .len()
                    .saturating_sub(self.home_page * de_ui::home::PAGE_SIZE)
                    .min(de_ui::home::PAGE_SIZE);
                let dock: Vec<String> = self
                    .catalog
                    .dock(&prefs)
                    .iter()
                    .map(|e| e.id.clone())
                    .collect();
                let size = de_api::Size::new(self.output.width as i32, self.output.height as i32);
                match de_ui::home::hit_test(size, pos, on_page, dock.len()) {
                    Some(de_ui::home::HomeHit::Grid(i)) => ordered
                        .get(self.home_page * de_ui::home::PAGE_SIZE + i)
                        .map(|id| PressTarget::HomeTile(id.clone())),
                    Some(de_ui::home::HomeHit::Dock(i)) => {
                        dock.get(i).map(|id| PressTarget::HomeTile(id.clone()))
                    }
                    _ => None,
                }
            }
            de_ui::nav::Screen::Drawer => {
                let recent = self.recent_drawer_icons();
                let ids = self.visible_ids();
                let apps = self.app_icons(&ids);
                let query = self.navigation.search_query.clone();
                let size = de_api::Size::new(self.output.width as i32, self.output.height as i32);
                match de_ui::drawer::hit_test_with_query(
                    size,
                    &recent,
                    &apps,
                    &query,
                    self.navigation.drawer_scroll,
                    pos,
                ) {
                    Some(de_ui::drawer::DrawerHit::App(id)) => Some(PressTarget::DrawerApp(id)),
                    _ => None,
                }
            }
            de_ui::nav::Screen::Search => {
                let rows = self.search_rows();
                let size = de_api::Size::new(self.output.width as i32, self.output.height as i32);
                let query = self.navigation.search_query.clone();
                de_ui::search::hit_test_for_query(size, &query, &rows, pos)
                    .map(PressTarget::SearchRow)
            }
            _ => None,
        }
    }

    /// A touch began on a shell screen: light up the surface under it.
    pub(crate) fn press_start(&mut self, pos: Point) {
        if self.foreground != Foreground::Shell
            || self.lock.shown()
            || self.panels.shown()
            || self.menu_is_open()
            || self.morph.is_some()
        {
            return;
        }
        if let Some(target) = self.press_target_at(pos) {
            self.press.anim.press(target);
            self.press.last_tick = Some(Instant::now());
            self.shell_dirty = true;
            self.needs_present = true;
        }
    }

    /// The pressed item was lifted for rearranging: 16 % state layer.
    pub(crate) fn press_drag(&mut self) {
        if self.press.anim.is_active() {
            self.press.anim.set_dragging(true);
            self.shell_dirty = true;
            self.needs_present = true;
        }
    }

    /// Release: reverse the scale from wherever it is.
    pub(crate) fn press_release(&mut self) {
        if self.press.anim.animating() {
            self.press.anim.release();
            self.press.last_tick = Some(Instant::now());
            self.shell_dirty = true;
            self.needs_present = true;
        }
    }

    /// Gesture turned into a scroll/page drag, or was superseded: cancel.
    pub(crate) fn press_cancel(&mut self) {
        if self.press.anim.animating() {
            self.press.anim.cancel();
            self.press.last_tick = Some(Instant::now());
            self.shell_dirty = true;
            self.needs_present = true;
        }
    }

    /// Advance the press animation (called once per present).
    pub(crate) fn advance_press(&mut self, now: Instant) {
        if !self.press.anim.animating() {
            self.press.last_tick = None;
            return;
        }
        let dt_ms = self
            .press
            .last_tick
            .map_or(1000.0 / 60.0, |t| {
                now.duration_since(t).as_secs_f32() * 1000.0
            })
            .clamp(1.0, 100.0);
        self.press.last_tick = Some(now);
        if self.press.anim.advance(dt_ms) {
            self.shell_dirty = true;
            self.needs_present = true;
        }
        if !self.press.anim.animating() {
            self.press.last_tick = None;
        }
    }

    /// When the event loop must wake for the next press frame.
    pub(crate) fn press_wake_at(&self, interval: std::time::Duration) -> Option<Instant> {
        self.press
            .anim
            .animating()
            .then(|| Instant::now() + interval)
    }

    /// Current paint, or `None` when nothing is pressed.
    #[must_use]
    pub(crate) fn press_paint(&self) -> Option<PressPaint> {
        self.press.anim.paint(self.motion_clock.motion_restricted())
    }

    /// `(icon id, paint)` when a home grid/dock icon is pressed.
    #[must_use]
    pub(crate) fn press_home_view(&self) -> Option<(String, PressPaint)> {
        let paint = self.press_paint()?;
        match self.press.anim.target() {
            Some(PressTarget::HomeTile(id)) => Some((id.clone(), paint)),
            _ => None,
        }
    }

    /// `(app id, paint)` when a drawer icon is pressed.
    #[must_use]
    pub(crate) fn press_drawer_view(&self) -> Option<(String, PressPaint)> {
        let paint = self.press_paint()?;
        match self.press.anim.target() {
            Some(PressTarget::DrawerApp(id)) => Some((id.clone(), paint)),
            _ => None,
        }
    }

    /// `(row index, paint)` when a search result is pressed.
    #[must_use]
    pub(crate) fn press_search_view(&self) -> Option<(usize, PressPaint)> {
        let paint = self.press_paint()?;
        match self.press.anim.target() {
            Some(PressTarget::SearchRow(i)) => Some((*i, paint)),
            _ => None,
        }
    }
}
