mod input;
mod render;

use std::time::Instant;

use de_design::motion::{bezier_eval, Bezier, BEZIER_ENTER, BEZIER_EXIT};
use rabbiz_app_kit::{
    ui, AccessibilitySnapshot, AccessibleAction, AccessibleActionRequest, AccessibleNode,
    AccessibleRole, AccessibleState, AppEvent, AppFrame, AppState, Canvas, FocusOrder, Rect,
    TextInputCtl, Theme,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose;

use crate::backend::Backend;
use crate::contacts::Contacts;
use crate::model::{self, format_phone, thread_key, Message, MsgState};
use crate::store;

// ---- Layout constants (px @ 720x1600; all positions derive from the live
// canvas size, never hardcoded) ----
pub(super) const GUTTER: i32 = 16;
pub(super) const BUBBLE_MAX_PCT: i32 = 72; // max bubble width, % of content width
pub(super) const BUBBLE_PAD_X: i32 = 18;
pub(super) const BUBBLE_PAD_Y: i32 = 10;
pub(super) const RUN_GAP: i32 = 4; // between bubbles of one run
pub(super) const RUN_SEP: i32 = 14; // between runs
pub(super) const DAY_SEP_H: i32 = 30;
pub(super) const TIME_CAPTION_H: i32 = 24;
pub(super) const ROW_H: i32 = 92;
const ANIM_ENTER_MS: u32 = 360; // list → thread (BEZIER_ENTER)
const ANIM_EXIT_MS: u32 = 160; // thread → list (BEZIER_EXIT)
pub(super) const FIELD_LINE_H: i32 = 28; // wrapped body line height inside the field

// ---- View/state types ----

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    List,
    Thread,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    None,
    To,
    Body,
    /// Conversation-list search pill.
    Search,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    NewMsg,
    Row(usize),
    Back,
    Send,
    ToField,
    BodyField,
    /// Thread-header shortcut: hand the peer number to the dialer.
    CallPeer,
    Search,
    SearchClear,
}

pub(super) struct Transition {
    start: Instant,
    dur_ms: u32,
    curve: Bezier,
    pub(super) exit: bool,
}

impl Transition {
    pub(super) fn progress(&self) -> f32 {
        let t = self.start.elapsed().as_secs_f32() * 1000.0 / self.dur_ms as f32;
        bezier_eval(self.curve, t.min(1.0))
    }
    pub(super) fn done(&self) -> bool {
        self.start.elapsed().as_secs_f32() * 1000.0 >= self.dur_ms as f32
    }
}

pub struct SmsApp {
    pub(super) msgs: Vec<Message>,
    /// Read-only contacts-store lookup for peer display names.
    pub(super) contacts: Contacts,
    pub(super) view: View,
    pub(super) peer_key: String,
    pub(super) peer_label: String,
    pub(super) is_new: bool,
    pub(super) to_draft: String,
    pub(super) body_draft: String,
    pub(super) focus: Focus,
    pub(super) scroll: i32,
    pub(super) list_scroll: i32,
    pub(super) list_area: Rect,
    pub(super) drag_origin_y: Option<i32>,
    pub(super) drag_last_y: Option<i32>,
    pub(super) pressed: Option<Hit>,
    pub(super) transition: Option<Transition>,
    /// Conversation-list search query (filters by peer name/number/body).
    pub(super) query: String,
    backend: Backend,
    next_id: u64,
    /// Where messages persist — a field (not the env-global helper) so
    /// tests can point the app at a tempdir and never touch the real
    /// user store.
    pub(super) store_path: std::path::PathBuf,
    pub(super) status: String,
    // Hit-test rects captured during the last render.
    pub(super) row_rects: Vec<(usize, Rect)>,
    pub(super) call_rect: Rect,
    pub(super) search_rect: Rect,
    pub(super) search_clear_rect: Rect,
    pub(super) new_msg_rect: Rect,
    pub(super) back_rect: Rect,
    pub(super) send_rect: Rect,
    pub(super) to_rect: Rect,
    pub(super) body_rect: Rect,
    pub(super) msg_area: Rect,
    /// Semantic Back reached the conversation-list root; consumed once by the runtime.
    pub(super) minimize_pending: bool,
    focus_order: FocusOrder,
    keyboard_focus_visible: bool,
}

impl SmsApp {
    pub fn new(initial_to: Option<String>) -> Self {
        let msgs = store::load(&store::store_path());
        let next_id = msgs.iter().map(|m| m.id).max().unwrap_or(0) + 1;
        let backend = Backend::detect();
        let status = match backend {
            Backend::Mmcli => String::new(),
            Backend::Unavailable => "No modem yet — messages are saved on this device".to_string(),
        };
        let mut app = Self {
            msgs,
            contacts: Contacts::load(),
            view: View::List,
            peer_key: String::new(),
            peer_label: String::new(),
            is_new: false,
            to_draft: String::new(),
            body_draft: String::new(),
            focus: Focus::None,
            scroll: 0,
            list_scroll: 0,
            list_area: Rect::new(0, 0, 0, 0),
            drag_origin_y: None,
            drag_last_y: None,
            pressed: None,
            transition: None,
            query: String::new(),
            backend,
            next_id,
            store_path: store::store_path(),
            status,
            row_rects: Vec::new(),
            call_rect: Rect::new(0, 0, 0, 0),
            search_rect: Rect::new(0, 0, 0, 0),
            search_clear_rect: Rect::new(0, 0, 0, 0),
            new_msg_rect: Rect::new(0, 0, 0, 0),
            back_rect: Rect::new(0, 0, 0, 0),
            send_rect: Rect::new(0, 0, 0, 0),
            to_rect: Rect::new(0, 0, 0, 0),
            body_rect: Rect::new(0, 0, 0, 0),
            msg_area: Rect::new(0, 0, 0, 0),
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
        };
        // `--to <number>` hand-off from rabbiz-contacts: jump straight into
        // the matching thread, or into a compose view when none exists.
        if let Some(num) = initial_to {
            app.open_to(num);
        }
        app
    }

    /// Open the thread for `num` (thread_key-normalized) or start a
    /// prefilled compose when no conversation exists yet.
    fn open_to(&mut self, num: String) {
        let key = thread_key(num.trim());
        if let Some((k, peer, _)) = self.threads().into_iter().find(|(k, _, _)| *k == key) {
            self.open_thread(k, peer, false);
            return;
        }
        // Compose: prefill To with the normalized number and focus the
        // message body — the user still has to type and press Send.
        let draft = if key.chars().any(|c| c.is_ascii_digit()) {
            key
        } else {
            num.trim().to_string()
        };
        let draft_key = thread_key(&draft);
        self.open_thread(draft_key, String::new(), true);
        self.to_draft = draft;
        self.focus = Focus::Body;
    }

    /// Display name for a peer: contacts-store name when known, else the
    /// formatted number. Read-only — never writes contacts.
    pub(super) fn display_peer(&self, peer: &str) -> String {
        if peer.trim().is_empty() {
            return "Unknown".to_string();
        }
        self.contacts
            .name_for(peer)
            .map_or_else(|| format_phone(peer), str::to_string)
    }

    fn save(&self) {
        let _ = store::save(&self.store_path.clone(), &self.msgs);
    }

    pub(super) fn now_ts() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    /// `(thread_key, display_peer, last_msg_index)` per conversation,
    /// most-recent-activity first.
    pub(super) fn threads(&self) -> Vec<(String, String, usize)> {
        model::threads(&self.msgs)
    }

    /// Threads visible under the current search query — matches the
    /// display name, the raw number, or any message body in the thread.
    pub(super) fn filtered_threads(&self) -> Vec<(String, String, usize)> {
        let q = self.query.trim().to_lowercase();
        let all = self.threads();
        if q.is_empty() {
            return all;
        }
        all.into_iter()
            .filter(|(key, peer, _)| {
                self.display_peer(peer).to_lowercase().contains(&q)
                    || key.contains(self.query.trim())
                    || self.msgs.iter().any(|m| {
                        crate::model::thread_key(&m.peer) == *key
                            && m.body.to_lowercase().contains(&q)
                    })
            })
            .collect()
    }

    /// Unread incoming count within one thread key.
    pub(super) fn unread_in(&self, key: &str) -> usize {
        self.msgs
            .iter()
            .filter(|m| !m.outgoing && !m.read && crate::model::thread_key(&m.peer) == key)
            .count()
    }

    /// Hand the peer's number to the dialer (`--dial` prefill, no
    /// auto-call). Honest failure: a status line when the dialer binary
    /// cannot be spawned.
    pub(super) fn call_peer(&mut self) {
        let num = if self.is_new {
            self.to_draft.trim().to_string()
        } else {
            self.peer_label.clone()
        };
        if num.is_empty() {
            self.status = "No number to call yet".to_string();
            return;
        }
        match std::process::Command::new("rabbiz-dialer")
            .arg("--dial")
            .arg(&num)
            .spawn()
        {
            Ok(_) => self.status.clear(),
            Err(_) => self.status = "Could not open the Phone app".to_string(),
        }
    }

    pub(super) fn open_thread(&mut self, key: String, peer: String, is_new: bool) {
        // Opening a conversation reads it: flip every unread incoming
        // message of this thread, persist when anything changed.
        let mut touched = false;
        for m in &mut self.msgs {
            if !m.outgoing && !m.read && crate::model::thread_key(&m.peer) == key {
                m.read = true;
                touched = true;
            }
        }
        if touched {
            self.save();
        }
        self.peer_key = key;
        self.peer_label = peer;
        self.is_new = is_new;
        self.body_draft.clear();
        if is_new {
            self.to_draft.clear();
        }
        self.scroll = 0;
        self.focus = if is_new { Focus::To } else { Focus::None };
        self.view = View::Thread;
        self.transition = Some(Transition {
            start: Instant::now(),
            dur_ms: ANIM_ENTER_MS,
            curve: BEZIER_ENTER,
            exit: false,
        });
    }

    /// Consume one semantic Back layer. Focus/IME dismisses first; it never sends.
    pub(super) fn system_back(&mut self, ti: &TextInputCtl) -> bool {
        if self.transition.is_some() {
            return true;
        }
        if self.focus != Focus::None {
            self.focus = Focus::None;
            ti.deactivate();
            return true;
        }
        if self.view == View::Thread {
            self.close_thread(ti);
            return true;
        }
        false
    }

    pub(super) fn close_thread(&mut self, ti: &TextInputCtl) {
        ti.deactivate();
        self.focus = Focus::None;
        self.transition = Some(Transition {
            start: Instant::now(),
            dur_ms: ANIM_EXIT_MS,
            curve: BEZIER_EXIT,
            exit: true,
        });
        // `view` flips to List when the exit transition completes (Tick).
    }

    pub(super) fn send(&mut self, ti: &TextInputCtl) {
        let peer = if self.is_new {
            self.to_draft.trim().to_string()
        } else {
            self.peer_label.clone()
        };
        let body = self.body_draft.trim().to_string();
        if peer.is_empty() {
            self.status = "Enter a phone number first".to_string();
            self.focus = Focus::To;
            ti.activate(ContentPurpose::Phone);
            return;
        }
        if body.is_empty() {
            self.status = "Type a message first".to_string();
            self.focus = Focus::Body;
            ti.activate(ContentPurpose::Normal);
            return;
        }
        let mut m = Message::new(self.next_id, &peer, &body, true, Self::now_ts());
        self.next_id += 1;
        match self.backend.send(&peer, &body) {
            Ok(()) => {
                m.state = MsgState::Sent;
                self.status = "Sent".to_string();
            }
            Err(_) => {
                // Unavailable = never attempted → stays Queued. Mmcli
                // present but rejected = attempted and failed → Failed.
                m.state = if self.backend == Backend::Unavailable {
                    MsgState::Queued
                } else {
                    MsgState::Failed
                };
                self.status = if self.backend == Backend::Unavailable {
                    "No modem — message saved on this device".to_string()
                } else {
                    "Send failed — saved on this device".to_string()
                };
            }
        }
        self.msgs.push(m);
        self.save();
        self.body_draft.clear();
        if self.is_new {
            self.is_new = false;
            self.peer_key = thread_key(&peer);
            self.peer_label = peer;
            self.to_draft.clear();
        }
        self.scroll = 0;
        self.focus = Focus::Body;
        ti.set_surrounding("", 0);
    }

    pub(super) fn append_to_focus(&mut self, s: &str) {
        match self.focus {
            Focus::To => self.to_draft.push_str(s),
            Focus::Body => self.body_draft.push_str(s),
            Focus::Search => self.query.push_str(s),
            Focus::None => {}
        }
    }

    pub(super) fn sync_surrounding(&self, ti: &TextInputCtl) {
        match self.focus {
            Focus::To => ti.set_surrounding(&self.to_draft, self.to_draft.len()),
            Focus::Body => ti.set_surrounding(&self.body_draft, self.body_draft.len()),
            Focus::Search => ti.set_surrounding(&self.query, self.query.len()),
            Focus::None => {}
        }
    }

    fn semantic_snapshot(&self) -> Option<AccessibilitySnapshot> {
        const ROOT: u64 = 1;
        const THREAD_LIST: u64 = 2;
        let mut nodes = vec![sms_node(
            ROOT,
            None,
            AccessibleRole::Window,
            "Messages",
            None,
            Rect::new(0, 0, 720, 1600),
            false,
            vec![],
        )];
        let focused = self.focus_order.focused();
        match self.view {
            View::List => {
                nodes.push(sms_node(
                    THREAD_LIST,
                    Some(ROOT),
                    AccessibleRole::List,
                    "Conversations",
                    Some(format!("{} conversations", self.filtered_threads().len())),
                    self.list_area,
                    false,
                    vec![],
                ));
                nodes.push(sms_node(
                    SMS_SEARCH,
                    Some(ROOT),
                    AccessibleRole::TextField,
                    "Search conversations",
                    Some(self.query.clone()),
                    self.search_rect,
                    focused == Some(SMS_SEARCH),
                    vec![AccessibleAction::Focus, AccessibleAction::SetValue],
                ));
                if !self.query.is_empty() {
                    nodes.push(sms_node(
                        SMS_SEARCH_CLEAR,
                        Some(ROOT),
                        AccessibleRole::Button,
                        "Clear conversation search",
                        None,
                        self.search_clear_rect,
                        focused == Some(SMS_SEARCH_CLEAR),
                        vec![AccessibleAction::Focus, AccessibleAction::Activate],
                    ));
                }
                nodes.push(sms_node(
                    SMS_NEW,
                    Some(ROOT),
                    AccessibleRole::Button,
                    "New message",
                    None,
                    self.new_msg_rect,
                    focused == Some(SMS_NEW),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
                let threads = self.filtered_threads();
                for (index, rect) in &self.row_rects {
                    let Some((key, peer, last)) = threads.get(*index) else {
                        continue;
                    };
                    let Some(last_message) = self.msgs.get(*last) else {
                        continue;
                    };
                    let id = sms_thread_id(key);
                    nodes.push(sms_node(
                        id,
                        Some(THREAD_LIST),
                        AccessibleRole::ListItem,
                        self.display_peer(peer),
                        Some(last_message.body.clone()),
                        *rect,
                        focused == Some(id),
                        vec![AccessibleAction::Focus, AccessibleAction::Activate],
                    ));
                }
                if !self.status.is_empty() {
                    nodes.push(sms_node(
                        SMS_STATUS,
                        Some(ROOT),
                        AccessibleRole::StaticText,
                        "Messaging status",
                        Some(self.status.clone()),
                        Rect::ZERO,
                        false,
                        vec![],
                    ));
                }
            }
            View::Thread => {
                nodes.push(sms_node(
                    SMS_MESSAGES,
                    Some(ROOT),
                    AccessibleRole::List,
                    "Conversation messages",
                    Some(format!("{} messages", self.thread_messages().len())),
                    self.msg_area,
                    false,
                    vec![],
                ));
                for message in self.thread_messages() {
                    let sender = if message.outgoing {
                        "You".to_string()
                    } else {
                        self.display_peer(&message.peer)
                    };
                    nodes.push(sms_node(
                        sms_message_id(message.id),
                        Some(SMS_MESSAGES),
                        AccessibleRole::ListItem,
                        sender,
                        Some(format!(
                            "{}; {}",
                            message.body,
                            crate::model::state_label(message.state)
                        )),
                        Rect::ZERO,
                        false,
                        vec![],
                    ));
                }
                nodes.push(sms_node(
                    SMS_BACK,
                    Some(ROOT),
                    AccessibleRole::Button,
                    "Back to conversations",
                    None,
                    self.back_rect,
                    focused == Some(SMS_BACK),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
                if !self.is_new {
                    nodes.push(sms_node(
                        SMS_CALL,
                        Some(ROOT),
                        AccessibleRole::Button,
                        format!("Call {}", self.display_peer(&self.peer_label)),
                        None,
                        self.call_rect,
                        focused == Some(SMS_CALL),
                        vec![AccessibleAction::Focus, AccessibleAction::Activate],
                    ));
                } else {
                    nodes.push(sms_node(
                        SMS_TO,
                        Some(ROOT),
                        AccessibleRole::TextField,
                        "Recipient phone number",
                        Some(self.to_draft.clone()),
                        self.to_rect,
                        focused == Some(SMS_TO),
                        vec![AccessibleAction::Focus, AccessibleAction::SetValue],
                    ));
                }
                nodes.push(sms_node(
                    SMS_BODY,
                    Some(ROOT),
                    AccessibleRole::TextField,
                    "Message text",
                    Some(self.body_draft.clone()),
                    self.body_rect,
                    focused == Some(SMS_BODY),
                    vec![AccessibleAction::Focus, AccessibleAction::SetValue],
                ));
                nodes.push(sms_node(
                    SMS_SEND,
                    Some(ROOT),
                    AccessibleRole::Button,
                    "Send message",
                    None,
                    self.send_rect,
                    focused == Some(SMS_SEND),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
            }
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

    fn thread_messages(&self) -> Vec<&Message> {
        self.msgs
            .iter()
            .filter(|message| crate::model::thread_key(&message.peer) == self.peer_key)
            .collect()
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

    fn focus_accessible(&mut self, id: u64, ti: &TextInputCtl) {
        let _ = self.focus_order.focus(id);
        match id {
            SMS_SEARCH => self.focus = Focus::Search,
            SMS_TO => self.focus = Focus::To,
            SMS_BODY => self.focus = Focus::Body,
            _ => {}
        }
        self.keyboard_focus_visible = true;
        self.sync_surrounding(ti);
        if matches!(id, SMS_SEARCH | SMS_TO | SMS_BODY) {
            let purpose = if id == SMS_TO {
                ContentPurpose::Phone
            } else {
                ContentPurpose::Normal
            };
            ti.activate(purpose);
        }
    }

    fn activate_accessible(&mut self, id: u64, ti: &TextInputCtl) {
        match id {
            SMS_NEW => {
                self.open_thread(String::new(), String::new(), true);
                self.sync_accessibility_focus();
                self.focus_accessible(SMS_TO, ti);
            }
            SMS_SEARCH_CLEAR => {
                self.query.clear();
                ti.set_surrounding("", 0);
            }
            SMS_BACK => self.close_thread(ti),
            SMS_SEND => self.send(ti),
            SMS_CALL => self.call_peer(),
            _ => {
                let Some((key, peer, _)) = self
                    .filtered_threads()
                    .into_iter()
                    .find(|(key, _, _)| sms_thread_id(key) == id)
                else {
                    return;
                };
                self.open_thread(key, peer, false);
            }
        }
    }
}

const SMS_SEARCH: u64 = 10;
const SMS_SEARCH_CLEAR: u64 = 11;
const SMS_NEW: u64 = 12;
const SMS_BACK: u64 = 20;
const SMS_CALL: u64 = 21;
const SMS_TO: u64 = 22;
const SMS_BODY: u64 = 23;
const SMS_SEND: u64 = 24;
const SMS_STATUS: u64 = 30;
const SMS_MESSAGES: u64 = 25;

fn sms_thread_id(key: &str) -> u64 {
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    0x3000_0000_0000_0000 | (hash & 0x0fff_ffff_ffff_ffff)
}

fn sms_message_id(id: u64) -> u64 {
    0x4000_0000_0000_0000 | (id & 0x0fff_ffff_ffff_ffff)
}

fn sms_node(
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

impl AppState for SmsApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::SMS
    }
    fn title(&self) -> &'static str {
        "Messages"
    }

    fn handle_event(&mut self, event: AppEvent, ti: &TextInputCtl) -> AppFrame {
        self.on_event(event, ti)
    }

    fn render(&mut self, canvas: &mut Canvas, theme: &Theme) {
        self.render_frame(canvas, theme);
        if self.keyboard_focus_visible {
            if let Some(id) = self.focus_order.focused() {
                if let Some(node) = self
                    .semantic_snapshot()
                    .and_then(|tree| tree.nodes.into_iter().find(|node| node.id == id))
                {
                    if !node.bounds.is_empty() {
                        ui::stroke_rounded(canvas, theme, node.bounds, 14.0, theme.accent, 3);
                    }
                }
            }
        }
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
            AccessibleAction::SetValue => {
                let Some(value) = request.value else {
                    return AppFrame::default();
                };
                match request.target_node {
                    SMS_SEARCH => self.query = value,
                    SMS_TO => self.to_draft = value,
                    SMS_BODY => self.body_draft = value,
                    _ => return AppFrame::default(),
                }
                self.focus_accessible(request.target_node, ti);
            }
            _ => return AppFrame::default(),
        }
        AppFrame {
            dirty: true,
            ..AppFrame::default()
        }
    }

    fn take_minimize_request(&mut self) -> bool {
        std::mem::take(&mut self.minimize_pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbiz_app_kit::{Point, TestHarness};
    use std::path::PathBuf;
    use std::time::Duration;

    fn shot_dir() -> PathBuf {
        let d = PathBuf::from("/tmp/rabbiz-shots");
        let _ = std::fs::create_dir_all(&d);
        d
    }

    /// Inject a deterministic conversation set: enough threads that the
    /// list must scroll (>12), plus a peer thread with in/out bubbles,
    /// a Failed outgoing and a Thai message.
    fn seed_msgs(app: &mut SmsApp) {
        let now = SmsApp::now_ts();
        let mut msgs = vec![
            Message::new(
                1,
                "0812345678",
                "Hey, are we still on for tonight?",
                false,
                now - 7_200,
            ),
            Message::new(2, "0812345678", "Yes! See you at 7.", true, now - 7_140),
            Message::new(3, "0812345678", "Don't be late.", false, now - 7_080),
            Message::new(4, "0812345678", "สวัสดีครับ เจอกันครับ", false, now - 3_600),
        ];
        // Long thread list so scrolling is exercised.
        for i in 0..14 {
            let peer = format!("089111{:04}", i);
            let mut m = Message::new(
                100 + i as u64,
                &peer,
                &format!("Thread message {}", i + 1),
                i % 3 == 0,
                now - 86_400 + i * 600,
            );
            m.read = true; // old conversations: realistic read state
            msgs.push(m);
        }
        let mut failed = Message::new(
            200,
            "0865551234",
            "Call me back when you can",
            true,
            now - 900,
        );
        failed.state = MsgState::Failed;
        msgs.push(failed);
        // Alex's two incoming messages are unread — the list row shows
        // the accent dot + bold preview until the thread is opened.
        for m in msgs
            .iter_mut()
            .filter(|m| !m.outgoing && m.peer == "0812345678")
        {
            m.read = false;
        }
        app.msgs = msgs;
    }

    #[test]
    fn touch_cancel_on_send_does_not_send_or_clear_draft() {
        let mut h = TestHarness::new(SmsApp::new(None));
        h.state_mut().store_path =
            std::env::temp_dir().join(format!("rabbiz-sms-cancel-{}", std::process::id()));
        h.state_mut().msgs.clear();
        h.state_mut()
            .open_thread("0812345678".into(), "0812345678".into(), false);
        h.state_mut().transition = None;
        h.state_mut().body_draft = "do not send yet".into();
        let _ = h.render();
        let before = h.state().msgs.len();
        let pos = h.state().send_rect.center();

        h.send(AppEvent::TouchDown { id: 5, pos });
        assert!(matches!(h.state().pressed, Some(Hit::Send)));
        assert!(h.cancel_touch(5).is_some());

        assert!(h.state().pressed.is_none());
        assert_eq!(
            h.state().msgs.len(),
            before,
            "cancelled send must not append"
        );
        assert_eq!(h.state().body_draft, "do not send yet");
    }

    /// Drives the app through list + thread and saves PNGs (the
    /// before/after evidence contract).
    #[test]
    fn renders_main_screens_to_png() {
        let dir = shot_dir();
        let mut h = TestHarness::new(SmsApp::new(None));
        h.state_mut().store_path =
            std::env::temp_dir().join(format!("rabbiz-sms-pngtest-{}", std::process::id()));
        h.state_mut().contacts = crate::contacts::Contacts::demo_entries();
        seed_msgs(h.state_mut());

        h.save_png(&dir.join("sms-after-list.png"))
            .expect("save list shot");

        let area = h.state().list_area;
        h.swipe(
            Point::new(150, area.bottom() - 16),
            Point::new(150, area.y + 16),
            8,
            Duration::from_millis(16),
        );
        assert!(
            h.state().view == View::List,
            "a swipe does not open a thread"
        );
        let _ = h.render();
        assert_eq!(
            h.state().row_rects.last().unwrap().0,
            h.state().threads().len() - 1,
        );

        h.state_mut()
            .open_thread("0812345678".into(), "0812345678".into(), false);
        h.state_mut().transition = None;
        h.save_png(&dir.join("sms-after-thread.png"))
            .expect("save thread shot");

        // Dark plum — the on-device product theme. Re-seed because
        // opening Alex's thread above marked his messages read.
        h.set_theme(de_design::tokens::DARK);
        seed_msgs(h.state_mut());
        h.state_mut().list_scroll = 0;
        h.state_mut().view = View::List;
        h.state_mut().peer_key.clear();
        h.save_png(&dir.join("sms-dark-list.png"))
            .expect("save dark list shot");
        h.state_mut()
            .open_thread("0812345678".into(), "0812345678".into(), false);
        h.state_mut().transition = None;
        h.state_mut().body_draft = "On my way!".to_string();
        h.save_png(&dir.join("sms-dark-thread.png"))
            .expect("save dark thread shot");
    }
}

#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use rabbiz_app_kit::{AccessibleActionRequest, TestHarness, TextInputCtl};

    #[test]
    fn accessibility_exposes_conversations_search_and_new_message_without_sending() {
        let mut h = TestHarness::new(SmsApp::new(None));
        let _ = h.render();
        let tree = h.accessibility_snapshot().expect("conversation tree");
        assert!(tree.validate().is_ok());
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.name == "Search conversations"));
        assert!(tree.nodes.iter().any(|node| node.name == "New message"));

        h.key(0xff09, None);
        assert_eq!(h.state().focus_order.focused(), Some(SMS_SEARCH));
        let ti = TextInputCtl::headless();
        h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: SMS_SEARCH,
                action: AccessibleAction::SetValue,
                value: Some("clinic".into()),
            },
            &ti,
        );
        assert_eq!(h.state().query, "clinic");

        let before = h.state().msgs.len();
        h.state_mut()
            .handle_accessibility_action(SMS_NEW, AccessibleAction::Activate, &ti);
        assert!(matches!(h.state().view, View::Thread));
        assert!(h.state().is_new);
        assert_eq!(h.state().focus_order.focused(), Some(SMS_TO));
        assert_eq!(h.state().msgs.len(), before);
        let compose = h.accessibility_snapshot().expect("compose tree");
        assert!(compose.validate().is_ok());
        assert!(compose
            .nodes
            .iter()
            .any(|node| node.name == "Recipient phone number"));
        assert!(compose.nodes.iter().any(|node| node.name == "Message text"));
        h.state_mut().msgs.push(Message::new(
            999_991,
            "12345",
            "fixture message",
            false,
            SmsApp::now_ts(),
        ));
        h.state_mut().peer_key = crate::model::thread_key("12345");
        let messages = h.accessibility_snapshot().expect("message tree");
        assert!(messages.nodes.iter().any(|node| {
            node.role == AccessibleRole::ListItem
                && node
                    .value
                    .as_deref()
                    .is_some_and(|value| value.contains("fixture message"))
        }));
    }

    #[test]
    fn back_defocuses_composer_closes_thread_then_minimizes_without_send() {
        let mut h = TestHarness::new(SmsApp::new(None));
        let messages_before = h.state().msgs.len();
        h.state_mut().view = View::Thread;
        h.state_mut().focus = Focus::Body;
        h.state_mut().body_draft = "draft not sent".into();

        h.back();
        assert!(matches!(h.state().focus, Focus::None));
        assert!(matches!(h.state().view, View::Thread));
        assert!(!h.minimize_requested());

        h.back();
        assert!(h.state().transition.is_some() || matches!(h.state().view, View::List));
        assert_eq!(h.state().msgs.len(), messages_before);
        assert!(!h.minimize_requested());

        h.state_mut().transition = None;
        h.state_mut().view = View::List;
        h.back();
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());
    }
}
