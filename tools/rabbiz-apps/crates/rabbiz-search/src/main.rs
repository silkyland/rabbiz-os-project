//! RabbizOS Search — fast native app + web search (`rabbiz-app-kit`).
//!
//! Launches directly from the Home search bar:
//! - Status-bar aware top search pill (auto-focused on open).
//! - Starts clean (no app clutter) until you start typing.
//! - Matching installed apps appear first (tap to launch).
//! - Native web search cards (domain + title + snippet) load asynchronously;
//!   tap any card or "Open in <Engine>" to launch in Chrome.
//! - Default search engine (Google, Perplexity, DuckDuckGo, Yahoo, Live) is
//!   configured in Settings (`Prefs::search_engine`).

mod apps;
mod cli;
mod web;

use std::time::{Duration, Instant};

use de_api::{Point, Size};
use de_config::Prefs;
use de_config::prefs::{search_engine_label, search_url};
use de_design::tokens;
use de_paint::text;
use rabbiz_app_kit::{
    AccessibilitySnapshot, AccessibleAction, AccessibleActionRequest, AccessibleNode,
    AccessibleRole, AccessibleState, AppEvent, AppFrame, AppState, Canvas, FocusOrder, Rect,
    TextBuffer, TextInputCtl, Theme, icons, ui,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose;

use apps::{AppItem, discover_apps, filter_apps, launch_app, open_url_in_browser};
use web::{WebHit, WebState, WebWorker};

const PAD: i32 = ui::MARGIN;
const TOP_Y: i32 = tokens::STATUS_BAR_HEIGHT + 16;
const BAR_H: i32 = 72;
const CONTENT_Y: i32 = TOP_Y + BAR_H + 18;
const APP_ROW_H: i32 = 84;
const ACTION_ROW_H: i32 = 80;
const WEB_CARD_H: i32 = 152;
const ROW_GAP: i32 = 12;
const DRAG_SLOP: i32 = 14;
const AUTO_SEARCH_DEBOUNCE: Duration = Duration::from_millis(450);
const A11Y_ROOT: u64 = 1;
const A11Y_BACK: u64 = 10;
const A11Y_SEARCH: u64 = 11;
const A11Y_CLEAR: u64 = 12;
const A11Y_OPEN_ENGINE: u64 = 13;
const A11Y_APP_BASE: u64 = 1_000;
const A11Y_WEB_BASE: u64 = 2_000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Hit {
    None,
    Back,
    SearchField,
    Clear,
    App(usize),
    OpenEngine,
    WebResult(usize),
}

#[derive(Debug, Clone)]
enum CardView {
    Section(String),
    AppRow { name: String },
    OpenEngineRow { engine: String, query: String },
    WebCard { hit: WebHit },
    StatusText(String),
}

#[derive(Debug, Clone)]
struct Placed {
    rect: Rect,
    view: CardView,
    hit: Hit,
}

struct TouchTrack {
    id: i32,
    start: Point,
    last: Point,
    scrolling: bool,
    hit: Hit,
}

struct SearchApp {
    size: Size,
    prefs: Prefs,
    installed: Vec<AppItem>,
    query: TextBuffer,
    focused: bool,
    auto_focused: bool,
    scroll: i32,
    touch: Option<TouchTrack>,
    worker: WebWorker,
    web: WebState,
    pending_web_at: Option<Instant>,
    last_edit: Instant,
    should_quit: bool,
    focus_order: FocusOrder,
}

impl SearchApp {
    fn new() -> Self {
        let prefs = Prefs::load();
        let installed = discover_apps();
        let mut app = Self {
            size: Size::new(720, 1600),
            prefs,
            installed,
            query: TextBuffer::new(),
            focused: true,
            auto_focused: false,
            scroll: 0,
            touch: None,
            worker: WebWorker::start(),
            web: WebState::default(),
            pending_web_at: None,
            last_edit: Instant::now(),
            should_quit: false,
            focus_order: FocusOrder::default(),
        };
        app.refresh_focus_order();
        let _ = app.focus_order.focus(A11Y_SEARCH);
        app
    }

    fn back_rect(&self) -> Rect {
        Rect::new(PAD, TOP_Y + 4, 64, BAR_H - 8)
    }

    fn field_rect(&self) -> Rect {
        let x = PAD + 74;
        Rect::new(x, TOP_Y, (self.size.w - x - PAD).max(120), BAR_H)
    }

    fn clear_rect(&self) -> Rect {
        let f = self.field_rect();
        Rect::new(f.x + f.w - 60, f.y + 4, 56, f.h - 8)
    }

    fn layout_cards(&self) -> (Vec<Placed>, i32) {
        let q = self.query.as_str().trim();
        if q.is_empty() {
            return (Vec::new(), 0);
        }
        let cw = (self.size.w - PAD * 2).max(160);
        let mut items = Vec::new();
        let mut y = CONTENT_Y - self.scroll;

        // 1. Matching apps first.
        let matched = filter_apps(&self.installed, q);
        if !matched.is_empty() {
            items.push(Placed {
                rect: Rect::new(PAD, y, cw, 34),
                view: CardView::Section("Apps".into()),
                hit: Hit::None,
            });
            y += 38;
            for (idx, app) in matched.iter().enumerate() {
                items.push(Placed {
                    rect: Rect::new(PAD, y, cw, APP_ROW_H),
                    view: CardView::AppRow {
                        name: app.name.clone(),
                    },
                    hit: Hit::App(idx),
                });
                y += APP_ROW_H + ROW_GAP;
            }
            y += 8;
        }

        // 2. Web search section (uses default engine configured in Settings).
        let engine_name = search_engine_label(&self.prefs.search_engine);
        items.push(Placed {
            rect: Rect::new(PAD, y, cw, 34),
            view: CardView::Section(format!("Web · {engine_name}")),
            hit: Hit::None,
        });
        y += 38;

        items.push(Placed {
            rect: Rect::new(PAD, y, cw, ACTION_ROW_H),
            view: CardView::OpenEngineRow {
                engine: engine_name.to_string(),
                query: q.to_string(),
            },
            hit: Hit::OpenEngine,
        });
        y += ACTION_ROW_H + ROW_GAP;

        if self.web.loading && self.web.query == q {
            items.push(Placed {
                rect: Rect::new(PAD, y, cw, 60),
                view: CardView::StatusText("Searching...".into()),
                hit: Hit::None,
            });
            y += 68;
        } else if let Some(err) = self.web.error.as_ref().filter(|_| self.web.query == q) {
            items.push(Placed {
                rect: Rect::new(PAD, y, cw, 60),
                view: CardView::StatusText(err.clone()),
                hit: Hit::None,
            });
            y += 68;
        } else if self.web.query == q {
            for (i, hit) in self.web.hits.iter().enumerate() {
                items.push(Placed {
                    rect: Rect::new(PAD, y, cw, WEB_CARD_H),
                    view: CardView::WebCard { hit: hit.clone() },
                    hit: Hit::WebResult(i),
                });
                y += WEB_CARD_H + ROW_GAP;
            }
        }

        let content_h = (y + self.scroll) - CONTENT_Y + ui::BOTTOM_SAFE + 24;
        (items, content_h.max(0))
    }

    fn max_scroll(&self) -> i32 {
        let (_, content_h) = self.layout_cards();
        let viewport = (self.size.h - CONTENT_Y).max(1);
        (content_h - viewport).max(0)
    }

    fn hit_at(&self, pos: Point) -> Hit {
        if self.back_rect().contains(pos) {
            return Hit::Back;
        }
        if !self.query.is_empty() && self.clear_rect().contains(pos) {
            return Hit::Clear;
        }
        if self.field_rect().contains(pos) {
            return Hit::SearchField;
        }
        if pos.y < CONTENT_Y {
            return Hit::None;
        }
        let (items, _) = self.layout_cards();
        for item in items {
            if item.hit != Hit::None && item.rect.contains(pos) {
                return item.hit;
            }
        }
        Hit::None
    }

    fn after_query_change(&mut self, ti: &TextInputCtl) {
        self.scroll = 0;
        self.last_edit = Instant::now();
        ti.set_surrounding(self.query.as_str(), self.query.cursor());
        if self.query.as_str().trim().is_empty() {
            self.pending_web_at = None;
            self.worker.clear();
            self.web = self.worker.snapshot();
        } else {
            self.pending_web_at = Some(Instant::now() + AUTO_SEARCH_DEBOUNCE);
        }
        self.refresh_focus_order();
    }

    fn trigger_web_search_now(&mut self) {
        self.pending_web_at = None;
        let q = self.query.as_str().trim().to_string();
        if !q.is_empty() {
            self.worker.search(&q);
            self.web = self.worker.snapshot();
        }
    }

    /// Semantic Back unwinds query/focus one layer at a time, then closes the
    /// transient Search overlay process (Search is not a Recents app).
    fn system_back(&mut self, ti: &TextInputCtl) {
        if !self.query.is_empty() {
            self.query.clear();
            self.after_query_change(ti);
        } else if self.focused {
            self.focused = false;
            ti.deactivate();
        } else {
            ti.deactivate();
            self.should_quit = true;
        }
    }

    fn activate_hit(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            Hit::Back => self.system_back(ti),
            Hit::SearchField => {
                let _ = self.focus_order.focus(A11Y_SEARCH);
                self.focused = true;
                ti.activate(ContentPurpose::Normal);
                ti.set_surrounding(self.query.as_str(), self.query.cursor());
            }
            Hit::Clear => {
                let _ = self.focus_order.focus(A11Y_SEARCH);
                self.query.clear();
                self.after_query_change(ti);
                self.focused = true;
                ti.activate(ContentPurpose::Normal);
            }
            Hit::App(idx) => {
                let q = self.query.as_str().to_string();
                let matched = filter_apps(&self.installed, &q);
                if let Some(app) = matched.get(idx) {
                    launch_app(app);
                    ti.deactivate();
                    self.should_quit = true;
                }
            }
            Hit::OpenEngine => {
                let q = self.query.as_str().trim();
                if !q.is_empty() {
                    let url = search_url(&self.prefs.search_engine, q);
                    open_url_in_browser(&url);
                    ti.deactivate();
                    self.should_quit = true;
                }
            }
            Hit::WebResult(idx) => {
                if let Some(item) = self.web.hits.get(idx) {
                    open_url_in_browser(&item.url);
                    ti.deactivate();
                    self.should_quit = true;
                }
            }
            Hit::None => {}
        }
    }

    fn frame(&self, dirty: bool) -> AppFrame {
        let animating = self.web.loading || self.pending_web_at.is_some();
        AppFrame {
            dirty,
            animating,
            quit: self.should_quit,
        }
    }

    fn refresh_focus_order(&mut self) {
        let mut ids = vec![A11Y_BACK, A11Y_SEARCH];
        if !self.query.is_empty() {
            ids.push(A11Y_CLEAR);
        }
        let (items, _) = self.layout_cards();
        for item in items {
            if !self.visible_result_rect(item.rect).is_empty() {
                match item.hit {
                    Hit::App(index) => ids.push(A11Y_APP_BASE + index as u64),
                    Hit::OpenEngine => ids.push(A11Y_OPEN_ENGINE),
                    Hit::WebResult(index) => ids.push(A11Y_WEB_BASE + index as u64),
                    _ => {}
                }
            }
        }
        self.focus_order.set_ids(ids);
        if self.focus_order.focused().is_none() {
            let _ = self.focus_order.focus(A11Y_SEARCH);
        }
    }

    fn visible_result_rect(&self, rect: Rect) -> Rect {
        let left = rect.x.max(0);
        let top = rect.y.max(CONTENT_Y);
        let right = rect.right().min(self.size.w);
        let bottom = rect.bottom().min(self.size.h - ui::BOTTOM_SAFE);
        if right <= left || bottom <= top {
            Rect::ZERO
        } else {
            Rect::new(left, top, right - left, bottom - top)
        }
    }

    fn accessibility_hit(&self, target: u64) -> Option<Hit> {
        match target {
            A11Y_BACK => Some(Hit::Back),
            A11Y_SEARCH => Some(Hit::SearchField),
            A11Y_CLEAR if !self.query.is_empty() => Some(Hit::Clear),
            A11Y_OPEN_ENGINE if !self.query.as_str().trim().is_empty() => Some(Hit::OpenEngine),
            id if id >= A11Y_APP_BASE && id < A11Y_WEB_BASE => {
                Some(Hit::App((id - A11Y_APP_BASE) as usize))
            }
            id if id >= A11Y_WEB_BASE => Some(Hit::WebResult((id - A11Y_WEB_BASE) as usize)),
            _ => None,
        }
    }

    fn node(
        id: u64,
        parent: u64,
        role: AccessibleRole,
        name: String,
        value: Option<String>,
        bounds: Rect,
        focused: bool,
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
                ..AccessibleState::default()
            },
            actions: vec![AccessibleAction::Focus, AccessibleAction::Activate],
        }
    }

    fn semantic_tree(&self) -> AccessibilitySnapshot {
        let focused = self.focus_order.focused();
        let mut nodes = vec![AccessibleNode {
            id: A11Y_ROOT,
            parent: None,
            role: AccessibleRole::Window,
            name: "Search".into(),
            value: None,
            bounds: Rect::new(0, 0, self.size.w, self.size.h),
            state: AccessibleState::default(),
            actions: vec![],
        }];
        nodes.push(Self::node(
            A11Y_BACK,
            A11Y_ROOT,
            AccessibleRole::Button,
            "Back".into(),
            None,
            self.back_rect(),
            focused == Some(A11Y_BACK),
        ));
        let mut search = Self::node(
            A11Y_SEARCH,
            A11Y_ROOT,
            AccessibleRole::TextField,
            "Search apps and web".into(),
            Some(self.query.as_str().into()),
            self.field_rect(),
            focused == Some(A11Y_SEARCH),
        );
        search.actions.push(AccessibleAction::SetValue);
        nodes.push(search);
        if !self.query.is_empty() {
            nodes.push(Self::node(
                A11Y_CLEAR,
                A11Y_ROOT,
                AccessibleRole::Button,
                "Clear search".into(),
                None,
                self.clear_rect(),
                focused == Some(A11Y_CLEAR),
            ));
        }

        let (items, _) = self.layout_cards();
        let mut result_nodes = Vec::new();
        for item in items {
            let bounds = self.visible_result_rect(item.rect);
            if bounds.is_empty() {
                continue;
            }
            let (id, name) = match item.hit {
                Hit::App(index) => {
                    let q = self.query.as_str();
                    let matched = filter_apps(&self.installed, q);
                    let Some(app) = matched.get(index) else {
                        continue;
                    };
                    (
                        A11Y_APP_BASE + index as u64,
                        if app.name.trim().is_empty() {
                            app.id.clone()
                        } else {
                            app.name.clone()
                        },
                    )
                }
                Hit::OpenEngine => {
                    let engine = search_engine_label(&self.prefs.search_engine);
                    (
                        A11Y_OPEN_ENGINE,
                        format!("Open {} in {engine}", self.query.as_str().trim()),
                    )
                }
                Hit::WebResult(index) => {
                    let Some(hit) = self.web.hits.get(index) else {
                        continue;
                    };
                    (
                        A11Y_WEB_BASE + index as u64,
                        format!("{} — {}", hit.domain, hit.title),
                    )
                }
                _ => continue,
            };
            result_nodes.push(Self::node(
                id,
                A11Y_ROOT,
                AccessibleRole::Button,
                name,
                None,
                bounds,
                focused == Some(id),
            ));
        }
        nodes.extend(result_nodes);
        nodes[0].bounds = Rect::new(0, 0, self.size.w, self.size.h);
        nodes[0].name = "Search".into();
        AccessibilitySnapshot {
            root: A11Y_ROOT,
            nodes,
        }
    }
}

impl AppState for SearchApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::SEARCH
    }

    fn title(&self) -> &'static str {
        "Search"
    }

    fn needs_tick(&self) -> bool {
        !self.auto_focused || self.web.loading || self.pending_web_at.is_some()
    }

    fn handle_event(&mut self, event: AppEvent, ti: &TextInputCtl) -> AppFrame {
        match event {
            AppEvent::Back => {
                self.system_back(ti);
                self.frame(true)
            }
            AppEvent::TouchDown { id, pos } => {
                let hit = self.hit_at(pos);
                self.touch = Some(TouchTrack {
                    id,
                    start: pos,
                    last: pos,
                    scrolling: false,
                    hit,
                });
                self.frame(false)
            }
            AppEvent::TouchMove { id, pos } => {
                if let Some(t) = self.touch.as_mut().filter(|t| t.id == id) {
                    let dy = pos.y - t.last.y;
                    t.last = pos;
                    if !t.scrolling && (pos.y - t.start.y).abs() > DRAG_SLOP {
                        t.scrolling = true;
                    }
                    if t.scrolling {
                        let max_s = self.max_scroll();
                        self.scroll = (self.scroll - dy).clamp(0, max_s);
                        return self.frame(true);
                    }
                }
                self.frame(false)
            }
            AppEvent::TouchUp { id, pos } => {
                if let Some(t) = self.touch.take().filter(|t| t.id == id) {
                    if !t.scrolling {
                        let hit = self.hit_at(pos);
                        if hit == t.hit {
                            self.activate_hit(hit, ti);
                            return self.frame(true);
                        }
                    }
                }
                self.frame(false)
            }
            AppEvent::TouchCancel { id, .. } => {
                if self.touch.as_ref().is_some_and(|t| t.id == id) {
                    self.touch = None;
                    return self.frame(true);
                }
                self.frame(false)
            }
            AppEvent::Scroll { dy, .. } => {
                let max_s = self.max_scroll();
                self.scroll = (self.scroll + (dy * 32.0).round() as i32).clamp(0, max_s);
                self.frame(true)
            }
            AppEvent::TextCommit(s) => {
                if !s.is_empty() {
                    self.query.insert(&s);
                    self.after_query_change(ti);
                    return self.frame(true);
                }
                self.frame(false)
            }
            AppEvent::TextBackspace(n) => {
                for _ in 0..n.max(1) {
                    self.query.backspace();
                }
                self.after_query_change(ti);
                self.frame(true)
            }
            AppEvent::Key { keysym, utf8 } => {
                match keysym {
                    0xff09 | 0xfe20 => {
                        self.refresh_focus_order();
                        let reverse = keysym == 0xfe20;
                        if let Some(id) = self.focus_order.next(reverse) {
                            self.focused = id == A11Y_SEARCH;
                            if self.focused {
                                ti.activate(ContentPurpose::Normal);
                                ti.set_surrounding(self.query.as_str(), self.query.cursor());
                            } else {
                                ti.deactivate();
                            }
                        }
                        return self.frame(true);
                    }
                    0xff1b => {
                        if !self.query.is_empty() {
                            self.query.clear();
                            self.after_query_change(ti);
                            return self.frame(true);
                        }
                        ti.deactivate();
                        self.should_quit = true;
                        return self.frame(true);
                    }
                    0xff0d => {
                        let target = self.focus_order.focused().unwrap_or(A11Y_SEARCH);
                        if target == A11Y_SEARCH {
                            ti.deactivate();
                            self.focused = false;
                            self.trigger_web_search_now();
                        } else if let Some(hit) = self.accessibility_hit(target) {
                            self.activate_hit(hit, ti);
                        }
                        return self.frame(true);
                    }
                    0x20 => {
                        let target = self.focus_order.focused().unwrap_or(A11Y_SEARCH);
                        if target != A11Y_SEARCH {
                            if let Some(hit) = self.accessibility_hit(target) {
                                self.activate_hit(hit, ti);
                                return self.frame(true);
                            }
                        }
                        if let Some(s) = utf8.filter(|s| !s.is_empty()) {
                            self.query.insert(&s);
                            self.after_query_change(ti);
                        }
                        return self.frame(true);
                    }
                    0xff08 => {
                        self.query.backspace();
                        self.after_query_change(ti);
                        return self.frame(true);
                    }
                    0xff51 => {
                        self.query.move_left();
                        ti.set_surrounding(self.query.as_str(), self.query.cursor());
                        return self.frame(true);
                    }
                    0xff53 => {
                        self.query.move_right();
                        ti.set_surrounding(self.query.as_str(), self.query.cursor());
                        return self.frame(true);
                    }
                    _ => {
                        if let Some(s) = utf8.filter(|s| !s.is_empty()) {
                            self.query.insert(&s);
                            self.after_query_change(ti);
                            return self.frame(true);
                        }
                    }
                }
                self.frame(false)
            }
            AppEvent::Tick(_) => {
                let mut dirty = false;
                if !self.auto_focused {
                    self.auto_focused = true;
                    self.focused = true;
                    ti.activate(ContentPurpose::Normal);
                    ti.set_surrounding(self.query.as_str(), self.query.cursor());
                    dirty = true;
                }
                if let Some(at) = self.pending_web_at {
                    if Instant::now() >= at {
                        self.trigger_web_search_now();
                        dirty = true;
                    }
                }
                let snap = self.worker.snapshot();
                if snap.seq != self.web.seq
                    || snap.loading != self.web.loading
                    || snap.hits.len() != self.web.hits.len()
                    || snap.error != self.web.error
                {
                    self.web = snap;
                    dirty = true;
                }
                if dirty {
                    self.refresh_focus_order();
                }
                self.frame(dirty)
            }
            AppEvent::PointerMove { .. } | AppEvent::PointerButton { .. } => self.frame(false),
        }
    }

    fn render(&mut self, c: &mut Canvas, t: &Theme) {
        self.size = c.size();
        self.refresh_focus_order();
        c.fill_rect(Rect::new(0, 0, self.size.w, self.size.h), t.bg);

        // 1. Scrollable results area first (clipped below CONTENT_Y by sticky header).
        let (items, _) = self.layout_cards();
        if self.query.as_str().trim().is_empty() {
            let msg = format!(
                "Search apps or {}",
                search_engine_label(&self.prefs.search_engine)
            );
            ui::draw_centered(
                c,
                &msg,
                &ui::body(t.text3),
                Rect::new(PAD, CONTENT_Y + 96, self.size.w - PAD * 2, 56),
            );
        } else {
            for item in &items {
                if item.rect.y + item.rect.h < CONTENT_Y || item.rect.y > self.size.h {
                    continue;
                }
                match &item.view {
                    CardView::Section(label) => {
                        ui::draw_text(
                            c,
                            label,
                            &ui::label(t.text3),
                            item.rect.x + 6,
                            item.rect.y + 4,
                            Some(item.rect.w - 12),
                        );
                    }
                    CardView::AppRow { name } => {
                        c.fill_rounded_rect(item.rect, 22.0, t.surface1);
                        let av = Rect::new(item.rect.x + 16, item.rect.y + 16, 52, 52);
                        c.fill_rounded_rect(av, 16.0, t.accent_dim);
                        let initial: String = name.chars().take(1).collect();
                        ui::draw_centered(
                            c,
                            &initial,
                            &ui::styled(24.0, 600, t.text_on_accent),
                            av,
                        );
                        ui::draw_text(
                            c,
                            name,
                            &ui::body(t.text),
                            av.x + av.w + 18,
                            item.rect.y + 28,
                            Some(item.rect.w - 108),
                        );
                    }
                    CardView::OpenEngineRow { engine, query } => {
                        c.fill_rounded_rect(item.rect, 22.0, t.surface2);
                        let ic = Rect::new(item.rect.x + 16, item.rect.y + 16, 48, 48);
                        c.fill_rounded_rect(ic, 24.0, t.accent);
                        ui::draw_centered(
                            c,
                            icons::SEARCH,
                            &text::LabelStyle::icon(26.0, t.text_on_accent),
                            ic,
                        );
                        let title = format!("Open \"{query}\" in {engine}");
                        ui::draw_text(
                            c,
                            &title,
                            &ui::body(t.text),
                            ic.x + ic.w + 16,
                            item.rect.y + 26,
                            Some(item.rect.w - 120),
                        );
                        ui::draw_centered(
                            c,
                            icons::CHEVRON_RIGHT,
                            &text::LabelStyle::icon(26.0, t.text3),
                            Rect::new(item.rect.x + item.rect.w - 46, item.rect.y + 20, 36, 40),
                        );
                    }
                    CardView::WebCard { hit } => {
                        c.fill_rounded_rect(item.rect, 22.0, t.surface1);
                        let tx = item.rect.x + 20;
                        let tw = item.rect.w - 40;
                        ui::draw_text(
                            c,
                            &hit.domain,
                            &ui::caption(t.accent),
                            tx,
                            item.rect.y + 16,
                            Some(tw),
                        );
                        ui::draw_text(
                            c,
                            &hit.title,
                            &ui::styled(24.0, 600, t.text),
                            tx,
                            item.rect.y + 44,
                            Some(tw),
                        );
                        if !hit.snippet.is_empty() {
                            ui::draw_text(
                                c,
                                &hit.snippet,
                                &ui::label(t.text2),
                                tx,
                                item.rect.y + 84,
                                Some(tw),
                            );
                        }
                    }
                    CardView::StatusText(msg) => {
                        ui::draw_text(
                            c,
                            msg,
                            &ui::body(t.text3),
                            item.rect.x + 12,
                            item.rect.y + 16,
                            Some(item.rect.w - 24),
                        );
                    }
                }
            }
        }

        // 2. Sticky top header (below status bar).
        c.fill_rect(Rect::new(0, 0, self.size.w, CONTENT_Y - 4), t.bg);

        // Back button.
        let back = self.back_rect();
        c.fill_rounded_rect(back, 32.0, t.surface2);
        ui::draw_centered(c, icons::BACK, &text::LabelStyle::icon(28.0, t.text), back);

        // Single clean search input pill.
        let field = self.field_rect();
        c.fill_rounded_rect(field, 36.0, t.surface2);
        if self.focused {
            ui::stroke_rounded(c, t, field, 36.0, t.accent, 2);
        }
        let q = self.query.as_str();
        let text_x = field.x + 24;
        let text_w = field.w - if q.is_empty() { 44 } else { 84 };
        if q.is_empty() {
            ui::draw_text(
                c,
                "Search apps & web...",
                &ui::body(t.text3),
                text_x,
                field.y + 22,
                Some(text_w),
            );
        } else {
            ui::draw_text(c, q, &ui::body(t.text), text_x, field.y + 22, Some(text_w));
            let clr = self.clear_rect();
            ui::draw_centered(c, icons::CLOSE, &text::LabelStyle::icon(26.0, t.text3), clr);
        }

        if let Some(id) = self.focus_order.focused() {
            if let Some(node) = self.semantic_tree().nodes.iter().find(|node| node.id == id) {
                ui::stroke_rounded(c, t, node.bounds, 22.0, t.accent, 3);
            }
        }
    }

    fn accessibility_snapshot(&self) -> Option<AccessibilitySnapshot> {
        Some(self.semantic_tree())
    }

    fn handle_accessibility_action(
        &mut self,
        target_node: u64,
        action: AccessibleAction,
        ti: &TextInputCtl,
    ) -> AppFrame {
        self.refresh_focus_order();
        let tree = self.semantic_tree();
        let Some(node) = tree.nodes.iter().find(|node| node.id == target_node) else {
            return AppFrame::default();
        };
        if !node.actions.contains(&action) {
            return AppFrame::default();
        }
        match action {
            AccessibleAction::Focus => {
                if !self.focus_order.focus(target_node) {
                    return AppFrame::default();
                }
                self.focused = target_node == A11Y_SEARCH;
                if self.focused {
                    ti.activate(ContentPurpose::Normal);
                    ti.set_surrounding(self.query.as_str(), self.query.cursor());
                } else {
                    ti.deactivate();
                }
            }
            AccessibleAction::Activate => {
                let Some(hit) = self.accessibility_hit(target_node) else {
                    return AppFrame::default();
                };
                let _ = self.focus_order.focus(target_node);
                self.activate_hit(hit, ti);
            }
            _ => return AppFrame::default(),
        }
        self.frame(true)
    }

    fn handle_accessibility_request(
        &mut self,
        request: AccessibleActionRequest,
        ti: &TextInputCtl,
    ) -> AppFrame {
        if request.target_node == A11Y_SEARCH && request.action == AccessibleAction::SetValue {
            self.refresh_focus_order();
            let valid = self.semantic_tree().nodes.iter().any(|node| {
                node.id == A11Y_SEARCH && node.actions.contains(&AccessibleAction::SetValue)
            });
            let Some(value) = request.value else {
                return AppFrame::default();
            };
            if !valid {
                return AppFrame::default();
            }
            self.query.clear();
            self.query.insert(&value);
            let _ = self.focus_order.focus(A11Y_SEARCH);
            self.focused = true;
            self.after_query_change(ti);
            ti.activate(ContentPurpose::Normal);
            ti.set_surrounding(self.query.as_str(), self.query.cursor());
            return self.frame(true);
        }
        self.handle_accessibility_action(request.target_node, request.action, ti)
    }
}

#[cfg(test)]
mod accessibility_tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn snapshot_exposes_search_and_visible_results_with_valid_focus_order() {
        let mut app = SearchApp::new();
        app.installed = vec![AppItem {
            id: "rabbiz-clock.desktop".into(),
            name: "Clock".into(),
            exec: "rabbiz-clock".into(),
        }];
        app.query.insert("clock");
        app.after_query_change(&TextInputCtl::default());
        let snapshot = app.accessibility_snapshot().unwrap();
        assert_eq!(snapshot.validate(), Ok(()));
        assert!(snapshot.nodes.iter().any(|node| {
            node.id == A11Y_SEARCH
                && node.role == AccessibleRole::TextField
                && node.value.as_deref() == Some("clock")
        }));
        assert!(snapshot.nodes.iter().any(|node| {
            node.id == A11Y_APP_BASE
                && node.role == AccessibleRole::Button
                && node.name == "Clock"
                && node.bounds.h > 0
        }));
        assert!(
            snapshot
                .focusable_ids()
                .contains(&app.focus_order.focused().unwrap())
        );
    }

    #[test]
    fn accessible_search_focus_and_activation_share_normal_input_path() {
        let mut h = TestHarness::new(SearchApp::new());
        let ti = TextInputCtl::default();
        let frame =
            h.state_mut()
                .handle_accessibility_action(A11Y_SEARCH, AccessibleAction::Focus, &ti);
        assert!(frame.dirty);
        assert!(h.state().focused);
        assert_eq!(h.state().focus_order.focused(), Some(A11Y_SEARCH));
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_SEARCH,
                action: AccessibleAction::SetValue,
                value: Some("clock".into()),
            },
            &ti,
        );
        assert!(frame.dirty);
        assert_eq!(h.state().query.as_str(), "clock");
        assert!(ti.is_active());
        let frame =
            h.state_mut()
                .handle_accessibility_action(999_999, AccessibleAction::Activate, &ti);
        assert!(!frame.dirty, "stale hidden controls must be ignored");
    }

    #[test]
    fn keyboard_traversal_moves_between_back_and_search() {
        let mut h = TestHarness::new(SearchApp::new());
        h.key(0xff09, None);
        assert_eq!(h.state().focus_order.focused(), Some(A11Y_BACK));
        assert!(!h.state().focused);
        h.key(0xfe20, None);
        assert_eq!(h.state().focus_order.focused(), Some(A11Y_SEARCH));
        assert!(h.state().focused);
    }

    #[test]
    fn space_activates_focused_back_control() {
        let mut h = TestHarness::new(SearchApp::new());
        h.key(0xff09, None);
        assert_eq!(h.state().focus_order.focused(), Some(A11Y_BACK));
        let frame = h.key(0x20, Some(" "));
        assert!(frame.quit);
        assert!(h.quit_requested());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_cancel_clears_tracking_without_activation() {
        let mut h = rabbiz_app_kit::TestHarness::new(SearchApp::new());
        let pos = Point::new(360, 500);
        h.send(AppEvent::TouchDown { id: 2, pos });
        assert!(h.state().touch.is_some());
        assert!(h.cancel_touch(2).is_some());
        assert!(h.state().touch.is_none());
        assert!(h.state().query.as_str().is_empty());
        assert!(!h.state().should_quit);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pos) = args.iter().position(|a| a == "--cli") {
        std::process::exit(cli::run(&args[pos + 1..]));
    }
    if args.iter().any(|a| a == "--mcp") {
        rabbiz_app_kit::mcp::serve(cli::TOOLS, "rabbiz-search", "0.1.0");
    }
    rabbiz_app_kit::run_app(SearchApp::new());
}

#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn back_clears_query_defocuses_then_quits_at_root() {
        let mut h = TestHarness::new(SearchApp::new());
        h.state_mut().query.insert("rabbiz");

        h.back();
        assert!(h.state().query.is_empty());
        assert!(h.state().focused);
        assert!(!h.quit_requested());
        assert!(!h.minimize_requested());

        h.back();
        assert!(!h.state().focused);
        assert!(!h.quit_requested());
        assert!(!h.minimize_requested());

        let frame = h.back();
        assert!(frame.quit);
        assert!(h.quit_requested());
        assert!(!h.minimize_requested());
        assert!(h.state().should_quit);
    }
}
