mod input;
mod render;

use std::path::PathBuf;
use std::time::Instant;

use de_design::motion::{bezier_eval, BEZIER_ENTER, STAGGER_MAX, STAGGER_MS};
use de_paint::fonts::font_system;
use rabbiz_app_kit::text::shape::Shaped;
use rabbiz_app_kit::text::{LabelStyle, TextWrap};
use rabbiz_app_kit::widgets::{FabSize, SearchPill, TopAppBar};
use rabbiz_app_kit::{
    ui, AccessibilitySnapshot, AccessibleAction, AccessibleActionRequest, AccessibleNode,
    AccessibleRole, AccessibleState, AppEvent, AppFrame, AppState, Canvas, FocusOrder, Point, Rect,
    ScrollView, Size, TextInputCtl, Theme,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose;

use crate::model::{matching_indices, now_unix, Note, TextBuf};
use crate::store as notes_store;
use render::caret_geometry;

/// Keep-style card height: title + 2-line preview + edited caption.
pub(super) const ROW_H: i32 = 112;
pub(super) const ROW_GAP: i32 = 4;
pub(super) const SEARCH_H: i32 = SearchPill::HEIGHT;
pub(super) const FAB_D: i32 = FabSize::Standard.px();
/// Title field metrics (borderless Keep-style editor, first line of body).
pub(super) const TITLE_SIZE: f32 = 30.0;
pub(super) const TITLE_LH: f32 = 38.0;
/// Vertical gap between the title block and the body block (content px).
pub(super) const TITLE_BODY_GAP: i32 = 14;
pub(super) const BODY_SIZE: f32 = 24.0;
pub(super) const BODY_LH: f32 = 32.0;
/// Stagger intro budget: STAGGER_MAX items x STAGGER_MS + settle tail.
pub(super) const INTRO_TOTAL_MS: f32 = 8.0 * STAGGER_MS as f32 + 200.0;
pub(super) const DRAG_SLOP: i32 = 10;
/// Estimated on-screen-keyboard height while a text field is focused.
/// `rabbiz-osk` is a bottom layer-shell surface: 5 rows x 62px + 40px strip
/// + gaps + 32px nav bar ≈ 407px; apps receive no layer-shell inset, so the
///   editor reserves this much bottom space whenever it owns text focus.
///   (A shared-kit `keyboard_inset` event would replace this guess.)
pub(super) const OSK_RESERVE: i32 = 430;

const A11Y_ROOT: u64 = 1;
const A11Y_SEARCH: u64 = 10;
const A11Y_CLEAR: u64 = 11;
const A11Y_NEW: u64 = 12;
const A11Y_LIST: u64 = 20;
const A11Y_BACK: u64 = 30;
const A11Y_DELETE: u64 = 31;
const A11Y_EDIT: u64 = 32;
const A11Y_NOTE_OFFSET: u64 = 0x4000_0000_0000_0000;

fn note_node_id(note_id: u64) -> u64 {
    let id = note_id.wrapping_add(A11Y_NOTE_OFFSET);
    if (A11Y_ROOT..=A11Y_EDIT).contains(&id) || id == A11Y_LIST {
        id.wrapping_add(100)
    } else {
        id
    }
}

fn accessible_node(
    id: u64,
    parent: u64,
    role: AccessibleRole,
    name: String,
    value: Option<String>,
    bounds: Rect,
    focused: bool,
    selected: bool,
    actions: Vec<AccessibleAction>,
) -> AccessibleNode {
    AccessibleNode {
        id,
        parent: Some(parent),
        role,
        name,
        value,
        bounds,
        state: AccessibleState {
            enabled: true,
            focused,
            selected,
            ..AccessibleState::default()
        },
        actions,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    List,
    Search,
    Editor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Back,
    Delete,
    New,
    Search,
    SearchClear,
    Row(u64), // note id
    EditField,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pending {
    None,
    OpenNote(u64),
    PlaceCursor,
    DefocusSearch,
}

/// Editor scroll drag (the list scrolls through `ScrollView` instead).
#[derive(Debug, Clone, Copy)]
pub(super) struct Drag {
    pub(super) id: i32,
    pub(super) start_y: i32,
    pub(super) start_scroll: i32,
    pub(super) moved: bool,
}

/// Layout shared by render (draw) and events (hit-test). Recomputed every
/// render from the live canvas size — never hardcode 720x1600.
#[derive(Debug, Clone, Copy)]
pub(super) struct Geom {
    pub(super) size: Size,
    pub(super) search: Rect,
    pub(super) list_vp: Rect,
    pub(super) fab: Rect,
    /// Editor chrome: back icon at left, delete at right (icon buttons).
    pub(super) bar: Rect,
    pub(super) back: Rect,
    pub(super) del: Rect,
    /// Editor scroll viewport (title + body content scrolls inside).
    pub(super) edit_vp: Rect,
    /// Text inset inside `edit_vp` — origin of the title/body content.
    pub(super) text_area: Rect,
}

pub struct NotesApp {
    pub(super) dir: PathBuf,
    pub(super) notes: Vec<Note>, // sorted updated-desc
    pub(super) focus: Focus,
    pub(super) search: TextBuf,
    pub(super) edit: TextBuf,
    pub(super) editing: Option<u64>, // note id — survives resorting
    pub(super) edit_gen: u64,
    /// Editor shaping split at the first newline: line 0 is the TITLE-size
    /// block, the rest is the body block — the Keep look over a single
    /// plain-text buffer (the title is still derived, never stored).
    pub(super) title_shaped: Option<Shaped>,
    pub(super) body_shaped: Option<Shaped>,
    pub(super) shaped_key: (u64, i32),
    pub(super) body_color: [u8; 4],
    pub(super) geom: Option<Geom>,
    /// List scroll physics (fling + rubber-band overscroll).
    pub(super) list_sv: ScrollView,
    /// Touch id that went down inside the list viewport.
    pub(super) list_touch: Option<i32>,
    /// Monotonic clock for ScrollView velocity timestamps.
    pub(super) t0: Instant,
    pub(super) edit_scroll: i32, // editor scroll, px
    pub(super) pressed: Option<Hit>,
    /// Editor scroll drag (list drags live in `list_sv`).
    pub(super) drag: Option<Drag>,
    pub(super) pending: Pending,
    pub(super) delete_armed: bool,
    pub(super) intro_ms: f32,
    /// Semantic Back reached the list root; consumed once by the runtime.
    pub(super) minimize_pending: bool,
    pub(super) focus_order: FocusOrder,
    pub(super) keyboard_focus_visible: bool,
    pub(super) editor_text_focused: bool,
}

impl NotesApp {
    pub fn new() -> Self {
        let dir = notes_store::data_dir();
        notes_store::migrate_legacy(&dir);
        let notes = notes_store::load_all(&dir);
        Self {
            dir,
            notes,
            focus: Focus::List,
            search: TextBuf::new(),
            edit: TextBuf::new(),
            editing: None,
            edit_gen: 0,
            title_shaped: None,
            body_shaped: None,
            shaped_key: (u64::MAX, -1),
            body_color: [0, 0, 0, 255],
            geom: None,
            list_sv: ScrollView::new(),
            list_touch: None,
            t0: Instant::now(),
            edit_scroll: 0,
            pressed: None,
            drag: None,
            pending: Pending::None,
            delete_armed: false,
            intro_ms: 0.0,
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
            editor_text_focused: false,
        }
    }

    pub(super) fn frame(&self, dirty: bool) -> AppFrame {
        AppFrame {
            dirty,
            animating: self.intro_ms < INTRO_TOTAL_MS || self.list_sv.is_animating(),
            quit: false,
        }
    }

    pub(super) fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    // -- persistence ---------------------------------------------------------

    /// Write the live edit buffer back into its note (title + updated +
    /// body), re-sort, and autosave. Called after every edit mutation.
    pub(super) fn sync_edit(&mut self) {
        let Some(id) = self.editing else { return };
        let now = now_unix();
        if let Some(n) = self.notes.iter_mut().find(|n| n.id == id) {
            n.body = self.edit.text.clone();
            n.touch(now);
            let snapshot = n.clone();
            notes_store::save_note(&self.dir, &snapshot);
        }
        self.notes
            .sort_by(|a, b| b.updated.cmp(&a.updated).then(a.id.cmp(&b.id)));
    }

    // -- navigation ----------------------------------------------------------

    pub(super) fn open_note(&mut self, id: u64, ti: &TextInputCtl) {
        let Some(n) = self.notes.iter().find(|n| n.id == id) else {
            return;
        };
        self.edit.set(&n.body);
        self.editing = Some(id);
        self.edit_gen += 1;
        self.edit_scroll = 0;
        self.title_shaped = None;
        self.body_shaped = None;
        self.focus = Focus::Editor;
        self.editor_text_focused = true;
        self.delete_armed = false;
        ti.activate(ContentPurpose::Normal);
        ti.set_surrounding(self.edit.as_str(), self.edit.cursor);
    }

    pub(super) fn close_editor(&mut self, ti: &TextInputCtl) {
        // Autosave already happened per keystroke; drop notes the user
        // emptied completely so blank files don't litter the list.
        if let Some(id) = self.editing.take() {
            let empty = self
                .notes
                .iter()
                .find(|n| n.id == id)
                .is_some_and(|n| n.body.trim().is_empty());
            if empty {
                if let Some(pos) = self.notes.iter().position(|n| n.id == id) {
                    self.notes.remove(pos);
                }
                notes_store::delete_note(&self.dir, id);
            }
        }
        self.edit.set("");
        self.title_shaped = None;
        self.body_shaped = None;
        self.focus = Focus::List;
        self.editor_text_focused = false;
        ti.deactivate();
    }

    pub(super) fn new_note(&mut self, ti: &TextInputCtl) {
        let id = notes_store::fresh_id(&self.dir, &self.notes);
        let n = Note::new(id, "", now_unix());
        notes_store::save_note(&self.dir, &n);
        self.notes.insert(0, n);
        self.open_note(id, ti);
    }

    pub(super) fn delete_editing(&mut self, ti: &TextInputCtl) {
        if let Some(id) = self.editing.take() {
            if let Some(pos) = self.notes.iter().position(|n| n.id == id) {
                self.notes.remove(pos);
            }
            notes_store::delete_note(&self.dir, id);
        }
        self.edit.set("");
        self.title_shaped = None;
        self.body_shaped = None;
        self.focus = Focus::List;
        self.editor_text_focused = false;
        self.delete_armed = false;
        ti.deactivate();
    }

    pub(super) fn focus_search(&mut self, ti: &TextInputCtl) {
        self.focus = Focus::Search;
        self.editor_text_focused = false;
        self.delete_armed = false;
        ti.activate(ContentPurpose::Normal);
        ti.set_surrounding(self.search.as_str(), self.search.cursor);
    }

    pub(super) fn defocus_search(&mut self, ti: &TextInputCtl) {
        if self.focus == Focus::Search {
            self.focus = Focus::List;
            ti.deactivate();
        }
    }

    /// Consume one semantic Back layer. Editor close autosaves through the
    /// same path as the existing Up affordance.
    pub(super) fn system_back(&mut self, ti: &TextInputCtl) -> bool {
        if self.delete_armed {
            self.delete_armed = false;
            return true;
        }
        match self.focus {
            Focus::Search => {
                self.defocus_search(ti);
                true
            }
            Focus::Editor => {
                self.close_editor(ti);
                true
            }
            Focus::List => false,
        }
    }

    // -- shaped text (editor, split at the first newline) ---------------------

    pub(super) fn body_style(&self) -> LabelStyle {
        let mut st = ui::styled(BODY_SIZE, 400, self.body_color);
        st.line_height = BODY_LH;
        st
    }

    pub(super) fn title_style(&self) -> LabelStyle {
        let mut st = ui::styled(TITLE_SIZE, 600, self.body_color);
        st.line_height = TITLE_LH;
        st
    }

    /// Split `text` at the first newline: (title line, body rest).
    pub(super) fn title_body_split(text: &str) -> (&str, &str) {
        match text.find('\n') {
            Some(i) => (&text[..i], &text[i + 1..]),
            None => (text, ""),
        }
    }

    /// (Re)shape title + body when (text,width) changed. Called from
    /// render (has theme) and lazily from events via stored color.
    pub(super) fn ensure_shaped(&mut self) {
        let Some(g) = self.geom else { return };
        if g.text_area.w <= 0 {
            return;
        }
        if self.editing.is_none() {
            self.title_shaped = None;
            self.body_shaped = None;
            return;
        }
        let key = (self.edit_gen, g.text_area.w);
        if self.shaped_key == key {
            return;
        }
        let (title_txt, body_txt) = Self::title_body_split(self.edit.as_str());
        let (title_txt, body_txt) = (title_txt.to_string(), body_txt.to_string());
        let title_style = self.title_style();
        let body_style = self.body_style();
        let w = g.text_area.w as f32;
        if let Ok(mut fs) = font_system().lock() {
            self.title_shaped = Some(Shaped::shape(
                &mut fs,
                &title_txt,
                &title_style,
                Some(w),
                TextWrap::Glyph,
            ));
            self.body_shaped = Some(Shaped::shape(
                &mut fs,
                &body_txt,
                &body_style,
                Some(w),
                TextWrap::Glyph,
            ));
            self.shaped_key = key;
        }
    }

    /// Title block height in content px — at least one title line tall so
    /// the placeholder/empty-title caret sits inside the same band.
    pub(super) fn title_block_h(&self) -> i32 {
        self.title_shaped
            .as_ref()
            .map(|s| s.extent().1)
            .unwrap_or(TITLE_LH as i32)
            .max(TITLE_LH as i32)
    }

    /// Composed editor content height (title + gap + body) in content px.
    pub(super) fn content_height(&self) -> i32 {
        let body_h = self
            .body_shaped
            .as_ref()
            .map(|s| s.extent().1)
            .unwrap_or(0)
            .max(BODY_LH as i32);
        self.title_block_h() + TITLE_BODY_GAP + body_h
    }

    /// Caret position in *content* coords (before scroll): (x, top, height).
    /// Cursor on buffer line 0 → title block; line ≥1 → body block offset
    /// by the title block height + gap.
    pub(super) fn caret_pos(&self) -> Option<(f32, f32, f32)> {
        let (line, index) = self.edit.cursor_line_col();
        if line == 0 {
            let sh = self.title_shaped.as_ref()?;
            Some(caret_geometry(sh, 0, index).unwrap_or((0.0, 0.0, TITLE_LH)))
        } else {
            let sh = self.body_shaped.as_ref()?;
            let dy = (self.title_block_h() + TITLE_BODY_GAP) as f32;
            caret_geometry(sh, line - 1, index).map(|(x, t, h)| (x, t + dy, h))
        }
    }

    // -- geometry ------------------------------------------------------------

    fn compute_geom(&self, w: i32, h: i32) -> Geom {
        let m = ui::MARGIN;
        let size = Size::new(w, h);
        // Editor top bar shares the TopAppBar slot (back + delete icons).
        let bar = TopAppBar::layout(size, ui::TOP_SAFE);
        let back = TopAppBar::back_rect(bar);
        let del = TopAppBar::action_rect(bar);

        let header_bottom = ui::TOP_SAFE + 56;
        let search = Rect::new(m, header_bottom + 8, w - m * 2, SEARCH_H);
        let list_top = search.y + SEARCH_H + 12;
        let list_vp = Rect::new(
            m,
            list_top,
            w - m * 2,
            (h - ui::BOTTOM_SAFE - 12 - list_top).max(80),
        );
        let fab = Rect::new(
            w - m - FAB_D,
            h - ui::BOTTOM_SAFE - 16 - FAB_D,
            FAB_D,
            FAB_D,
        );

        // While editing, the OSK covers the bottom ~430px — end the
        // viewport above it so the caret never hides behind the keyboard.
        // (Reserve applies only while the editor owns text focus, i.e.
        // focus == Editor; the guess is documented at OSK_RESERVE.)
        let edit_bottom = if self.focus == Focus::Editor {
            h - OSK_RESERVE - 8
        } else {
            h - ui::BOTTOM_SAFE - 8
        };
        let edit_vp = Rect::new(
            0,
            bar.bottom() + 4,
            w,
            (edit_bottom - bar.bottom() - 4).max(120),
        );
        // Borderless Keep-style fields: text inset only by the margin —
        // no boxed card around title or body.
        let text_area = Rect::new(
            m + 8,
            edit_vp.y + 12,
            (w - (m + 8) * 2).max(40),
            (edit_vp.h - 24).max(80),
        );
        Geom {
            size,
            search,
            list_vp,
            fab,
            bar,
            back,
            del,
            edit_vp,
            text_area,
        }
    }

    fn semantic_snapshot(&self) -> Option<AccessibilitySnapshot> {
        let g = self.geom?;
        let focused = self.focus_order.focused();
        let mut nodes = vec![AccessibleNode {
            id: A11Y_ROOT,
            parent: None,
            role: AccessibleRole::Window,
            name: "Notes".into(),
            value: None,
            bounds: Rect::new(0, 0, g.size.w, g.size.h),
            state: AccessibleState::default(),
            actions: Vec::new(),
        }];
        if self.focus == Focus::Editor {
            nodes.push(accessible_node(
                A11Y_BACK,
                A11Y_ROOT,
                AccessibleRole::Button,
                "Back to notes".into(),
                None,
                g.back,
                self.keyboard_focus_visible && focused == Some(A11Y_BACK),
                false,
                vec![AccessibleAction::Focus, AccessibleAction::Activate],
            ));
            nodes.push(accessible_node(
                A11Y_DELETE,
                A11Y_ROOT,
                AccessibleRole::Button,
                if self.delete_armed {
                    "Confirm delete note".into()
                } else {
                    "Delete note".into()
                },
                None,
                g.del,
                self.keyboard_focus_visible && focused == Some(A11Y_DELETE),
                self.delete_armed,
                vec![AccessibleAction::Focus, AccessibleAction::Activate],
            ));
            nodes.push(accessible_node(
                A11Y_EDIT,
                A11Y_ROOT,
                AccessibleRole::TextField,
                "Note title and body".into(),
                Some(self.edit.as_str().to_string()),
                g.text_area,
                self.editor_text_focused
                    || (self.keyboard_focus_visible && focused == Some(A11Y_EDIT)),
                false,
                vec![
                    AccessibleAction::Focus,
                    AccessibleAction::Activate,
                    AccessibleAction::SetValue,
                ],
            ));
        } else {
            nodes.push(accessible_node(
                A11Y_SEARCH,
                A11Y_ROOT,
                AccessibleRole::TextField,
                "Search notes".into(),
                Some(self.search.as_str().to_string()),
                g.search,
                self.focus == Focus::Search
                    || (self.keyboard_focus_visible && focused == Some(A11Y_SEARCH)),
                false,
                vec![
                    AccessibleAction::Focus,
                    AccessibleAction::Activate,
                    AccessibleAction::SetValue,
                ],
            ));
            if !self.search.as_str().is_empty() {
                nodes.push(accessible_node(
                    A11Y_CLEAR,
                    A11Y_ROOT,
                    AccessibleRole::Button,
                    "Clear note search".into(),
                    None,
                    SearchPill::clear_rect(g.search),
                    self.keyboard_focus_visible && focused == Some(A11Y_CLEAR),
                    false,
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
            }
            nodes.push(accessible_node(
                A11Y_LIST,
                A11Y_ROOT,
                AccessibleRole::List,
                "Notes list".into(),
                None,
                g.list_vp,
                false,
                false,
                Vec::new(),
            ));
            let matches = matching_indices(&self.notes, self.search.as_str());
            let scroll = self.list_sv.offset_i32();
            for (visible_index, note_index) in matches.into_iter().enumerate() {
                let note = &self.notes[note_index];
                let y = g.list_vp.y + visible_index as i32 * (ROW_H + ROW_GAP) - scroll
                    + self.stagger_offset(visible_index);
                let row = Rect::new(g.list_vp.x, y, g.list_vp.w, ROW_H);
                let bounds = row;
                let name = if note.title.trim().is_empty() {
                    "Untitled note".to_string()
                } else {
                    note.title.clone()
                };
                nodes.push(accessible_node(
                    note_node_id(note.id),
                    A11Y_LIST,
                    AccessibleRole::ListItem,
                    name,
                    Some(note.body.clone()),
                    bounds,
                    self.keyboard_focus_visible && focused == Some(note_node_id(note.id)),
                    false,
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
            }
            if self.focus != Focus::Search {
                nodes.push(accessible_node(
                    A11Y_NEW,
                    A11Y_ROOT,
                    AccessibleRole::Button,
                    "New note".into(),
                    None,
                    g.fab,
                    self.keyboard_focus_visible && focused == Some(A11Y_NEW),
                    false,
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
            }
        }
        let snapshot = AccessibilitySnapshot {
            root: A11Y_ROOT,
            nodes,
        };
        snapshot.validate().ok()?;
        Some(snapshot)
    }

    fn sync_accessibility_focus(&mut self) {
        let ids = self
            .semantic_snapshot()
            .map(|snapshot| snapshot.focusable_ids())
            .unwrap_or_default();
        self.focus_order.set_ids(ids);
        let active_text_id = match self.focus {
            Focus::Search => Some(A11Y_SEARCH),
            Focus::Editor if self.editor_text_focused => Some(A11Y_EDIT),
            _ => None,
        };
        if let Some(id) = active_text_id {
            let _ = self.focus_order.focus(id);
        }
    }

    fn apply_accessibility_focus(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            Hit::Search => self.focus_search(ti),
            Hit::EditField => {
                self.focus = Focus::Editor;
                self.editor_text_focused = true;
                ti.activate(ContentPurpose::Normal);
                ti.set_surrounding(self.edit.as_str(), self.edit.cursor);
            }
            _ => {
                if self.focus == Focus::Search {
                    self.focus = Focus::List;
                    ti.deactivate();
                } else if self.focus == Focus::Editor && self.editor_text_focused {
                    self.editor_text_focused = false;
                    ti.deactivate();
                }
            }
        }
    }

    fn activate_accessible_hit(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            Hit::Row(id) => self.open_note(id, ti),
            Hit::EditField | Hit::Search => self.apply_accessibility_focus(hit, ti),
            Hit::Back | Hit::Delete | Hit::New | Hit::SearchClear => self.activate_control(hit, ti),
        }
    }

    fn hit_for_accessibility_id(&self, id: u64) -> Option<Hit> {
        match id {
            A11Y_SEARCH => Some(Hit::Search),
            A11Y_CLEAR => Some(Hit::SearchClear),
            A11Y_NEW => Some(Hit::New),
            A11Y_BACK => Some(Hit::Back),
            A11Y_DELETE => Some(Hit::Delete),
            A11Y_EDIT => Some(Hit::EditField),
            _ => self
                .notes
                .iter()
                .find(|note| note_node_id(note.id) == id)
                .map(|note| Hit::Row(note.id)),
        }
    }

    fn move_accessibility_focus(&mut self, reverse: bool, ti: &TextInputCtl) -> bool {
        self.sync_accessibility_focus();
        let ids = self
            .semantic_snapshot()
            .map(|snapshot| snapshot.focusable_ids())
            .unwrap_or_default();
        if ids.is_empty() {
            return false;
        }
        let had_text_focus = self.focus == Focus::Search
            || (self.focus == Focus::Editor && self.editor_text_focused);
        let next = if self.keyboard_focus_visible || had_text_focus {
            self.focus_order.next(reverse)
        } else if reverse {
            let id = *ids.last().expect("nonempty focus order");
            let _ = self.focus_order.focus(id);
            Some(id)
        } else {
            let id = ids[0];
            let _ = self.focus_order.focus(id);
            Some(id)
        };
        let Some(id) = next else { return false };
        self.keyboard_focus_visible = true;
        if let Some(hit) = self.hit_for_accessibility_id(id) {
            self.apply_accessibility_focus(hit, ti);
            if let Hit::Row(note_id) = hit {
                self.ensure_note_visible(note_id);
            }
        }
        true
    }

    fn ensure_note_visible(&mut self, note_id: u64) {
        let Some(geom) = self.geom else { return };
        let Some(index) = matching_indices(&self.notes, self.search.as_str())
            .iter()
            .position(|index| self.notes[*index].id == note_id)
        else {
            return;
        };
        let y = geom.list_vp.y + index as i32 * (ROW_H + ROW_GAP);
        let scroll = self.list_sv.offset_i32();
        if y - scroll < geom.list_vp.y {
            self.list_sv
                .scroll_to(y.saturating_sub(geom.list_vp.y) as f32);
        } else if y + ROW_H - scroll > geom.list_vp.bottom() {
            self.list_sv
                .scroll_to((y + ROW_H - geom.list_vp.bottom()).max(0) as f32);
        }
    }

    fn activate_keyboard_focus(&mut self, ti: &TextInputCtl) -> bool {
        if !self.keyboard_focus_visible {
            return false;
        }
        let Some(id) = self.focus_order.focused() else {
            return false;
        };
        let Some(hit) = self.hit_for_accessibility_id(id) else {
            return false;
        };
        self.activate_accessible_hit(hit, ti);
        true
    }

    pub(super) fn activate_control(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            Hit::Back => self.close_editor(ti),
            Hit::Delete => {
                if self.delete_armed {
                    self.delete_editing(ti);
                } else {
                    self.delete_armed = true;
                }
            }
            Hit::New => self.new_note(ti),
            Hit::Search => self.focus_search(ti),
            Hit::SearchClear => {
                self.search.set("");
                ti.set_surrounding("", 0);
                self.list_sv.scroll_to(0.0);
            }
            Hit::Row(id) => self.open_note(id, ti),
            Hit::EditField => self.apply_accessibility_focus(Hit::EditField, ti),
        }
    }

    fn draw_accessibility_focus_ring(&self, canvas: &mut Canvas, theme: &Theme) {
        if !self.keyboard_focus_visible {
            return;
        }
        let Some(id) = self.focus_order.focused() else {
            return;
        };
        let Some(node) = self
            .semantic_snapshot()
            .and_then(|tree| tree.nodes.into_iter().find(|node| node.id == id))
        else {
            return;
        };
        if !node.bounds.is_empty() {
            ui::stroke_rounded(canvas, theme, node.bounds, 20.0, theme.accent, 3);
        }
    }

    pub(super) fn edit_max_scroll(&self) -> i32 {
        let Some(g) = self.geom else { return 0 };
        (self.content_height() - g.text_area.h).max(0)
    }

    /// Note id under `pos` for the current scroll, or None.
    pub(super) fn row_at(&self, pos: Point) -> Option<u64> {
        let g = self.geom?;
        if !g.list_vp.contains(pos) {
            return None;
        }
        let scroll = self.list_sv.offset_i32();
        let dy = pos.y - g.list_vp.y + scroll;
        if dy < 0 {
            return None;
        }
        let vis_i = dy / (ROW_H + ROW_GAP);
        let ids = matching_indices(&self.notes, &self.search.text);
        let &note_i = ids.get(vis_i as usize)?;
        // Undo the first-paint stagger so hit-testing matches what is drawn.
        let row_top =
            g.list_vp.y + vis_i * (ROW_H + ROW_GAP) - scroll + self.stagger_offset(vis_i as usize);
        if pos.y < row_top || pos.y >= row_top + ROW_H {
            return None;
        }
        Some(self.notes[note_i].id)
    }

    /// Vertical offset for the first-paint stagger (translate-only; rows
    /// never animate large surfaces, per the motion budget).
    pub(super) fn stagger_offset(&self, i: usize) -> i32 {
        if self.intro_ms >= INTRO_TOTAL_MS || i >= STAGGER_MAX {
            return 0;
        }
        let start = i as f32 * STAGGER_MS as f32;
        let t = ((self.intro_ms - start).max(0.0)) / 160.0;
        if t >= 1.0 {
            0
        } else {
            ((1.0 - bezier_eval(BEZIER_ENTER, t)) * 14.0).round() as i32
        }
    }
}

impl AppState for NotesApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::NOTES
    }
    fn title(&self) -> &'static str {
        "Notes"
    }

    fn handle_event(&mut self, event: AppEvent, ti: &TextInputCtl) -> AppFrame {
        match event {
            AppEvent::Back => {
                if self.system_back(ti) {
                    self.frame(true)
                } else {
                    self.minimize_pending = true;
                    self.frame(false)
                }
            }
            AppEvent::TouchDown { id, pos } => self.on_touch_down(id, pos, ti),
            AppEvent::TouchMove { id, pos } => self.on_touch_move(id, pos),
            AppEvent::TouchUp { id, pos } => self.on_touch_up(id, pos, ti),
            AppEvent::TouchCancel { id, .. } => self.on_touch_cancel(id),
            AppEvent::TextCommit(s) => {
                let dirty = self.text_commit(&s, ti);
                self.frame(dirty)
            }
            AppEvent::TextBackspace(n) => {
                let dirty = self.text_backspace(n, ti);
                self.frame(dirty)
            }
            AppEvent::Key { keysym, utf8 } => {
                if matches!(keysym, 0xff09 | 0xfe20) {
                    let _ = self.move_accessibility_focus(keysym == 0xfe20, ti);
                    return self.frame(true);
                }
                if matches!(keysym, 0xff0d | 0xff8d | 0x20) && self.keyboard_focus_visible {
                    let active_text = match self.focus_order.focused() {
                        Some(A11Y_SEARCH) => self.focus == Focus::Search,
                        Some(A11Y_EDIT) => self.focus == Focus::Editor && self.editor_text_focused,
                        _ => false,
                    };
                    if !active_text && self.activate_keyboard_focus(ti) {
                        return self.frame(true);
                    }
                }
                let dirty = self.key(keysym, utf8.as_deref(), ti);
                self.frame(dirty)
            }
            AppEvent::Scroll { dy, .. } => self.on_scroll(dy),
            // Left-button presses already arrive as Touch*; hover and
            // non-primary buttons carry no actionable state here.
            AppEvent::PointerMove { .. } | AppEvent::PointerButton { .. } => self.frame(false),
            AppEvent::Tick(dt) => self.on_tick(dt),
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
        let Some(snapshot) = self.semantic_snapshot() else {
            return AppFrame::default();
        };
        let Some(node) = snapshot
            .nodes
            .iter()
            .find(|node| node.id == request.target_node)
        else {
            return AppFrame::default();
        };
        if !node.actions.contains(&request.action) {
            return AppFrame::default();
        }
        if request.action == AccessibleAction::SetValue {
            let Some(value) = request.value else {
                return AppFrame::default();
            };
            match request.target_node {
                A11Y_SEARCH => {
                    self.apply_accessibility_focus(Hit::Search, ti);
                    self.search.set(&value.replace('\n', " "));
                    self.list_sv.scroll_to(0.0);
                    ti.set_surrounding(self.search.as_str(), self.search.cursor);
                }
                A11Y_EDIT => {
                    self.apply_accessibility_focus(Hit::EditField, ti);
                    self.edit.set(&value);
                    self.edit_gen += 1;
                    self.sync_edit();
                    self.ensure_shaped();
                    ti.set_surrounding(self.edit.as_str(), self.edit.cursor);
                }
                _ => return AppFrame::default(),
            }
            return self.frame(true);
        }
        let Some(hit) = self.hit_for_accessibility_id(request.target_node) else {
            return AppFrame::default();
        };
        match request.action {
            AccessibleAction::Focus => {
                if !self.focus_order.focus(request.target_node) {
                    return AppFrame::default();
                }
                self.keyboard_focus_visible = true;
                self.apply_accessibility_focus(hit, ti);
                if let Hit::Row(note_id) = hit {
                    self.ensure_note_visible(note_id);
                }
            }
            AccessibleAction::Activate | AccessibleAction::Toggle => {
                if !self.focus_order.focus(request.target_node) {
                    return AppFrame::default();
                }
                self.keyboard_focus_visible = true;
                self.activate_accessible_hit(hit, ti);
            }
            _ => return AppFrame::default(),
        }
        self.sync_accessibility_focus();
        self.frame(true)
    }

    fn render(&mut self, canvas: &mut Canvas, theme: &Theme) {
        let size = canvas.size();
        let w = size.w;
        let h = size.h;
        self.body_color = theme.text;
        let g = self.compute_geom(w, h);
        self.geom = Some(g);
        self.sync_accessibility_focus();
        self.ensure_shaped();

        match self.focus {
            Focus::Editor => self.render_editor(canvas, theme, g),
            _ => self.render_list(canvas, theme, g),
        }
        self.draw_accessibility_focus_ring(canvas, theme);
    }
}

#[cfg(test)]
mod accessibility_tests {
    use super::*;
    use crate::model::Note;
    use rabbiz_app_kit::TestHarness;

    fn test_app(notes: Vec<Note>) -> NotesApp {
        NotesApp {
            dir: std::env::temp_dir().join(format!(
                "rabbiz-notes-a11y-{}-{}",
                std::process::id(),
                notes.first().map_or(0, |note| note.id)
            )),
            notes,
            focus: Focus::List,
            search: TextBuf::new(),
            edit: TextBuf::new(),
            editing: None,
            edit_gen: 0,
            title_shaped: None,
            body_shaped: None,
            shaped_key: (u64::MAX, -1),
            body_color: [0, 0, 0, 255],
            geom: None,
            list_sv: ScrollView::new(),
            list_touch: None,
            t0: Instant::now(),
            edit_scroll: 0,
            pressed: None,
            drag: None,
            pending: Pending::None,
            delete_armed: false,
            intro_ms: INTRO_TOTAL_MS,
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
            editor_text_focused: false,
        }
    }

    #[test]
    fn list_snapshot_is_labeled_and_contains_visible_note_rows() {
        let mut h = TestHarness::new(test_app(vec![Note::new(
            9001,
            "Accessible title\nBody text",
            now_unix(),
        )]));
        let _ = h.render();
        let tree = h.accessibility_snapshot().unwrap();
        assert_eq!(tree.validate(), Ok(()));
        assert!(tree
            .nodes
            .iter()
            .any(|node| { node.role == AccessibleRole::TextField && node.name == "Search notes" }));
        assert!(tree.nodes.iter().any(|node| {
            node.id == note_node_id(9001)
                && node.role == AccessibleRole::ListItem
                && node.name == "Accessible title"
                && node.value.as_deref() == Some("Accessible title\nBody text")
                && node.bounds.h > 0
        }));
    }

    #[test]
    fn keyboard_traversal_focuses_search_then_note_and_shows_focus_state() {
        let mut h = TestHarness::new(test_app(vec![Note::new(9002, "Title\nBody", now_unix())]));
        let _ = h.render();
        h.key(0xff09, None);
        let _ = h.render();
        assert!(h.state().keyboard_focus_visible);
        assert_eq!(h.state().focus_order.focused(), Some(A11Y_SEARCH));
        h.key(0xff09, None);
        let _ = h.render();
        assert_eq!(h.state().focus_order.focused(), Some(note_node_id(9002)));
        let tree = h.accessibility_snapshot().unwrap();
        assert!(tree
            .nodes
            .iter()
            .any(|node| { node.id == note_node_id(9002) && node.state.focused }));
    }

    #[test]
    fn set_value_updates_search_and_editor_through_shared_action_request() {
        let mut h = TestHarness::new(test_app(vec![Note::new(
            9003,
            "Title\nOld body",
            now_unix(),
        )]));
        let _ = h.render();
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_SEARCH,
                action: AccessibleAction::SetValue,
                value: Some("title".into()),
            },
            &TextInputCtl::default(),
        );
        assert!(frame.dirty);
        assert_eq!(h.state().search.as_str(), "title");

        let ti = TextInputCtl::default();
        h.state_mut().open_note(9003, &ti);
        let _ = h.render();
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_EDIT,
                action: AccessibleAction::SetValue,
                value: Some("Title\nUpdated body".into()),
            },
            &ti,
        );
        assert!(frame.dirty);
        assert_eq!(h.state().edit.as_str(), "Title\nUpdated body");
        assert!(h.state().editor_text_focused);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Note;
    use std::path::Path;

    fn app_with_notes(notes: Vec<Note>) -> NotesApp {
        let dir = std::env::temp_dir().join(format!("rabbiz-notes-shots-{}", std::process::id()));
        let mut app = NotesApp::new();
        app.dir = dir;
        app.notes = notes;
        app
    }

    #[test]
    fn touch_cancel_clears_pending_note_open() {
        let note = Note::new(77, "Cancelled row\nbody", now_unix());
        let mut h = rabbiz_app_kit::TestHarness::new(app_with_notes(vec![note]));
        let _ = h.render();
        let g = h.state().geom.expect("geometry");
        let pos = Point::new(g.list_vp.x + 40, g.list_vp.y + 40);

        h.send(AppEvent::TouchDown { id: 2, pos });
        assert_eq!(h.state().pending, Pending::OpenNote(77));
        assert!(h.cancel_touch(2).is_some());
        assert_eq!(h.state().pending, Pending::None);
        assert_eq!(h.state().pressed, None);
        assert!(matches!(h.state().focus, Focus::List));
    }

    #[test]
    fn harness_renders_note_states() {
        let tag = std::env::var("SHOT_TAG").unwrap_or_else(|_| "current".into());
        let out = Path::new("/tmp/rabbiz-shots");
        let now = now_unix();
        let notes: Vec<Note> = (0..12)
            .map(|i| {
                Note::new(
                    100 + i as u64,
                    &format!(
                        "Note {i} title\nFirst preview line {i}\nSecond preview line {i} with more words"
                    ),
                    now - i as i64 * 3600,
                )
            })
            .collect();

        let mut h = rabbiz_app_kit::TestHarness::new(app_with_notes(notes));
        h.save_png(&out.join(format!("notes-{tag}-list.png")))
            .unwrap();

        // Editor: tap the first row.
        let _ = h.render();
        let g = h.state().geom.unwrap();
        h.tap(Point::new(g.list_vp.x + 40, g.list_vp.y + 40));
        h.save_png(&out.join(format!("notes-{tag}-editor.png")))
            .unwrap();
        h.tap(g.back.center());
        let _ = h.render();

        // Search with no match.
        h.tap(Point::new(g.search.x + 60, g.search.y + g.search.h / 2));
        h.type_text("zzzznope");
        h.save_png(&out.join(format!("notes-{tag}-nomatch.png")))
            .unwrap();

        let mut h_empty = rabbiz_app_kit::TestHarness::new(app_with_notes(Vec::new()));
        h_empty
            .save_png(&out.join(format!("notes-{tag}-empty.png")))
            .unwrap();
    }
}

#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use crate::model::Note;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn back_closes_editor_after_autosave_path_then_minimizes() {
        let mut app = NotesApp::new();
        app.dir = std::env::temp_dir().join(format!("rabbiz-notes-back-{}", std::process::id()));
        app.notes = vec![Note::new(88, "Back note\nkept body", now_unix())];
        let mut h = TestHarness::new(app);
        let ti = TextInputCtl::headless();
        h.state_mut().open_note(88, &ti);
        assert!(matches!(h.state().focus, Focus::Editor));

        h.back();
        assert!(matches!(h.state().focus, Focus::List));
        assert!(h.state().editing.is_none());
        assert!(h.state().notes.iter().any(|n| n.id == 88));
        assert!(!h.minimize_requested());

        h.back();
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());
    }
}
