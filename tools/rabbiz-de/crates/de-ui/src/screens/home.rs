//! P2 home (M3-T2): wallpaper + parallax, status bar, compact Smart Widget
//! (clock/date/charging line), 4×4 icon grid for the current page, page
//! dots, the drawer pill, and the pinned dock.
//!
//! The render is pure data-in/pixels-out: the compositor passes a wallpaper
//! already cover-scaled and parallax-shifted (`de-paint::wallpaper`), icon
//! pixels when `de-apps` resolved them, and the page index — so golden
//! frames stay deterministic and device frames just feed real data.

use de_api::{Pixels, Point, Rect, Size};
use de_design::tokens::{self, Theme};
use de_design::type_scale::TITLE;
use de_paint::{text, Canvas};

use crate::chrome::{self, style, IconEntry, StatusInfo};
use crate::i18n::Strings;
use crate::press::PressPaint;

/// Drop shadow behind home icon labels: 1 px down, 40 % black (the
/// Launcher3 on-wallpaper pattern; the label colour alone is not enough on
/// ember's lighter bands).
const LABEL_SHADOW: [u8; 4] = [0x00, 0x00, 0x00, 0x66];

/// Geometry follows the Stitch light home (docs/DE-DESIGN-LIGHT-TOKENS.md,
/// assets/design/light-v1/home.png) scaled to 720 px: a big clock and date
/// at the left, a rounded search card, 4 columns of 112 px tiles, a small
/// "All apps" pill and a floating five-slot dock.
const CELL_W: i32 = 168;
const CELL_H: i32 = 172;
const GRID_Y: i32 = 580;
const ICON: i32 = 112;
const DOCK_ICON: i32 = 100;
/// Left edge of the clock, date and search card.
const LEFT: i32 = 44;
const SEARCH_CARD_Y: i32 = 414;
const SEARCH_CARD_H: i32 = 124;
/// Portrait drawer-pill width: 200 px clipped the rounded end of the Thai
/// "แอปทั้งหมด" label (ends 4 px from the edge); 208 px keeps 12 px clear
/// without shrinking the body text.
const PILL_W: i32 = 208;
/// Icons per home page: 4×4 portrait, 8×2 landscape (same count, so page
/// membership never changes when the device is turned).
pub const PAGE_SIZE: usize = 16;

/// Everything the layout depends on the output shape for. Portrait is the
/// original design (the constants above); landscape moves the clock, search
/// card and drawer pill into one header row, lays the 16 icons out 8×2 and
/// shrinks the dock so everything fits a ~720 px tall panel.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geo {
    landscape: bool,
    cols: i32,
    cell_w: i32,
    cell_h: i32,
    grid_x: i32,
    grid_y: i32,
    icon: i32,
    dock_icon: i32,
    dock: Rect,
    dock_radius: f32,
    search: Rect,
    pill: Rect,
    clock_xy: (i32, i32),
    clock_size: f32,
    date_xy: (i32, i32),
    charging_xy: (i32, i32),
}

fn geo(size: Size) -> Geo {
    if size.w > size.h {
        let cell_w = 150;
        let cols = 8;
        let search = Rect::new(520, 78, (size.w - 520 - 260 - LEFT - 16).max(200), 92);
        Geo {
            landscape: true,
            cols,
            cell_w,
            cell_h: 160,
            grid_x: (size.w - cell_w * cols) / 2,
            grid_y: 220,
            icon: 104,
            dock_icon: 84,
            dock: Rect::new(16, size.h - 156, size.w - 32, 112),
            dock_radius: 48.0,
            search,
            pill: Rect::new(search.x + search.w + 16, search.y + 18, 220, 84),
            clock_xy: (LEFT - 2, 60),
            clock_size: 96.0,
            date_xy: (LEFT, 164),
            charging_xy: (LEFT, 204),
        }
    } else {
        Geo {
            landscape: false,
            cols: 4,
            cell_w: CELL_W,
            cell_h: CELL_H,
            grid_x: (size.w - CELL_W * 4) / 2,
            grid_y: GRID_Y,
            icon: ICON,
            dock_icon: DOCK_ICON,
            dock: Rect::new(16, size.h - 220, size.w - 32, 150),
            dock_radius: 60.0,
            search: Rect::new(LEFT, SEARCH_CARD_Y, size.w - LEFT * 2, SEARCH_CARD_H),
            pill: Rect::new((size.w - PILL_W) / 2, size.h - 308, PILL_W, 84),
            clock_xy: (LEFT - 4, 118),
            clock_size: 156.0,
            date_xy: (LEFT, 318),
            charging_xy: (LEFT, 360),
        }
    }
}

/// Everything the home screen paints.
pub struct HomeModel<'a> {
    pub status: StatusInfo,
    /// "09:41" — compositor-formatted.
    pub clock: &'a str,
    /// "Mon, 9 Jun" — compositor-formatted, localized.
    pub date: &'a str,
    /// Charging label under the clock ("" hides it).
    pub charging: &'a str,
    /// Wallpaper already cover-scaled + parallax-shifted to output size.
    /// `None` paints the theme canvas (sim/tests).
    pub wallpaper: Option<&'a Pixels>,
    /// Current-page icons (≤ 16, already ordered by `Catalog::home_order`).
    pub apps: &'a [IconEntry],
    /// Dock entries (≤ 6, from `Catalog::dock`).
    pub dock: &'a [IconEntry],
    /// Current page (0-based) and page count (≥ 1) for the dots.
    pub page: usize,
    pub page_count: usize,
    /// The active drag is over the remove target; turn the drawer pill into
    /// an explicit destructive drop affordance.
    pub removing_app: bool,
    /// Icon under a touch-down (matched by `IconEntry.id`) plus its current
    /// press paint: state layer + 0.96 scale from `de-design::motion`.
    pub press: Option<(&'a str, PressPaint)>,
}

impl<'a> HomeModel<'a> {
    /// Convenience for sim/tests: static data, no wallpaper.
    #[must_use]
    pub fn demo(clock: &'a str, apps: &'a [IconEntry]) -> Self {
        Self {
            status: StatusInfo::new(clock, "86"),
            clock,
            date: "",
            charging: "",
            wallpaper: None,
            apps,
            dock: &[],
            page: 0,
            page_count: 1,
            removing_app: false,
            press: None,
        }
    }
}

/// Pages needed for `n` apps.
#[must_use]
pub const fn pages_for(n: usize) -> usize {
    if n == 0 {
        1
    } else {
        n.div_ceil(PAGE_SIZE)
    }
}

/// Slice of `apps` living on `page` (empty when out of range).
#[must_use]
pub fn page_slice(apps: &[IconEntry], page: usize) -> &[IconEntry] {
    let start = page * PAGE_SIZE;
    if start >= apps.len() {
        return &[];
    }
    &apps[start..(start + PAGE_SIZE).min(apps.len())]
}

/// What a tap on the home screen hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeHit {
    /// Grid icon at page-local index (`0..apps_on_page`).
    Grid(usize),
    /// Dock slot index.
    Dock(usize),
    /// The search card (→ opens search).
    Search,
    /// The small "All apps" pill above the dock (→ opens the app drawer).
    Drawer,
}

fn grid_cell(size: Size, index: usize) -> Rect {
    let g = geo(size);
    let x = g.grid_x + (index as i32 % g.cols) * g.cell_w;
    let y = g.grid_y + (index as i32 / g.cols) * g.cell_h;
    Rect::new(x, y, g.cell_w, g.cell_h)
}

pub fn dock_shelf(size: Size) -> Rect {
    geo(size).dock
}

fn search_card(size: Size) -> Rect {
    geo(size).search
}

/// The small "All apps" pill above the dock: opens the app drawer.
fn drawer_pill(size: Size) -> Rect {
    geo(size).pill
}

/// Glyph and locale key painted inside the drawer pill. At rest it names the
/// action (apps glyph + the drawer title, also used by its a11y node); while
/// an app is dragged over it, it turns into the remove target.
fn pill_ink(removing: bool) -> (&'static str, &'static str) {
    if removing {
        ("\u{e872}", "home.remove_from_home") // delete
    } else {
        ("\u{e5c3}", "drawer.title") // apps
    }
}

fn grid_icon(size: Size, cell: Rect) -> Rect {
    let g = geo(size);
    Rect::new(cell.x + (g.cell_w - g.icon) / 2, cell.y + 6, g.icon, g.icon)
}

pub fn dock_icon(size: Size, dock: Rect, index: usize, slots: usize) -> Rect {
    let d = geo(size).dock_icon;
    let slots = slots.clamp(1, 6) as i32;
    let cell = dock.w as f32 / slots as f32;
    let cx = dock.x as f32 + cell * (index.min(slots as usize - 1) as f32 + 0.5);
    Rect::new(cx.round() as i32 - d / 2, dock.y + (dock.h - d) / 2, d, d)
}

/// Exact painted icon bounds for a launch from a grid cell or dock slot.
#[must_use]
pub fn icon_rect(size: Size, hit: HomeHit, dock_len: usize) -> Option<Rect> {
    match hit {
        HomeHit::Grid(i) => Some(grid_icon(size, grid_cell(size, i))),
        HomeHit::Dock(i) => Some(dock_icon(size, dock_shelf(size), i, dock_len.clamp(1, 6))),
        HomeHit::Search | HomeHit::Drawer => None,
    }
}

/// Visible, painted bounds for keyboard and accessibility focus. App icon
/// bounds match their tiles; the two shell actions use their full hit target.
#[must_use]
pub fn focus_rect(size: Size, hit: HomeHit, dock_len: usize) -> Option<Rect> {
    match hit {
        HomeHit::Search => Some(search_card(size)),
        HomeHit::Drawer => Some(drawer_pill(size)),
        _ => icon_rect(size, hit, dock_len),
    }
}

/// Hit-test `pos` against the same geometry [`render`] paints: grid cells,
/// the drawer pill, dock slots. Pure — `de-core` calls it on
/// [`crate::gestures::Gesture::Tap`].
#[must_use]
pub fn hit_test(size: Size, pos: Point, apps_on_page: usize, dock_len: usize) -> Option<HomeHit> {
    if chrome::touch::expand(search_card(size), size).contains(pos) {
        return Some(HomeHit::Search);
    }
    if chrome::touch::expand(drawer_pill(size), size).contains(pos) {
        return Some(HomeHit::Drawer);
    }
    for i in 0..apps_on_page.min(PAGE_SIZE) {
        if grid_cell(size, i).contains(pos) {
            return Some(HomeHit::Grid(i));
        }
    }
    let slots = dock_slots(dock_len);
    for i in 0..dock_len.min(slots) {
        if dock_icon(size, dock_shelf(size), i, slots).contains(pos) {
            return Some(HomeHit::Dock(i));
        }
    }
    None
}

/// Sentinel `IconEntry.id` the compositor inserts into `HomeModel` lists
/// while an icon is being dragged: the cell renders as an empty drop
/// pocket instead of a tile.
pub const GAP_ID: &str = "\u{1}drop-gap";

/// Where a dragged icon would land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropTarget {
    /// Page-local grid cell (`0..PAGE_SIZE`).
    Grid(usize),
    /// Dock slot (`0..dock slots`).
    Dock(usize),
    /// Remove from Home and dock by dropping on the drawer pill.
    Remove,
}

/// Number of dock slots painted for `dock_len` pinned apps.
#[must_use]
pub fn dock_slots(dock_len: usize) -> usize {
    dock_len.min(6)
}

/// Which drop target `pos` points at while an icon is being dragged: the
/// dock (nearest slot, with a generous catch zone above the shelf) or a
/// grid cell. Pure, shares geometry with [`render`].
#[must_use]
pub fn drop_target(size: Size, pos: Point, dock_len: usize) -> Option<DropTarget> {
    let pill = drawer_pill(size);
    let remove_zone = Rect::new(pill.x - 28, pill.y - 24, pill.w + 56, pill.h + 48);
    if remove_zone.contains(pos) {
        return Some(DropTarget::Remove);
    }
    let shelf = dock_shelf(size);
    let catch = Rect::new(shelf.x, shelf.y - 40, shelf.w, shelf.h + 40);
    let slots = (dock_len + 1).clamp(1, 6);
    if catch.contains(pos) {
        let best = (0..slots)
            .min_by_key(|&i| {
                let r = dock_icon(size, shelf, i, slots);
                (pos.x - (r.x + r.w / 2)).abs()
            })
            .unwrap_or(0);
        return Some(DropTarget::Dock(best));
    }
    let g = geo(size);
    let rows = PAGE_SIZE as i32 / g.cols;
    let area = Rect::new(g.grid_x, g.grid_y, g.cell_w * g.cols, g.cell_h * rows);
    if area.contains(pos) {
        let col = ((pos.x - g.grid_x) / g.cell_w).clamp(0, g.cols - 1) as usize;
        let row = ((pos.y - g.grid_y) / g.cell_h).clamp(0, rows - 1) as usize;
        return Some(DropTarget::Grid(row * g.cols as usize + col));
    }
    None
}

/// Painted bounds of a drop target (for the highlight under the finger).
#[must_use]
pub fn drop_rect(size: Size, target: DropTarget, dock_len: usize) -> Rect {
    match target {
        DropTarget::Grid(i) => grid_icon(size, grid_cell(size, i)),
        DropTarget::Dock(i) => dock_icon(size, dock_shelf(size), i, (dock_len + 1).clamp(1, 6)),
        DropTarget::Remove => drawer_pill(size),
    }
}

/// Top of the page-dots strip (between the dock and the gesture bar).
#[must_use]
pub fn dots_y(size: Size) -> i32 {
    let dock = dock_shelf(size);
    dock.y + dock.h + 12
}

/// The page-dots row for `page` of `count`, as a strip `size.w` wide
/// painted at [`dots_y`]; the pager shows one per settled page.
#[must_use]
pub fn render_dots(size: Size, t: &Theme, count: usize, page: usize) -> Pixels {
    let mut c = Canvas::new(Size::new(size.w, 12));
    let dots_w = count as i32 * 20 - 12;
    let mut x = (size.w - dots_w) / 2;
    for i in 0..count {
        let (d, col) = if i == page {
            (10, t.accent)
        } else {
            (8, t.text3)
        };
        c.fill_rounded_rect(Rect::new(x, 1, d, d), 999.0, col);
        x += 20;
    }
    c.into_pixels()
}

/// Only the icon grid of one page, on a transparent canvas: the layer the
/// pager slides while the rest of the home screen stays put.
#[must_use]
pub fn render_grid(
    size: Size,
    t: &Theme,
    apps: &[IconEntry],
    wallpaper: Option<&Pixels>,
) -> Pixels {
    let mut c = Canvas::new(Size::new(size.w, grid_band_h(size)));
    let top = grid_band_y(size);
    let g = geo(size);
    for (i, e) in apps.iter().take(PAGE_SIZE).enumerate() {
        let abs = grid_cell(size, i);
        let mut cell = abs;
        cell.y -= top;
        if e.id == GAP_ID {
            draw_gap(&mut c, t, grid_icon(size, cell));
        } else {
            let band = Rect::new(abs.x + (g.cell_w - 160) / 2, abs.y + g.icon + 12, 160, 40);
            draw_icon(&mut c, t, size, e, cell, None, wallpaper, band);
        }
    }
    c.into_pixels()
}

/// Height of the strip [`render_grid`] returns (it is blitted at [`grid_band_y`]).
#[must_use]
pub fn grid_band_h(size: Size) -> i32 {
    let g = geo(size);
    g.cell_h * (PAGE_SIZE as i32 / g.cols)
}

/// Top of the grid strip on screen.
#[must_use]
pub fn grid_band_y(size: Size) -> i32 {
    geo(size).grid_y
}

/// Render the home screen.
#[allow(clippy::too_many_lines)] // one pass over home's visual layers
#[must_use]
pub fn render(size: Size, s: &Strings, t: &Theme, m: &HomeModel) -> Pixels {
    render_with_hidden(size, s, t, m, None, false)
}

/// Interaction layers own the pressed/lifted tile and dock while moving;
/// omit those pixels from the cached base once, then animate textures.
#[must_use]
pub fn render_with_hidden(
    size: Size,
    s: &Strings,
    t: &Theme,
    m: &HomeModel,
    hidden: Option<&str>,
    hide_dock: bool,
) -> Pixels {
    let mut c = match m.wallpaper {
        Some(wp) => {
            let mut c = Canvas::new(size);
            c.blit(wp, Point::ZERO);
            c
        }
        None => Canvas::filled(size, t.bg),
    };
    chrome::status_bar_on_wallpaper(&mut c, t, &m.status);

    // Clock and date, left-aligned, cream on wallpaper (matching status bar).
    let on_wp = t.on_wallpaper;
    let on_wp_sub = [on_wp[0], on_wp[1], on_wp[2], 0xD8];
    let g = geo(size);
    let clock_style = text::LabelStyle {
        size: g.clock_size,
        line_height: g.clock_size + 8.0,
        weight: 400,
        tnum: true,
        color: on_wp,
        ..text::LabelStyle::default()
    };
    chrome::draw(
        &mut c,
        m.clock,
        &clock_style,
        g.clock_xy.0,
        g.clock_xy.1,
        None,
    );
    if !m.date.is_empty() {
        let date_style = style::from_type(TITLE.with(30.0, 38.0, 600), on_wp_sub);
        chrome::draw(&mut c, m.date, &date_style, g.date_xy.0, g.date_xy.1, None);
    }
    if !m.charging.is_empty() {
        chrome::draw(
            &mut c,
            m.charging,
            &style::caption(on_wp_sub),
            g.charging_xy.0,
            g.charging_xy.1,
            None,
        );
    }

    // Search card: glass + search glyph + hint text (single tap target).
    let card = search_card(size);
    c.fill_rounded_rect(card, (card.h as f32 / 2.0).min(44.0), t.glass);
    chrome::draw_ink_centered(
        &mut c,
        "\u{e8b6}",
        &text::LabelStyle::icon(32.0, t.text3),
        Rect::new(card.x + 28, card.y, 48, card.h),
    );
    chrome::draw(
        &mut c,
        s.get("home.search_hint"),
        &style::body(t.text2),
        card.x + 84,
        card.y + (card.h - 34) / 2,
        Some(card.w - 84 - 28),
    );

    // 4×4 grid for the current page.
    for (i, e) in m.apps.iter().take(PAGE_SIZE).enumerate() {
        let cell = grid_cell(size, i);
        if e.id == GAP_ID {
            draw_gap(&mut c, t, grid_icon(size, cell));
        } else if hidden == Some(e.id.as_str()) {
            // The label remains in place; the tile is a separate texture.
            let (color, shadow) = wallpaper_label_style(
                m.wallpaper,
                Rect::new(cell.x + (g.cell_w - 160) / 2, cell.y + g.icon + 12, 160, 40),
                t,
            );
            blit_wallpaper_label(
                &mut c,
                &e.label,
                color,
                cell.x + g.cell_w / 2,
                cell.y + g.icon + 14,
                shadow,
            );
        } else {
            draw_icon(
                &mut c,
                t,
                size,
                e,
                cell,
                pressed_for(m.press, &e.id),
                m.wallpaper,
                Rect::new(cell.x + (g.cell_w - 160) / 2, cell.y + g.icon + 12, 160, 40),
            );
        }
    }

    // Small "All apps" pill above the dock (opens the drawer). While an app
    // is dragged over it, it turns into the destructive remove target.
    let pill = drawer_pill(size);
    let (glyph, label_key) = pill_ink(m.removing_app);
    c.fill_rounded_rect(
        pill,
        tokens::RADIUS_PILL,
        if m.removing_app { t.danger } else { t.glass },
    );
    chrome::draw_ink_centered(
        &mut c,
        glyph,
        &text::LabelStyle::icon(
            28.0,
            if m.removing_app {
                t.text_on_accent
            } else {
                t.accent
            },
        ),
        Rect::new(pill.x + 22, pill.y, 40, pill.h),
    );
    let pill_st = style::body(if m.removing_app {
        t.text_on_accent
    } else {
        t.text
    });
    if let Some(px) = pill_label_pixels(s.get(label_key), pill, pill_st) {
        c.blit(&px, Point::new(pill.x + 72, pill.y + (pill.h - 28) / 2));
    }

    // Page dots, tucked between the dock and the gesture bar.
    if m.page_count > 1 {
        c.blit(
            &render_dots(size, t, m.page_count, m.page),
            Point::new(0, dots_y(size)),
        );
    }

    if !hide_dock {
        let dock = dock_shelf(size);
        c.fill_rounded_rect(dock, g.dock_radius, t.glass);
        let slots = dock_slots(m.dock.len());
        for (i, e) in m.dock.iter().take(slots).enumerate() {
            let r = dock_icon(size, dock, i, slots);
            if e.id == GAP_ID {
                draw_gap(&mut c, t, r);
            } else if hidden != Some(e.id.as_str()) {
                draw_tile(&mut c, t, e, r, pressed_for(m.press, &e.id));
            }
        }
    }
    chrome::nav_pill(&mut c, t);
    c.into_pixels()
}

/// Draw the pill label within the fixed pill width: natural render when it
/// fits (byte-identical at font scale 1.0), ellipsized only when the scaled
/// text would cross the 8 px right padding.
fn pill_label_pixels(label: &str, pill: Rect, st: text::LabelStyle) -> Option<de_api::Pixels> {
    let x = pill.x + 72;
    let avail = (pill.right() - 8 - x).max(1);
    let px = match text::label(label, st, None) {
        Some(natural) if natural.width() as i32 <= avail => natural,
        _ => text::label_fitted(label, st, avail)?,
    };
    Some(de_api::Pixels::new(
        Size::new(px.width() as i32, px.height() as i32),
        px.data().to_vec(),
    ))
}

/// The drop pocket under the finger during a rearrange drag: a faint tile
/// outline where the icon will land.
fn draw_gap(c: &mut Canvas, t: &Theme, r: Rect) {
    c.fill_rounded_rect(r, 28.0, t.glass_hi);
    let b = 3;
    let inner = Rect::new(r.x + b, r.y + b, r.w - b * 2, r.h - b * 2);
    c.fill_rounded_rect(inner, 25.0, t.scrim);
}

/// The press paint for `id`, when that icon is the one under the finger.
fn pressed_for(press: Option<(&str, PressPaint)>, id: &str) -> Option<PressPaint> {
    press
        .filter(|(pressed_id, _)| *pressed_id == id)
        .map(|(_, p)| p)
}

/// Draw one app tile with its press feedback: the tile scales about its
/// centre and a content-colour state layer fades in over it.
fn draw_tile(c: &mut Canvas, t: &Theme, e: &IconEntry, r: Rect, press: Option<PressPaint>) {
    let Some(p) = press else {
        chrome::draw_app_icon(c, t, e, r);
        return;
    };
    let scaled = p.scaled_rect(r);
    chrome::draw_app_icon(c, t, e, scaled);
    let radius = tokens::ICON_TILE_RADIUS * (scaled.w as f32 / 96.0);
    c.fill_rounded_rect(scaled, radius, p.layer_rgba(t.on_wallpaper));
}

#[allow(clippy::too_many_arguments)] // one tile: canvas, theme, geometry, press, wallpaper band
fn draw_icon(
    c: &mut Canvas,
    t: &Theme,
    size: Size,
    e: &IconEntry,
    cell: Rect,
    press: Option<PressPaint>,
    wallpaper: Option<&Pixels>,
    band: Rect,
) {
    let g = geo(size);
    draw_tile(c, t, e, grid_icon(size, cell), press);
    let (color, shadow) = wallpaper_label_style(wallpaper, band, t);
    blit_wallpaper_label(
        c,
        &e.label,
        color,
        cell.x + g.cell_w / 2,
        cell.y + g.icon + 14,
        shadow,
    );
}

/// Draw an icon label over the wallpaper: pick whichever of the cream
/// [`Theme::on_wallpaper`] and the theme text colour contrasts more with the
/// wallpaper band behind the label, add a 1 px 40 % drop shadow for the cream
/// case, and centre it on `center_x`.
fn blit_wallpaper_label(
    c: &mut Canvas,
    label: &str,
    color: [u8; 4],
    center_x: i32,
    y: i32,
    shadow: bool,
) {
    let Some(px) = text::label_clamped(label, style::label(color), 150, 1) else {
        return;
    };
    let (w, h) = (px.width() as i32, px.height() as i32);
    let x = center_x - w / 2;
    if shadow {
        if let Some(sh) = text::label_clamped(label, style::label(LABEL_SHADOW), 150, 1) {
            let sp = Pixels::new(
                Size::new(sh.width() as i32, sh.height() as i32),
                sh.data().to_vec(),
            );
            c.blit(&sp, Point::new(x, y + 1));
        }
    }
    c.blit(
        &Pixels::new(Size::new(w, h), px.data().to_vec()),
        Point::new(x, y),
    );
}

/// Relative luminance of one straight RGBA colour (WCAG).
fn relative_luminance(c: [u8; 4]) -> f64 {
    fn channel(v: u8) -> f64 {
        let s = f64::from(v) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2])
}

/// Contrast of `fg` against a backdrop of known luminance.
fn contrast_on(fg: [u8; 4], bg_luminance: f64) -> f64 {
    let fg_l = relative_luminance(fg);
    let (hi, lo) = if fg_l >= bg_luminance {
        (fg_l, bg_luminance)
    } else {
        (bg_luminance, fg_l)
    };
    (hi + 0.05) / (lo + 0.05)
}

/// Label colour for the wallpaper pixels under `band`, and whether it needs
/// the drop shadow. Ember runs from dark plum at the top to a pale cream at
/// the bottom, so one fixed label colour cannot be readable on every row.
fn wallpaper_label_style(wallpaper: Option<&Pixels>, band: Rect, t: &Theme) -> ([u8; 4], bool) {
    let slim = |c: [u8; 4]| relative_luminance(c);
    let Some(px) = wallpaper else {
        return (t.on_wallpaper, true);
    };
    let x0 = band.x.max(0).min(px.size.w);
    let x1 = (band.x + band.w).max(0).min(px.size.w);
    let y0 = band.y.max(0).min(px.size.h);
    let y1 = (band.y + band.h).max(0).min(px.size.h);
    if x1 <= x0 || y1 <= y0 {
        return (t.on_wallpaper, true);
    }
    // Sample every 4th pixel: a label band is ~160x40, so this stays cheap
    // per shell raster while covering the whole area.
    let (mut sum, mut n) = (0.0f64, 0u32);
    for y in (y0..y1).step_by(4) {
        for x in (x0..x1).step_by(4) {
            let i = ((y * px.size.w + x) * 4) as usize;
            let c = [px.data[i], px.data[i + 1], px.data[i + 2], px.data[i + 3]];
            sum += slim(c);
            n += 1;
        }
    }
    if n == 0 {
        return (t.on_wallpaper, true);
    }
    let bg_l = sum / f64::from(n);
    // Both `text` tokens are light in the dark map, so the dark-on-accent
    // ink is the fallback that keeps labels readable on ember's pale band.
    let mut best = (t.on_wallpaper, true);
    for (candidate, shadow) in [(t.text, false), (t.text_on_accent, false)] {
        if contrast_on(candidate, bg_l) > contrast_on(best.0, bg_l) {
            best = (candidate, shadow);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_uses_only_occupied_slots_and_centres_every_count() {
        let shelf = dock_shelf(Size::new(720, 1600));
        for n in 1..=6 {
            assert_eq!(dock_slots(n), n);
            let first = dock_icon(Size::new(720, 1600), shelf, 0, n);
            let last = dock_icon(Size::new(720, 1600), shelf, n - 1, n);
            assert!((first.x - shelf.x - (shelf.x + shelf.w - last.x - last.w)).abs() <= 1);
            for i in 0..n {
                assert!(shelf.contains(dock_icon(Size::new(720, 1600), shelf, i, n).origin()));
            }
        }
        assert_eq!(dock_slots(0), 0);
        assert_eq!(dock_slots(7), 6);
        assert_eq!(
            dock_icon(Size::new(720, 1600), shelf, 0, 1).x + DOCK_ICON / 2,
            360
        );
    }

    #[test]
    fn pressed_icon_paints_a_state_layer_and_scaled_tile() {
        use crate::press::PressPaint;
        let apps = [IconEntry::new("rabbiz-files", "Files")];
        let size = Size::new(720, 1600);
        let t = tokens::DEFAULT;
        let s = Strings::default();
        let rest = render(size, &s, &t, &HomeModel::demo("09:41", &apps));
        let mut m = HomeModel::demo("09:41", &apps);
        m.press = Some((
            "rabbiz-files",
            PressPaint {
                progress: 1.0,
                dragging: false,
                active: true,
                reduced_motion: false,
            },
        ));
        let pressed = render(size, &s, &t, &m);
        assert_ne!(rest.data, pressed.data);
        // Something changed inside the first grid cell.
        let cell = grid_cell(size, 0);
        let sample = Point::new(cell.x + cell.w / 2, cell.y + 20);
        let at = |px: &Pixels| {
            let i = (sample.y * size.w + sample.x) as usize * 4;
            [px.data[i], px.data[i + 1], px.data[i + 2], px.data[i + 3]]
        };
        assert_ne!(at(&rest), at(&pressed));
    }

    #[test]
    fn landscape_geometry_fits_and_hit_tests() {
        let size = Size::new(1600, 720);
        let screen = Rect::new(0, 0, size.w, size.h);
        let dock = dock_shelf(size);
        let band_end = grid_band_y(size) + grid_band_h(size);
        assert!(
            band_end <= dock.y,
            "grid {band_end} must clear the dock {}",
            dock.y
        );
        assert!(dots_y(size) + 12 <= size.h);
        for i in 0..PAGE_SIZE {
            let cell = grid_cell(size, i);
            assert!(screen.contains(cell.origin()) && cell.x + cell.w <= size.w);
            let c = cell.center();
            assert_eq!(
                hit_test(size, c, PAGE_SIZE, 4),
                Some(HomeHit::Grid(i)),
                "cell {i}"
            );
            let icon = icon_rect(size, HomeHit::Grid(i), 4).unwrap();
            assert_eq!(
                drop_target(size, icon.center(), 4),
                Some(DropTarget::Grid(i))
            );
        }
        let (card, pill) = (search_card(size), drawer_pill(size));
        assert_eq!(hit_test(size, card.center(), 16, 4), Some(HomeHit::Search));
        assert_eq!(hit_test(size, pill.center(), 16, 4), Some(HomeHit::Drawer));
        assert!(card.x + card.w < pill.x && pill.x + pill.w <= size.w);
        for n in 1..=6 {
            for i in 0..n {
                let r = dock_icon(size, dock, i, n);
                assert!(dock.contains(r.origin()) && r.x + r.w <= dock.x + dock.w);
                let c = r.center();
                assert_eq!(hit_test(size, c, 16, n), Some(HomeHit::Dock(i)));
            }
        }
        let px = render(
            size,
            &Strings::default(),
            &tokens::DEFAULT,
            &HomeModel::demo("09:41", &[]),
        );
        assert_eq!(px.size, size);
    }

    #[test]
    fn paging_math() {
        assert_eq!(pages_for(0), 1);
        assert_eq!(pages_for(16), 1);
        assert_eq!(pages_for(17), 2);
        let apps: Vec<IconEntry> = (0..20)
            .map(|_i| IconEntry::new("a", "x"))
            .enumerate()
            .map(|(i, mut e)| {
                e.id = format!("a{i}");
                e
            })
            .collect();
        assert_eq!(page_slice(&apps, 0).len(), 16);
        assert_eq!(page_slice(&apps, 1).len(), 4);
        assert!(page_slice(&apps, 2).is_empty());
    }

    #[test]
    fn drop_targets_cover_grid_and_dock() {
        let size = Size::new(720, 1600);
        let gx = (720 - CELL_W * 4) / 2;
        assert_eq!(
            drop_target(
                size,
                Point::new(gx + CELL_W + 5, GRID_Y + CELL_H * 2 + 5),
                4
            ),
            Some(DropTarget::Grid(9))
        );
        // Far left of the dock catches slot 0, far right the last slot.
        let y = dock_shelf(size).y + 60;
        assert_eq!(
            drop_target(size, Point::new(40, y), 4),
            Some(DropTarget::Dock(0))
        );
        assert_eq!(
            drop_target(size, Point::new(690, y), 4),
            Some(DropTarget::Dock(4))
        );
        assert_eq!(
            drop_target(size, Point::new(690, y), 6),
            Some(DropTarget::Dock(5))
        );
        assert_eq!(
            drop_target(size, drawer_pill(size).center(), 4),
            Some(DropTarget::Remove)
        );
        let landscape = Size::new(1600, 720);
        assert_eq!(
            drop_target(landscape, drawer_pill(landscape).center(), 4),
            Some(DropTarget::Remove)
        );
        // Above the dock's catch zone, outside the grid: nothing.
        assert_eq!(drop_target(size, Point::new(360, 100), 4), None);
        // The rect of a target is where hit_test finds the same icon.
        let r = drop_rect(size, DropTarget::Dock(2), 4);
        assert_eq!(
            hit_test(size, Point::new(r.x + r.w / 2, r.y + r.h / 2), 16, 5),
            Some(HomeHit::Dock(2))
        );
    }

    #[test]
    fn grid_layer_is_transparent_outside_icons() {
        let size = Size::new(720, 1600);
        let apps = vec![IconEntry::new("a", "A")];
        let px = render_grid(size, &tokens::DEFAULT, &apps, None);
        assert_eq!(px.size, Size::new(720, grid_band_h(Size::new(720, 1600))));
        // The strip corner away from the first icon is untouched.
        assert_eq!(
            &px.data[(px.size.w as usize - 1) * 4..px.size.w as usize * 4],
            &[0, 0, 0, 0]
        );
    }

    #[test]
    fn pill_ink_matches_the_action() {
        // Resting pill names the real action: apps glyph + drawer title.
        assert_eq!(pill_ink(false), ("\u{e5c3}", "drawer.title"));
        // Dragging over it keeps the destructive remove affordance.
        assert_eq!(pill_ink(true), ("\u{e872}", "home.remove_from_home"));
    }

    #[test]
    fn drawer_pill_label_fits_both_locales_and_orientations() {
        for font_scale in [1.0, 1.30] {
            chrome::text::with_test_font_scale(font_scale, || {
                for locale in [crate::i18n::Locale::En, crate::i18n::Locale::Th] {
                    let s = Strings::load(locale);
                    let label = s.get("drawer.title");
                    let st = style::body([0, 0, 0, 255]);
                    assert!(
                        (st.size - 26.0 * font_scale).abs() < 1e-4,
                        "drawer label style must follow font scale {font_scale}"
                    );
                    for size in [Size::new(720, 1600), Size::new(1600, 720)] {
                        let pill = drawer_pill(size);
                        let y = pill.y + (pill.h - 28) / 2;
                        let px = pill_label_pixels(label, pill, st).expect("label raster");
                        let ink = {
                            let (mut x0, mut y0, mut x1, mut y1) =
                                (px.size.w, px.size.h, -1, -1);
                            for yy in 0..px.size.h {
                                for xx in 0..px.size.w {
                                    if px.data[((yy * px.size.w + xx) * 4 + 3) as usize] > 8 {
                                        x0 = x0.min(xx);
                                        y0 = y0.min(yy);
                                        x1 = x1.max(xx + 1);
                                        y1 = y1.max(yy + 1);
                                    }
                                }
                            }
                            assert!(x1 >= 0, "label painted no ink");
                            (x0, y0, x1, y1)
                        };
                        let right = pill.x + 72 + ink.2;
                        let bottom = y + ink.3;
                        let margin = if font_scale > 1.0 { 8 } else { 12 };
                        assert!(
                            right <= pill.right() - margin,
                            "{locale:?} {size:?} @ {font_scale}: ink ends at {right}, pill ends at {} (text {label:?})",
                            pill.right()
                        );
                        assert!(
                            pill.x + 72 + ink.0 >= pill.x + 72,
                            "{locale:?} {size:?} @ {font_scale}: ink left escapes"
                        );
                        assert!(
                            bottom <= pill.bottom() - 8,
                            "{locale:?} {size:?} @ {font_scale}: ink bottom {bottom} below pill {}",
                            pill.bottom()
                        );
                        assert!(
                            px.size.w > 0 && px.size.h > 0,
                            "{locale:?} {size:?} @ {font_scale}: empty label"
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn remove_target_changes_the_drawer_pill_into_a_clear_action() {
        let size = Size::new(720, 1600);
        let normal = render(
            size,
            &Strings::default(),
            &tokens::DEFAULT,
            &HomeModel::demo("09:41", &[]),
        );
        let mut removing = HomeModel::demo("09:41", &[]);
        removing.removing_app = true;
        let remove = render(size, &Strings::default(), &tokens::DEFAULT, &removing);
        assert_ne!(normal.data, remove.data);
        assert_eq!(remove.size, size);
    }

    #[test]
    fn hit_test_grid_dock_search() {
        let size = Size::new(720, 1600);
        // First grid cell centre.
        let gx = (720 - CELL_W * 4) / 2;
        assert_eq!(
            hit_test(
                size,
                Point::new(gx + CELL_W / 2, GRID_Y + CELL_H / 2),
                16,
                4
            ),
            Some(HomeHit::Grid(0))
        );
        // Last grid cell on the first row.
        assert_eq!(
            hit_test(
                size,
                Point::new(gx + 3 * CELL_W + CELL_W / 2, GRID_Y + CELL_H / 2),
                16,
                4
            ),
            Some(HomeHit::Grid(3))
        );
        // Search card centre.
        assert_eq!(
            hit_test(
                size,
                Point::new(360, SEARCH_CARD_Y + SEARCH_CARD_H / 2),
                16,
                4
            ),
            Some(HomeHit::Search)
        );
        // The small pill above the dock opens the drawer.
        let p = drawer_pill(size);
        assert_eq!(
            hit_test(size, Point::new(p.x + p.w / 2, p.y + p.h / 2), 16, 4),
            Some(HomeHit::Drawer)
        );
        // First dock slot centre.
        let d0 = dock_icon(size, dock_shelf(size), 0, 4);
        assert_eq!(
            hit_test(size, Point::new(d0.x + d0.w / 2, d0.y + d0.h / 2), 16, 4),
            Some(HomeHit::Dock(0))
        );
        // Wallpaper beside the pill hits nothing.
        assert_eq!(hit_test(size, Point::new(100, 1330), 16, 4), None);
    }

    #[test]
    fn keyboard_focus_bounds_activate_the_same_home_controls() {
        let size = Size::new(720, 1600);
        for hit in [
            HomeHit::Search,
            HomeHit::Grid(0),
            HomeHit::Drawer,
            HomeHit::Dock(0),
        ] {
            let rect = focus_rect(size, hit, 4).expect("focusable home control has visible bounds");
            assert!(rect.w > 0 && rect.h > 0);
            assert_eq!(hit_test(size, rect.center(), 16, 4), Some(hit));
        }
    }
}
