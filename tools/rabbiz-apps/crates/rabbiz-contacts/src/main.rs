//! rabbiz-contacts — native Contacts app for RabbizOS.
//!
//! Screens: contact list (search + favorites strip + FAB), contact detail
//! (call / message / edit / delete / favorite), and an add/edit form
//! (name, labelled phones, labelled emails, note). All state persists to the
//! shared store in `store.rs` (`~/.local/share/rabbiz-contacts/contacts.json`)
//! which the dialer and SMS app read — edits here are edits there.
//!
//! Launch integration: phone rows exec `rabbiz-dialer --dial <number>` and
//! message rows exec `rabbiz-sms --to <number>` (via `setsid`, same detach
//! pattern as de-apps launch). Both peers prefill/open the target — the
//! dialer never auto-calls and SMS never auto-sends.

mod headless;
mod model;
mod store;
mod ui;
mod views;

use std::path::PathBuf;
use std::time::Instant;

use rabbiz_app_kit::{
    ui as kit_ui, AccessibilitySnapshot, AccessibleAction, AccessibleActionRequest, AccessibleNode,
    AccessibleRole, AccessibleState, AppEvent, AppFrame, AppState, Canvas, FocusOrder, Rect,
    TextInputCtl, Theme,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose;

use model::{Contact, TextBuf};

const DRAG_SLOP: i32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    List,
    Detail,
    Form,
}

/// Which text buffer currently owns the IME.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    None,
    Search,
    Name,
    PhoneLabel(usize),
    PhoneNum(usize),
    EmailLabel(usize),
    EmailAddr(usize),
    Note,
}

/// Everything the finger can land on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Hit {
    Search,
    SearchClear,
    FavCard(usize), // index into favorites list
    Row(usize),     // contact index in `contacts`
    DialRow(usize), // quick-dial button on a contact row
    Fab,
    EmptyAdd,
    Back,
    Edit,
    Delete,
    FavToggle,
    Call,
    Message,
    Dial(usize), // phone index within the open contact
    Sms(usize),
    Field(Focus),
    AddPhone,
    AddEmail,
    RemovePhone(usize),
    RemoveEmail(usize),
    Save,
    Cancel,
    List, // scroll viewport, no action on tap
    Detail,
    Form,
}

// ---- Form model: every field owns its TextBuf so per-field cursors and
// Thai-grapheme editing survive focus switches for free. ----

#[derive(Debug, Clone)]
pub(crate) struct PhoneRow {
    pub(crate) label: TextBuf,
    pub(crate) number: TextBuf,
}

#[derive(Debug, Clone)]
pub(crate) struct EmailRow {
    pub(crate) label: TextBuf,
    pub(crate) address: TextBuf,
}

#[derive(Debug, Clone)]
pub(crate) struct Form {
    pub(crate) name: TextBuf,
    pub(crate) phones: Vec<PhoneRow>,
    pub(crate) emails: Vec<EmailRow>,
    pub(crate) note: TextBuf,
}

impl Form {
    fn blank() -> Self {
        Self {
            name: TextBuf::new(),
            phones: vec![PhoneRow {
                label: TextBuf::new(),
                number: TextBuf::new(),
            }],
            emails: Vec::new(),
            note: TextBuf::new(),
        }
    }

    fn from_contact(c: &Contact) -> Self {
        Self {
            name: TextBuf::from_text(&c.name),
            phones: if c.phones.is_empty() {
                vec![PhoneRow {
                    label: TextBuf::new(),
                    number: TextBuf::new(),
                }]
            } else {
                c.phones
                    .iter()
                    .map(|p| PhoneRow {
                        label: TextBuf::from_text(&p.label),
                        number: TextBuf::from_text(&p.number),
                    })
                    .collect()
            },
            emails: c
                .emails
                .iter()
                .map(|e| EmailRow {
                    label: TextBuf::from_text(&e.label),
                    address: TextBuf::from_text(&e.address),
                })
                .collect(),
            note: TextBuf::from_text(&c.note),
        }
    }

    /// Snapshot into a `Contact` (caller sets id/timestamps/favorite).
    fn to_contact(&self, base: &Contact) -> Contact {
        let mut c = base.clone();
        c.name = self.name.text.trim().to_string();
        c.phones = self
            .phones
            .iter()
            .map(|p| model::Phone {
                label: p.label.text.trim().to_string(),
                number: p.number.text.trim().to_string(),
            })
            .collect();
        c.emails = self
            .emails
            .iter()
            .map(|e| model::Email {
                label: e.label.text.trim().to_string(),
                address: e.address.text.trim().to_string(),
            })
            .collect();
        c.note = self.note.text.trim().to_string();
        c.prune_empty();
        c
    }
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    id: i32,
    start_y: i32,
    start_scroll: i32,
    moved: bool,
}

pub(crate) struct ContactsApp {
    dir: PathBuf,
    pub(crate) contacts: Vec<Contact>, // sorted: favorites first, then name
    pub(crate) screen: Screen,
    pub(crate) search: TextBuf,
    pub(crate) search_focus: bool,
    // Detail
    open_id: String,
    pub(crate) delete_armed: bool,
    // Form
    pub(crate) form: Form,
    pub(crate) editing_id: Option<String>,
    pub(crate) focus: Focus,
    pub(crate) form_error: bool,
    // Interaction
    pub(crate) pressed: Option<Hit>,
    drag: Option<Drag>,
    pub(crate) scroll: i32,
    pub(crate) vp: (i32, i32),
    pub(crate) intro_start: Instant,
    /// Semantic Back reached the list root; consumed once by the runtime.
    minimize_pending: bool,
    focus_order: FocusOrder,
    keyboard_focus_visible: bool,
}

const A11Y_ROOT: u64 = 1;
const A11Y_CONTENT: u64 = 2;
const A11Y_SEARCH: u64 = 10;
const A11Y_SEARCH_CLEAR: u64 = 11;
const A11Y_FAB: u64 = 12;
const A11Y_EMPTY_ADD: u64 = 13;
const A11Y_BACK: u64 = 20;
const A11Y_EDIT: u64 = 21;
const A11Y_DELETE: u64 = 22;
const A11Y_FAV_TOGGLE: u64 = 23;
const A11Y_CALL: u64 = 24;
const A11Y_MESSAGE: u64 = 25;
const A11Y_CANCEL: u64 = 30;
const A11Y_SAVE: u64 = 31;
const A11Y_NAME: u64 = 32;
const A11Y_ADD_PHONE: u64 = 33;
const A11Y_ADD_EMAIL: u64 = 34;
const A11Y_NOTE: u64 = 35;
const A11Y_DETAIL_HEADER: u64 = 40;
const A11Y_DETAIL_PHONES_LABEL: u64 = 41;
const A11Y_DETAIL_EMAILS_LABEL: u64 = 42;
const A11Y_DETAIL_NOTE_LABEL: u64 = 43;
const A11Y_DETAIL_EMPTY_HINT: u64 = 44;
const A11Y_DETAIL_NOTE_TEXT: u64 = 45;
const A11Y_LIST_FAVS_LABEL: u64 = 46;
const A11Y_LIST_SECTION_LABEL: u64 = 47;
const A11Y_LIST_STATUS: u64 = 48;
const A11Y_FORM_PHONES_LABEL: u64 = 50;
const A11Y_FORM_EMAILS_LABEL: u64 = 51;
const A11Y_FORM_NOTE_LABEL: u64 = 52;
const A11Y_FORM_ERROR: u64 = 53;
const A11Y_FAV_CARD_BASE: u64 = 1u64 << 32;
const A11Y_ROW_BASE: u64 = 2u64 << 32;
const A11Y_DIAL_ROW_BASE: u64 = 3u64 << 32;
const A11Y_DIAL_BASE: u64 = 4u64 << 32;
const A11Y_SMS_BASE: u64 = 5u64 << 32;
const A11Y_PHONE_LABEL_BASE: u64 = 6u64 << 32;
const A11Y_PHONE_NUM_BASE: u64 = 7u64 << 32;
const A11Y_REMOVE_PHONE_BASE: u64 = 8u64 << 32;
const A11Y_EMAIL_LABEL_BASE: u64 = 9u64 << 32;
const A11Y_EMAIL_ADDR_BASE: u64 = 10u64 << 32;
const A11Y_REMOVE_EMAIL_BASE: u64 = 11u64 << 32;
const A11Y_DETAIL_EMAIL_BASE: u64 = 12u64 << 32;

#[derive(Debug, Clone)]
struct A11yCtl {
    id: u64,
    hit: Hit,
    rect: Rect,
    role: AccessibleRole,
    name: String,
    value: Option<String>,
    focused: bool,
    checked: Option<bool>,
    actions: Vec<AccessibleAction>,
}

fn focus_a11y_id(f: Focus) -> Option<u64> {
    match f {
        Focus::None => None,
        Focus::Search => Some(A11Y_SEARCH),
        Focus::Name => Some(A11Y_NAME),
        Focus::PhoneLabel(i) => Some(A11Y_PHONE_LABEL_BASE + i as u64),
        Focus::PhoneNum(i) => Some(A11Y_PHONE_NUM_BASE + i as u64),
        Focus::EmailLabel(i) => Some(A11Y_EMAIL_LABEL_BASE + i as u64),
        Focus::EmailAddr(i) => Some(A11Y_EMAIL_ADDR_BASE + i as u64),
        Focus::Note => Some(A11Y_NOTE),
    }
}

#[cfg(test)]
fn hit_a11y_id(hit: Hit) -> Option<u64> {
    match hit {
        Hit::Search => Some(A11Y_SEARCH),
        Hit::SearchClear => Some(A11Y_SEARCH_CLEAR),
        Hit::FavCard(i) => Some(A11Y_FAV_CARD_BASE + i as u64),
        Hit::Row(i) => Some(A11Y_ROW_BASE + i as u64),
        Hit::DialRow(i) => Some(A11Y_DIAL_ROW_BASE + i as u64),
        Hit::Fab => Some(A11Y_FAB),
        Hit::EmptyAdd => Some(A11Y_EMPTY_ADD),
        Hit::Back => Some(A11Y_BACK),
        Hit::Edit => Some(A11Y_EDIT),
        Hit::Delete => Some(A11Y_DELETE),
        Hit::FavToggle => Some(A11Y_FAV_TOGGLE),
        Hit::Call => Some(A11Y_CALL),
        Hit::Message => Some(A11Y_MESSAGE),
        Hit::Dial(i) => Some(A11Y_DIAL_BASE + i as u64),
        Hit::Sms(i) => Some(A11Y_SMS_BASE + i as u64),
        Hit::Field(f) => focus_a11y_id(f),
        Hit::AddPhone => Some(A11Y_ADD_PHONE),
        Hit::AddEmail => Some(A11Y_ADD_EMAIL),
        Hit::RemovePhone(i) => Some(A11Y_REMOVE_PHONE_BASE + i as u64),
        Hit::RemoveEmail(i) => Some(A11Y_REMOVE_EMAIL_BASE + i as u64),
        Hit::Save => Some(A11Y_SAVE),
        Hit::Cancel => Some(A11Y_CANCEL),
        Hit::List | Hit::Detail | Hit::Form => None,
    }
}

fn contact_a11y_name(contact: &Contact) -> String {
    let name = contact.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    if let Some(phone) = contact.primary_phone() {
        return model::format_number(&phone.number);
    }
    if let Some(email) = contact.primary_email() {
        return email.address.clone();
    }
    "Unnamed contact".into()
}

fn a11y_button(id: u64, hit: Hit, rect: Rect, name: String, focused: bool) -> A11yCtl {
    A11yCtl {
        id,
        hit,
        rect,
        role: AccessibleRole::Button,
        name,
        value: None,
        focused,
        checked: None,
        actions: vec![AccessibleAction::Focus, AccessibleAction::Activate],
    }
}

fn a11y_static(id: u64, hit: Hit, rect: Rect, name: String) -> A11yCtl {
    A11yCtl {
        id,
        hit,
        rect,
        role: AccessibleRole::StaticText,
        name,
        value: None,
        focused: false,
        checked: None,
        actions: Vec::new(),
    }
}

impl ContactsApp {
    fn new() -> Self {
        let dir = store::data_dir();
        let contacts = store::load(&dir);
        Self {
            dir,
            contacts,
            screen: Screen::List,
            search: TextBuf::new(),
            search_focus: false,
            open_id: String::new(),
            delete_armed: false,
            form: Form::blank(),
            editing_id: None,
            focus: Focus::None,
            form_error: false,
            pressed: None,
            drag: None,
            scroll: 0,
            vp: (720, 1600),
            intro_start: Instant::now(),
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
        }
    }

    fn frame(&self, dirty: bool) -> AppFrame {
        AppFrame {
            dirty,
            // No continuous animation: press feedback is a static state and
            // the intro stagger is wall-clock (see stagger_offset). Ticks are
            // not required for correctness.
            animating: false,
            quit: false,
        }
    }

    // ---------------- focus / text input ----------------

    /// The TextBuf owned by the current focus (None when nothing focused).
    fn active_buf(&mut self) -> Option<&mut TextBuf> {
        match self.focus {
            Focus::None => None,
            Focus::Search => Some(&mut self.search),
            Focus::Name => Some(&mut self.form.name),
            Focus::PhoneLabel(i) => self.form.phones.get_mut(i).map(|p| &mut p.label),
            Focus::PhoneNum(i) => self.form.phones.get_mut(i).map(|p| &mut p.number),
            Focus::EmailLabel(i) => self.form.emails.get_mut(i).map(|e| &mut e.label),
            Focus::EmailAddr(i) => self.form.emails.get_mut(i).map(|e| &mut e.address),
            Focus::Note => Some(&mut self.form.note),
        }
    }

    fn set_focus(&mut self, f: Focus, ti: &TextInputCtl) {
        if self.focus == f {
            return;
        }
        self.focus = f;
        self.search_focus = f == Focus::Search;
        match f {
            Focus::None => ti.deactivate(),
            _ => {
                ti.activate(ContentPurpose::Normal);
                if let Some(b) = self.active_buf() {
                    ti.set_surrounding(b.as_str(), b.cursor);
                }
            }
        }
    }

    fn defocus(&mut self, ti: &TextInputCtl) {
        self.set_focus(Focus::None, ti);
    }

    /// Newlines are stripped for every field except the note.
    fn multiline(f: Focus) -> bool {
        f == Focus::Note
    }

    fn text_commit(&mut self, s: &str, ti: &TextInputCtl) -> bool {
        let multiline = Self::multiline(self.focus);
        let Some(buf) = self.active_buf() else {
            return false;
        };
        let s = if multiline {
            s.to_string()
        } else {
            s.replace('\n', " ")
        };
        buf.insert_str(&s);
        ti.set_surrounding(buf.as_str(), buf.cursor);
        true
    }

    fn text_backspace(&mut self, n: usize, ti: &TextInputCtl) -> bool {
        let Some(buf) = self.active_buf() else {
            return false;
        };
        if buf.delete_before(n.max(1)) {
            ti.set_surrounding(buf.as_str(), buf.cursor);
            return true;
        }
        false
    }

    fn key(&mut self, keysym: u32, utf8: Option<&str>, ti: &TextInputCtl) -> bool {
        if self.focus == Focus::None {
            return false;
        }
        let multiline = Self::multiline(self.focus);
        let mut defocus_now = false;
        let changed = {
            let Some(buf) = self.active_buf() else {
                return false;
            };
            let mut changed = false;
            match keysym {
                0xFF08 => changed = buf.delete_grapheme_back(), // Backspace
                0xFF0D => {
                    // Return/Enter
                    if multiline {
                        buf.insert_str("\n");
                        changed = true;
                    } else {
                        defocus_now = true;
                    }
                }
                0xFFFF => changed = buf.delete_grapheme_fwd(), // Delete
                0xFF51 => buf.left(),                          // Left
                0xFF53 => buf.right(),                         // Right
                0xFF50 => buf.line_home(),                     // Home
                0xFF57 => buf.line_end(),                      // End
                _ => match utf8 {
                    Some(s) if s.chars().all(|c| !c.is_control() || c == '\t' || c == '\n') => {
                        if multiline {
                            buf.insert_str(s);
                        } else {
                            buf.insert_str(&s.replace('\n', " "));
                        }
                        changed = true;
                    }
                    _ => return false,
                },
            }
            changed
        };
        if defocus_now {
            self.defocus(ti);
            return true;
        }
        if changed {
            if let Some(b) = self.active_buf() {
                ti.set_surrounding(b.as_str(), b.cursor);
            }
        }
        true
    }

    /// Consume one semantic Back layer. Returns false at the list root.
    fn system_back(&mut self, ti: &TextInputCtl) -> bool {
        if self.delete_armed {
            self.delete_armed = false;
            return true;
        }
        if self.focus != Focus::None {
            self.defocus(ti);
            return true;
        }
        match self.screen {
            Screen::Form => {
                self.cancel_form(ti);
                true
            }
            Screen::Detail => {
                self.back_to_list(ti);
                true
            }
            Screen::List => false,
        }
    }

    // ---------------- navigation / actions ----------------

    fn open_detail(&mut self, id: &str, ti: &TextInputCtl) {
        self.defocus(ti);
        self.open_id = id.to_string();
        self.screen = Screen::Detail;
        self.scroll = 0;
        self.delete_armed = false;
    }

    fn back_to_list(&mut self, ti: &TextInputCtl) {
        self.defocus(ti);
        self.screen = Screen::List;
        self.scroll = 0;
        self.delete_armed = false;
    }

    fn start_add(&mut self, ti: &TextInputCtl) {
        self.defocus(ti);
        self.form = Form::blank();
        self.editing_id = None;
        self.screen = Screen::Form;
        self.scroll = 0;
        self.form_error = false;
        self.focus = Focus::None;
    }

    fn start_edit(&mut self, ti: &TextInputCtl) {
        self.defocus(ti);
        let Some(c) = self.open_contact().cloned() else {
            return;
        };
        self.form = Form::from_contact(&c);
        self.editing_id = Some(c.id.clone());
        self.screen = Screen::Form;
        self.scroll = 0;
        self.form_error = false;
        self.focus = Focus::None;
    }

    fn cancel_form(&mut self, ti: &TextInputCtl) {
        // Discard: the store is only written on Save. Editing returns to the
        // contact's detail page; a new contact returns to the list.
        self.defocus(ti);
        if let Some(id) = self.editing_id.take() {
            self.open_id = id;
            self.screen = Screen::Detail;
        } else {
            self.screen = Screen::List;
        }
        self.scroll = 0;
        self.delete_armed = false;
    }

    fn save_form(&mut self, ti: &TextInputCtl) {
        // Build from the live buffers; editing keeps id/created/favorite.
        let base = match &self.editing_id {
            Some(id) => self
                .contacts
                .iter()
                .find(|c| &c.id == id)
                .cloned()
                .unwrap_or_else(|| Contact::new(model::fresh_id(), "", model::now_unix())),
            None => Contact::new(model::fresh_id(), "", model::now_unix()),
        };
        let mut c = self.form.to_contact(&base);
        c.updated = model::now_unix();
        if !c.is_meaningful() {
            self.form_error = true;
            return;
        }
        c.prune_empty();
        match self.editing_id.clone() {
            Some(id) => {
                if let Some(slot) = self.contacts.iter_mut().find(|x| x.id == id) {
                    *slot = c.clone();
                }
                self.open_id = id;
            }
            None => {
                self.contacts.push(c.clone());
                self.open_id = c.id.clone();
            }
        }
        model::sort_contacts(&mut self.contacts);
        store::save(&self.dir, &self.contacts);
        self.screen = Screen::Detail;
        self.scroll = 0;
        self.delete_armed = false;
        self.form_error = false;
        self.focus = Focus::None;
        let _ = ti;
    }

    fn toggle_favorite(&mut self) {
        let Some(c) = self.contacts.iter_mut().find(|c| c.id == self.open_id) else {
            return;
        };
        c.favorite = !c.favorite;
        // Favorite is a list-ordering flag, not content — don't bump `updated`.
        model::sort_contacts(&mut self.contacts);
        store::save(&self.dir, &self.contacts);
    }

    fn delete_open(&mut self, ti: &TextInputCtl) {
        let id = self.open_id.clone();
        self.contacts.retain(|c| c.id != id);
        store::save(&self.dir, &self.contacts);
        self.back_to_list(ti);
    }

    pub(crate) fn open_contact(&self) -> Option<&Contact> {
        self.contacts.iter().find(|c| c.id == self.open_id)
    }

    pub(crate) fn favorites(&self) -> Vec<usize> {
        self.contacts
            .iter()
            .enumerate()
            .filter(|(_, c)| c.favorite)
            .map(|(i, _)| i)
            .collect()
    }

    pub(crate) fn filtered(&self) -> Vec<usize> {
        model::matching_indices(&self.contacts, &self.search.text)
    }

    /// Launch a peer RabbizOS app detached (setsid, like de-apps launch)
    /// with the number hand-off args both peers accept:
    /// `rabbiz-dialer --dial <number>` prefills the keypad (no auto-call),
    /// `rabbiz-sms --to <number>` opens the thread or a prefilled compose.
    fn peer_argv(prog: &str, flag: &str, number: &str) -> (String, Vec<String>) {
        (
            prog.to_string(),
            vec![flag.to_string(), number.trim().to_string()],
        )
    }

    fn launch_peer_argv(prog: &str, args: &[String]) {
        use std::process::Stdio;
        let _ = std::process::Command::new("setsid")
            .arg(prog)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    fn launch_peer(prog: &str, flag: &str, number: &str) {
        let (prog, args) = Self::peer_argv(prog, flag, number);
        Self::launch_peer_argv(&prog, &args);
    }

    fn dial(&self, phone_idx: usize) {
        if let Some(c) = self.open_contact() {
            if let Some(p) = c.phones.get(phone_idx) {
                if !p.number.trim().is_empty() {
                    Self::launch_peer("rabbiz-dialer", "--dial", &p.number);
                }
            }
        }
    }

    fn sms(&self, phone_idx: usize) {
        if let Some(c) = self.open_contact() {
            if let Some(p) = c.phones.get(phone_idx) {
                if !p.number.trim().is_empty() {
                    Self::launch_peer("rabbiz-sms", "--to", &p.number);
                }
            }
        }
    }

    fn dispatch(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            // ---- list ----
            Hit::Search => self.set_focus(Focus::Search, ti),
            Hit::SearchClear => {
                self.search.set("");
                self.scroll = 0;
                if let Focus::Search = self.focus {
                    ti.set_surrounding("", 0);
                }
            }
            Hit::FavCard(i) => {
                let favs = self.favorites();
                if let Some(&ci) = favs.get(i) {
                    let id = self.contacts[ci].id.clone();
                    self.open_detail(&id, ti);
                }
            }
            Hit::Row(ci) => {
                let id = self.contacts[ci].id.clone();
                self.open_detail(&id, ti);
            }
            Hit::DialRow(ci) => {
                // Quick-dial straight from the list: launch the dialer
                // prefilled with the primary number (no auto-call).
                if let Some(p) = self.contacts[ci].primary_phone() {
                    Self::launch_peer("rabbiz-dialer", "--dial", &p.number);
                }
            }
            Hit::Fab | Hit::EmptyAdd => self.start_add(ti),
            // ---- detail ----
            Hit::Back => self.back_to_list(ti),
            Hit::Edit => self.start_edit(ti),
            Hit::Delete => {
                if self.delete_armed {
                    self.delete_open(ti);
                } else {
                    self.delete_armed = true;
                }
            }
            Hit::FavToggle => self.toggle_favorite(),
            Hit::Call => self.dial(0),
            Hit::Message => self.sms(0),
            Hit::Dial(i) => self.dial(i),
            Hit::Sms(i) => self.sms(i),
            Hit::Detail => {}
            // ---- form ----
            Hit::Field(f) => self.set_focus(f, ti),
            Hit::AddPhone => {
                self.form.phones.push(PhoneRow {
                    label: TextBuf::new(),
                    number: TextBuf::new(),
                });
                self.scroll = self.max_scroll(self.vp.0, self.vp.1);
            }
            Hit::AddEmail => {
                self.form.emails.push(EmailRow {
                    label: TextBuf::new(),
                    address: TextBuf::new(),
                });
                self.scroll = self.max_scroll(self.vp.0, self.vp.1);
            }
            Hit::RemovePhone(i) => {
                if self.form.phones.len() > 1 {
                    self.form.phones.remove(i);
                } else {
                    // Keep at least one row; just clear it.
                    if let Some(p) = self.form.phones.get_mut(0) {
                        p.label.set("");
                        p.number.set("");
                    }
                }
                if let Focus::PhoneLabel(j) | Focus::PhoneNum(j) = self.focus {
                    if j >= self.form.phones.len() {
                        self.defocus(ti);
                    }
                }
            }
            Hit::RemoveEmail(i) => {
                self.form.emails.remove(i);
                if let Focus::EmailLabel(j) | Focus::EmailAddr(j) = self.focus {
                    if j >= self.form.emails.len() {
                        self.defocus(ti);
                    }
                }
            }
            Hit::Save => self.save_form(ti),
            Hit::Cancel => self.cancel_form(ti),
            Hit::List | Hit::Form => {}
        }
    }

    fn touch48(rect: Rect) -> Rect {
        let w = rect.w.max(48);
        let h = rect.h.max(48);
        Rect::new(rect.x - (w - rect.w) / 2, rect.y - (h - rect.h) / 2, w, h)
    }

    fn a11y_focused(&self, id: u64) -> bool {
        (self.keyboard_focus_visible && self.focus_order.focused() == Some(id))
            || focus_a11y_id(self.focus) == Some(id)
    }

    fn text_control(&self, id: u64, hit: Hit, rect: Rect, name: String, value: String) -> A11yCtl {
        A11yCtl {
            id,
            hit,
            rect,
            role: AccessibleRole::TextField,
            name,
            value: (!value.is_empty()).then_some(value),
            focused: self.a11y_focused(id),
            checked: None,
            actions: vec![
                AccessibleAction::Focus,
                AccessibleAction::Activate,
                AccessibleAction::SetValue,
            ],
        }
    }

    fn a11y_controls(&self) -> Vec<A11yCtl> {
        let (w, h) = self.vp;
        let mut out = Vec::new();
        match self.screen {
            Screen::List => {
                let g = self.list_geom(w, h);
                out.push(self.text_control(
                    A11Y_SEARCH,
                    Hit::Search,
                    g.search,
                    "Search contacts".into(),
                    self.search.text.clone(),
                ));
                if !self.search.text.is_empty() {
                    let glyph = Rect::new(g.search.x + g.search.w - 46, g.search.y + 14, 30, 30);
                    out.push(a11y_button(
                        A11Y_SEARCH_CLEAR,
                        Hit::SearchClear,
                        Self::touch48(glyph),
                        "Clear search".into(),
                        self.a11y_focused(A11Y_SEARCH_CLEAR),
                    ));
                }
                let favs = self.favorites();
                if self.search.text.trim().is_empty() && !favs.is_empty() {
                    out.push(a11y_static(
                        A11Y_LIST_FAVS_LABEL,
                        Hit::List,
                        Rect::new(kit_ui::MARGIN, g.favs_label_y, w - kit_ui::MARGIN * 2, 24),
                        "Favorites".into(),
                    ));
                    let n = favs.len() as i32;
                    let card_w = (w - kit_ui::MARGIN * 2 - 12 * (n - 1)) / n;
                    for (i, ci) in favs.iter().enumerate() {
                        let r = Rect::new(
                            kit_ui::MARGIN + i as i32 * (card_w + 12),
                            g.favs_top,
                            card_w,
                            views::FAV_CARD_H,
                        );
                        out.push(a11y_button(
                            A11Y_FAV_CARD_BASE + i as u64,
                            Hit::FavCard(i),
                            r,
                            format!(
                                "Favorite contact {}",
                                contact_a11y_name(&self.contacts[*ci])
                            ),
                            self.a11y_focused(A11Y_FAV_CARD_BASE + i as u64),
                        ));
                    }
                }
                out.push(a11y_static(
                    A11Y_LIST_SECTION_LABEL,
                    Hit::List,
                    Rect::new(kit_ui::MARGIN, g.section_y, w - kit_ui::MARGIN * 2, 26),
                    if self.search.text.trim().is_empty() {
                        "All contacts"
                    } else {
                        "Results"
                    }
                    .into(),
                ));
                if self.contacts.is_empty() {
                    let cy = g.vp.y + g.vp.h / 2 - 90;
                    out.push(a11y_static(
                        A11Y_LIST_STATUS,
                        Hit::List,
                        Rect::new(0, cy + 56, w, 88),
                        "No contacts yet. Add the people you call and text most".into(),
                    ));
                } else if self.filtered().is_empty() {
                    out.push(a11y_static(
                        A11Y_LIST_STATUS,
                        Hit::List,
                        Rect::new(g.vp.x, g.vp.y + g.vp.h / 2 - 20, g.vp.w, 40),
                        format!("No contacts match \"{}\"", self.search.text.trim()),
                    ));
                }
                for (vis, ci) in self.filtered().into_iter().enumerate() {
                    let top = g.vp.y + vis as i32 * views::ROW_PITCH - self.scroll
                        + self.stagger_offset(vis);
                    let row = Rect::new(g.vp.x, top, g.vp.w, views::ROW_H);
                    let ct = &self.contacts[ci];
                    let id = A11Y_ROW_BASE + ci as u64;
                    out.push(a11y_button(
                        id,
                        Hit::Row(ci),
                        row,
                        format!("Contact {}", contact_a11y_name(ct)),
                        self.a11y_focused(id),
                    ));
                    if ct.primary_phone().is_some() {
                        let id = A11Y_DIAL_ROW_BASE + ci as u64;
                        out.push(a11y_button(
                            id,
                            Hit::DialRow(ci),
                            views::row_call_button(row),
                            format!("Dial {}", contact_a11y_name(ct)),
                            self.a11y_focused(id),
                        ));
                    }
                }
                if self.contacts.is_empty() {
                    let r = Rect::new(w / 2 - 110, g.vp.y + g.vp.h / 2 + 78, 220, 56);
                    out.push(a11y_button(
                        A11Y_EMPTY_ADD,
                        Hit::EmptyAdd,
                        r,
                        "Add contact".into(),
                        self.a11y_focused(A11Y_EMPTY_ADD),
                    ));
                } else if !self.search_focus {
                    out.push(a11y_button(
                        A11Y_FAB,
                        Hit::Fab,
                        g.fab,
                        "Add contact".into(),
                        self.a11y_focused(A11Y_FAB),
                    ));
                }
            }
            Screen::Detail => {
                let g = self.detail_geom(w, h);
                out.push(a11y_button(
                    A11Y_BACK,
                    Hit::Back,
                    g.back,
                    "Back to contacts".into(),
                    self.a11y_focused(A11Y_BACK),
                ));
                let mut fav = a11y_button(
                    A11Y_FAV_TOGGLE,
                    Hit::FavToggle,
                    g.fav,
                    "Favorite".into(),
                    self.a11y_focused(A11Y_FAV_TOGGLE),
                );
                fav.role = AccessibleRole::Checkbox;
                fav.checked = self.open_contact().map(|c| c.favorite);
                fav.actions = vec![AccessibleAction::Focus, AccessibleAction::Toggle];
                out.push(fav);
                for (id, hit, r, name) in [
                    (A11Y_EDIT, Hit::Edit, g.edit, "Edit contact"),
                    (
                        A11Y_DELETE,
                        Hit::Delete,
                        g.del,
                        if self.delete_armed {
                            "Confirm delete"
                        } else {
                            "Delete contact"
                        },
                    ),
                ] {
                    out.push(a11y_button(id, hit, r, name.into(), self.a11y_focused(id)));
                }
                if let Some(c) = self.open_contact() {
                    let (items, _) = self.detail_items(w);
                    let dy = g.vp.y - self.scroll;
                    for item in items {
                        match item {
                            views::DetailItem::Header { y } => {
                                let mut text = contact_a11y_name(c);
                                if let Some(phone) = c.primary_phone() {
                                    let number = model::format_number(&phone.number);
                                    let meta = if phone.label.trim().is_empty() {
                                        number
                                    } else {
                                        format!("{} · {}", phone.label, number)
                                    };
                                    text = format!("{text}, {meta}");
                                } else if let Some(email) = c.primary_email() {
                                    text = format!("{text}, {}", email.address);
                                }
                                out.push(a11y_static(
                                    A11Y_DETAIL_HEADER,
                                    Hit::Detail,
                                    Rect::new(
                                        kit_ui::MARGIN,
                                        y + dy,
                                        w - kit_ui::MARGIN * 2,
                                        views::HEADER_H,
                                    ),
                                    text,
                                ));
                            }
                            views::DetailItem::Label(label, y) => {
                                let (id, height) = match label {
                                    "Phones" => (A11Y_DETAIL_PHONES_LABEL, 26),
                                    "Emails" => (A11Y_DETAIL_EMAILS_LABEL, 26),
                                    "Note" => (A11Y_DETAIL_NOTE_LABEL, 26),
                                    _ => (A11Y_DETAIL_EMPTY_HINT, 40),
                                };
                                out.push(a11y_static(
                                    id,
                                    Hit::Detail,
                                    Rect::new(
                                        kit_ui::MARGIN,
                                        y + dy,
                                        w - kit_ui::MARGIN * 2,
                                        height,
                                    ),
                                    label.into(),
                                ));
                            }
                            views::DetailItem::Phone {
                                idx, y, h: rh, sms, ..
                            } => {
                                let row =
                                    Rect::new(kit_ui::MARGIN, y + dy, w - kit_ui::MARGIN * 2, rh);
                                if let Some(p) = c.phones.get(idx) {
                                    let id = A11Y_DIAL_BASE + idx as u64;
                                    out.push(a11y_button(
                                        id,
                                        Hit::Dial(idx),
                                        row,
                                        format!("Call {}", model::format_number(&p.number)),
                                        self.a11y_focused(id),
                                    ));
                                    let sid = A11Y_SMS_BASE + idx as u64;
                                    out.push(a11y_button(
                                        sid,
                                        Hit::Sms(idx),
                                        sms.translate(0, dy),
                                        format!("Message {}", model::format_number(&p.number)),
                                        self.a11y_focused(sid),
                                    ));
                                }
                            }
                            views::DetailItem::Email { idx, y, h: rh } => {
                                if let Some(email) = c.emails.get(idx) {
                                    let text = if email.label.trim().is_empty() {
                                        email.address.clone()
                                    } else {
                                        format!("{} · {}", email.label, email.address)
                                    };
                                    out.push(a11y_static(
                                        A11Y_DETAIL_EMAIL_BASE + idx as u64,
                                        Hit::Detail,
                                        Rect::new(
                                            kit_ui::MARGIN,
                                            y + dy,
                                            w - kit_ui::MARGIN * 2,
                                            rh,
                                        ),
                                        text,
                                    ));
                                }
                            }
                            views::DetailItem::NoteCard { y, h: rh } => {
                                out.push(a11y_static(
                                    A11Y_DETAIL_NOTE_TEXT,
                                    Hit::Detail,
                                    Rect::new(kit_ui::MARGIN, y + dy, w - kit_ui::MARGIN * 2, rh),
                                    c.note.clone(),
                                ));
                            }
                        }
                    }
                }
                if !g.call.is_empty() {
                    if let Some(phone) = self.open_contact().and_then(|c| c.primary_phone()) {
                        let number = model::format_number(&phone.number);
                        out.push(a11y_button(
                            A11Y_CALL,
                            Hit::Call,
                            g.call,
                            format!("Call {number}"),
                            self.a11y_focused(A11Y_CALL),
                        ));
                        out.push(a11y_button(
                            A11Y_MESSAGE,
                            Hit::Message,
                            g.message,
                            format!("Message {number}"),
                            self.a11y_focused(A11Y_MESSAGE),
                        ));
                    }
                }
            }
            Screen::Form => {
                let g = self.form_geom(w, h);
                out.push(a11y_button(
                    A11Y_CANCEL,
                    Hit::Cancel,
                    g.back,
                    "Cancel".into(),
                    self.a11y_focused(A11Y_CANCEL),
                ));
                let dy = g.vp.y - self.scroll;
                let shift = |r: Rect| r.translate(kit_ui::MARGIN, dy);
                let (items, _) = self.form_items(w);
                for item in items {
                    match item {
                        views::FormItem::Name { card } => out.push(self.text_control(
                            A11Y_NAME,
                            Hit::Field(Focus::Name),
                            shift(card),
                            "Name".into(),
                            self.form.name.text.clone(),
                        )),
                        views::FormItem::Phone {
                            idx,
                            label,
                            number,
                            remove,
                            ..
                        } => {
                            if let Some(row) = self.form.phones.get(idx) {
                                let lid = A11Y_PHONE_LABEL_BASE + idx as u64;
                                out.push(self.text_control(
                                    lid,
                                    Hit::Field(Focus::PhoneLabel(idx)),
                                    shift(label),
                                    format!("Phone {} label", idx + 1),
                                    row.label.text.clone(),
                                ));
                                let nid = A11Y_PHONE_NUM_BASE + idx as u64;
                                out.push(self.text_control(
                                    nid,
                                    Hit::Field(Focus::PhoneNum(idx)),
                                    shift(number),
                                    format!("Phone {} number", idx + 1),
                                    row.number.text.clone(),
                                ));
                                let rid = A11Y_REMOVE_PHONE_BASE + idx as u64;
                                out.push(a11y_button(
                                    rid,
                                    Hit::RemovePhone(idx),
                                    Self::touch48(shift(remove)),
                                    format!("Remove phone {}", idx + 1),
                                    self.a11y_focused(rid),
                                ));
                            }
                        }
                        views::FormItem::AddPhone { rect } => out.push(a11y_button(
                            A11Y_ADD_PHONE,
                            Hit::AddPhone,
                            shift(rect),
                            "Add phone".into(),
                            self.a11y_focused(A11Y_ADD_PHONE),
                        )),
                        views::FormItem::Email {
                            idx,
                            label,
                            address,
                            remove,
                            ..
                        } => {
                            if let Some(row) = self.form.emails.get(idx) {
                                let lid = A11Y_EMAIL_LABEL_BASE + idx as u64;
                                out.push(self.text_control(
                                    lid,
                                    Hit::Field(Focus::EmailLabel(idx)),
                                    shift(label),
                                    format!("Email {} label", idx + 1),
                                    row.label.text.clone(),
                                ));
                                let aid = A11Y_EMAIL_ADDR_BASE + idx as u64;
                                out.push(self.text_control(
                                    aid,
                                    Hit::Field(Focus::EmailAddr(idx)),
                                    shift(address),
                                    format!("Email {} address", idx + 1),
                                    row.address.text.clone(),
                                ));
                                let rid = A11Y_REMOVE_EMAIL_BASE + idx as u64;
                                out.push(a11y_button(
                                    rid,
                                    Hit::RemoveEmail(idx),
                                    Self::touch48(shift(remove)),
                                    format!("Remove email {}", idx + 1),
                                    self.a11y_focused(rid),
                                ));
                            }
                        }
                        views::FormItem::AddEmail { rect } => out.push(a11y_button(
                            A11Y_ADD_EMAIL,
                            Hit::AddEmail,
                            shift(rect),
                            "Add email".into(),
                            self.a11y_focused(A11Y_ADD_EMAIL),
                        )),
                        views::FormItem::Note { card } => out.push(self.text_control(
                            A11Y_NOTE,
                            Hit::Field(Focus::Note),
                            shift(card),
                            "Note".into(),
                            self.form.note.text.clone(),
                        )),
                        views::FormItem::Label(label, y) => {
                            let id = match label {
                                "Phones" => A11Y_FORM_PHONES_LABEL,
                                "Emails" => A11Y_FORM_EMAILS_LABEL,
                                "Note" => A11Y_FORM_NOTE_LABEL,
                                _ => 0,
                            };
                            if id != 0 {
                                out.push(a11y_static(
                                    id,
                                    Hit::Form,
                                    Rect::new(
                                        kit_ui::MARGIN + 4,
                                        y + dy,
                                        w - kit_ui::MARGIN * 2 - 4,
                                        26,
                                    ),
                                    label.into(),
                                ));
                            }
                        }
                    }
                }
                if self.form_error {
                    let bar = views::save_bar(w, h);
                    out.push(a11y_static(
                        A11Y_FORM_ERROR,
                        Hit::Form,
                        Rect::new(kit_ui::MARGIN, bar.y - 26, w - kit_ui::MARGIN * 2, 22),
                        "Add a name or a phone number".into(),
                    ));
                }
                out.push(a11y_button(
                    A11Y_SAVE,
                    Hit::Save,
                    views::save_bar(w, h),
                    "Save contact".into(),
                    self.a11y_focused(A11Y_SAVE),
                ));
            }
        }
        out
    }

    fn sync_a11y_focus(&mut self) {
        let ids = self
            .a11y_controls()
            .into_iter()
            .filter(|c| c.actions.contains(&AccessibleAction::Focus))
            .map(|c| c.id);
        self.focus_order.set_ids(ids);
        if let Some(id) = focus_a11y_id(self.focus) {
            let _ = self.focus_order.focus(id);
        }
    }

    fn focused_a11y_control(&self) -> Option<A11yCtl> {
        let id = self.focus_order.focused()?;
        self.a11y_controls().into_iter().find(|c| c.id == id)
    }

    fn focus_text_state(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            Hit::Search => self.set_focus(Focus::Search, ti),
            Hit::Field(f) => self.set_focus(f, ti),
            _ => self.defocus(ti),
        }
    }

    fn a11y_hit_scrollable(hit: Hit) -> bool {
        matches!(
            hit,
            Hit::Row(_)
                | Hit::DialRow(_)
                | Hit::Dial(_)
                | Hit::Sms(_)
                | Hit::Field(_)
                | Hit::AddPhone
                | Hit::AddEmail
                | Hit::RemovePhone(_)
                | Hit::RemoveEmail(_)
        )
    }

    fn ensure_a11y_focus_visible(&mut self) {
        let Some(control) = self.focused_a11y_control() else {
            return;
        };
        if !Self::a11y_hit_scrollable(control.hit) {
            return;
        }
        let (w, h) = self.vp;
        let vp = match self.screen {
            Screen::List => self.list_geom(w, h).vp,
            Screen::Detail => self.detail_geom(w, h).vp,
            Screen::Form => self.form_geom(w, h).vp,
        };
        let mut scroll = self.scroll;
        if control.rect.y < vp.y {
            scroll -= vp.y - control.rect.y + 8;
        } else if control.rect.bottom() > vp.bottom() {
            scroll += control.rect.bottom() - vp.bottom() + 8;
        }
        self.scroll = scroll.clamp(0, self.max_scroll(w, h));
    }

    fn move_a11y_focus(&mut self, reverse: bool, ti: &TextInputCtl) -> bool {
        self.sync_a11y_focus();
        let ids: Vec<u64> = self
            .a11y_controls()
            .into_iter()
            .filter(|c| c.actions.contains(&AccessibleAction::Focus))
            .map(|c| c.id)
            .collect();
        if ids.is_empty() {
            return false;
        }
        let id = if !self.keyboard_focus_visible {
            if self.focus != Focus::None {
                self.focus_order.next(reverse).expect("focus ids")
            } else {
                let id = if reverse {
                    *ids.last().expect("focus ids")
                } else {
                    ids[0]
                };
                let _ = self.focus_order.focus(id);
                id
            }
        } else {
            self.focus_order.next(reverse).expect("focus ids")
        };
        self.keyboard_focus_visible = true;
        if let Some(control) = self.a11y_controls().into_iter().find(|c| c.id == id) {
            self.focus_text_state(control.hit, ti);
        }
        self.ensure_a11y_focus_visible();
        true
    }

    fn activate_a11y_control(&mut self, control: A11yCtl, ti: &TextInputCtl) {
        let previous_screen = self.screen;
        let _ = self.focus_order.focus(control.id);
        self.keyboard_focus_visible = true;
        self.focus_text_state(control.hit, ti);
        self.dispatch(control.hit, ti);
        let target_survives = self.a11y_controls().iter().any(|c| c.id == control.id);
        self.sync_a11y_focus();
        if previous_screen != self.screen || !target_survives {
            if let Some(first) = self.a11y_controls().first().cloned() {
                let _ = self.focus_order.focus(first.id);
                self.focus_text_state(first.hit, ti);
            }
        }
        self.ensure_a11y_focus_visible();
    }

    fn activate_a11y_focus(&mut self, ti: &TextInputCtl) -> bool {
        if !self.keyboard_focus_visible {
            return false;
        }
        self.sync_a11y_focus();
        let Some(control) = self.focused_a11y_control() else {
            return false;
        };
        self.activate_a11y_control(control, ti);
        true
    }

    fn buffer_for_focus(&mut self, f: Focus) -> Option<&mut TextBuf> {
        match f {
            Focus::None => None,
            Focus::Search => Some(&mut self.search),
            Focus::Name => Some(&mut self.form.name),
            Focus::PhoneLabel(i) => self.form.phones.get_mut(i).map(|p| &mut p.label),
            Focus::PhoneNum(i) => self.form.phones.get_mut(i).map(|p| &mut p.number),
            Focus::EmailLabel(i) => self.form.emails.get_mut(i).map(|e| &mut e.label),
            Focus::EmailAddr(i) => self.form.emails.get_mut(i).map(|e| &mut e.address),
            Focus::Note => Some(&mut self.form.note),
        }
    }

    fn draw_a11y_focus_ring(&self, canvas: &mut Canvas, theme: &Theme) {
        if !self.keyboard_focus_visible {
            return;
        }
        let Some(control) = self.focused_a11y_control() else {
            return;
        };
        let r = control.rect;
        if r.is_empty() {
            return;
        }
        let clip = if Self::a11y_hit_scrollable(control.hit) {
            let (w, h) = self.vp;
            Some(self.viewport(w, h))
        } else {
            None
        };
        let w = 3;
        for edge in [
            Rect::new(r.x, r.y, r.w, w),
            Rect::new(r.x, r.bottom() - w, r.w, w),
            Rect::new(r.x, r.y, w, r.h),
            Rect::new(r.right() - w, r.y, w, r.h),
        ] {
            let visible = clip.and_then(|c| edge.intersect(c)).unwrap_or(edge);
            if !visible.is_empty() {
                canvas.fill_rect(visible, theme.accent);
            }
        }
    }
}

// ===========================================================================
// AppState
// ===========================================================================

impl AppState for ContactsApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::CONTACTS
    }
    fn title(&self) -> &'static str {
        "Contacts"
    }

    fn handle_event(&mut self, event: AppEvent, ti: &TextInputCtl) -> AppFrame {
        let (w, h) = self.vp;
        self.scroll = self.scroll.clamp(0, self.max_scroll(w, h));
        let mut dirty = false;

        match event {
            AppEvent::Back => {
                if self.system_back(ti) {
                    dirty = true;
                } else {
                    self.minimize_pending = true;
                }
            }
            AppEvent::TouchDown { id, pos } => {
                self.delete_armed = false;
                self.keyboard_focus_visible = false;
                self.pressed = self.hit_at(pos);
                let vp = self.viewport(w, h);
                if vp.contains(pos) {
                    self.drag = Some(Drag {
                        id,
                        start_y: pos.y,
                        start_scroll: self.scroll,
                        moved: false,
                    });
                }
                dirty = true;
            }
            AppEvent::TouchMove { id, pos } => {
                if let Some(d) = self.drag {
                    if d.id == id {
                        let delta = d.start_y - pos.y;
                        if !d.moved && delta.abs() > DRAG_SLOP {
                            if let Some(d) = self.drag.as_mut() {
                                d.moved = true;
                            }
                            self.pressed = None;
                        }
                        if self.drag.as_ref().is_some_and(|d| d.moved) {
                            self.scroll = (d.start_scroll + delta).clamp(0, self.max_scroll(w, h));
                            dirty = true;
                        }
                    }
                }
            }
            AppEvent::TouchUp { id, pos } => {
                let moved = self.drag.take().is_some_and(|d| d.id == id && d.moved);
                let hit = self.pressed.take();
                if !moved {
                    if let Some(hit) = hit {
                        if self.hit_at(pos) == Some(hit) {
                            self.dispatch(hit, ti);
                        }
                    } else if self.focus != Focus::None {
                        // Tap on blank area defocuses the field.
                        self.defocus(ti);
                    }
                }
                dirty = true;
            }
            AppEvent::TouchCancel { id, .. } => {
                if self.drag.is_some_and(|d| d.id == id) {
                    self.drag = None;
                }
                self.pressed = None;
                dirty = true;
            }
            AppEvent::Key { keysym, utf8 } => {
                if matches!(keysym, 0xFF09 | 0xFE20) {
                    self.move_a11y_focus(keysym == 0xFE20, ti);
                } else if self.focus == Focus::None && matches!(keysym, 0xFF0D | 0xFF8D | 0x20) {
                    self.activate_a11y_focus(ti);
                } else if keysym == 0xFF1B {
                    // Escape: leave the form or defocus.
                    match self.screen {
                        Screen::Form => self.cancel_form(ti),
                        _ => self.defocus(ti),
                    }
                } else {
                    self.key(keysym, utf8.as_deref(), ti);
                }
                dirty = true;
            }
            AppEvent::TextCommit(s) => {
                dirty = self.text_commit(&s, ti);
            }
            AppEvent::TextBackspace(n) => {
                dirty = self.text_backspace(n, ti);
            }
            AppEvent::PointerMove { .. } | AppEvent::PointerButton { .. } => {
                // Hover/non-primary buttons: no action (touch-first app).
            }
            AppEvent::Scroll { dy, .. } => {
                // Wheel/trackpad: positive dy scrolls content down per the
                // kit contract → decrease the scroll offset.
                self.scroll = (self.scroll - dy.round() as i32).clamp(0, self.max_scroll(w, h));
                dirty = true;
            }
            AppEvent::Tick(_) => {
                // Wall-clock intro needs no tick; keep dirty=false so the
                // loop doesn't spin. (animating is never set.)
            }
        }

        self.frame(dirty)
    }

    fn accessibility_snapshot(&self) -> Option<AccessibilitySnapshot> {
        if self.vp.0 <= 0 || self.vp.1 <= 0 {
            return None;
        }
        let controls = self.a11y_controls();
        if controls.is_empty() {
            return None;
        }
        let mut nodes = vec![
            AccessibleNode {
                id: A11Y_ROOT,
                parent: None,
                role: AccessibleRole::Window,
                name: self.title().into(),
                value: None,
                bounds: Rect::new(0, 0, self.vp.0, self.vp.1),
                state: AccessibleState {
                    enabled: true,
                    ..AccessibleState::default()
                },
                actions: Vec::new(),
            },
            AccessibleNode {
                id: A11Y_CONTENT,
                parent: Some(A11Y_ROOT),
                role: AccessibleRole::Group,
                name: match self.screen {
                    Screen::List => "Contact list",
                    Screen::Detail => "Contact detail",
                    Screen::Form => {
                        if self.editing_id.is_some() {
                            "Edit contact"
                        } else {
                            "New contact"
                        }
                    }
                }
                .into(),
                value: None,
                bounds: Rect::new(0, 0, self.vp.0, self.vp.1),
                state: AccessibleState {
                    enabled: true,
                    ..AccessibleState::default()
                },
                actions: Vec::new(),
            },
        ];
        nodes.extend(controls.into_iter().map(|control| AccessibleNode {
            id: control.id,
            parent: Some(A11Y_CONTENT),
            role: control.role,
            name: control.name,
            value: control.value,
            bounds: control.rect,
            state: AccessibleState {
                enabled: true,
                focused: control.focused,
                selected: false,
                checked: control.checked,
                expanded: None,
            },
            actions: control.actions,
        }));
        let snapshot = AccessibilitySnapshot {
            root: A11Y_ROOT,
            nodes,
        };
        snapshot.validate().ok()?;
        Some(snapshot)
    }

    fn handle_accessibility_request(
        &mut self,
        request: AccessibleActionRequest,
        ti: &TextInputCtl,
    ) -> AppFrame {
        self.sync_a11y_focus();
        let Some(control) = self
            .a11y_controls()
            .into_iter()
            .find(|c| c.id == request.target_node)
        else {
            return AppFrame::default();
        };
        if !control.actions.contains(&request.action) {
            return AppFrame::default();
        }
        let handled = match request.action {
            AccessibleAction::Focus => {
                let _ = self.focus_order.focus(control.id);
                self.keyboard_focus_visible = true;
                self.focus_text_state(control.hit, ti);
                self.ensure_a11y_focus_visible();
                true
            }
            AccessibleAction::Activate | AccessibleAction::Toggle => {
                self.activate_a11y_control(control, ti);
                true
            }
            AccessibleAction::SetValue => {
                let focus = match control.hit {
                    Hit::Search => Focus::Search,
                    Hit::Field(f) => f,
                    _ => return AppFrame::default(),
                };
                let Some(value) = request.value else {
                    return AppFrame::default();
                };
                self.set_focus(focus, ti);
                if let Some(buf) = self.buffer_for_focus(focus) {
                    buf.set(&value);
                    ti.set_surrounding(buf.as_str(), buf.cursor);
                }
                if focus == Focus::Search {
                    self.scroll = 0;
                }
                let _ = self.focus_order.focus(control.id);
                self.keyboard_focus_visible = true;
                true
            }
            _ => false,
        };
        self.frame(handled)
    }

    fn take_minimize_request(&mut self) -> bool {
        std::mem::take(&mut self.minimize_pending)
    }

    fn render(&mut self, canvas: &mut Canvas, theme: &Theme) {
        let size = canvas.size();
        let (w, h) = (size.w, size.h);
        self.vp = (w, h);
        self.scroll = self.scroll.clamp(0, self.max_scroll(w, h));

        match self.screen {
            Screen::List => self.render_list(canvas, theme, w, h),
            Screen::Detail => self.render_detail(canvas, theme, w, h),
            Screen::Form => self.render_form(canvas, theme, w, h),
        }
        self.sync_a11y_focus();
        self.draw_a11y_focus_ring(canvas, theme);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Headless modes run before the Wayland app: `--cli <cmd>` for the text
    // CLI, `--mcp` for the stdio MCP server. Both share store.rs.
    if args.iter().any(|a| a == "--mcp") {
        headless::mcp_serve();
    }
    if let Some(i) = args.iter().position(|a| a == "--cli") {
        std::process::exit(headless::run_cli(&args[i + 1..]));
    }
    rabbiz_app_kit::run_app(ContactsApp::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_argv_builds_hand_off_args() {
        let (prog, args) = ContactsApp::peer_argv("rabbiz-dialer", "--dial", " 081-234-5678 ");
        assert_eq!(prog, "rabbiz-dialer");
        assert_eq!(args, vec!["--dial".to_string(), "081-234-5678".to_string()]);

        let (prog, args) = ContactsApp::peer_argv("rabbiz-sms", "--to", "+66 81 234 5678");
        assert_eq!(prog, "rabbiz-sms");
        assert_eq!(
            args,
            vec!["--to".to_string(), "+66 81 234 5678".to_string()]
        );
    }

    #[test]
    fn search_clear_has_a_48px_touch_target_without_expanding_the_search_field() {
        let mut h = rabbiz_app_kit::TestHarness::new(ContactsApp::new());
        h.state_mut().search.set("rabbiz");
        let search = h.state().list_geom(720, 1600).search;
        let clear_target_left = search.right() - 55;

        assert_eq!(search.h, 56);
        assert_eq!(
            h.state()
                .hit_at(rabbiz_app_kit::Point::new(clear_target_left, search.y + 5,)),
            Some(Hit::SearchClear)
        );
        assert_eq!(
            h.state().hit_at(rabbiz_app_kit::Point::new(
                clear_target_left + 47,
                search.y + 52,
            )),
            Some(Hit::SearchClear)
        );
        assert_eq!(
            h.state().hit_at(rabbiz_app_kit::Point::new(
                clear_target_left - 1,
                search.y + search.h / 2,
            )),
            Some(Hit::Search)
        );
    }

    #[test]
    fn phone_remove_44px_visual_button_has_48px_hit_slop() {
        let mut h = rabbiz_app_kit::TestHarness::new(ContactsApp::new());
        h.state_mut().screen = Screen::Form;
        let geom = h.state().form_geom(720, 1600);
        let (items, _) = h.state().form_items(720);
        let remove = items
            .iter()
            .find_map(|item| match item {
                views::FormItem::Phone { remove, .. } => Some(*remove),
                _ => None,
            })
            .expect("default phone row has a remove button");

        // Test the added two-pixel slop outside the 44×44 visual control.
        let pos = rabbiz_app_kit::Point::new(
            rabbiz_app_kit::ui::MARGIN + remove.x - 2,
            geom.vp.y + remove.y - 2,
        );
        assert_eq!(h.state().hit_at(pos), Some(Hit::RemovePhone(0)));
    }

    #[test]
    fn touch_cancel_clears_drag_and_press() {
        let mut h = rabbiz_app_kit::TestHarness::new(ContactsApp::new());
        let pos = rabbiz_app_kit::Point::new(360, 500);
        h.send(AppEvent::TouchDown { id: 6, pos });
        h.state_mut().drag = Some(Drag {
            id: 6,
            start_y: pos.y,
            start_scroll: 0,
            moved: true,
        });
        h.state_mut().pressed = Some(Hit::Fab);

        assert!(h.cancel_touch(6).is_some());
        assert!(h.state().drag.is_none());
        assert_eq!(h.state().pressed, None);
    }

    /// Drives the app through list/detail/form and saves PNGs (the
    /// before/after evidence contract). `XDG_DATA_HOME` is pointed at a
    /// fresh temp dir so the deterministic demo seed loads and nothing in
    /// the real store is touched; no other test in this binary reads the
    /// env var, so mutating it here is safe.
    #[test]
    fn renders_main_screens_to_png() {
        let dir =
            std::env::temp_dir().join(format!("rabbiz-contacts-shots-{}", std::process::id()));
        std::env::set_var("XDG_DATA_HOME", &dir);
        let shots = std::path::PathBuf::from("/tmp/rabbiz-shots");
        let _ = std::fs::create_dir_all(&shots);

        let mut h = rabbiz_app_kit::TestHarness::new(ContactsApp::new());
        assert_eq!(h.state().contacts.len(), 8, "expected demo seed");
        // Skip the wall-clock intro stagger for deterministic shots.
        h.state_mut().intro_start = Instant::now() - std::time::Duration::from_secs(10);

        h.save_png(&shots.join("contacts-after-list.png"))
            .expect("save list shot");

        let id = h.state().contacts[0].id.clone();
        h.state_mut().open_id = id;
        h.state_mut().screen = Screen::Detail;
        h.save_png(&shots.join("contacts-after-detail.png"))
            .expect("save detail shot");

        let ct = h.state().contacts[0].clone();
        h.state_mut().form = Form::from_contact(&ct);
        h.state_mut().editing_id = Some(ct.id.clone());
        h.state_mut().screen = Screen::Form;
        h.save_png(&shots.join("contacts-after-form.png"))
            .expect("save form shot");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn accessibility_test_app() -> ContactsApp {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
        let mut contacts = model::demo_seed(1_700_000_000);
        model::sort_contacts(&mut contacts);
        let dir = std::env::temp_dir().join(format!(
            "rabbiz-contacts-a11y-test-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        ContactsApp {
            dir,
            contacts,
            screen: Screen::List,
            search: TextBuf::new(),
            search_focus: false,
            open_id: String::new(),
            delete_armed: false,
            form: Form::blank(),
            editing_id: None,
            focus: Focus::None,
            form_error: false,
            pressed: None,
            drag: None,
            scroll: 0,
            vp: (720, 1600),
            intro_start: Instant::now() - std::time::Duration::from_secs(10),
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
        }
    }

    fn accessibility_harness() -> rabbiz_app_kit::TestHarness<ContactsApp> {
        rabbiz_app_kit::TestHarness::new(accessibility_test_app())
    }

    fn focused_a11y_node(snapshot: &AccessibilitySnapshot) -> Option<&AccessibleNode> {
        snapshot.nodes.iter().find(|node| node.state.focused)
    }

    fn a11y_node(snapshot: &AccessibilitySnapshot, id: u64) -> &AccessibleNode {
        snapshot
            .nodes
            .iter()
            .find(|node| node.id == id)
            .expect("accessibility node")
    }

    #[test]
    fn accessibility_list_tree_is_valid_labeled_and_uses_list_geometry() {
        let mut h = accessibility_harness();
        let _ = h.render();
        let snapshot = h.accessibility_snapshot().expect("list snapshot");
        assert_eq!(snapshot.validate(), Ok(()));
        assert!(snapshot
            .nodes
            .iter()
            .all(|node| { node.actions.is_empty() || !node.name.trim().is_empty() }));

        let g = h.state().list_geom(720, 1600);
        let search = a11y_node(&snapshot, A11Y_SEARCH);
        assert_eq!(search.role, AccessibleRole::TextField);
        assert_eq!(search.name, "Search contacts");
        assert_eq!(search.bounds, g.search);
        assert!(search.actions.contains(&AccessibleAction::SetValue));
        assert_eq!(search.parent, Some(A11Y_CONTENT));

        let first_ci = h.state().filtered()[0];
        let row_rect = Rect::new(g.vp.x, g.vp.y, g.vp.w, views::ROW_H);
        let row = a11y_node(&snapshot, hit_a11y_id(Hit::Row(first_ci)).expect("row id"));
        assert_eq!(row.bounds, row_rect);
        assert!(row.name.starts_with("Contact "));
        let dial = a11y_node(
            &snapshot,
            hit_a11y_id(Hit::DialRow(first_ci)).expect("dial row id"),
        );
        assert_eq!(dial.bounds, views::row_call_button(row_rect));
        assert!(dial.name.starts_with("Dial "));

        assert!(!snapshot.nodes.iter().any(|node| node.id == A11Y_EDIT));
        assert!(!snapshot.nodes.iter().any(|node| node.id == A11Y_SAVE));
    }

    #[test]
    fn accessibility_detail_tree_uses_detail_geometry_and_exposes_delete_confirmation() {
        let mut h = accessibility_harness();
        let mut contact = h.state().contacts[0].clone();
        contact.emails.push(model::Email {
            label: "home".into(),
            address: "mom@example.com".into(),
        });
        contact.note = "Call after dinner".into();
        let id = contact.id.clone();
        h.state_mut().contacts[0] = contact;
        h.state_mut().open_id = id;
        h.state_mut().screen = Screen::Detail;
        let _ = h.render();
        let snapshot = h.accessibility_snapshot().expect("detail snapshot");
        assert_eq!(snapshot.validate(), Ok(()));

        let g = h.state().detail_geom(720, 1600);
        assert_eq!(a11y_node(&snapshot, A11Y_BACK).bounds, g.back);
        assert_eq!(a11y_node(&snapshot, A11Y_EDIT).bounds, g.edit);
        assert_eq!(a11y_node(&snapshot, A11Y_DELETE).bounds, g.del);
        assert_eq!(a11y_node(&snapshot, A11Y_DELETE).name, "Delete contact");
        assert_eq!(a11y_node(&snapshot, A11Y_CALL).bounds, g.call);
        assert_eq!(a11y_node(&snapshot, A11Y_MESSAGE).bounds, g.message);
        assert_eq!(
            a11y_node(&snapshot, A11Y_FAV_TOGGLE).role,
            AccessibleRole::Checkbox
        );
        assert_eq!(
            a11y_node(&snapshot, A11Y_DETAIL_HEADER).role,
            AccessibleRole::StaticText
        );
        assert!(a11y_node(&snapshot, A11Y_DETAIL_HEADER)
            .name
            .contains(&h.state().contacts[0].name));
        assert_eq!(
            a11y_node(&snapshot, A11Y_DETAIL_EMAIL_BASE).name,
            "home · mom@example.com"
        );
        assert_eq!(
            a11y_node(&snapshot, A11Y_DETAIL_NOTE_TEXT).name,
            "Call after dinner"
        );

        let (items, _) = h.state().detail_items(720);
        let (idx, y, rh) = items
            .iter()
            .find_map(|item| match item {
                views::DetailItem::Phone { idx, y, h, .. } => Some((*idx, *y, *h)),
                _ => None,
            })
            .expect("seed contact has a phone row");
        let expected = Rect::new(
            kit_ui::MARGIN,
            y + g.vp.y - h.state().scroll,
            720 - kit_ui::MARGIN * 2,
            rh,
        );
        assert_eq!(
            a11y_node(&snapshot, A11Y_DIAL_BASE + idx as u64).bounds,
            expected
        );

        h.state_mut().delete_armed = true;
        let armed = h.accessibility_snapshot().expect("armed detail snapshot");
        assert_eq!(armed.validate(), Ok(()));
        assert_eq!(a11y_node(&armed, A11Y_DELETE).name, "Confirm delete");
    }

    #[test]
    fn accessibility_form_tree_is_valid_and_uses_scrolled_form_geometry() {
        let mut h = accessibility_harness();
        h.state_mut().screen = Screen::Form;
        for _ in 0..10 {
            h.state_mut().form.phones.push(PhoneRow {
                label: TextBuf::new(),
                number: TextBuf::new(),
            });
        }
        h.state_mut().scroll = 12;
        h.state_mut().form_error = true;
        let _ = h.render();
        assert_eq!(h.state().scroll, 12);
        let snapshot = h.accessibility_snapshot().expect("form snapshot");
        assert_eq!(snapshot.validate(), Ok(()));
        assert!(snapshot.nodes.iter().any(|node| node.id == A11Y_NAME));
        assert!(snapshot.nodes.iter().any(|node| node.id == A11Y_ADD_PHONE));
        assert!(snapshot.nodes.iter().any(|node| node.id == A11Y_SAVE));

        let g = h.state().form_geom(720, 1600);
        let dy = g.vp.y - h.state().scroll;
        let (items, _) = h.state().form_items(720);
        let name_card = items
            .iter()
            .find_map(|item| match item {
                views::FormItem::Name { card } => Some(*card),
                _ => None,
            })
            .expect("name card");
        assert_eq!(
            a11y_node(&snapshot, A11Y_NAME).bounds,
            name_card.translate(kit_ui::MARGIN, dy)
        );
        assert_eq!(
            a11y_node(&snapshot, A11Y_SAVE).bounds,
            views::save_bar(720, 1600)
        );
        assert_eq!(
            a11y_node(&snapshot, A11Y_FORM_ERROR).name,
            "Add a name or a phone number"
        );
        assert_eq!(
            a11y_node(&snapshot, A11Y_NAME).role,
            AccessibleRole::TextField
        );
    }

    #[test]
    fn accessibility_tab_shift_tab_moves_focus_and_draws_visible_ring() {
        let mut h = accessibility_harness();
        let _ = h.render();
        h.key(0xff09, None);
        let snapshot = h.accessibility_snapshot().expect("first tab snapshot");
        assert_eq!(
            focused_a11y_node(&snapshot).map(|node| node.id),
            Some(A11Y_SEARCH)
        );
        assert_eq!(h.state().focus, Focus::Search);
        assert!(h.ime_active());

        let second_id = h
            .state()
            .a11y_controls()
            .into_iter()
            .filter(|control| control.actions.contains(&AccessibleAction::Focus))
            .nth(1)
            .expect("second focusable control")
            .id;
        h.key(0xff09, None);
        let snapshot = h.accessibility_snapshot().expect("second tab snapshot");
        let focused = focused_a11y_node(&snapshot)
            .expect("focused control")
            .clone();
        assert_eq!(focused.id, second_id);
        assert_ne!(focused.id, A11Y_SEARCH);
        assert_eq!(h.state().focus, Focus::None);
        assert!(h.state().keyboard_focus_visible);

        let accent = h.theme().accent;
        let px = h.render();
        let x = (focused.bounds.x + 1).clamp(0, px.size.w - 1);
        let y = (focused.bounds.y + 1).clamp(0, px.size.h - 1);
        let at = ((y * px.size.w + x) * 4) as usize;
        assert_eq!(&px.data[at..at + 3], &accent[..3]);

        h.key(0xfe20, None);
        let snapshot = h.accessibility_snapshot().expect("shift-tab snapshot");
        assert_eq!(
            focused_a11y_node(&snapshot).map(|node| node.id),
            Some(A11Y_SEARCH)
        );
    }

    #[test]
    fn accessibility_enter_and_space_activate_focused_controls_across_screens() {
        let mut h = accessibility_harness();
        let id = h.state().contacts[0].id.clone();
        h.state_mut().open_id = id;
        h.state_mut().screen = Screen::Detail;
        let _ = h.render();
        assert!(h.state_mut().focus_order.focus(A11Y_EDIT));
        h.state_mut().keyboard_focus_visible = true;

        h.key(0x20, Some(" "));
        assert_eq!(h.state().screen, Screen::Form);
        let snapshot = h.accessibility_snapshot().expect("form focus snapshot");
        assert_eq!(
            focused_a11y_node(&snapshot).map(|node| node.id),
            Some(A11Y_CANCEL)
        );

        h.key(0xff0d, None);
        assert_eq!(h.state().screen, Screen::Detail);
        let snapshot = h.accessibility_snapshot().expect("detail focus snapshot");
        assert_eq!(
            focused_a11y_node(&snapshot).map(|node| node.id),
            Some(A11Y_BACK)
        );
    }

    #[test]
    fn accessibility_reverse_traversal_scrolls_focused_form_control_into_view() {
        let mut h = accessibility_harness();
        h.state_mut().screen = Screen::Form;
        for _ in 0..10 {
            h.state_mut().form.phones.push(PhoneRow {
                label: TextBuf::new(),
                number: TextBuf::new(),
            });
        }
        let _ = h.render();
        h.key(0xfe20, None);
        h.key(0xfe20, None);
        let snapshot = h.accessibility_snapshot().expect("reverse focus snapshot");
        let focused = focused_a11y_node(&snapshot).expect("focused control");
        assert_eq!(focused.id, A11Y_NOTE);
        assert!(h.state().scroll > 0);
        let vp = h.state().form_geom(720, 1600).vp;
        assert!(focused.bounds.y >= vp.y);
        assert!(focused.bounds.bottom() <= vp.bottom());
    }

    #[test]
    fn accessibility_actions_route_set_value_add_row_and_reject_inactive_nodes() {
        let mut h = accessibility_harness();
        h.state_mut().screen = Screen::Form;
        let _ = h.render();
        let ti = TextInputCtl::headless();

        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_NAME,
                action: AccessibleAction::SetValue,
                value: Some("Ada Lovelace".into()),
            },
            &ti,
        );
        assert!(frame.dirty);
        assert_eq!(h.state().form.name.text, "Ada Lovelace");
        assert_eq!(h.state().focus, Focus::Name);
        assert!(ti.is_active());

        let before = h.state().form.phones.len();
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_ADD_PHONE,
                action: AccessibleAction::Activate,
                value: None,
            },
            &ti,
        );
        assert!(frame.dirty);
        assert_eq!(h.state().form.phones.len(), before + 1);

        let screen_before = h.state().screen;
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_EDIT,
                action: AccessibleAction::Activate,
                value: None,
            },
            &ti,
        );
        assert!(!frame.dirty);
        assert_eq!(h.state().screen, screen_before);
    }

    #[test]
    fn accessibility_set_value_updates_search_and_the_visible_result_tree() {
        let mut h = accessibility_harness();
        let _ = h.render();
        let ti = TextInputCtl::headless();
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_SEARCH,
                action: AccessibleAction::SetValue,
                value: Some("mom".into()),
            },
            &ti,
        );
        assert!(frame.dirty);
        assert_eq!(h.state().search.text, "mom");
        assert_eq!(h.state().focus, Focus::Search);
        assert_eq!(h.state().filtered().len(), 1);

        let snapshot = h.accessibility_snapshot().expect("filtered snapshot");
        assert_eq!(snapshot.validate(), Ok(()));
        assert_eq!(
            a11y_node(&snapshot, A11Y_SEARCH).value.as_deref(),
            Some("mom")
        );
        assert!(snapshot
            .nodes
            .iter()
            .any(|node| node.id == A11Y_SEARCH_CLEAR));
        assert!(!snapshot.nodes.iter().any(|node| node.id == A11Y_FAB));
        let rows = snapshot
            .nodes
            .iter()
            .filter(|node| (A11Y_ROW_BASE..A11Y_DIAL_ROW_BASE).contains(&node.id))
            .count();
        assert_eq!(rows, 1);
    }

    #[test]
    fn accessibility_keyboard_mode_does_not_change_touch_dispatch() {
        let mut h = accessibility_harness();
        let _ = h.render();
        h.key(0xff09, None);
        assert!(h.state().keyboard_focus_visible);

        let g = h.state().list_geom(720, 1600);
        h.tap(rabbiz_app_kit::Point::new(
            g.search.x + g.search.w / 2,
            g.search.y + g.search.h / 2,
        ));
        assert_eq!(h.state().focus, Focus::Search);
        assert!(!h.state().keyboard_focus_visible);
        h.state_mut().defocus(&TextInputCtl::headless());

        let first_ci = h.state().filtered()[0];
        let row = Rect::new(g.vp.x, g.vp.y, g.vp.w, views::ROW_H);
        h.tap(rabbiz_app_kit::Point::new(row.x + 100, row.y + row.h / 2));
        assert_eq!(h.state().screen, Screen::Detail);
        assert_eq!(h.state().open_id, h.state().contacts[first_ci].id);
    }

    #[test]
    fn accessibility_delete_activation_preserves_two_step_confirmation() {
        let mut h = accessibility_harness();
        let id = h.state().contacts[0].id.clone();
        let before = h.state().contacts.len();
        h.state_mut().open_id = id;
        h.state_mut().screen = Screen::Detail;
        let _ = h.render();
        let ti = TextInputCtl::headless();
        let request = AccessibleActionRequest {
            target_node: A11Y_DELETE,
            action: AccessibleAction::Activate,
            value: None,
        };

        let frame = h
            .state_mut()
            .handle_accessibility_request(request.clone(), &ti);
        assert!(frame.dirty);
        assert!(h.state().delete_armed);
        assert_eq!(h.state().contacts.len(), before);
        let armed = h.accessibility_snapshot().expect("armed snapshot");
        assert_eq!(a11y_node(&armed, A11Y_DELETE).name, "Confirm delete");

        let frame = h.state_mut().handle_accessibility_request(request, &ti);
        assert!(frame.dirty);
        assert_eq!(h.state().contacts.len(), before - 1);
        assert_eq!(h.state().screen, Screen::List);
    }
}

#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn back_unwinds_focus_and_detail_then_minimizes() {
        let mut h = TestHarness::new(ContactsApp::new());
        h.state_mut().focus = Focus::Search;
        h.back();
        assert_eq!(h.state().focus, Focus::None);
        assert!(!h.minimize_requested());

        h.state_mut().screen = Screen::Detail;
        h.back();
        assert_eq!(h.state().screen, Screen::List);
        assert!(!h.minimize_requested());

        h.back();
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());
    }
}
