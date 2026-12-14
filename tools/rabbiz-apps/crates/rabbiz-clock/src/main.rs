//! RabbizOS Clock — M3 clock / alarm / timer / stopwatch.
//!
//! Alarm persistence shares the QML app's contract
//! (`~/.local/share/rabbiz-clock/alarms.json`, a JSON array of
//! `{id, hour, minute, enabled, firedDay}`) so both implementations read and
//! write the same file. Writes are atomic (tmp + rename). Alarms ring only
//! while the app is open — the same honest limitation as the QML app — and
//! notify through `notify-send`/`gdbus` → `org.freedesktop.Notifications`.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use de_design::motion::{bezier_eval, BEZIER_STANDARD};
use rabbiz_app_kit::{AppEvent, AppFrame, AppState, Canvas, TextInputCtl, Theme};

mod cli;
mod mcp;
mod model;
mod ui;

use model::{
    alarm_due, clamp_int, load_alarms, local_now, save_alarm_list, step_wrapped, timer_remaining,
    Alarm, Alert, Now, Tab, TabAnim, ALERT_SHOW, TAB_ANIM_S,
};

pub(crate) struct ClockApp {
    pub(crate) tab: Tab,
    pub(crate) view: (i32, i32),
    pub(crate) pressed: Option<u32>,
    press: rabbiz_app_kit::PressController,
    focus_order: rabbiz_app_kit::FocusOrder,
    pub(crate) tab_anim: Option<TabAnim>,

    // stopwatch
    pub(crate) sw_running: bool,
    sw_elapsed: Duration,
    sw_started: Option<Instant>,
    pub(crate) laps: Vec<Duration>, // cumulative, oldest → newest

    // timer
    pub(crate) tm_running: bool,
    pub(crate) tm_total: Duration,
    pub(crate) tm_bank: Duration, // remaining while paused / base while running
    tm_started: Option<Instant>,
    tm_done_notified: bool,

    // alarms
    pub(crate) alarms: Vec<Alarm>,
    pub(crate) adding: bool,
    pub(crate) draft_hour: i32,
    pub(crate) draft_minute: i32,
    pub(crate) alert: Option<Alert>,
    last_min_key: i64,
    /// Semantic Back reached the app root; consumed once by the runtime.
    minimize_pending: bool,
}

impl ClockApp {
    pub(crate) fn new() -> Self {
        let now = local_now();
        Self {
            tab: Tab::Clock,
            view: (720, 1600),
            pressed: None,
            press: rabbiz_app_kit::PressController::default(),
            focus_order: rabbiz_app_kit::FocusOrder::default(),
            tab_anim: None,
            sw_running: false,
            sw_elapsed: Duration::ZERO,
            sw_started: None,
            laps: Vec::new(),
            tm_running: false,
            tm_total: Duration::from_secs(300),
            tm_bank: Duration::from_secs(300),
            tm_started: None,
            tm_done_notified: false,
            alarms: load_alarms(),
            adding: false,
            draft_hour: (now.hour + 1).rem_euclid(24),
            draft_minute: 0,
            alert: None,
            last_min_key: -1,
            minimize_pending: false,
        }
    }

    pub(crate) fn current_sw(&self) -> Duration {
        self.sw_elapsed + self.sw_started.map_or(Duration::ZERO, |t| t.elapsed())
    }

    pub(crate) fn current_tm(&self) -> Duration {
        timer_remaining(self.tm_bank, self.tm_started.filter(|_| self.tm_running))
    }

    pub(crate) fn tm_finished(&self) -> bool {
        self.tm_running && self.current_tm().is_zero()
    }

    fn save_alarms(&self) {
        let _ = save_alarm_list(&self.alarms);
    }

    // ---------- notifications ----------

    /// Fire-and-forget desktop notification via the session bus
    /// (`org.freedesktop.Notifications`, served by de-system). Tries
    /// `notify-send` first (what the QML app uses), falls back to `gdbus`.
    fn notify(title: &str, body: &str) {
        let ok = std::process::Command::new("notify-send")
            .args(["-a", "Clock", title, body])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return;
        }
        let _ = std::process::Command::new("gdbus")
            .args([
                "call",
                "--session",
                "-d",
                "org.freedesktop.Notifications",
                "-o",
                "/org/freedesktop/Notifications",
                "-m",
                "org.freedesktop.Notifications.Notify",
                "rabbiz-clock",
                "0",
                "",
                title,
                body,
                "[]",
                "{'urgency': <2>}",
                "0",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    fn raise_alert(&mut self, title: &str, body: &str) {
        self.alert = Some(Alert {
            title: title.to_string(),
            body: body.to_string(),
            since: Instant::now(),
        });
    }

    fn check_alarms(&mut self, now: &Now) {
        let minute_key = now.year as i64 * 525_600
            + now.wday as i64 * 1440
            + now.hour as i64 * 60
            + now.minute as i64;
        if minute_key == self.last_min_key {
            return;
        }
        self.last_min_key = minute_key;
        // Indices of alarms due right now (immutable pass first).
        let due: Vec<usize> = self
            .alarms
            .iter()
            .enumerate()
            .filter(|(_, a)| alarm_due(a, now))
            .map(|(i, _)| i)
            .collect();
        if due.is_empty() {
            return;
        }
        let times: Vec<String> = due
            .iter()
            .map(|&i| {
                let a = &self.alarms[i];
                format!("{:02}:{:02}", a.hour, a.minute)
            })
            .collect();
        // `fired_day` needs &mut — apply after collecting the display strings.
        for &i in &due {
            self.alarms[i].fired_day = now.day_key.clone();
        }
        for t in &times {
            Self::notify("Alarm", &format!("{t} — ringing now"));
            self.raise_alert("Alarm", &format!("{t} is ringing"));
        }
        self.save_alarms();
    }

    /// Alarms sorted by (hour, minute); `controls` row indices refer to this.
    pub(crate) fn sorted_alarms(&self) -> Vec<&Alarm> {
        let mut v: Vec<&Alarm> = self.alarms.iter().collect();
        v.sort_by_key(|a| (a.hour, a.minute));
        v
    }

    pub(crate) fn tab_frac(&self) -> f32 {
        match &self.tab_anim {
            Some(a) => {
                let t = (a.start.elapsed().as_secs_f32() / TAB_ANIM_S).min(1.0);
                let e = bezier_eval(BEZIER_STANDARD, t);
                a.from + (a.to - a.from) * e
            }
            None => self.tab.index() as f32,
        }
    }

    pub(crate) fn tab_anim_active(&self) -> bool {
        self.tab_anim
            .as_ref()
            .is_some_and(|a| a.start.elapsed().as_secs_f32() < TAB_ANIM_S)
    }

    fn set_tab(&mut self, idx: usize) {
        let next = Tab::from_index(idx);
        if next == self.tab {
            return;
        }
        let cur = self.tab_frac();
        self.tab_anim = Some(TabAnim {
            from: cur,
            to: idx as f32,
            start: Instant::now(),
        });
        self.tab = next;
    }

    fn dispatch(&mut self, id: u32) {
        match id {
            0..=3 => self.set_tab(id as usize),
            // stopwatch
            10 => {
                if self.sw_running {
                    self.sw_elapsed = self.current_sw();
                    self.sw_started = None;
                    self.sw_running = false;
                } else {
                    self.sw_started = Some(Instant::now());
                    self.sw_running = true;
                }
            }
            11 => {
                if self.sw_running {
                    self.laps.push(self.current_sw());
                    if self.laps.len() > 999 {
                        self.laps.remove(0);
                    }
                } else {
                    self.sw_elapsed = Duration::ZERO;
                    self.sw_started = None;
                    self.laps.clear();
                }
            }
            // timer presets / reset / start
            20..=22 => {
                let add = match id {
                    20 => 60,
                    21 => 300,
                    _ => 600,
                };
                let d = Duration::from_secs(add);
                self.tm_total += d;
                self.tm_bank += d;
                self.tm_done_notified = false;
            }
            23 => {
                self.tm_running = false;
                self.tm_started = None;
                self.tm_bank = self.tm_total;
                self.tm_done_notified = false;
            }
            24 => {
                if self.tm_finished() {
                    self.dispatch(23);
                } else if self.tm_running {
                    self.tm_bank = self.current_tm();
                    self.tm_started = None;
                    self.tm_running = false;
                } else if self.tm_bank > Duration::ZERO {
                    self.tm_started = Some(Instant::now());
                    self.tm_running = true;
                    self.tm_done_notified = false;
                }
            }
            // alarm add panel
            199 => self.adding = !self.adding,
            200..=203 => {
                let (dh, dm) = match id {
                    200 => (-1, 0),
                    201 => (1, 0),
                    202 => (0, -1),
                    _ => (0, 1),
                };
                if dh != 0 {
                    self.draft_hour = step_wrapped(self.draft_hour, dh, 0, 23);
                }
                if dm != 0 {
                    self.draft_minute = step_wrapped(self.draft_minute, dm, 0, 59);
                }
            }
            210 => {
                let now = local_now();
                let mut fired_day = String::new();
                // Don't ring instantly for the minute that is already running.
                if self.draft_hour == now.hour && self.draft_minute == now.minute {
                    fired_day = now.day_key.clone();
                }
                let id = format!(
                    "alarm-{}",
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis())
                        .unwrap_or(0)
                );
                self.alarms.push(Alarm {
                    id,
                    hour: clamp_int(self.draft_hour, 0, 23),
                    minute: clamp_int(self.draft_minute, 0, 59),
                    enabled: true,
                    fired_day,
                });
                self.alarms.sort_by_key(|a| (a.hour, a.minute));
                self.save_alarms();
                self.adding = false;
            }
            211 => self.adding = false,
            // alarm rows: even id = switch toggle, odd id = delete
            300..=599 => {
                let i = ((id - 300) / 2) as usize;
                let target = self.sorted_alarms().get(i).map(|a| a.id.clone());
                let Some(target) = target else { return };
                if id.is_multiple_of(2) {
                    if let Some(a) = self.alarms.iter_mut().find(|a| a.id == target) {
                        a.enabled = !a.enabled;
                    }
                } else if let Some(pos) = self.alarms.iter().position(|a| a.id == target) {
                    self.alarms.remove(pos);
                }
                self.save_alarms();
            }
            _ => {}
        }
    }
}

impl AppState for ClockApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::CLOCK
    }
    fn title(&self) -> &'static str {
        "Clock"
    }

    fn handle_event(&mut self, event: AppEvent, _ti: &TextInputCtl) -> AppFrame {
        let (w, h) = self.view;
        let controls = ui::controls(self, w, h);
        let animating = self.sw_running
            || self.tm_running
            || self.tab_anim_active()
            || self.alert.is_some()
            || self.tab == Tab::Clock;
        match event {
            AppEvent::Back => {
                // A ringing alarm is a safety surface: Back must not silence or
                // dismiss it implicitly. Consume the key as a no-op; only the
                // explicit Stop/Snooze controls may end the alert.
                let consumed = if self.alert.is_some() {
                    true
                } else if self.adding {
                    self.adding = false;
                    true
                } else {
                    false
                };
                if !consumed {
                    self.minimize_pending = true;
                }
                AppFrame {
                    dirty: consumed,
                    animating,
                    quit: false,
                }
            }
            AppEvent::TouchDown { id, pos } => {
                let control = controls
                    .iter()
                    .find(|c| c.hit_rect().contains(pos))
                    .map(|c| c.id);
                self.pressed = self.press.begin(id, control);
                AppFrame {
                    dirty: true,
                    animating,
                    quit: false,
                }
            }
            AppEvent::TouchMove { id, pos } => {
                if self.press.tracks_touch(id) {
                    let hit_rect = self.press.tracked_control().and_then(|control_id| {
                        controls
                            .iter()
                            .find(|c| c.id == control_id)
                            .map(|c| c.hit_rect())
                    });
                    self.pressed = hit_rect
                        .map(|rect| self.press.move_to(id, pos, rect))
                        .unwrap_or(None);
                }
                AppFrame {
                    dirty: true,
                    animating,
                    quit: false,
                }
            }
            AppEvent::TouchUp { id, pos } => {
                let hit = if self.press.tracks_touch(id) {
                    let hit_rect = self.press.tracked_control().and_then(|control_id| {
                        controls
                            .iter()
                            .find(|c| c.id == control_id)
                            .map(|c| c.hit_rect())
                    });
                    let hit = hit_rect.and_then(|rect| self.press.release(id, pos, rect));
                    self.pressed = None;
                    hit
                } else {
                    None
                };
                if let Some(control_id) = hit {
                    self.dispatch(control_id);
                }
                AppFrame {
                    dirty: true,
                    animating,
                    quit: false,
                }
            }
            AppEvent::TouchCancel { id, .. } => {
                if self.press.cancel(id) {
                    self.pressed = None;
                }
                AppFrame {
                    dirty: true,
                    animating,
                    quit: false,
                }
            }
            AppEvent::Key { keysym, .. } if matches!(keysym, 0xff09 | 0xfe20) => {
                let reverse = keysym == 0xfe20; // ISO_Left_Tab (Shift+Tab)
                let old_focus = self.focus_order.focused();
                if let Some(tree) = self.accessibility_snapshot() {
                    let ids = tree.focusable_ids();
                    self.focus_order.set_ids(ids.clone());
                    if old_focus.is_some() && self.focus_order.focused() == old_focus {
                        let _ = self.focus_order.next(reverse);
                    } else if reverse {
                        if let Some(last) = ids.last() {
                            let _ = self.focus_order.focus(*last);
                        }
                    }
                }
                AppFrame {
                    dirty: true,
                    animating,
                    quit: false,
                }
            }
            AppEvent::Key { keysym, .. } if matches!(keysym, 0xff0d | 0xff8d) => {
                if let Some(tree) = self.accessibility_snapshot() {
                    self.focus_order.set_ids(tree.focusable_ids());
                }
                let control = self
                    .focus_order
                    .focused()
                    .and_then(|node| node.checked_sub(1000))
                    .and_then(|id| u32::try_from(id).ok());
                if let Some(control) = control {
                    self.dispatch(control);
                    AppFrame {
                        dirty: true,
                        animating,
                        quit: false,
                    }
                } else {
                    AppFrame {
                        dirty: false,
                        animating,
                        quit: false,
                    }
                }
            }
            AppEvent::Tick(_dt) => {
                let now = local_now();
                self.check_alarms(&now);
                if self.tm_running && self.current_tm().is_zero() {
                    self.tm_bank = Duration::ZERO;
                    self.tm_started = None;
                    self.tm_running = false;
                    if !self.tm_done_notified {
                        self.tm_done_notified = true;
                        Self::notify("Timer", "Time is up");
                        self.raise_alert("Timer", "Time is up");
                    }
                }
                if let Some(a) = &self.alert {
                    if a.since.elapsed() >= ALERT_SHOW {
                        self.alert = None;
                    }
                }
                // The big clock only needs a repaint when the minute rolls over.
                let minute_key = now.year as i64 * 525_600
                    + now.wday as i64 * 1440
                    + now.hour as i64 * 60
                    + now.minute as i64;
                let dirty = self.tab != Tab::Clock || minute_key != self.last_min_key;
                self.last_min_key = minute_key;
                AppFrame {
                    dirty,
                    animating,
                    quit: false,
                }
            }
            _ => AppFrame {
                dirty: false,
                animating,
                quit: false,
            },
        }
    }

    fn render(&mut self, canvas: &mut Canvas, theme: &Theme) {
        ui::render(self, canvas, theme);
    }

    fn accessibility_snapshot(&self) -> Option<rabbiz_app_kit::AccessibilitySnapshot> {
        use rabbiz_app_kit::{
            AccessibilitySnapshot, AccessibleAction as Action, AccessibleNode as Node,
            AccessibleRole as Role, AccessibleState as State,
        };

        let (w, h) = self.view;
        let root_id = 1;
        let mut nodes = vec![Node {
            id: root_id,
            parent: None,
            role: Role::Window,
            name: self.title().into(),
            value: None,
            bounds: rabbiz_app_kit::Rect::new(0, 0, w, h),
            state: State::default(),
            actions: vec![],
        }];
        for control in ui::controls(self, w, h) {
            let (role, name, selected, checked, actions) = match &control.kind {
                ui::Kind::Tab(index) => (
                    Role::Tab,
                    model::TAB_LABELS[*index].to_string(),
                    self.tab.index() == *index,
                    None,
                    vec![Action::Focus, Action::Activate],
                ),
                ui::Kind::Pill { label, .. } => (
                    Role::Button,
                    label.clone(),
                    false,
                    None,
                    vec![Action::Focus, Action::Activate],
                ),
                ui::Kind::Switch { on } => (
                    Role::Checkbox,
                    control
                        .id
                        .checked_sub(300)
                        .and_then(|row| self.sorted_alarms().get((row / 2) as usize).copied())
                        .map(|alarm| format!("Alarm {:02}:{:02} enabled", alarm.hour, alarm.minute))
                        .unwrap_or_else(|| "Alarm enabled".to_string()),
                    false,
                    Some(*on),
                    vec![Action::Focus, Action::Toggle],
                ),
                ui::Kind::Stepper { dh, dm } => {
                    let unit = if *dh != 0 { "hour" } else { "minute" };
                    let direction = if *dh + *dm < 0 {
                        "Decrease"
                    } else {
                        "Increase"
                    };
                    (
                        Role::Button,
                        format!("{direction} {unit}"),
                        false,
                        None,
                        vec![Action::Focus, Action::Activate],
                    )
                }
            };
            nodes.push(Node {
                id: 1000 + u64::from(control.id),
                parent: Some(root_id),
                role,
                name,
                value: None,
                bounds: control.hit_rect(),
                state: State {
                    enabled: true,
                    selected,
                    checked,
                    focused: self.focus_order.focused() == Some(1000 + u64::from(control.id)),
                    ..State::default()
                },
                actions,
            });
        }
        Some(AccessibilitySnapshot {
            root: root_id,
            nodes,
        })
    }

    fn handle_accessibility_action(
        &mut self,
        target_node: u64,
        action: rabbiz_app_kit::AccessibleAction,
        _ti: &TextInputCtl,
    ) -> AppFrame {
        let animating = self.sw_running
            || self.tm_running
            || self.tab_anim_active()
            || self.alert.is_some()
            || self.tab == Tab::Clock;
        let Some(tree) = self.accessibility_snapshot() else {
            return AppFrame::default();
        };
        let Some(node) = tree.nodes.iter().find(|node| {
            node.id == target_node && node.state.enabled && !node.actions.is_empty()
        }) else {
            return AppFrame::default();
        };
        let action_supported = node.actions.contains(&action)
            || (action == rabbiz_app_kit::AccessibleAction::Activate
                && node
                    .actions
                    .contains(&rabbiz_app_kit::AccessibleAction::Toggle));
        match action {
            rabbiz_app_kit::AccessibleAction::Focus => {
                self.focus_order.set_ids(tree.focusable_ids());
                let _ = self.focus_order.focus(target_node);
            }
            rabbiz_app_kit::AccessibleAction::Activate
            | rabbiz_app_kit::AccessibleAction::Toggle
            | rabbiz_app_kit::AccessibleAction::Increment
            | rabbiz_app_kit::AccessibleAction::Decrement
            | rabbiz_app_kit::AccessibleAction::Dismiss
                if action_supported =>
            {
                if let Some(control_id) = target_node
                    .checked_sub(1000)
                    .and_then(|id| u32::try_from(id).ok())
                {
                    self.dispatch(control_id);
                }
            }
            rabbiz_app_kit::AccessibleAction::SetValue => {}
            _ => {}
        }
        AppFrame {
            dirty: true,
            animating,
            quit: false,
        }
    }

    fn take_minimize_request(&mut self) -> bool {
        std::mem::take(&mut self.minimize_pending)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--mcp") {
        mcp::serve();
    }
    if args.first().is_some_and(|a| a == "--cli") {
        match cli::run(&args[1..]) {
            Ok(out) => print!("{out}"),
            Err(e) => {
                eprintln!("rabbiz-clock: {e}");
                std::process::exit(2);
            }
        }
        return;
    }
    rabbiz_app_kit::run_app(ClockApp::new());
}

// ---------------------------------------------------------------------------
// Tests (headless, no Wayland).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn alarm(id: &str, hour: i32, minute: i32, enabled: bool) -> Alarm {
        Alarm {
            id: id.to_string(),
            hour,
            minute,
            enabled,
            fired_day: String::new(),
        }
    }

    #[test]
    fn touch_cancel_clears_press_without_dispatch() {
        let mut h = rabbiz_app_kit::TestHarness::new(ClockApp::new());
        let controls = ui::controls(h.state(), 720, 1600);
        let tab = controls
            .iter()
            .find(|c| c.id == 1)
            .expect("alarm tab control")
            .r;
        let pos = tab.center();
        h.send(AppEvent::TouchDown { id: 0, pos });
        assert_eq!(h.state().pressed, Some(1));
        assert!(h.cancel_touch(0).is_some());
        assert_eq!(h.state().pressed, None);
        assert!(matches!(h.state().tab, Tab::Clock));
    }

    #[test]
    fn clock_exposes_a_valid_labeled_accessibility_tree() {
        let h = rabbiz_app_kit::TestHarness::new(ClockApp::new());
        let tree = h
            .accessibility_snapshot()
            .expect("Clock provides semantic controls");
        assert_eq!(tree.validate(), Ok(()));
        assert_eq!(tree.nodes[0].role, rabbiz_app_kit::AccessibleRole::Window);
        assert_eq!(tree.focusable_ids(), vec![1000, 1001, 1002, 1003]);
        assert_eq!(
            tree.nodes
                .iter()
                .find(|node| node.id == 1000)
                .map(|node| node.state.selected),
            Some(true)
        );
    }

    #[test]
    fn keyboard_focus_cycles_and_enter_activates_focused_control() {
        let mut h = rabbiz_app_kit::TestHarness::new(ClockApp::new());
        let before_focus = h.render();
        h.send(AppEvent::Key {
            keysym: 0xff09, // Tab
            utf8: None,
        });
        assert_eq!(h.state().focus_order.focused(), Some(1000));
        assert_ne!(before_focus.data, h.render().data, "focus indicator is visible");
        assert_eq!(
            h.accessibility_snapshot()
                .unwrap()
                .nodes
                .iter()
                .find(|node| node.id == 1000)
                .unwrap()
                .state
                .focused,
            true
        );
        h.send(AppEvent::Key {
            keysym: 0xff09,
            utf8: None,
        });
        assert_eq!(h.state().focus_order.focused(), Some(1001));
        h.send(AppEvent::Key {
            keysym: 0xff0d, // Return
            utf8: None,
        });
        assert!(matches!(h.state().tab, Tab::Alarm));
    }

    #[test]
    fn accessibility_activation_uses_current_valid_node_and_toggles_switch() {
        let mut h = rabbiz_app_kit::TestHarness::new(ClockApp::new());
        h.state_mut().tab = Tab::Alarm;
        h.state_mut().alarms = vec![alarm("accessible-alarm", 8, 0, true)];
        let tree = h.accessibility_snapshot().unwrap();
        let switch = tree
            .nodes
            .iter()
            .find(|node| node.role == rabbiz_app_kit::AccessibleRole::Checkbox)
            .expect("alarm switch");
        let switch_id = switch.id;
        let ti = TextInputCtl::headless();
        assert!(h
            .state_mut()
            .handle_accessibility_action(
                switch_id,
                rabbiz_app_kit::AccessibleAction::Activate,
                &ti,
            )
            .dirty);
        assert!(!h.state().alarms[0].enabled);

        assert!(!h
            .state_mut()
            .handle_accessibility_action(999_999, rabbiz_app_kit::AccessibleAction::Activate, &ti)
            .dirty);
        assert!(!h.state().alarms[0].enabled);
    }

    #[test]
    fn dragging_out_and_back_does_not_activate_clock_control() {
        let mut h = rabbiz_app_kit::TestHarness::new(ClockApp::new());
        let tab = ui::controls(h.state(), 720, 1600)
            .into_iter()
            .find(|c| c.id == 1)
            .expect("stopwatch tab control")
            .hit_rect();
        let start = tab.center();
        h.send(AppEvent::TouchDown { id: 3, pos: start });
        h.send(AppEvent::TouchMove {
            id: 3,
            pos: rabbiz_app_kit::Point::new(700, 1500),
        });
        assert_eq!(h.state().pressed, None);
        h.send(AppEvent::TouchMove { id: 3, pos: start });
        h.send(AppEvent::TouchUp { id: 3, pos: start });
        assert!(matches!(h.state().tab, Tab::Clock));
        assert_eq!(h.state().pressed, None);
    }

    #[test]
    fn alarm_switch_uses_48px_hit_height_without_changing_its_visual_bounds() {
        let mut h = rabbiz_app_kit::TestHarness::new(ClockApp::new());
        h.state_mut().tab = Tab::Alarm;
        h.state_mut().alarms = vec![alarm("test", 8, 0, true)];
        let switch = ui::controls(h.state(), 720, 1600)
            .into_iter()
            .find(|c| matches!(c.kind, ui::Kind::Switch { .. }))
            .expect("alarm switch");
        assert_eq!(switch.r.h, 32, "visible switch remains compact");
        assert_eq!(switch.hit_rect().h, 48, "touch target reaches 48 px");

        // Touch the 8px slop above the visible track and verify the alarm toggles.
        let pos = rabbiz_app_kit::Point::new(switch.r.center().x, switch.r.y - 8);
        h.send(AppEvent::TouchDown { id: 9, pos });
        h.send(AppEvent::TouchUp { id: 9, pos });
        assert!(!h.state().alarms[0].enabled);
    }

    /// Evidence screenshots: renders the four tabs to
    /// `/tmp/rabbiz-shots/clock-<tag>-<state>.png`. `SHOT_TAG` selects the
    /// filename tag (`before`/`after`); defaults to `current`.
    #[test]
    fn shots() {
        let tag = std::env::var("SHOT_TAG").unwrap_or_else(|_| "current".into());
        let dir = Path::new("/tmp/rabbiz-shots");
        let mut h = rabbiz_app_kit::TestHarness::new(ClockApp::new());

        // Use in-memory alarms for both the clock and alarm tab captures.
        h.state_mut().alarms = vec![
            alarm("a1", 6, 45, true),
            alarm("a2", 8, 30, true),
            alarm("a3", 22, 0, false),
        ];
        h.save_png(&dir.join(format!("clock-{tag}-clock.png")))
            .expect("save clock tab");

        h.state_mut().tab = Tab::Alarm;
        h.save_png(&dir.join(format!("clock-{tag}-alarm.png")))
            .expect("save alarm tab");

        // Add-alarm panel open.
        h.state_mut().adding = true;
        h.save_png(&dir.join(format!("clock-{tag}-alarm-add.png")))
            .expect("save add panel");
        h.state_mut().adding = false;

        // Timer tab (mid-countdown look: running is wall-clock driven, so
        // just render the idle 5:00 bank).
        h.state_mut().tab = Tab::Timer;
        h.save_png(&dir.join(format!("clock-{tag}-timer.png")))
            .expect("save timer tab");

        // Stopwatch tab with lap rows.
        h.state_mut().tab = Tab::Stopwatch;
        h.state_mut().laps = vec![
            Duration::from_millis(12_340),
            Duration::from_millis(27_890),
            Duration::from_millis(40_010),
        ];
        h.save_png(&dir.join(format!("clock-{tag}-stopwatch.png")))
            .expect("save stopwatch tab");
    }


}


#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn back_cancels_add_panel_then_minimizes() {
        let mut h = TestHarness::new(ClockApp::new());
        let alarms_before = h.state().alarms.len();
        h.state_mut().raise_alert("Timer", "Time is up");
        h.state_mut().adding = true;

        h.back();
        assert!(h.state().alert.is_some());
        assert!(h.state().adding);
        assert!(!h.minimize_requested());

        h.state_mut().alert = None;
        h.back();
        assert!(!h.state().adding);
        assert!(!h.minimize_requested());
        assert_eq!(h.state().alarms.len(), alarms_before);

        h.back();
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());
    }
}
