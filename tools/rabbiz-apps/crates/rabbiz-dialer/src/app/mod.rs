//! rabbiz-dialer — Phone app for RabbizOS (Rust/native Wayland build).
//!
//! Layout and behaviour mirror the removed shell-owned QML dialer
//! (`shell/apps/dialer/Dialer.qml`, git history): Keypad / Recents / Contacts tabs,
//! T9 sub-labels, `3-3-4` number grouping, caller-ID matching, and the
//! same simulated call progression until a real telephony backend exists
//! (`backend.rs` documents the ModemManager/`mmcli` path).

mod call_ui;
mod chrome;
mod input;
mod keypad;
mod lists;

use std::path::PathBuf;
use std::time::Instant;

use rabbiz_app_kit::{
    ui, widgets, AccessibilitySnapshot, AccessibleAction, AccessibleActionRequest, AccessibleNode,
    AccessibleRole, AccessibleState, AppEvent, AppFrame, AppState, Canvas, FocusOrder, Rect,
    TextInputCtl, Theme,
};

use crate::backend::{self, Backend, BackendKind};
use crate::contacts;
use crate::model::{self, CallDir, CallPhase, CallSession, Contact, Recents};

pub(super) const MAX_DIGITS: usize = 24;
/// Release "pop" duration — inside the ≤600 ms motion budget, near the
/// `de_design::motion::DURATIONS_MS` 160/240 ladder.
pub(super) const POP_S: f32 = 0.18;
/// Pressed-state shrink derived from `de_design::motion::PRESS_SCALE`.
pub(super) const PRESS_SHRINK: f32 = 1.0 - de_design::motion::PRESS_SCALE;

// Row metrics (pitch includes the gap).
pub(super) const ROW_PITCH: i32 = 92;
pub(super) const ROW_H: i32 = 88;

/// Visible pages — M3 bottom-navigation destinations. The keypad is not a
/// tab: it is a bottom-sheet overlay opened from the dialpad FAB, like the
/// AOSP Phone app where the call log is the hero surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Favorites,
    Recents,
    Contacts,
}

impl Tab {
    pub(super) const ALL: [Tab; 3] = [Tab::Favorites, Tab::Recents, Tab::Contacts];
    pub(super) fn label(self) -> &'static str {
        match self {
            Tab::Favorites => "Favorites",
            Tab::Recents => "Recents",
            Tab::Contacts => "Contacts",
        }
    }
    pub(super) fn icon(self) -> &'static str {
        match self {
            Tab::Favorites => rabbiz_app_kit::icons::STAR,
            Tab::Recents => rabbiz_app_kit::icons::HISTORY,
            Tab::Contacts => rabbiz_app_kit::icons::GROUP,
        }
    }
}

/// One visual unit in a scrolling list — section headers interleave with
/// data rows, so hit-testing and scrolling share a single geometry walk.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Row {
    /// Day/letter section header band.
    Header(String),
    /// Index into `recents.entries`.
    Recent(usize),
    /// Index into `contacts`.
    Contact(usize),
}

/// Section header band height (caption baseline + breathing room).
pub(super) const HEADER_H: i32 = 44;

/// Everything the finger can land on. Copy so `pressed` can snapshot it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Hit {
    Pad(usize),
    Dtmf(usize),
    /// Keypad-sheet backspace *and* the DTMF-sheet "hide keypad" button
    /// (context decides).
    Bksp,
    /// Keypad call FAB *and* in-call end/decline buttons (context decides).
    Call,
    /// Header "Ring" simulator *and* the incoming-call answer button.
    RingSim,
    Tab(Tab),
    Search,
    SearchClear,
    RecClear,
    FilterAll,
    FilterMissed,
    RecRow(usize),
    RecCall(usize),
    ConRow(usize),
    ConCall(usize),
    /// Bottom-center dialpad FAB opening the keypad sheet.
    KeypadFab,
    /// Scrim tap or the keypad sheet's hide button — closes the sheet.
    KeypadHide,
    /// In-call toggle buttons (explicit hits — no sentinel Pad indices).
    Mute,
    Speaker,
    DtmfToggle,
    /// Inside a scrollable list viewport (drag scroll; tap = no action).
    List,
}

pub struct DialerApp {
    pub(super) backend: Backend,
    pub(super) tab: Tab,
    pub(super) number: String,
    pub(super) query: String,
    pub(super) search_focus: bool,
    pub(super) missed_only: bool,
    pub(super) recents: Recents,
    pub(super) recents_dirty: bool,
    /// Resolved contact list (shared store or built-in demo) — loaded once
    /// at startup; every contacts-tab/lookup surface reads this.
    pub(super) contacts: Vec<Contact>,
    pub(super) call: Option<CallSession>,
    /// Keypad bottom-sheet overlay (opened by the dialpad FAB).
    pub(super) keypad_open: bool,
    /// Sheet slide-in progress 0→1 (spring-ish ease-out over ~240 ms).
    pub(super) sheet_anim: f32,
    pub(super) pressed: Option<Hit>,
    /// Release "pop" animation: (key index, elapsed s).
    pub(super) pop: Option<(usize, f32)>,
    /// List scroll offset px; drag = (start_y, scroll_at_start, moved).
    pub(super) scroll: i32,
    pub(super) max_scroll: i32,
    pub(super) drag: Option<(i32, i32, bool)>,
    /// Long-press backspace repeat: seconds the bksp key has been held;
    /// after the 0.5 s delay digits delete every 60 ms (AOSP behavior).
    pub(super) bksp_hold: f32,
    pub(super) status: String,
    /// Wall-clock anchor: the kit only delivers `Tick` while `animating`
    /// was set, so call progression, the elapsed timer and pop animation
    /// are advanced by real elapsed time in `pump()` instead.
    last_instant: Option<Instant>,
    /// Last rendered size — hit-testing uses it between frames.
    pub(super) vp: (i32, i32),
    /// Semantic Back reached the app root; consumed once by the runtime.
    pub(super) minimize_pending: bool,
    focus_order: FocusOrder,
    keyboard_focus_visible: bool,
}

impl DialerApp {
    pub fn new(initial_number: Option<String>) -> Self {
        let backend = Backend::detect();
        let recents = Self::load_recents();
        // `--dial <number>` hand-off: prefill the keypad, never auto-call.
        let number = initial_number.map_or_else(String::new, |n| model::digits_only(&n));
        let keypad_open = !number.is_empty();
        Self {
            backend,
            tab: Tab::Recents,
            number,
            query: String::new(),
            search_focus: false,
            missed_only: false,
            recents,
            recents_dirty: false,
            contacts: contacts::resolved(),
            call: None,
            keypad_open,
            // Start settled at the initial state: cold-start ticks are not
            // guaranteed before the first input event, so a prefilled
            // `--dial` sheet must not depend on the animation to appear.
            sheet_anim: if keypad_open { 1.0 } else { 0.0 },
            pressed: None,
            pop: None,
            scroll: 0,
            max_scroll: 0,
            drag: None,
            bksp_hold: 0.0,
            status: String::new(),
            last_instant: None,
            vp: (720, 1600),
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
        }
    }

    // ---------------- persistence ----------------

    pub(crate) fn data_dir() -> PathBuf {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("rabbiz-dialer")
    }

    /// Load the persisted call log, falling back to the demo seed — the
    /// same source the headless CLI/MCP surfaces read.
    pub(crate) fn load_recents() -> Recents {
        let p = Self::data_dir().join("recents.json");
        std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| Recents::demo_seed(now_unix()))
    }

    /// Write `recents` to `recents.json` (shared with the headless CLI/MCP
    /// dial path, which has no `DialerApp` instance).
    pub(crate) fn persist_recents(recents: &Recents) {
        let dir = Self::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(s) = serde_json::to_string(recents) {
            let _ = std::fs::write(dir.join("recents.json"), s);
        }
    }

    fn save_recents(&mut self) {
        Self::persist_recents(&self.recents);
        self.recents_dirty = false;
    }

    // ---------------- wall-clock pump ----------------

    /// Advance time-driven state by real elapsed time. Called from both
    /// `handle_event` and `render` so the call timer, phase progression and
    /// pop animation move even when no `Tick` events arrive.
    fn pump(&mut self) {
        let now = Instant::now();
        let dt = self
            .last_instant
            .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
        self.last_instant = Some(now);
        if dt <= 0.0 {
            return;
        }
        if let Some(c) = self.call.as_mut() {
            c.tick(dt);
            if c.incoming_missed() {
                self.end_call();
                return;
            }
        }
        if let Some((_, t)) = self.pop.as_mut() {
            *t += dt;
            if *t >= POP_S {
                self.pop = None;
            }
        }
        // Sheet slide: ease-out toward open/closed; small snap window.
        let target = if self.keypad_open { 1.0 } else { 0.0 };
        if (self.sheet_anim - target).abs() > 0.001 {
            let dir = if target > self.sheet_anim { 1.0 } else { -1.0 };
            self.sheet_anim = (self.sheet_anim + dir * dt / 0.24).clamp(0.0, 1.0);
        }
        // Long-press backspace: after the initial hold delay, delete one
        // digit per repeat interval until the key is released.
        if self.pressed == Some(Hit::Bksp) && self.call.is_none() && self.keypad_open {
            self.bksp_hold += dt;
            if self.bksp_hold > 0.5 {
                let reps = ((self.bksp_hold - 0.5) / 0.06) as usize;
                let prev = ((self.bksp_hold - dt - 0.5).max(0.0) / 0.06) as usize;
                for _ in prev..reps {
                    self.number.pop();
                }
            }
        } else {
            self.bksp_hold = 0.0;
        }
    }

    /// Ease-out cubic for the sheet travel (fast start, soft landing).
    pub(super) fn sheet_ease(&self) -> f32 {
        let x = self.sheet_anim.clamp(0.0, 1.0);
        1.0 - (1.0 - x).powi(3)
    }

    // ---------------- actions ----------------

    pub(super) fn push_digit(&mut self, d: &str) {
        if !self.status.is_empty() {
            self.status.clear(); // typing dismisses the last error/status
        }
        if self.number.chars().count() < MAX_DIGITS {
            self.number.push_str(d);
        }
    }

    /// Place a call; `number` is sanitized with `digits_only`.
    pub(super) fn place_call(&mut self, number: &str) {
        if self.call.is_some() {
            return;
        }
        let n = model::digits_only(number);
        if n.is_empty() {
            self.status = "Enter a number".to_string();
            return;
        }
        match self.backend.kind {
            BackendKind::Mmcli { modem } => match backend::mmcli_create_call(modem, &n) {
                Ok(path) => {
                    self.call = Some(CallSession::outgoing(n, (!path.is_empty()).then_some(path)));
                    self.status.clear();
                }
                Err(e) => {
                    self.status = if e.is_empty() {
                        "Call failed".to_string()
                    } else {
                        e
                    };
                }
            },
            BackendKind::Simulated => {
                self.call = Some(CallSession::outgoing(n, None));
                self.status.clear();
            }
        }
    }

    pub(super) fn simulate_incoming(&mut self) {
        if self.call.is_some() || !self.backend.can_simulate_incoming() {
            return;
        }
        // Same demo number the shell's "Ring" button uses.
        self.call = Some(CallSession::incoming("0812345678".to_string()));
    }

    pub(super) fn end_call(&mut self) {
        if let Some(c) = self.call.take() {
            let n = model::digits_only(&c.number);
            if !n.is_empty() {
                let name = model::lookup_in(&self.contacts, &n).map_or("", |ct| ct.name.as_str());
                self.recents.add(&n, name, c.log_dir(), now_unix());
                self.recents_dirty = true;
            }
            if let Some(path) = c.backend_path {
                let _ = backend::mmcli_hangup(&path);
            }
        }
    }

    pub(super) fn answer_call(&mut self) {
        if let Some(c) = self.call.as_mut() {
            c.answer();
        }
    }

    pub(super) fn send_dtmf(&mut self, d: &str) {
        if let Some(c) = self.call.as_mut() {
            c.last_dtmf.push_str(d);
            if let Some(path) = c.backend_path.clone() {
                let tones = c.last_dtmf.clone();
                let _ = backend::mmcli_send_dtmf(&path, &tones);
            }
        }
    }

    pub(super) fn leave_search(&mut self, ti: &TextInputCtl) {
        if self.search_focus {
            self.search_focus = false;
            ti.deactivate();
        }
    }

    /// Consume one semantic Back layer. Never ends or rejects a call.
    pub(super) fn system_back(&mut self, ti: &TextInputCtl) -> bool {
        if self.search_focus {
            self.leave_search(ti);
            return true;
        }
        if let Some(call) = self.call.as_mut() {
            if call.dtmf_open {
                call.dtmf_open = false;
                return true;
            }
            return false;
        }
        if self.keypad_open {
            self.keypad_open = false;
            self.pressed = None;
            self.bksp_hold = 0.0;
            return true;
        }
        false
    }

    fn accessibility_items(&self) -> Vec<(Hit, AccessibleRole, String, Option<String>, Rect)> {
        let (w, h) = self.vp;
        let mut items = Vec::new();
        let mut push = |hit, role, name: String, value, bounds| {
            items.push((hit, role, name, value, bounds));
        };

        if let Some(call) = &self.call {
            if call.phase == CallPhase::Ringing && call.dir == CallDir::In && !call.answered {
                let (decline, answer, _, _) = self.incoming_rects(w, h);
                push(
                    Hit::Call,
                    AccessibleRole::Button,
                    "Decline incoming call".into(),
                    None,
                    decline,
                );
                push(
                    Hit::RingSim,
                    AccessibleRole::Button,
                    "Answer incoming call".into(),
                    None,
                    answer,
                );
            } else if call.dtmf_open {
                for (i, (digit, rect)) in model::DTMF_KEYS
                    .iter()
                    .zip(self.dtmf_key_rects(w, h))
                    .enumerate()
                {
                    push(
                        Hit::Dtmf(i),
                        AccessibleRole::Button,
                        format!("Send DTMF {digit}"),
                        None,
                        rect,
                    );
                }
                push(
                    Hit::Bksp,
                    AccessibleRole::Button,
                    "Hide DTMF keypad".into(),
                    None,
                    self.dtmf_hide_rect(w, h),
                );
            } else {
                let grid = self.in_call_grid(w, h);
                for (hit, label, index, checked) in [
                    (Hit::Mute, "Mute microphone", 0, call.muted),
                    (Hit::DtmfToggle, "Show DTMF keypad", 1, call.dtmf_open),
                    (Hit::Speaker, "Speakerphone", 2, call.speaker),
                ] {
                    let rect = grid[0][index];
                    let _ = checked;
                    push(hit, AccessibleRole::Button, label.into(), None, rect);
                }
                push(
                    Hit::Call,
                    AccessibleRole::Button,
                    "End call".into(),
                    None,
                    self.end_call_rect(w, h),
                );
            }
            return items;
        }

        if self.keypad_open {
            let sheet = self.keypad_sheet_anim(w, h);
            push(
                Hit::List,
                AccessibleRole::Group,
                "Dial keypad".into(),
                Some(if self.number.is_empty() {
                    "Enter number".into()
                } else {
                    model::format_number(&self.number)
                }),
                sheet,
            );
            for (i, (key, rect)) in model::KEYS.iter().zip(self.pad_key_rects(w, h)).enumerate() {
                let name = match key.sub {
                    model::SubLabel::Letters(letters) => format!("{} {letters}", key.digit),
                    model::SubLabel::Icon(_) => key.digit.to_string(),
                    model::SubLabel::None => key.digit.to_string(),
                };
                push(Hit::Pad(i), AccessibleRole::Button, name, None, rect);
            }
            let (hide, call, backspace) = self.action_row(w, h);
            push(
                Hit::KeypadHide,
                AccessibleRole::Button,
                "Hide keypad".into(),
                None,
                hide,
            );
            push(
                Hit::Call,
                AccessibleRole::Button,
                "Place call".into(),
                None,
                call,
            );
            push(
                Hit::Bksp,
                AccessibleRole::Button,
                "Delete last digit".into(),
                None,
                backspace,
            );
            return items;
        }

        push(
            Hit::Search,
            AccessibleRole::TextField,
            "Search contacts or numbers".into(),
            Some(self.query.clone()),
            self.search_rect(w),
        );
        if !self.query.is_empty() {
            let clear = widgets::SearchPill::clear_rect(self.search_rect(w));
            push(
                Hit::SearchClear,
                AccessibleRole::Button,
                "Clear search".into(),
                None,
                clear,
            );
        }
        for tab in Tab::ALL {
            let index = Tab::ALL
                .iter()
                .position(|candidate| *candidate == tab)
                .unwrap_or(0);
            let bar = self.navbar_rect(w, h);
            let tab_w = bar.w / Tab::ALL.len() as i32;
            let rect = Rect::new(bar.x + index as i32 * tab_w, bar.y, tab_w, bar.h);
            push(
                Hit::Tab(tab),
                AccessibleRole::Tab,
                tab.label().into(),
                None,
                rect,
            );
        }
        push(
            Hit::KeypadFab,
            AccessibleRole::Button,
            "Open dial keypad".into(),
            None,
            self.fab_rect(w, h),
        );

        match self.tab {
            Tab::Favorites => {
                let viewport = Rect::new(
                    0,
                    self.content_top(),
                    w,
                    self.content_bottom(w, h) - self.content_top(),
                );
                for (visible, real) in self.favorite_indices().into_iter().enumerate() {
                    let Some(contact) = self.contacts.get(real) else {
                        continue;
                    };
                    let rect = self.fav_card_rect(w, h, visible);
                    let _ = viewport;
                    push(
                        Hit::ConCall(real),
                        AccessibleRole::Button,
                        format!("Call {}", contact.name),
                        Some(contact.number.clone()),
                        rect,
                    );
                }
            }
            Tab::Recents => {
                let (all, missed, clear) = self.recents_chip_rects(w);
                push(
                    Hit::FilterAll,
                    AccessibleRole::Button,
                    "Show all recent calls".into(),
                    None,
                    all,
                );
                push(
                    Hit::FilterMissed,
                    AccessibleRole::Button,
                    "Show missed calls".into(),
                    None,
                    missed,
                );
                if let Some(rect) = clear {
                    push(
                        Hit::RecClear,
                        AccessibleRole::Button,
                        "Clear call history".into(),
                        None,
                        rect,
                    );
                }
                let items = self.recents_items();
                let viewport = self.recents_viewport(w, h);
                for (visible, row) in items.iter().enumerate() {
                    let Row::Recent(real) = row else { continue };
                    let rect = self.item_rect(w, &items, visible, viewport.y);
                    let Some(entry) = self.recents.entries.get(*real) else {
                        continue;
                    };
                    let _ = viewport;
                    let name = if entry.name.is_empty() {
                        model::format_number(&entry.number)
                    } else {
                        entry.name.clone()
                    };
                    push(
                        Hit::RecRow(*real),
                        AccessibleRole::ListItem,
                        name.clone(),
                        Some(format!(
                            "{} · {}",
                            entry.dir.label(),
                            model::format_number(&entry.number)
                        )),
                        rect,
                    );
                    push(
                        Hit::RecCall(*real),
                        AccessibleRole::Button,
                        format!("Call {name}"),
                        Some(entry.number.clone()),
                        crate::app::input::row_call_rect(rect),
                    );
                }
            }
            Tab::Contacts => {
                let items = self.contacts_items();
                let viewport = self.contacts_viewport(w, h);
                for (visible, row) in items.iter().enumerate() {
                    let Row::Contact(real) = row else { continue };
                    let rect = self.item_rect(w, &items, visible, viewport.y);
                    let Some(contact) = self.contacts.get(*real) else {
                        continue;
                    };
                    let _ = viewport;
                    push(
                        Hit::ConRow(*real),
                        AccessibleRole::ListItem,
                        contact.name.clone(),
                        Some(contact.number.clone()),
                        rect,
                    );
                    push(
                        Hit::ConCall(*real),
                        AccessibleRole::Button,
                        format!("Call {}", contact.name),
                        Some(contact.number.clone()),
                        crate::app::input::row_call_rect(rect),
                    );
                }
            }
        }
        if self.backend.can_simulate_incoming() {
            push(
                Hit::RingSim,
                AccessibleRole::Button,
                "Simulate incoming call".into(),
                None,
                crate::app::chrome::ring_rect(w),
            );
        }
        items
    }

    fn semantic_snapshot(&self) -> Option<AccessibilitySnapshot> {
        const ROOT: u64 = 1;
        const CONTENT: u64 = 2;
        let (w, h) = self.vp;
        let mut nodes = vec![dialer_node(
            ROOT,
            None,
            AccessibleRole::Window,
            "Phone",
            None,
            Rect::new(0, 0, w, h),
            false,
            vec![],
        )];
        let modal = self.keypad_open || self.call.is_some();
        let group_name = if self.call.is_some() {
            "Active call"
        } else if self.keypad_open {
            "Dial keypad"
        } else {
            match self.tab {
                Tab::Favorites => "Favorite contacts",
                Tab::Recents => "Recent calls",
                Tab::Contacts => "Contacts",
            }
        };
        let group_role = if modal {
            AccessibleRole::Dialog
        } else {
            AccessibleRole::Group
        };
        nodes.push(dialer_node(
            CONTENT,
            Some(ROOT),
            group_role,
            group_name,
            None,
            Rect::new(0, 0, w, h),
            false,
            vec![],
        ));
        if !modal {
            let bounds = match self.tab {
                Tab::Favorites => Rect::new(
                    0,
                    self.content_top(),
                    w,
                    self.content_bottom(w, h) - self.content_top(),
                ),
                Tab::Recents => self.recents_viewport(w, h),
                Tab::Contacts => self.contacts_viewport(w, h),
            };
            let name = match self.tab {
                Tab::Favorites => "Favorites list",
                Tab::Recents => "Recent calls list",
                Tab::Contacts => "Contacts list",
            };
            nodes.push(dialer_node(
                DIALER_LIST,
                Some(CONTENT),
                AccessibleRole::List,
                name,
                None,
                bounds,
                false,
                vec![],
            ));
            nodes.push(dialer_node(
                DIALER_STATUS,
                Some(CONTENT),
                AccessibleRole::StaticText,
                "Phone service status",
                Some(self.backend.status_line().to_string()),
                crate::app::chrome::chip_rect(w, self.backend.can_simulate_incoming()),
                false,
                vec![],
            ));
        }
        let focused = self.focus_order.focused();
        for (hit, role, label, value, bounds) in self.accessibility_items() {
            if matches!(hit, Hit::List) {
                nodes.push(dialer_node(
                    DIALER_VALUE,
                    Some(CONTENT),
                    AccessibleRole::StaticText,
                    label,
                    value,
                    bounds,
                    false,
                    vec![],
                ));
                continue;
            }
            let id = dialer_hit_id(hit);
            let actions = if role == AccessibleRole::TextField {
                vec![AccessibleAction::Focus, AccessibleAction::SetValue]
            } else {
                vec![AccessibleAction::Focus, AccessibleAction::Activate]
            };
            let parent = if role == AccessibleRole::ListItem {
                DIALER_LIST
            } else {
                CONTENT
            };
            let mut node = dialer_node(
                id,
                Some(parent),
                role,
                label,
                value,
                bounds,
                focused == Some(id),
                actions,
            );
            if let Hit::Tab(tab) = hit {
                node.state.selected = self.tab == tab;
            }
            if let Hit::Mute = hit {
                node.state.checked = self.call.as_ref().map(|call| call.muted);
            }
            if let Hit::Speaker = hit {
                node.state.checked = self.call.as_ref().map(|call| call.speaker);
            }
            if let Hit::DtmfToggle = hit {
                node.state.expanded = self.call.as_ref().map(|call| call.dtmf_open);
            }
            nodes.push(node);
        }
        let tree = AccessibilitySnapshot { root: ROOT, nodes };
        tree.validate().ok()?;
        Some(tree)
    }

    fn sync_accessibility_focus(&mut self) {
        if let Some(tree) = self.semantic_snapshot() {
            self.focus_order.set_ids(tree.focusable_ids());
        }
    }

    fn focus_accessible(&mut self, id: u64, ti: &TextInputCtl) {
        let _ = self.focus_order.focus(id);
        self.keyboard_focus_visible = true;
        if id == dialer_hit_id(Hit::Search) {
            self.search_focus = true;
            ti.activate(wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose::Normal);
            ti.set_surrounding(&self.query, self.query.len());
        }
        self.scroll_accessible_into_view(id);
    }

    fn scroll_accessible_into_view(&mut self, id: u64) {
        let Some((hit, _, _, _, bounds)) = self
            .accessibility_items()
            .into_iter()
            .find(|(hit, _, _, _, _)| dialer_hit_id(*hit) == id)
        else {
            return;
        };
        if !matches!(
            hit,
            Hit::ConCall(_) | Hit::ConRow(_) | Hit::RecRow(_) | Hit::RecCall(_)
        ) {
            return;
        }
        let (w, h) = self.vp;
        let viewport = match self.tab {
            Tab::Favorites => Rect::new(
                0,
                self.content_top(),
                w,
                self.content_bottom(w, h) - self.content_top(),
            ),
            Tab::Recents => self.recents_viewport(w, h),
            Tab::Contacts => self.contacts_viewport(w, h),
        };
        if bounds.y < viewport.y {
            self.scroll = (self.scroll + bounds.y - viewport.y).clamp(0, self.max_scroll);
        } else if bounds.bottom() > viewport.bottom() {
            self.scroll =
                (self.scroll + bounds.bottom() - viewport.bottom()).clamp(0, self.max_scroll);
        }
    }

    fn move_accessibility_focus(&mut self, reverse: bool, ti: &TextInputCtl) {
        self.sync_accessibility_focus();
        if self.keyboard_focus_visible {
            let _ = self.focus_order.next(reverse);
        } else if let Some(tree) = self.semantic_snapshot() {
            let ids = tree.focusable_ids();
            let id = if reverse {
                ids.last().copied()
            } else {
                ids.first().copied()
            };
            if let Some(id) = id {
                let _ = self.focus_order.focus(id);
            }
        }
        self.keyboard_focus_visible = true;
        if let Some(id) = self.focus_order.focused() {
            self.focus_accessible(id, ti);
        }
    }

    fn activate_accessible(&mut self, id: u64, ti: &TextInputCtl) {
        if let Some((hit, _, _, _, _)) = self
            .accessibility_items()
            .into_iter()
            .find(|(hit, _, _, _, _)| dialer_hit_id(*hit) == id)
        {
            self.dispatch(hit, ti);
        }
    }

    /// Append committed text to whichever field has focus. Digits typed
    /// while no call is up open the keypad sheet — same as tapping a digit
    /// in the AOSP Phone app.
    fn commit_text(&mut self, s: &str) {
        if self.search_focus {
            self.query.push_str(s);
            return;
        }
        if self.call.is_some() {
            return;
        }
        for ch in s.chars() {
            let d = model::digits_only(&ch.to_string());
            if !d.is_empty() {
                self.keypad_open = true;
                self.push_digit(&d);
            }
        }
    }

    fn backspace_chars(&mut self, n: usize) {
        if self.search_focus {
            for _ in 0..n {
                self.query.pop();
            }
        } else if self.call.is_none() && self.keypad_open {
            for _ in 0..n {
                self.number.pop();
            }
        }
    }

    /// Search filters both pages: name or number substring against the log.
    pub(super) fn filtered_recents(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        self.recents
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !self.missed_only || e.dir == CallDir::Missed)
            .filter(|(_, e)| {
                q.is_empty()
                    || e.name.to_lowercase().contains(&q)
                    || e.number.contains(self.query.trim())
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn update_scroll_limits(&mut self, w: i32, h: i32) {
        let (vp_h, content) = match self.tab {
            Tab::Favorites => {
                let top = self.content_top();
                let vp_h = self.content_bottom(w, h) - top;
                (vp_h, self.favorites_height(self.favorite_indices().len()))
            }
            Tab::Recents => {
                let vp = self.recents_viewport(w, h);
                (vp.h, Self::items_height(&self.recents_items()))
            }
            Tab::Contacts => {
                let vp = self.contacts_viewport(w, h);
                (vp.h, Self::items_height(&self.contacts_items()))
            }
        };
        // +FAB clearance: the last row scrolls fully above the dialpad FAB.
        self.max_scroll = (content + 108 - vp_h).max(0);
        self.scroll = self.scroll.clamp(0, self.max_scroll);
    }

    fn draw_accessibility_focus(&self, canvas: &mut Canvas, theme: &Theme) {
        if !self.keyboard_focus_visible {
            return;
        }
        let Some(id) = self.focus_order.focused() else {
            return;
        };
        let Some((_, _, _, _, bounds)) = self
            .accessibility_items()
            .into_iter()
            .find(|(hit, _, _, _, _)| dialer_hit_id(*hit) == id)
        else {
            return;
        };
        ui::stroke_rounded(canvas, theme, bounds, 14.0, theme.accent, 3);
    }
}

const DIALER_LIST: u64 = 3;
const DIALER_STATUS: u64 = 4;
const DIALER_VALUE: u64 = 5;

fn dialer_hit_id(hit: Hit) -> u64 {
    let value = format!("{hit:?}");
    let hash = value.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    0x1000_0000_0000_0000 | (hash & 0x0fff_ffff_ffff_ffff)
}

fn dialer_node(
    id: u64,
    parent: Option<u64>,
    role: AccessibleRole,
    name: impl Into<String>,
    value: Option<String>,
    bounds: Rect,
    focused: bool,
    actions: Vec<AccessibleAction>,
) -> AccessibleNode {
    AccessibleNode {
        id,
        parent,
        role,
        name: name.into(),
        value,
        bounds,
        state: AccessibleState {
            enabled: true,
            focused,
            ..AccessibleState::default()
        },
        actions,
    }
}

impl AppState for DialerApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::DIALER
    }
    fn title(&self) -> &'static str {
        "Phone"
    }

    fn handle_event(&mut self, event: AppEvent, ti: &TextInputCtl) -> AppFrame {
        self.pump();
        let (w, h) = self.vp;
        let mut dirty = false;

        if let AppEvent::Key { keysym, .. } = &event {
            if *keysym == 0xff09 || *keysym == 0xfe20 {
                self.move_accessibility_focus(*keysym == 0xfe20, ti);
                return AppFrame {
                    dirty: true,
                    animating: self.call.is_some(),
                    quit: false,
                };
            }
            if (*keysym == 0xff0d || *keysym == 0x20) && self.keyboard_focus_visible {
                if let Some(id) = self.focus_order.focused() {
                    self.activate_accessible(id, ti);
                    return AppFrame {
                        dirty: true,
                        animating: self.call.is_some(),
                        quit: false,
                    };
                }
            }
        }

        match event {
            AppEvent::Back => {
                if self.system_back(ti) {
                    dirty = true;
                } else {
                    self.minimize_pending = true;
                }
            }
            AppEvent::TouchDown { pos, .. } => {
                let hit = self.hit_at(w, h, pos);
                self.pressed = hit;
                // Any touch inside a list viewport can start a scroll drag;
                // a tap without movement still dispatches the row action.
                let in_list = !self.keypad_open
                    && self.call.is_none()
                    && match self.tab {
                        Tab::Favorites => {
                            let top = self.content_top();
                            Rect::new(0, top, w, self.content_bottom(w, h) - top).contains(pos)
                        }
                        Tab::Recents => self.recents_viewport(w, h).contains(pos),
                        Tab::Contacts => self.contacts_viewport(w, h).contains(pos),
                    };
                if in_list {
                    self.drag = Some((pos.y, self.scroll, false));
                }
                dirty = true;
            }
            AppEvent::TouchMove { pos, .. } => {
                if let Some((sy, ss, moved)) = self.drag.as_mut() {
                    if (*sy - pos.y).abs() > 10 {
                        *moved = true;
                    }
                    self.scroll = (*ss + *sy - pos.y).clamp(0, self.max_scroll);
                    self.pressed = None;
                    dirty = true;
                }
            }
            AppEvent::TouchUp { pos, .. } => {
                let drag_moved = self.drag.take().is_some_and(|(_, _, m)| m);
                let hit = self.pressed.take();
                self.pressed = None;
                if !drag_moved {
                    if let Some(hit) = hit {
                        if self.hit_at(w, h, pos) == Some(hit) {
                            self.dispatch(hit, ti);
                        }
                    }
                }
                dirty = true;
            }
            AppEvent::TouchCancel { .. } => {
                self.drag = None;
                self.pressed = None;
                dirty = true;
            }
            AppEvent::Key { keysym, utf8 } => {
                match keysym {
                    0xff08 => self.backspace_chars(1), // BackSpace
                    0xff0d => {
                        // Return places the call when the keypad is up.
                        if self.call.is_none() && self.keypad_open && !self.number.is_empty() {
                            let n = self.number.clone();
                            self.place_call(&n);
                        }
                    }
                    0xff1b => self.leave_search(ti), // Escape
                    _ => {
                        if let Some(s) = utf8 {
                            self.commit_text(&s);
                        }
                    }
                }
                dirty = true;
            }
            AppEvent::TextCommit(s) => {
                self.commit_text(&s);
                dirty = true;
            }
            AppEvent::TextBackspace(n) => {
                self.backspace_chars(n);
                dirty = true;
            }
            AppEvent::Scroll { dy, .. } => {
                // Mouse wheel/trackpad: scroll whichever list is visible.
                // `dy` follows the wl_pointer axis sign (positive = scroll
                // down → larger offset); flip if on-device feel disagrees.
                if !self.keypad_open && self.call.is_none() {
                    let next = (self.scroll as f32 + dy)
                        .round()
                        .clamp(0.0, self.max_scroll as f32) as i32;
                    if next != self.scroll {
                        self.scroll = next;
                        dirty = true;
                    }
                }
            }
            // Left-button presses already arrive as Touch*; hover and
            // non-primary buttons carry no actionable state here.
            AppEvent::PointerMove { .. } | AppEvent::PointerButton { .. } => {}
            AppEvent::Tick(_) => dirty = true,
        }

        if self.recents_dirty {
            self.save_recents();
        }
        let sheet_moving =
            (self.sheet_anim - if self.keypad_open { 1.0 } else { 0.0 }).abs() > 0.001;
        let bksp_held = self.pressed == Some(Hit::Bksp) && self.keypad_open;
        AppFrame {
            dirty,
            animating: self.call.is_some() || self.pop.is_some() || sheet_moving || bksp_held,
            quit: false,
        }
    }

    fn take_minimize_request(&mut self) -> bool {
        std::mem::take(&mut self.minimize_pending)
    }

    fn accessibility_snapshot(&self) -> Option<AccessibilitySnapshot> {
        self.semantic_snapshot()
    }

    fn handle_accessibility_action(
        &mut self,
        target_node: u64,
        action: AccessibleAction,
        ti: &TextInputCtl,
    ) -> AppFrame {
        self.handle_accessibility_request(
            AccessibleActionRequest {
                target_node,
                action,
                value: None,
            },
            ti,
        )
    }

    fn handle_accessibility_request(
        &mut self,
        request: AccessibleActionRequest,
        ti: &TextInputCtl,
    ) -> AppFrame {
        self.sync_accessibility_focus();
        let Some(tree) = self.semantic_snapshot() else {
            return AppFrame::default();
        };
        let Some(node) = tree
            .nodes
            .iter()
            .find(|node| node.id == request.target_node)
        else {
            return AppFrame::default();
        };
        if !node.state.enabled || !node.actions.contains(&request.action) {
            return AppFrame::default();
        }
        match request.action {
            AccessibleAction::Focus => self.focus_accessible(request.target_node, ti),
            AccessibleAction::Activate => self.activate_accessible(request.target_node, ti),
            AccessibleAction::SetValue if request.target_node == dialer_hit_id(Hit::Search) => {
                let Some(value) = request.value else {
                    return AppFrame::default();
                };
                self.query = value;
                self.focus_accessible(request.target_node, ti);
            }
            _ => return AppFrame::default(),
        }
        AppFrame {
            dirty: true,
            animating: self.call.is_some(),
            quit: false,
        }
    }

    fn render(&mut self, canvas: &mut Canvas, theme: &Theme) {
        self.pump();
        let size = canvas.size();
        let (w, h) = (size.w, size.h);
        self.vp = (w, h);
        self.update_scroll_limits(w, h);

        if self.call.is_some() {
            self.render_call(canvas, theme, w, h);
            self.draw_accessibility_focus(canvas, theme);
            return;
        }

        self.render_header(canvas, theme, w);
        self.render_search(canvas, theme, w);
        match self.tab {
            Tab::Favorites => self.render_favorites(canvas, theme, w, h),
            Tab::Recents => self.render_recents(canvas, theme, w, h),
            Tab::Contacts => self.render_contacts(canvas, theme, w, h),
        }
        self.render_navbar(canvas, theme, w, h);
        // The sheet is a modal overlay: it slides over the nav bar and
        // hides the FAB (its own action row replaces it).
        if self.sheet_anim > 0.001 {
            self.render_keypad_sheet(canvas, theme, w, h);
        } else {
            self.render_fab(canvas, theme, w, h);
        }
        self.draw_accessibility_focus(canvas, theme);
    }
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn run(initial_number: Option<String>) {
    rabbiz_app_kit::run_app(DialerApp::new(initial_number));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CallPhase;
    use rabbiz_app_kit::TestHarness;
    use std::path::PathBuf;

    fn shot_dir() -> PathBuf {
        let d = PathBuf::from("/tmp/rabbiz-shots");
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn touch_cancel_clears_drag_and_press_without_dispatch() {
        let mut h = TestHarness::new(DialerApp::new(None));
        let pos = rabbiz_app_kit::Point::new(360, 500);
        h.send(AppEvent::TouchDown { id: 4, pos });
        h.state_mut().drag = Some((pos.y, 0, true));
        h.state_mut().pressed = Some(Hit::KeypadFab);

        assert!(h.cancel_touch(4).is_some());
        assert_eq!(h.state().drag, None);
        assert_eq!(h.state().pressed, None);
        assert!(!h.state().keypad_open);
    }

    /// Drives the app through its main screens and saves PNGs (the
    /// before/after evidence contract). Deterministic data is injected so
    /// the shots are stable regardless of the host's store files.
    #[test]
    fn renders_main_screens_to_png() {
        let dir = shot_dir();
        let mut h = TestHarness::new(DialerApp::new(None));
        h.state_mut().recents = Recents::demo_seed(now_unix());

        h.state_mut().tab = Tab::Favorites;
        h.save_png(&dir.join("dialer-after-favorites.png"))
            .expect("save favorites shot");

        h.state_mut().tab = Tab::Recents;
        h.save_png(&dir.join("dialer-after-recents.png"))
            .expect("save recents shot");

        h.state_mut().tab = Tab::Contacts;
        h.save_png(&dir.join("dialer-after-contacts.png"))
            .expect("save contacts shot");

        h.state_mut().keypad_open = true;
        h.state_mut().sheet_anim = 1.0;
        h.state_mut().number = "0812345678".to_string();
        h.save_png(&dir.join("dialer-after-keypad.png"))
            .expect("save keypad shot");

        // Incoming ring + active outgoing call.
        h.state_mut().keypad_open = false;
        h.state_mut().call = Some(CallSession::incoming("0812345678".to_string()));
        h.save_png(&dir.join("dialer-after-incoming.png"))
            .expect("save incoming shot");

        let mut active = CallSession::outgoing("0865551234".to_string(), None);
        active.phase = CallPhase::Active;
        active.secs = 74.0;
        h.state_mut().call = Some(active);
        h.save_png(&dir.join("dialer-after-incall.png"))
            .expect("save in-call shot");

        // Dark plum — the on-device product theme.
        h.set_theme(de_design::tokens::DARK);
        h.state_mut().call = None;
        h.state_mut().tab = Tab::Recents;
        h.save_png(&dir.join("dialer-dark-recents.png"))
            .expect("save dark recents shot");
        h.state_mut().tab = Tab::Favorites;
        h.save_png(&dir.join("dialer-dark-favorites.png"))
            .expect("save dark favorites shot");
        h.state_mut().keypad_open = true;
        h.state_mut().sheet_anim = 1.0;
        h.save_png(&dir.join("dialer-dark-keypad.png"))
            .expect("save dark keypad shot");
        h.state_mut().keypad_open = false;
        h.state_mut().sheet_anim = 0.0;
        let mut dark_call = CallSession::outgoing("0865551234".to_string(), None);
        dark_call.phase = CallPhase::Active;
        dark_call.secs = 74.0;
        h.state_mut().call = Some(dark_call);
        h.save_png(&dir.join("dialer-dark-incall.png"))
            .expect("save dark in-call shot");
    }
}

#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use crate::model::CallPhase;
    use rabbiz_app_kit::{AccessibleActionRequest, TestHarness, TextInputCtl};

    #[test]
    fn accessibility_exposes_tabs_search_keypad_and_call_controls() {
        let mut h = TestHarness::new(DialerApp::new(None));
        h.state_mut().recents = Recents::demo_seed(now_unix());
        let _ = h.render();
        let tree = h.accessibility_snapshot().expect("dialer tree");
        assert!(tree.validate().is_ok());
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.role == AccessibleRole::Tab && node.name == "Recents"));
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.name == "Search contacts or numbers"));
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.role == AccessibleRole::ListItem));

        h.key(0xff09, None);
        assert_eq!(
            h.state().focus_order.focused(),
            Some(dialer_hit_id(Hit::Search))
        );
        let ti = TextInputCtl::headless();
        h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: dialer_hit_id(Hit::Search),
                action: AccessibleAction::SetValue,
                value: Some("0812".into()),
            },
            &ti,
        );
        assert_eq!(h.state().query, "0812");

        h.state_mut().handle_accessibility_action(
            dialer_hit_id(Hit::KeypadFab),
            AccessibleAction::Activate,
            &ti,
        );
        let _ = h.render();
        let keypad = h.accessibility_snapshot().expect("keypad tree");
        assert!(keypad.validate().is_ok());
        assert!(keypad.nodes.iter().any(|node| node.name == "Place call"));
        assert!(keypad.nodes.iter().any(|node| node.name == "2 ABC"));

        let mut call = CallSession::outgoing("0865551234".into(), None);
        call.phase = CallPhase::Active;
        h.state_mut().call = Some(call);
        h.state_mut().keypad_open = false;
        let in_call = h.accessibility_snapshot().expect("in-call tree");
        assert!(in_call.validate().is_ok());
        assert!(in_call
            .nodes
            .iter()
            .any(|node| node.name == "Mute microphone"));
        assert!(in_call.nodes.iter().any(|node| node.name == "End call"));
    }

    #[test]
    fn back_closes_keypad_then_minimizes_and_never_ends_call() {
        let mut h = TestHarness::new(DialerApp::new(None));
        h.state_mut().keypad_open = true;
        h.back();
        assert!(!h.state().keypad_open);
        assert!(!h.minimize_requested());

        h.back();
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());

        let mut h = TestHarness::new(DialerApp::new(None));
        let mut active = CallSession::outgoing("0865551234".to_string(), None);
        active.phase = CallPhase::Active;
        h.state_mut().call = Some(active);
        h.back();
        assert!(h.state().call.is_some());
        assert!(matches!(
            h.state().call.as_ref().map(|c| c.phase),
            Some(CallPhase::Active)
        ));
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());
    }
}
