//! Material Design 3 drawing & layout primitives on `de_paint::Canvas`.

use std::sync::OnceLock;
use std::time::Duration;

use de_api::{Point, Rect, Size};
use de_config::device_profile::DeviceProfile;
use de_design::metrics::Metrics;
use de_design::motion::{Bezier, FormFactor, bezier_eval};
use de_design::tokens::{self, Theme};
use de_paint::{Canvas, text};

pub const TOP_SAFE: i32 = tokens::STATUS_BAR_HEIGHT;
pub const BOTTOM_SAFE: i32 = tokens::GESTURE_BAR_HEIGHT + 12;
pub const MARGIN: i32 = 24;

/// Display-aware spacing, safe-area and minimum touch-target metrics.
#[must_use]
pub fn display_metrics(size: Size, form_factor: FormFactor) -> de_design::metrics::Metrics {
    de_design::metrics::Metrics::for_display(size, form_factor)
}

/// Center a visual control in a hit area that meets the current touch target.
#[must_use]
pub fn hit_target(rect: Rect, size: Size, form_factor: FormFactor) -> Rect {
    display_metrics(size, form_factor).hit_target(rect, size)
}

/// Density-aware metrics for a caller that already knows the panel density.
#[must_use]
pub fn display_metrics_with_density(
    size: Size,
    form_factor: FormFactor,
    density_dpi: u16,
) -> Metrics {
    Metrics::for_display_with_density(size, form_factor, density_dpi)
}

/// Installed device profile (form factor, density) loaded once per process
/// from the same source as the shell: `RABBIZ_DE_DEVICE_PROFILE`, then
/// `/etc/rabbiz-de/device.toml`, then the handset defaults.
fn device() -> (FormFactor, u16) {
    static DEVICE: OnceLock<(FormFactor, u16)> = OnceLock::new();
    *DEVICE.get_or_init(|| {
        let profile = DeviceProfile::load().unwrap_or_default();
        (
            FormFactor::from_profile_name(&profile.display.form_factor),
            profile.display.density_dpi,
        )
    })
}

/// Metrics for the installed display profile (real dp touch targets).
#[must_use]
pub fn device_metrics(size: Size) -> Metrics {
    let (form_factor, density_dpi) = device();
    display_metrics_with_density(size, form_factor, density_dpi)
}

/// Minimum touch target in px for the installed display profile.
#[must_use]
pub fn minimum_target(bounds: Size) -> i32 {
    device_metrics(bounds).minimum_target
}

/// Expand a drawn control into its centered 48 dp hit target for the
/// installed display profile, clamped to `bounds`.
#[must_use]
pub fn hit_rect(visual: Rect, bounds: Size) -> Rect {
    device_metrics(bounds).hit_target(visual, bounds)
}

/// Pure [`hit_rect`] with an explicit panel density (tests/tools).
#[must_use]
pub fn hit_rect_with_density(
    visual: Rect,
    bounds: Size,
    form_factor: FormFactor,
    density_dpi: u16,
) -> Rect {
    display_metrics_with_density(bounds, form_factor, density_dpi).hit_target(visual, bounds)
}

/// Resolve a touch among visual rects: expand each to the installed
/// profile's minimum target, then pick the visual whose centre is nearest
/// the touch (AOSP behaviour). Returns `None` when no expanded target
/// contains `pos`.
#[must_use]
pub fn hit_nearest(visuals: &[Rect], pos: Point, bounds: Size) -> Option<usize> {
    let metrics = device_metrics(bounds);
    hit_nearest_with_metrics(visuals, pos, bounds, metrics)
}

/// Pure [`hit_nearest`] with an explicit density (tests/tools).
#[must_use]
pub fn hit_nearest_with_density(
    visuals: &[Rect],
    pos: Point,
    bounds: Size,
    form_factor: FormFactor,
    density_dpi: u16,
) -> Option<usize> {
    let metrics = display_metrics_with_density(bounds, form_factor, density_dpi);
    hit_nearest_with_metrics(visuals, pos, bounds, metrics)
}

/// Resolve a touch among dense chip/pill cells laid out in a row or grid.
/// The group's bounding box is expanded to the minimum target; every point
/// inside it (including the gaps between cells) goes to the nearest visual
/// centre, so there is no dead zone and no double hit.
#[must_use]
pub fn hit_cells(visuals: &[Rect], pos: Point, bounds: Size) -> Option<usize> {
    let metrics = device_metrics(bounds);
    hit_cells_with_metrics(visuals, pos, bounds, metrics)
}

/// Pure [`hit_cells`] with an explicit panel density (tests/tools).
#[must_use]
pub fn hit_cells_with_density(
    visuals: &[Rect],
    pos: Point,
    bounds: Size,
    form_factor: FormFactor,
    density_dpi: u16,
) -> Option<usize> {
    let metrics = display_metrics_with_density(bounds, form_factor, density_dpi);
    hit_cells_with_metrics(visuals, pos, bounds, metrics)
}

/// Pure [`hit_cells`] with explicit metrics (used by app model hit tests).
///
/// Cells are clustered into neighboring groups first (expanded targets that
/// overlap or visuals within 16 px of each other) so separate chip/pill
/// blocks in different cards never merge into one giant hit region.
#[must_use]
pub fn hit_cells_with_metrics(
    visuals: &[Rect],
    pos: Point,
    bounds: Size,
    metrics: Metrics,
) -> Option<usize> {
    const MAX_VISUAL_GAP: i32 = 16;
    let n = visuals.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let targets: Vec<Rect> = visuals
        .iter()
        .map(|v| {
            if v.is_empty() {
                Rect::new(0, 0, 0, 0)
            } else {
                metrics.hit_target(*v, bounds)
            }
        })
        .collect();
    for i in 0..n {
        if visuals[i].is_empty() {
            continue;
        }
        for j in (i + 1)..n {
            if visuals[j].is_empty() {
                continue;
            }
            let overlap = targets[i].x < targets[j].right()
                && targets[j].x < targets[i].right()
                && targets[i].y < targets[j].bottom()
                && targets[j].y < targets[i].bottom();
            let dx = (visuals[i].x - visuals[j].right()).max(visuals[j].x - visuals[i].right()).max(0);
            let dy = (visuals[i].y - visuals[j].bottom()).max(visuals[j].y - visuals[i].bottom()).max(0);
            let close = dx <= MAX_VISUAL_GAP && dy <= MAX_VISUAL_GAP;
            if overlap || close {
                let a = find(&mut parent, i);
                let b = find(&mut parent, j);
                if a != b {
                    parent[b] = a;
                }
            }
        }
    }
    let mut best: Option<(usize, i64)> = None;
    let px = i64::from(pos.x) * 2;
    let py = i64::from(pos.y) * 2;
    for root in 0..n {
        if find(&mut parent, root) != root {
            continue;
        }
        let members: Vec<usize> = (0..n)
            .filter(|&i| !visuals[i].is_empty() && find(&mut parent, i) == root)
            .collect();
        let Some(&first) = members.first() else {
            continue;
        };
        let (mut x0, mut y0, mut x1, mut y1) = (
            visuals[first].x,
            visuals[first].y,
            visuals[first].right(),
            visuals[first].bottom(),
        );
        for &i in &members[1..] {
            x0 = x0.min(visuals[i].x);
            y0 = y0.min(visuals[i].y);
            x1 = x1.max(visuals[i].right());
            y1 = y1.max(visuals[i].bottom());
        }
        let group = Rect::new(x0, y0, x1 - x0, y1 - y0);
        if !metrics.hit_target(group, bounds).contains(pos) {
            continue;
        }
        for &i in &members {
            let v = visuals[i];
            let cx = i64::from(v.x) * 2 + i64::from(v.w);
            let cy = i64::from(v.y) * 2 + i64::from(v.h);
            let d = (px - cx) * (px - cx) + (py - cy) * (py - cy);
            if best.map_or(true, |(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
    }
    best.map(|(i, _)| i)
}

fn nearest_centre(visuals: &[Rect], pos: Point) -> Option<usize> {
    let mut best: Option<(usize, i64)> = None;
    let px = i64::from(pos.x) * 2;
    let py = i64::from(pos.y) * 2;
    for (i, visual) in visuals.iter().enumerate() {
        if visual.is_empty() {
            continue;
        }
        let cx = i64::from(visual.x) * 2 + i64::from(visual.w);
        let cy = i64::from(visual.y) * 2 + i64::from(visual.h);
        let d = (px - cx) * (px - cx) + (py - cy) * (py - cy);
        if best.map_or(true, |(_, bd)| d < bd) {
            best = Some((i, d));
        }
    }
    best.map(|(i, _)| i)
}

/// Pure [`hit_nearest`] with explicit metrics (used by app model hit tests).
#[must_use]
pub fn hit_nearest_with_metrics(
    visuals: &[Rect],
    pos: Point,
    bounds: Size,
    metrics: Metrics,
) -> Option<usize> {
    let mut best: Option<(usize, i64)> = None;
    for (i, visual) in visuals.iter().enumerate() {
        let target = metrics.hit_target(*visual, bounds);
        if !target.contains(pos) {
            continue;
        }
        // Compare doubled coordinates to stay in integers; nearest visual
        // centre wins when expanded targets overlap.
        let cx = i64::from(visual.x) * 2 + i64::from(visual.w);
        let cy = i64::from(visual.y) * 2 + i64::from(visual.h);
        let px = i64::from(pos.x) * 2;
        let py = i64::from(pos.y) * 2;
        let d = (px - cx) * (px - cx) + (py - cy) * (py - cy);
        if best.map_or(true, |(_, bd)| d < bd) {
            best = Some((i, d));
        }
    }
    best.map(|(i, _)| i)
}

#[must_use]
pub fn styled(size: f32, weight: u16, color: [u8; 4]) -> text::LabelStyle {
    text::LabelStyle {
        size,
        line_height: size * 1.25,
        weight,
        color,
        ..text::LabelStyle::default()
    }
}

#[must_use]
pub fn body(color: [u8; 4]) -> text::LabelStyle {
    styled(22.0, 400, color)
}

#[must_use]
pub fn label(color: [u8; 4]) -> text::LabelStyle {
    styled(20.0, 500, color)
}

#[must_use]
pub fn caption(color: [u8; 4]) -> text::LabelStyle {
    styled(17.0, 400, color)
}

#[must_use]
pub fn title(color: [u8; 4]) -> text::LabelStyle {
    styled(34.0, 600, color)
}

#[must_use]
pub fn display(color: [u8; 4]) -> text::LabelStyle {
    styled(56.0, 600, color)
}

pub fn draw_text(
    c: &mut Canvas,
    s: &str,
    st: &text::LabelStyle,
    x: i32,
    y: i32,
    max_w: Option<i32>,
) -> Rect {
    if s.is_empty() {
        return Rect::new(x, y, 0, 0);
    }
    if let Some(px) = text::label(s, *st, max_w) {
        let r = Rect::new(x, y, px.width() as i32, px.height() as i32);
        c.blit(
            &de_api::Pixels::new(Size::new(r.w, r.h), px.data().to_vec()),
            Point::new(x, y),
        );
        return r;
    }
    Rect::new(x, y, 0, 0)
}

pub fn draw_centered(c: &mut Canvas, s: &str, st: &text::LabelStyle, r: Rect) {
    if s.is_empty() {
        return;
    }
    if let Some(px) = text::label(s, *st, Some((r.w - 8).max(16))) {
        let w = px.width() as i32;
        let h = px.height() as i32;
        let (x0, y0, x1, y1) = text::ink_bounds(&px).unwrap_or((0, 0, w, h));
        let dx = r.x + (r.w - (x1 - x0)) / 2 - x0;
        let dy = r.y + (r.h - (y1 - y0)) / 2 - y0;
        c.blit(
            &de_api::Pixels::new(Size::new(w, h), px.data().to_vec()),
            Point::new(dx, dy),
        );
    }
}

/// Rasterize and draw a Google Material Icon glyph at `(x, y)` (top-left of ink).
pub fn draw_icon(c: &mut Canvas, codepoint: &str, size: f32, color: [u8; 4], x: i32, y: i32) {
    if let Some(px) = text::icon(codepoint, size, color) {
        let w = px.width() as i32;
        let h = px.height() as i32;
        let (x0, y0, _, _) = text::ink_bounds(&px).unwrap_or((0, 0, w, h));
        c.blit(
            &de_api::Pixels::new(Size::new(w, h), px.data().to_vec()),
            Point::new(x - x0, y - y0),
        );
    }
}

pub fn draw_header(c: &mut Canvas, t: &Theme, heading: &str, subtitle: &str) -> i32 {
    let y = TOP_SAFE + 16;
    draw_text(
        c,
        heading,
        &title(t.text),
        MARGIN,
        y,
        Some(c.size().w - MARGIN * 2),
    );
    if !subtitle.is_empty() {
        draw_text(
            c,
            subtitle,
            &caption(t.text3),
            MARGIN,
            y + 44,
            Some(c.size().w - MARGIN * 2),
        );
        y + 80
    } else {
        y + 56
    }
}

pub fn draw_pill_button(
    c: &mut Canvas,
    t: &Theme,
    r: Rect,
    text_str: &str,
    primary: bool,
    pressed: bool,
) {
    let bg = if primary { t.accent } else { t.surface2 };
    let fg = if primary { t.text_on_accent } else { t.text };
    let rr = if pressed {
        Rect::new(r.x + 2, r.y + 2, (r.w - 4).max(1), (r.h - 4).max(1))
    } else {
        r
    };
    c.fill_rounded_rect(rr, (rr.h as f32) / 2.0, bg);
    if pressed {
        c.fill_rounded_rect(rr, (rr.h as f32) / 2.0, [255, 255, 255, 28]);
    }
    draw_centered(c, text_str, &label(fg), rr);
}

pub fn draw_card(c: &mut Canvas, t: &Theme, r: Rect, pressed: bool) {
    c.fill_rounded_rect(r, tokens::RADIUS_CARD, t.surface1);
    if pressed {
        c.fill_rounded_rect(r, tokens::RADIUS_CARD, [255, 255, 255, 18]);
    }
}

pub fn draw_switch(c: &mut Canvas, t: &Theme, x: i32, y: i32, on: bool) {
    let track = Rect::new(x, y, 56, 32);
    c.fill_rounded_rect(track, 16.0, if on { t.accent } else { t.surface2 });
    let kx = if on { x + 56 - 4 - 24 } else { x + 4 };
    c.fill_rounded_rect(
        Rect::new(kx, y + 4, 24, 24),
        12.0,
        if on { t.text_on_accent } else { t.text3 },
    );
}

/// Right-aligned text inside `r` (vertically centered, `pad` inset on the
/// right). Calculator-style readouts and numeric columns need this; mirror of
/// [`draw_centered`] on the opposite edge.
pub fn draw_text_right(c: &mut Canvas, s: &str, st: &text::LabelStyle, r: Rect, pad: i32) {
    if s.is_empty() {
        return;
    }
    let max_w = (r.w - pad * 2).max(16);
    let Some(px) = text::label(s, *st, Some(max_w)) else {
        return;
    };
    let w = px.width() as i32;
    let h = px.height() as i32;
    c.blit(
        &de_api::Pixels::new(Size::new(w, h), px.data().to_vec()),
        Point::new(r.right() - pad - w, r.y + (r.h - h).max(0) / 2),
    );
}

/// M3 state-layer tint derived from the theme's text color, for press/drag
/// overlays drawn with `fill_rounded_rect`. `alpha` is 0.0–1.0 (pressed ≈
/// 0.10, dragged ≈ 0.16); deriving from `text` keeps it legible on cream and
/// plum themes alike.
#[must_use]
pub fn state_layer(t: &Theme, alpha: f32) -> [u8; 4] {
    [
        t.text[0],
        t.text[1],
        t.text[2],
        (alpha.clamp(0.0, 1.0) * 255.0) as u8,
    ]
}

/// `color` with its alpha channel replaced by `a` (0–255).
#[must_use]
pub fn with_alpha(color: [u8; 4], a: u8) -> [u8; 4] {
    [color[0], color[1], color[2], a]
}

/// Per-channel linear interpolation `a → b` by `t` (unclamped — pass 0.0–1.0).
#[must_use]
pub fn mix(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    [l(a[0], b[0]), l(a[1], b[1]), l(a[2], b[2]), l(a[3], b[3])]
}

/// Rounded press/hover overlay — a [`state_layer`] fill at `alpha` (0.0–1.0,
/// pressed ≈ 0.10). One-liner for the pattern apps hand-roll per button.
pub fn press_overlay(c: &mut Canvas, t: &Theme, rect: Rect, radius: f32, alpha: f32) {
    if rect.is_empty() {
        return;
    }
    c.fill_rounded_rect(rect, radius, state_layer(t, alpha));
}

/// 1 px `t.line` hairline vertically centered inside `rect` (pass the row or
/// band the divider belongs to).
pub fn divider(c: &mut Canvas, t: &Theme, rect: Rect) {
    if rect.w <= 0 {
        return;
    }
    c.fill_rect(Rect::new(rect.x, rect.y + rect.h / 2, rect.w, 1), t.line);
}

/// 1 px `t.line` hairline from `x0` to `x1` at `y` (for inset list dividers).
pub fn divider_inset(c: &mut Canvas, t: &Theme, x0: i32, x1: i32, y: i32) {
    if x1 <= x0 {
        return;
    }
    c.fill_rect(Rect::new(x0, y, x1 - x0, 1), t.line);
}

/// Fake stroke: paints `color` on the outer edge and re-fills the inset
/// interior with `t.surface1`. Only reads as a border when the row/card sits
/// on a `surface1` (or matching) background — composite-aware callers should
/// pick `color`/`rect` accordingly.
pub fn stroke_rounded(
    c: &mut Canvas,
    t: &Theme,
    rect: Rect,
    radius: f32,
    color: [u8; 4],
    width: i32,
) {
    if rect.is_empty() {
        return;
    }
    c.fill_rounded_rect(rect, radius, color);
    let inner = rect.inset(width.max(0));
    if !inner.is_empty() {
        c.fill_rounded_rect(inner, (radius - width as f32).max(0.0), t.surface1);
    }
}

/// Thin scrollbar thumb inside `track` (the full-height lane). `offset` is
/// the scroll offset in content px, `content_h` the total scrollable height;
/// no thumb is drawn when the content fits the viewport.
pub fn scrollbar(c: &mut Canvas, t: &Theme, track: Rect, offset: i32, content_h: i32) {
    if track.is_empty() || content_h <= track.h {
        return;
    }
    let thumb_w = track.w.clamp(2, 6);
    let thumb_h = ((track.h as i64 * track.h as i64) / content_h as i64)
        .clamp(i64::from(32.min(track.h)), i64::from(track.h)) as i32;
    let max_off = (content_h - track.h).max(1);
    let travel = (track.h - thumb_h).max(0);
    let thumb_y =
        track.y + ((offset.clamp(0, max_off) as i64 * travel as i64) / max_off as i64) as i32;
    let thumb = Rect::new(track.right() - thumb_w, thumb_y, thumb_w, thumb_h);
    c.fill_rounded_rect(thumb, thumb_w as f32 / 2.0, with_alpha(t.text3, 0x66));
}

// ---------------------------------------------------------------------------
// Avatar tint palette
// ---------------------------------------------------------------------------

/// Stable avatar tint palette shared by dialer/contacts/sms — a peer gets
/// the same color in every app. Six hues chosen for contrast on both cream
/// and plum surfaces.
pub const AVATAR_TINTS: &[[u8; 4]] = &[
    [0x3B, 0x82, 0xF6, 0xFF], // blue
    [0x10, 0xB9, 0x81, 0xFF], // emerald
    [0xF5, 0x9E, 0x0B, 0xFF], // amber
    [0xEC, 0x48, 0x99, 0xFF], // pink
    [0x8B, 0x5C, 0xF6, 0xFF], // violet
    [0x06, 0xB6, 0xD4, 0xFF], // cyan
];

/// Deterministic tint from [`AVATAR_TINTS`] for a peer name/number seed
/// (djb-style `h*31 + b` hash, same contract the apps shared before
/// centralisation — existing avatars keep their colors).
#[must_use]
pub fn avatar_tint(seed: &str) -> [u8; 4] {
    let mut h: u32 = 0;
    for b in seed.bytes() {
        h = h.wrapping_mul(31).wrapping_add(u32::from(b)) & 0xFFFF;
    }
    AVATAR_TINTS[(h as usize) % AVATAR_TINTS.len()]
}

/// Bezier-eased scalar tween advanced by `AppEvent::Tick(dt)`.
/// `Tween::new(from, to, ..)` with `from == to` starts finished so it never
/// keeps `animating` alive for a no-op.
pub struct Tween {
    from: f32,
    to: f32,
    t: f32,
    dur: f32,
    curve: Bezier,
}

impl Tween {
    #[must_use]
    pub fn new(from: f32, to: f32, dur_s: f32, curve: Bezier) -> Self {
        let dur = dur_s.max(0.001);
        let t = if from == to { dur } else { 0.0 };
        Self {
            from,
            to,
            t,
            dur,
            curve,
        }
    }

    #[must_use]
    pub fn value(&self) -> f32 {
        let k = bezier_eval(self.curve, (self.t / self.dur).min(1.0));
        self.from + (self.to - self.from) * k
    }

    /// Advance by `dt`; returns true while still running.
    pub fn tick(&mut self, dt: Duration) -> bool {
        self.t += dt.as_secs_f32();
        self.t < self.dur
    }

    #[must_use]
    pub fn done(&self) -> bool {
        self.t >= self.dur
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_tint_is_deterministic_and_in_palette() {
        for seed in ["Alice", "+6681234", "", "Zoë", "สมชาย"] {
            let tint = avatar_tint(seed);
            assert!(AVATAR_TINTS.contains(&tint), "seed {seed:?} out of palette");
            assert_eq!(tint, avatar_tint(seed), "seed {seed:?} not stable");
        }
        // Distinct seeds reach more than one palette slot.
        let hits: std::collections::BTreeSet<_> = ["a", "b", "c", "d", "e", "f"]
            .iter()
            .map(|s| avatar_tint(s))
            .collect();
        assert!(hits.len() > 1);
    }

    #[test]
    fn color_helpers() {
        assert_eq!(with_alpha([1, 2, 3, 4], 0x80), [1, 2, 3, 0x80]);
        assert_eq!(mix([0, 0, 0, 0], [100, 200, 50, 255], 0.0), [0, 0, 0, 0]);
        assert_eq!(
            mix([0, 0, 0, 0], [100, 200, 50, 255], 1.0),
            [100, 200, 50, 255]
        );
        let mid = mix([0, 0, 0, 255], [100, 200, 50, 255], 0.5);
        assert_eq!(mid[0], 50);
        assert_eq!(mid[1], 100);
    }

    #[test]
    fn scrollbar_draws_inside_short_viewport() {
        let track = Rect::new(0, 0, 6, 12);
        let mut canvas = Canvas::new(Size::new(track.w, track.h));
        scrollbar(&mut canvas, &tokens::LIGHT, track, 20, 100);
        assert!(canvas.pixmap().data().iter().any(|&byte| byte != 0));
    }

    #[test]
    fn scrollbar_skips_when_content_fits() {
        let track = Rect::new(700, 0, 6, 800);
        let mut c = Canvas::new(Size::new(720, 800));
        scrollbar(&mut c, &tokens::LIGHT, track, 0, 800);
        assert!(c.pixmap().data().iter().all(|&b| b == 0));

        scrollbar(&mut c, &tokens::LIGHT, track, 400, 2400);
        assert!(c.pixmap().data().iter().any(|&b| b != 0));
    }

    #[test]
    fn hit_target_uses_form_factor_metrics() {
        let phone = hit_target(
            Rect::new(50, 50, 24, 24),
            Size::new(720, 1600),
            FormFactor::Handset,
        );
        assert_eq!(phone.w, 48);
        assert_eq!(phone.h, 48);

        let tablet = hit_target(
            Rect::new(400, 400, 24, 24),
            Size::new(1600, 2560),
            FormFactor::Tablet,
        );
        assert_eq!(tablet.w, 72);
        assert_eq!(tablet.h, 72);
    }

    #[test]
    fn density_280_gives_84px_target_and_unknown_density_keeps_legacy_sizes() {
        let a21s = display_metrics_with_density(Size::new(720, 1600), FormFactor::Handset, 280);
        assert_eq!(a21s.minimum_target, 84);
        assert_eq!(a21s.dp(48.0), 84);

        let phone = display_metrics_with_density(Size::new(720, 1600), FormFactor::Handset, 0);
        assert_eq!(phone.minimum_target, 48);
        assert_eq!(phone, display_metrics(Size::new(720, 1600), FormFactor::Handset));

        let tablet = display_metrics_with_density(Size::new(1600, 2560), FormFactor::Tablet, 0);
        assert_eq!(tablet.minimum_target, 72);
        assert_eq!(
            tablet,
            display_metrics(Size::new(1600, 2560), FormFactor::Tablet)
        );
    }

    #[test]
    fn hit_rect_expands_48px_control_to_84px_at_280dpi() {
        let visual = Rect::new(100, 100, 48, 48);
        let bounds = Size::new(720, 1600);
        let hit = hit_rect_with_density(visual, bounds, FormFactor::Handset, 280);
        assert_eq!(hit, Rect::new(82, 82, 84, 84));
        assert!(hit.contains(Point::new(100, 88)), "12 px above visual top");
        // Unknown density keeps the drawn 48 px control untouched.
        assert_eq!(
            hit_rect_with_density(visual, bounds, FormFactor::Handset, 0),
            visual
        );
    }

    #[test]
    fn hit_nearest_expands_pills_and_resolves_overlap_by_nearest_centre() {
        let bounds = Size::new(720, 1600);
        let pills = [Rect::new(100, 200, 150, 48), Rect::new(260, 200, 150, 48)];
        let first_center = pills[0].center();
        // 15 px above the visual centre still selects the pill; 12 px above
        // the visual top needs the 84 px target from 280 dpi.
        assert_eq!(
            hit_cells_with_density(&pills, Point::new(first_center.x, first_center.y - 15), bounds, FormFactor::Handset, 280),
            Some(0)
        );
        assert_eq!(
            hit_cells_with_density(&pills, Point::new(first_center.x, pills[0].y - 12), bounds, FormFactor::Handset, 280),
            Some(0)
        );
        assert_eq!(
            hit_cells_with_density(&pills, Point::new(first_center.x, pills[0].y - 12), bounds, FormFactor::Handset, 0),
            None
        );
        // Gap between the pills is 10 px (x 250..260). The group box covers
        // it and the nearer visual centre wins (centres at 175 and 335).
        assert_eq!(
            hit_cells_with_density(&pills, Point::new(252, 224), bounds, FormFactor::Handset, 280),
            Some(0)
        );
        assert_eq!(
            hit_cells_with_density(&pills, Point::new(258, 224), bounds, FormFactor::Handset, 280),
            Some(1)
        );
        // Midpoint is an exact tie: deterministic first-match order.
        assert_eq!(
            hit_cells_with_density(&pills, Point::new(255, 224), bounds, FormFactor::Handset, 280),
            Some(0)
        );
        // Outside the group box stays dead.
        assert_eq!(
            hit_cells_with_density(&pills, Point::new(600, 224), bounds, FormFactor::Handset, 280),
            None
        );
        // hit_nearest only accepts points inside an expanded target.
        let close = [Rect::new(100, 300, 48, 48), Rect::new(160, 300, 48, 48)];
        assert_eq!(
            hit_nearest_with_density(&close, Point::new(104, 324), bounds, FormFactor::Handset, 280),
            Some(0)
        );
        assert_eq!(
            hit_nearest_with_density(&close, Point::new(156, 324), bounds, FormFactor::Handset, 280),
            Some(1)
        );
        assert_eq!(
            hit_nearest_with_density(&close, Point::new(130, 324), bounds, FormFactor::Handset, 280),
            Some(0)
        );
        assert_eq!(
            hit_nearest_with_density(&close, Point::new(300, 324), bounds, FormFactor::Handset, 280),
            None
        );
    }

    #[test]
    fn device_profile_env_override_is_loaded_once_per_process() {
        let path = std::env::temp_dir().join(format!(
            "rabbiz-app-kit-device-{}.toml",
            std::process::id()
        ));
        std::fs::write(&path, "[display]\nform_factor = \"handset\"\ndensity_dpi = 280\n")
            .expect("temp device profile");
        let old = std::env::var_os("RABBIZ_DE_DEVICE_PROFILE");
        std::env::set_var("RABBIZ_DE_DEVICE_PROFILE", &path);
        let metrics = device_metrics(Size::new(720, 1600));
        let hit = hit_rect(Rect::new(100, 100, 48, 48), Size::new(720, 1600));
        match old {
            Some(v) => std::env::set_var("RABBIZ_DE_DEVICE_PROFILE", v),
            None => std::env::remove_var("RABBIZ_DE_DEVICE_PROFILE"),
        }
        let _ = std::fs::remove_file(&path);
        assert_eq!(metrics.minimum_target, 84);
        assert_eq!(metrics.density, 1.75);
        assert_eq!(hit, Rect::new(82, 82, 84, 84));
    }
}
