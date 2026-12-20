//! PDF reader application state, chrome geometry, and document/page render cache.

mod input;
mod screens;
mod viewer;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

use de_api::{Pixels, Point, Rect, Size};
use rabbiz_app_kit::ui;
use rabbiz_app_kit::{
    AccessibilitySnapshot, AccessibleAction, AccessibleNode, AccessibleRole, AccessibleState,
    FocusOrder,
};

use crate::doc::{self, Doc, DocError, PdfFile};
use crate::view;

pub(super) const OPEN_MS: f32 = 240.0;
pub(super) const CLOSE_MS: f32 = 180.0;
pub(super) const SLIDE_MS: f32 = 210.0;
pub(super) const SETTLE_MS: f32 = 140.0;
/// Viewer chrome fade duration (seconds).
pub(super) const CHROME_FADE_S: f32 = 0.18;
/// Full-page pixmap cache cap in bytes (~120 MB worst case; typical use is
/// far below since only ±2 pages per zoom bucket are kept).
const PAGE_CACHE_BYTES: usize = 120 * 1024 * 1024;
/// Overview thumbnail cache cap (count, not bytes — thumbs are ~300 KB).
const THUMB_CACHE_CAP: usize = 64;
/// Picker row height.
pub(super) const ROW_H: i32 = 72;
/// Y where the scrollable list/grid starts (below `ui::draw_header`).
pub(super) const LIST_TOP: i32 = ui::TOP_SAFE + 104;
const A11Y_ROOT: u64 = 1;
const A11Y_PICKER_LIST: u64 = 10;
const A11Y_PICKER_REFRESH: u64 = 11;
const A11Y_PICKER_RESCAN: u64 = 12;
const A11Y_ERROR_BACK: u64 = 20;
const A11Y_ERROR_RETRY: u64 = 21;
const A11Y_VIEWER_BACK: u64 = 30;
const A11Y_VIEWER_OVERVIEW: u64 = 31;
const A11Y_PREV: u64 = 32;
const A11Y_ZOOM_OUT: u64 = 33;
const A11Y_ZOOM_RESET: u64 = 34;
const A11Y_ZOOM_IN: u64 = 35;
const A11Y_NEXT: u64 = 36;
const A11Y_OVERVIEW_BACK: u64 = 40;
const A11Y_FILE_BASE: u64 = 0x4000_0000_0000_0000;
const A11Y_PAGE_BASE: u64 = 0x2000_0000_0000_0000;

fn path_node_id(base: u64, path: &Path) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in path.to_string_lossy().as_bytes() {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
    }
    base | (hash & !base)
}

fn a11y_node(
    id: u64,
    parent: Option<u64>,
    role: AccessibleRole,
    name: impl Into<String>,
    value: Option<String>,
    bounds: Rect,
    enabled: bool,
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
            enabled,
            focused,
            ..AccessibleState::default()
        },
        actions,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Screen {
    Picker,
    Viewer,
    Overview,
    Error,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Anim {
    pub(super) open: bool,
    pub(super) t: f32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Slide {
    pub(super) from: usize,
    pub(super) to: usize,
    /// Finger offset at release; sign picks the direction.
    pub(super) u: f32,
    pub(super) t: f32,
}

/// One page to draw in the viewer: page index, zoom-step bucket, pixel
/// offsets for slide/open motion, and whether the live zoom/pan applies.
#[derive(Debug, Clone, Copy)]
pub(super) struct PageDraw {
    pub(super) idx: usize,
    pub(super) z: usize,
    pub(super) dx: f32,
    pub(super) rise: f32,
    pub(super) apply_transform: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Gesture {
    Undecided,
    Pan,
    Swipe,
    Ignore,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Touch {
    pub(super) id: i32,
    pub(super) down: Point,
    pub(super) prev: Point,
    pub(super) mode: Gesture,
    pub(super) last_t: Instant,
    pub(super) vx: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NavBtn {
    Prev,
    Next,
    ZoomMinus,
    ZoomPlus,
    ZoomLabel,
}

/// Chrome geometry shared by hit-testing and drawing — keep this the single
/// source for every interactive viewer rect.
#[derive(Debug, Clone, Copy)]
pub(super) struct Chrome {
    pub(super) back: Rect,
    pub(super) grid_btn: Rect,
    /// Full-bleed page area — overlay chrome floats above it.
    pub(super) content: Rect,
    /// Floating bottom pill backing the nav buttons.
    pub(super) pill: Rect,
    pub(super) prev: Rect,
    pub(super) next: Rect,
    pub(super) zminus: Rect,
    /// Center of the pill: zoom percentage. Tap to reset.
    pub(super) zlabel: Rect,
    pub(super) zplus: Rect,
}

pub(super) fn chrome(w: i32, h: i32) -> Chrome {
    const BTN: i32 = 48;
    let counter_w = (w - BTN * 4 - 32).clamp(52, 92);
    const PAD: i32 = 8;
    const GAP: i32 = 4;
    const PILL_H: i32 = 64;

    let top_y = ui::TOP_SAFE + 8;
    let back = Rect::new(ui::MARGIN, top_y, BTN, BTN);
    let grid_btn = Rect::new(w - ui::MARGIN - BTN, top_y, BTN, BTN);

    // Floating bottom pill: previous, zoom controls, next.
    let pill_w = PAD * 2 + BTN * 4 + counter_w + GAP * 4;
    let pill = Rect::new(
        (w - pill_w) / 2,
        h - ui::BOTTOM_SAFE - 12 - PILL_H,
        pill_w,
        PILL_H,
    );
    let by = pill.y + (PILL_H - BTN) / 2;
    let mut x = pill.x + PAD;
    let prev = Rect::new(x, by, BTN, BTN);
    x += BTN + GAP;
    let zminus = Rect::new(x, by, BTN, BTN);
    x += BTN + GAP;
    let zlabel = Rect::new(x, by, counter_w, BTN);
    x += counter_w + GAP;
    let zplus = Rect::new(x, by, BTN, BTN);
    x += BTN + GAP;
    let next = Rect::new(x, by, BTN, BTN);

    Chrome {
        back,
        grid_btn,
        content: Rect::new(0, 0, w, h),
        pill,
        prev,
        next,
        zminus,
        zlabel,
        zplus,
    }
}

pub(super) fn nav_hit(ch: Chrome, pos: Point) -> Option<NavBtn> {
    // Pill buttons are 48 px visuals inside a 64 px pill; expand each to the
    // display touch target and resolve overlaps by nearest visual centre.
    let bounds = Size::new(ch.content.w, ch.content.h);
    let rects = [ch.prev, ch.next, ch.zminus, ch.zplus, ch.zlabel];
    ui::hit_nearest(&rects, pos, bounds).map(|i| {
        [
            NavBtn::Prev,
            NavBtn::Next,
            NavBtn::ZoomMinus,
            NavBtn::ZoomPlus,
            NavBtn::ZoomLabel,
        ][i]
    })
}

/// Scrollable grid area for the overview screen.
pub(super) fn overview_view(w: i32, h: i32) -> Rect {
    Rect::new(
        ui::MARGIN,
        LIST_TOP,
        w - ui::MARGIN * 2,
        h - ui::BOTTOM_SAFE - LIST_TOP,
    )
}

pub(super) struct PdfApp {
    pub(super) files: Vec<PdfFile>,
    pub(super) doc: Option<Doc>,
    /// Page sizes in points, fetched lazily per page.
    pub(super) page_pts: HashMap<usize, (f32, f32)>,
    pub(super) screen: Screen,
    pub(super) error: String,

    pub(super) cur_w: i32,
    pub(super) cur_h: i32,

    // ---- picker ----
    pub(super) picker_scroll: f32,
    pub(super) pressed_file: Option<usize>,

    // ---- overview ----
    pub(super) ov_scroll: f32,

    // ---- viewer ----
    pub(super) page: usize,
    pub(super) zoom: f32,
    /// Which `view::ZOOM_STEPS` index the current zoom is (cache key + label).
    pub(super) zoom_i: usize,
    pub(super) pan: (f32, f32),
    /// (page, zoom bucket) → pixels; `None` value = render failed.
    pub(super) pages: HashMap<(usize, usize), Option<Pixels>>,
    pub(super) page_queue: VecDeque<(usize, usize, f32)>, // idx, zoom bucket, px_per_pt
    pub(super) queued: HashSet<(usize, usize)>,
    pub(super) thumb_queue: VecDeque<usize>,
    pub(super) thumbs: HashMap<usize, Option<Pixels>>,
    pub(super) thumb_queued: HashSet<usize>,
    pub(super) touch: Option<Touch>,
    pub(super) last_up: Option<(Instant, Point)>,
    pub(super) drag_dx: f32,
    pub(super) slide: Option<Slide>,
    pub(super) settle: Option<(f32, f32)>,
    pub(super) anim: Option<Anim>,
    pub(super) back_pressed: bool,
    pub(super) grid_pressed: bool,
    pub(super) nav_pressed: Option<NavBtn>,
    /// Viewer overlay-chrome visibility target; `chrome_fade` animates it.
    pub(super) chrome_vis: bool,
    pub(super) chrome_fade: ui::Tween,
    /// Picker header rescan / empty-state rescan / error retry presses.
    pub(super) picker_action_pressed: bool,
    pub(super) rescan_pressed: bool,
    pub(super) retry_pressed: bool,
    /// Last path `open_path` was asked to load — the error screen's Retry.
    pub(super) last_path: Option<PathBuf>,
    /// Semantic Back reached the picker root; consumed once by the runtime.
    pub(super) minimize_pending: bool,
    focus_order: FocusOrder,
    keyboard_focus_visible: bool,
}

impl PdfApp {
    pub(super) fn new(initial: Option<PathBuf>) -> Self {
        let mut app = Self {
            files: doc::scan(&doc::default_dirs()),
            doc: None,
            page_pts: HashMap::new(),
            screen: Screen::Picker,
            error: String::new(),
            cur_w: 0,
            cur_h: 0,
            picker_scroll: 0.0,
            pressed_file: None,
            ov_scroll: 0.0,
            page: 0,
            zoom: 1.0,
            zoom_i: 0,
            pan: (0.0, 0.0),
            pages: HashMap::new(),
            page_queue: VecDeque::new(),
            queued: HashSet::new(),
            thumb_queue: VecDeque::new(),
            thumbs: HashMap::new(),
            thumb_queued: HashSet::new(),
            touch: None,
            last_up: None,
            drag_dx: 0.0,
            slide: None,
            settle: None,
            anim: None,
            back_pressed: false,
            grid_pressed: false,
            nav_pressed: None,
            chrome_vis: true,
            chrome_fade: ui::Tween::new(
                1.0,
                1.0,
                CHROME_FADE_S,
                de_design::motion::BEZIER_STANDARD,
            ),
            picker_action_pressed: false,
            rescan_pressed: false,
            retry_pressed: false,
            last_path: None,
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
        };
        if let Some(path) = initial {
            app.open_path(&path);
        }
        app
    }

    fn semantic_snapshot(&self) -> Option<AccessibilitySnapshot> {
        let mut nodes = vec![a11y_node(
            A11Y_ROOT,
            None,
            AccessibleRole::Window,
            "PDF",
            None,
            Rect::new(0, 0, self.cur_w.max(1), self.cur_h.max(1)),
            true,
            false,
            vec![],
        )];
        let focused = self.focus_order.focused();
        match self.screen {
            Screen::Picker => {
                let list = Rect::new(
                    ui::MARGIN,
                    LIST_TOP,
                    self.cur_w - ui::MARGIN * 2,
                    self.cur_h - ui::BOTTOM_SAFE - LIST_TOP,
                );
                nodes.push(a11y_node(
                    A11Y_PICKER_LIST,
                    Some(A11Y_ROOT),
                    AccessibleRole::List,
                    "PDF documents",
                    Some(format!("{} documents", self.files.len())),
                    list,
                    true,
                    false,
                    vec![],
                ));
                nodes.push(a11y_node(
                    A11Y_PICKER_REFRESH,
                    Some(A11Y_ROOT),
                    AccessibleRole::Button,
                    "Refresh PDF list",
                    None,
                    crate::app::screens::refresh_rect(self.cur_w.max(1)),
                    true,
                    focused == Some(A11Y_PICKER_REFRESH),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
                if self.files.is_empty() {
                    nodes.push(a11y_node(
                        A11Y_PICKER_RESCAN,
                        Some(A11Y_ROOT),
                        AccessibleRole::Button,
                        "Rescan Documents and Downloads",
                        None,
                        crate::app::screens::state_action_rect(
                            self.cur_w.max(1),
                            self.cur_h.max(1),
                        ),
                        true,
                        focused == Some(A11Y_PICKER_RESCAN),
                        vec![AccessibleAction::Focus, AccessibleAction::Activate],
                    ));
                } else {
                    for (index, file) in self.files.iter().enumerate() {
                        let y = LIST_TOP + index as i32 * ROW_H - self.picker_scroll as i32;
                        let id = path_node_id(A11Y_FILE_BASE, &file.path);
                        nodes.push(a11y_node(
                            id,
                            Some(A11Y_PICKER_LIST),
                            AccessibleRole::ListItem,
                            file.name.clone(),
                            Some(format!("{} bytes", file.bytes)),
                            Rect::new(ui::MARGIN, y, self.cur_w - ui::MARGIN * 2, ROW_H),
                            true,
                            focused == Some(id),
                            vec![AccessibleAction::Focus, AccessibleAction::Activate],
                        ));
                    }
                }
            }
            Screen::Error => {
                let ch = chrome(self.cur_w.max(1), self.cur_h.max(1));
                nodes.push(a11y_node(
                    A11Y_ERROR_BACK,
                    Some(A11Y_ROOT),
                    AccessibleRole::Button,
                    "Back to PDF list",
                    None,
                    ch.back,
                    true,
                    focused == Some(A11Y_ERROR_BACK),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
                if self.last_path.is_some() {
                    nodes.push(a11y_node(
                        A11Y_ERROR_RETRY,
                        Some(A11Y_ROOT),
                        AccessibleRole::Button,
                        "Retry opening PDF",
                        Some(self.error.clone()),
                        crate::app::screens::state_action_rect(
                            self.cur_w.max(1),
                            self.cur_h.max(1),
                        ),
                        true,
                        focused == Some(A11Y_ERROR_RETRY),
                        vec![AccessibleAction::Focus, AccessibleAction::Activate],
                    ));
                }
            }
            Screen::Viewer => {
                let ch = chrome(self.cur_w.max(1), self.cur_h.max(1));
                nodes.push(a11y_node(
                    A11Y_VIEWER_BACK,
                    Some(A11Y_ROOT),
                    AccessibleRole::Button,
                    "Back to PDF list",
                    None,
                    ch.back,
                    true,
                    focused == Some(A11Y_VIEWER_BACK),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
                nodes.push(a11y_node(
                    A11Y_VIEWER_OVERVIEW,
                    Some(A11Y_ROOT),
                    AccessibleRole::Button,
                    "Open page overview",
                    None,
                    ch.grid_btn,
                    true,
                    focused == Some(A11Y_VIEWER_OVERVIEW),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
                nodes.push(a11y_node(
                    50,
                    Some(A11Y_ROOT),
                    AccessibleRole::StaticText,
                    format!("Page {} of {}", self.page + 1, self.page_count()),
                    Some(format!("{}% zoom", (self.zoom * 100.0).round() as u32)),
                    ch.content,
                    true,
                    false,
                    vec![],
                ));
                for (id, name, rect, enabled) in [
                    (A11Y_PREV, "Previous page", ch.prev, self.page > 0),
                    (A11Y_ZOOM_OUT, "Zoom out", ch.zminus, self.zoom_i > 0),
                    (A11Y_ZOOM_RESET, "Reset zoom", ch.zlabel, self.zoom_i != 0),
                    (
                        A11Y_ZOOM_IN,
                        "Zoom in",
                        ch.zplus,
                        self.zoom_i + 1 < view::ZOOM_STEPS.len(),
                    ),
                    (
                        A11Y_NEXT,
                        "Next page",
                        ch.next,
                        self.page + 1 < self.page_count(),
                    ),
                ] {
                    nodes.push(a11y_node(
                        id,
                        Some(A11Y_ROOT),
                        AccessibleRole::Button,
                        name,
                        None,
                        rect,
                        enabled,
                        focused == Some(id),
                        vec![AccessibleAction::Focus, AccessibleAction::Activate],
                    ));
                }
            }
            Screen::Overview => {
                let ch = chrome(self.cur_w.max(1), self.cur_h.max(1));
                let list = overview_view(self.cur_w.max(1), self.cur_h.max(1));
                nodes.push(a11y_node(
                    A11Y_OVERVIEW_BACK,
                    Some(A11Y_ROOT),
                    AccessibleRole::Button,
                    "Back to PDF page",
                    None,
                    ch.back,
                    true,
                    focused == Some(A11Y_OVERVIEW_BACK),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ));
                nodes.push(a11y_node(
                    41,
                    Some(A11Y_ROOT),
                    AccessibleRole::List,
                    "PDF pages",
                    Some(format!("{} pages", self.page_count())),
                    list,
                    true,
                    false,
                    vec![],
                ));
                for index in 0..self.page_count() {
                    let id = A11Y_PAGE_BASE | index as u64;
                    if let Some(bounds) =
                        view::grid_cell(list, index, view::GRID_COLS, self.ov_scroll)
                    {
                        nodes.push(a11y_node(
                            id,
                            Some(41),
                            AccessibleRole::ListItem,
                            format!("Page {}", index + 1),
                            None,
                            bounds,
                            true,
                            focused == Some(id),
                            vec![AccessibleAction::Focus, AccessibleAction::Activate],
                        ));
                    }
                }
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
        if let Some(snapshot) = self.semantic_snapshot() {
            self.focus_order.set_ids(snapshot.focusable_ids());
        }
    }

    fn move_accessibility_focus(&mut self, reverse: bool) -> bool {
        self.sync_accessibility_focus();
        let id = if self.keyboard_focus_visible {
            self.focus_order.next(reverse)
        } else {
            self.semantic_snapshot().and_then(|snapshot| {
                let ids = snapshot.focusable_ids();
                let id = if reverse {
                    ids.last().copied()
                } else {
                    ids.first().copied()
                }?;
                self.focus_order.focus(id).then_some(id)
            })
        };
        let Some(id) = id else { return false };
        self.keyboard_focus_visible = true;
        match self.screen {
            Screen::Picker => {
                if let Some(index) = self
                    .files
                    .iter()
                    .position(|file| path_node_id(A11Y_FILE_BASE, &file.path) == id)
                {
                    let y = LIST_TOP + index as i32 * ROW_H;
                    let bottom = y + ROW_H;
                    let scroll = self.picker_scroll as i32;
                    let top = LIST_TOP + scroll;
                    let view_bottom = self.cur_h - ui::BOTTOM_SAFE + scroll;
                    if y < top {
                        self.picker_scroll = (y - LIST_TOP) as f32;
                    } else if bottom > view_bottom {
                        self.picker_scroll = (bottom - (self.cur_h - ui::BOTTOM_SAFE)) as f32;
                    }
                    self.picker_scroll =
                        view::clamp_scroll(self.picker_scroll, self.picker_max_scroll());
                }
            }
            Screen::Overview if id & A11Y_PAGE_BASE == A11Y_PAGE_BASE => {
                let index = (id & !A11Y_PAGE_BASE) as usize;
                if let Some(bounds) = view::grid_cell(
                    overview_view(self.cur_w, self.cur_h),
                    index,
                    view::GRID_COLS,
                    self.ov_scroll,
                ) {
                    let list = overview_view(self.cur_w, self.cur_h);
                    if bounds.y < list.y {
                        self.ov_scroll = (self.ov_scroll + (bounds.y - list.y) as f32).max(0.0);
                    } else if bounds.bottom() > list.bottom() {
                        self.ov_scroll += (bounds.bottom() - list.bottom()) as f32;
                    }
                    self.ov_scroll = view::clamp_scroll(self.ov_scroll, self.ov_max_scroll());
                }
            }
            _ => {}
        }
        true
    }

    fn activate_accessible(&mut self, id: u64) -> bool {
        match self.screen {
            Screen::Picker => {
                if id == A11Y_PICKER_REFRESH || id == A11Y_PICKER_RESCAN {
                    self.rescan_picker();
                } else if let Some(index) = self
                    .files
                    .iter()
                    .position(|file| path_node_id(A11Y_FILE_BASE, &file.path) == id)
                {
                    self.open_file(index);
                } else {
                    return false;
                }
            }
            Screen::Error => match id {
                A11Y_ERROR_BACK => self.go_picker(),
                A11Y_ERROR_RETRY => {
                    if let Some(path) = self.last_path.clone() {
                        self.open_path(&path);
                    } else {
                        return false;
                    }
                }
                _ => return false,
            },
            Screen::Viewer => match id {
                A11Y_VIEWER_BACK => self.go_picker(),
                A11Y_VIEWER_OVERVIEW => self.enter_overview(),
                A11Y_PREV => self.nav_action(NavBtn::Prev),
                A11Y_ZOOM_OUT => self.nav_action(NavBtn::ZoomMinus),
                A11Y_ZOOM_RESET => self.nav_action(NavBtn::ZoomLabel),
                A11Y_ZOOM_IN => self.nav_action(NavBtn::ZoomPlus),
                A11Y_NEXT => self.nav_action(NavBtn::Next),
                _ => return false,
            },
            Screen::Overview => {
                if id == A11Y_OVERVIEW_BACK {
                    self.screen = Screen::Viewer;
                } else if id >= A11Y_PAGE_BASE {
                    let index = (id & !A11Y_PAGE_BASE) as usize;
                    if index < self.page_count() {
                        self.enter_viewer(index);
                    } else {
                        return false;
                    }
                } else {
                    return false;
                }
            }
        }
        true
    }

    fn focus_accessible(&mut self, id: u64) -> bool {
        self.keyboard_focus_visible = self.focus_order.focus(id);
        self.keyboard_focus_visible
    }

    fn focus_bounds(&self) -> Option<Rect> {
        let id = self.focus_order.focused()?;
        self.semantic_snapshot()?
            .nodes
            .into_iter()
            .find(|node| node.id == id)
            .map(|node| node.bounds)
    }

    // ---------------- document ----------------

    pub(super) fn open_path(&mut self, path: &Path) {
        self.last_path = Some(path.to_path_buf());
        match Doc::open(path) {
            Ok(d) => {
                self.doc = Some(d);
                self.page_pts.clear();
                self.pages.clear();
                self.page_queue.clear();
                self.queued.clear();
                self.thumbs.clear();
                self.thumb_queue.clear();
                self.thumb_queued.clear();
                self.enter_viewer(0);
            }
            Err(e) => {
                self.error = match e {
                    DocError::Open(m) | DocError::Render(m) => m,
                };
                self.screen = Screen::Error;
            }
        }
    }

    pub(super) fn open_file(&mut self, idx: usize) {
        let Some(f) = self.files.get(idx) else {
            return;
        };
        let path = f.path.clone();
        self.open_path(&path);
    }

    pub(super) fn enter_viewer(&mut self, page: usize) {
        self.page = page.min(self.page_count().saturating_sub(1));
        self.zoom = 1.0;
        self.zoom_i = 0;
        self.pan = self.home_pan_for(self.page);
        self.drag_dx = 0.0;
        self.slide = None;
        self.settle = None;
        self.screen = Screen::Viewer;
        self.anim = Some(Anim { open: true, t: 0.0 });
        // Chrome auto-shows on page open (fades in).
        self.chrome_vis = true;
        self.chrome_fade =
            ui::Tween::new(0.0, 1.0, CHROME_FADE_S, de_design::motion::BEZIER_STANDARD);
        self.request_page(self.page, self.zoom_i);
        self.prefetch_neighbors();
    }

    /// Re-scan the picker roots (header action + empty-state button).
    pub(super) fn rescan_picker(&mut self) {
        self.files = doc::scan(&doc::default_dirs());
        self.picker_scroll = 0.0;
        self.pressed_file = None;
    }

    /// Toggle viewer chrome visibility with a fade.
    pub(super) fn toggle_chrome(&mut self) {
        self.chrome_vis = !self.chrome_vis;
        let target = if self.chrome_vis { 1.0 } else { 0.0 };
        self.chrome_fade = ui::Tween::new(
            self.chrome_fade.value(),
            target,
            CHROME_FADE_S,
            de_design::motion::BEZIER_STANDARD,
        );
    }

    /// Current chrome opacity 0..=1 (drives every chrome draw).
    pub(super) fn chrome_alpha(&self) -> f32 {
        self.chrome_fade.value().clamp(0.0, 1.0)
    }

    /// Consume one semantic Back layer. Returns false at the picker root.
    pub(super) fn system_back(&mut self) -> bool {
        match self.screen {
            Screen::Viewer | Screen::Error => self.go_picker(),
            Screen::Overview => self.screen = Screen::Viewer,
            Screen::Picker => return false,
        }
        true
    }

    pub(super) fn go_picker(&mut self) {
        self.screen = Screen::Picker;
        self.doc = None;
        self.anim = None;
        self.touch = None;
        self.slide = None;
        self.settle = None;
        self.drag_dx = 0.0;
        self.back_pressed = false;
        self.grid_pressed = false;
        self.nav_pressed = None;
        self.picker_action_pressed = false;
        self.rescan_pressed = false;
        self.retry_pressed = false;
    }

    pub(super) fn page_count(&self) -> usize {
        self.doc.as_ref().map_or(0, Doc::page_count)
    }

    pub(super) fn page_pt(&mut self, idx: usize) -> (f32, f32) {
        if let Some(p) = self.page_pts.get(&idx) {
            return *p;
        }
        let p = self
            .doc
            .as_ref()
            .and_then(|d| d.page_size(idx))
            .unwrap_or((612.0, 792.0));
        self.page_pts.insert(idx, p);
        p
    }

    /// Fit scale (screen px per PDF pt) for page `idx`: page width fills the
    /// content area at zoom 1.
    fn base_scale(&mut self, idx: usize) -> f32 {
        let cw = chrome(self.cur_w.max(1), self.cur_h.max(1)).content.w;
        let (w_pt, _) = self.page_pt(idx);
        view::fit_width_scale(cw, w_pt)
    }

    /// px per pt to ask hayro for, for page `idx` at zoom bucket `z`
    /// (includes the supersample factor for zoom sharpness).
    fn render_scale(&mut self, idx: usize, z: usize) -> f32 {
        let zoom = view::ZOOM_STEPS[z.min(view::ZOOM_STEPS.len() - 1)];
        self.base_scale(idx) * zoom * view::SUPERSAMPLE
    }

    pub(super) fn request_page(&mut self, idx: usize, z: usize) {
        let n = self.page_count();
        if idx >= n || self.pages.contains_key(&(idx, z)) || self.queued.contains(&(idx, z)) {
            return;
        }
        let scale = self.render_scale(idx, z);
        self.queued.insert((idx, z));
        self.page_queue.push_back((idx, z, scale));
    }

    pub(super) fn prefetch_neighbors(&mut self) {
        let n = self.page_count();
        for d in [-2, -1, 1, 2] {
            let idx = self.page as i32 + d;
            if idx >= 0 && (idx as usize) < n {
                self.request_page(idx as usize, self.zoom_i);
            }
        }
        self.evict_page_cache();
    }

    pub(super) fn request_thumb(&mut self, idx: usize) {
        let n = self.page_count();
        if idx >= n || self.thumbs.contains_key(&idx) || self.thumb_queued.contains(&idx) {
            return;
        }
        self.thumb_queued.insert(idx);
        self.thumb_queue.push_back(idx);
    }

    /// Render at most one queued item: viewer pages first (they gate the UI),
    /// then overview thumbs.
    pub(super) fn pump(&mut self) {
        if let Some((idx, z, scale)) = self.page_queue.pop_front() {
            self.queued.remove(&(idx, z));
            let px = self
                .doc
                .as_ref()
                .and_then(|d| d.render_page(idx, scale).ok());
            self.pages.insert((idx, z), px);
            self.evict_page_cache();
            return;
        }
        if let Some(idx) = self.thumb_queue.pop_front() {
            self.thumb_queued.remove(&idx);
            let px = self.doc.as_ref().and_then(|d| {
                let (w_pt, _) = d.page_size(idx).unwrap_or((612.0, 792.0));
                let cw = (self.cur_w - ui::MARGIN * 2 - view::GRID_GAP * 2) / view::GRID_COLS;
                let scale = view::thumb_scale_for(w_pt, 792.0, cw.max(64));
                d.render_page(idx, scale).ok()
            });
            if self.thumbs.len() >= THUMB_CACHE_CAP {
                if let Some(k) = self.thumbs.keys().next().copied() {
                    self.thumbs.remove(&k);
                }
            }
            self.thumbs.insert(idx, px);
        }
    }

    fn evict_page_cache(&mut self) {
        // Keep only the current zoom bucket within ±2 pages; drop the rest.
        let cur = self.page;
        let z = self.zoom_i;
        self.pages
            .retain(|(idx, zz), _| *zz == z && idx.abs_diff(cur) <= 2);
        self.queued
            .retain(|(idx, zz)| *zz == z && idx.abs_diff(cur) <= 2);
        self.page_queue
            .retain(|(idx, zz, _)| *zz == z && idx.abs_diff(cur) <= 2);
        // Byte budget: drop farthest pages first if over cap.
        let mut total: usize = self.pages.values().flatten().map(|p| p.data.len()).sum();
        if total > PAGE_CACHE_BYTES {
            let mut keys: Vec<(usize, usize)> = self.pages.keys().copied().collect();
            keys.sort_by_key(|(idx, _)| idx.abs_diff(cur));
            for k in keys.into_iter().rev() {
                if let Some(Some(p)) = self.pages.remove(&k) {
                    total = total.saturating_sub(p.data.len());
                }
                if total <= PAGE_CACHE_BYTES {
                    break;
                }
            }
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.anim.is_some()
            || self.slide.is_some()
            || self.settle.is_some()
            || !self.chrome_fade.done()
            || !self.page_queue.is_empty()
            || !self.thumb_queue.is_empty()
    }
}

pub fn run(initial: Option<PathBuf>) {
    rabbiz_app_kit::run_app(PdfApp::new(initial));
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbiz_app_kit::{AppEvent, TestHarness};
    use std::time::{Duration, Instant};

    #[test]
    fn touch_cancel_settles_swipe_without_page_commit() {
        let mut h = TestHarness::new(PdfApp::new(None));
        let pos = Point::new(360, 800);
        h.send(AppEvent::TouchDown { id: 4, pos });
        h.state_mut().screen = Screen::Viewer;
        h.state_mut().touch = Some(Touch {
            id: 4,
            down: pos,
            prev: Point::new(pos.x - 120, pos.y),
            mode: Gesture::Swipe,
            last_t: Instant::now(),
            vx: -1.0,
        });
        h.state_mut().drag_dx = -120.0;
        h.state_mut().nav_pressed = Some(NavBtn::Next);

        assert!(h.cancel_touch(4).is_some());
        assert!(h.state().touch.is_none());
        assert!(h.state().nav_pressed.is_none());
        assert!(h.state().settle.is_some());
        assert_eq!(h.state().page, 0);
    }

    /// Drive picker → viewer → chrome-toggle → overview → back and save PNG
    /// evidence to /tmp/rabbiz-shots/pdf-*.png.
    #[test]
    fn evidence_screens() {
        let home = std::env::temp_dir().join(format!("rabbiz-pdf-home-{}", std::process::id()));
        let docs = home.join("Documents");
        std::fs::create_dir_all(&docs).unwrap();
        let pdf_path = docs.join("hello.pdf");
        std::fs::write(&pdf_path, crate::doc::tiny_pdf()).unwrap();
        let shots = std::path::Path::new("/tmp/rabbiz-shots");
        let mut app = PdfApp::new(None);
        app.files = doc::scan(&[docs]);
        let mut h = TestHarness::new(app);
        let _ = h.render(); // sets cur_w/cur_h
        h.save_png(&shots.join("pdf-picker.png")).unwrap();

        // Open the first document row.
        h.tap(Point::new(360, LIST_TOP + ROW_H / 2));
        h.settle(120, Duration::from_millis(16));
        h.save_png(&shots.join("pdf-viewer-on.png")).unwrap();

        // Single tap on the page (chrome toggle after the restyle).
        h.tap(Point::new(360, 800));
        h.settle(60, Duration::from_millis(16));
        h.save_png(&shots.join("pdf-viewer-tap.png")).unwrap();

        assert!(!h.state().chrome_vis);

        // Reveal the chrome again with a separate tap, then open the page overview.
        h.tap(Point::new(240, 800));
        h.settle(60, Duration::from_millis(16));
        let ch = chrome(720, 1600);
        h.tap(ch.grid_btn.center());
        h.settle(120, Duration::from_millis(16));
        assert_eq!(h.state().screen, Screen::Overview);
        h.save_png(&shots.join("pdf-overview.png")).unwrap();

        // Back from overview — should return to the viewer.
        h.tap(ch.back.center());
        h.settle(120, Duration::from_millis(16));
        assert_eq!(h.state().screen, Screen::Viewer);
        h.save_png(&shots.join("pdf-after-back.png")).unwrap();

        let _ = std::fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn back_walks_overview_viewer_picker_then_minimizes() {
        let mut h = TestHarness::new(PdfApp::new(None));
        h.state_mut().screen = Screen::Overview;
        h.back();
        assert_eq!(h.state().screen, Screen::Viewer);
        assert!(!h.minimize_requested());

        h.back();
        assert_eq!(h.state().screen, Screen::Picker);
        assert!(!h.minimize_requested());

        h.back();
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());
    }
}

#[cfg(test)]
mod accessibility_tests {
    use super::*;
    use rabbiz_app_kit::{AccessibleActionRequest, AppState, TestHarness, TextInputCtl};

    #[test]
    fn picker_tree_and_keyboard_focus_include_empty_state_actions() {
        let mut h = TestHarness::new(PdfApp::new(None));
        h.state_mut().files.clear();
        let _ = h.render();
        let tree = h.accessibility_snapshot().unwrap();
        assert_eq!(tree.validate(), Ok(()));
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.name == "Refresh PDF list"));
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.name == "Rescan Documents and Downloads"));

        h.key(0xff09, None);
        let _ = h.render();
        assert_eq!(h.state().focus_order.focused(), Some(A11Y_PICKER_REFRESH));
        h.key(0xff09, None);
        let _ = h.render();
        assert_eq!(h.state().focus_order.focused(), Some(A11Y_PICKER_RESCAN));
    }

    #[test]
    fn viewer_and_error_screens_have_valid_semantics_and_actions() {
        let mut h = TestHarness::new(PdfApp::new(None));
        h.state_mut().screen = Screen::Viewer;
        let _ = h.render();
        let tree = h.accessibility_snapshot().unwrap();
        assert_eq!(tree.validate(), Ok(()));
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.name == "Open page overview"));
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_VIEWER_OVERVIEW,
                action: AccessibleAction::Activate,
                value: None,
            },
            &TextInputCtl::default(),
        );
        assert!(frame.dirty);
        assert_eq!(h.state().screen, Screen::Overview);

        h.state_mut().screen = Screen::Error;
        h.state_mut().error = "Could not open document".into();
        h.state_mut().last_path = Some(PathBuf::from("/tmp/nonexistent-test.pdf"));
        let _ = h.render();
        let tree = h.accessibility_snapshot().unwrap();
        assert_eq!(tree.validate(), Ok(()));
        assert!(tree
            .nodes
            .iter()
            .any(|node| node.name == "Retry opening PDF"));
    }
}
