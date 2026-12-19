//! Shared chrome pieces used by the screen skeletons (M2-T5): status bar,
//! nav pill, battery glyph, grouped-card rows. All geometry comes from
//! `de-design::tokens` safe-area constants.

pub mod menu;
pub mod nav_bar;
pub mod text;

use de_api::{Point, Rect, Size};
use de_design::metrics::Metrics;
use de_design::motion::FormFactor;
use de_design::status_bar::StatusBarMetrics;
use de_design::tokens::{self, Theme};
use de_design::type_scale::TypeStyle;
use de_paint::{text as paint_text, Canvas};

/// Reference form factor for shell sizing at `size`: the same handset/tablet
/// split used by the golden harness (shortest side 900 px).
fn reference_form_factor(size: Size) -> FormFactor {
    if size.w.min(size.h) >= 900 {
        FormFactor::Tablet
    } else {
        FormFactor::Handset
    }
}

/// Shell metrics for `size`, scaled from the 720×1600 reference layout.
fn shell_metrics(size: Size) -> Metrics {
    Metrics::for_display(size, reference_form_factor(size))
}

/// Status bar height in px for `size`: 56 px at 720×1600 and 84 px at the
/// 1080×2400 seam. Every status-bar consumer must ask this instead of a const.
#[must_use]
pub fn status_height(size: Size) -> i32 {
    status_bar_metrics(size).height
}

/// Status-bar sizing from AOSP SystemUI numbers (see `de-design::status_bar`).
/// Text styles also follow the resolved font scale; layout stays fixed.
fn status_bar_metrics(size: Size) -> StatusBarMetrics {
    StatusBarMetrics::for_metrics(shell_metrics(size), crate::chrome::text::font_scale())
}

/// Nav pill area (gesture bar 32 px).
pub const NAV_H: i32 = tokens::GESTURE_BAR_HEIGHT;
/// Page margin (§7.17: 24 px).
pub const MARGIN: i32 = tokens::PAGE_MARGIN;
/// Content width on 720 px output (672 px).
#[must_use]
pub fn content_w(size: Size) -> i32 {
    size.w - MARGIN * 2
}

/// Touch geometry in real dp: 48 dp is 84 px on the A21s 280 dpi panel.
/// The installed device profile supplies the density; an unknown density
/// keeps the 1 px per dp fallback from [`de_design::metrics::Metrics`].
pub mod touch {
    use std::sync::OnceLock;

    use de_api::{Rect, Size};
    use de_design::metrics::Metrics;
    use de_design::motion::FormFactor;

    fn device() -> (FormFactor, u16) {
        static DEVICE: OnceLock<(FormFactor, u16)> = OnceLock::new();
        *DEVICE.get_or_init(|| {
            let profile =
                de_config::device_profile::DeviceProfile::load().unwrap_or_default();
            (
                FormFactor::from_profile_name(&profile.display.form_factor),
                profile.display.density_dpi,
            )
        })
    }

    fn metrics(bounds: Size) -> Metrics {
        let (form_factor, density_dpi) = device();
        Metrics::for_display_with_density(bounds, form_factor, density_dpi)
    }

    /// Minimum accessible touch size in px for this display.
    #[must_use]
    pub fn minimum_target(bounds: Size) -> i32 {
        metrics(bounds).minimum_target
    }

    /// Expand a painted control into its centered 48 dp hit target, clamped
    /// to the display bounds.
    #[must_use]
    pub fn expand(visual: Rect, bounds: Size) -> Rect {
        metrics(bounds).hit_target(visual, bounds)
    }
}

/// Label style helpers bound to the type-scale ladder and the resolved shell
/// font scale. Layout pixels stay fixed; only size and line height grow.
pub mod style {
    use de_design::type_scale::{TypeStyle, BODY, CAPTION, DISPLAY, H2, LABEL};
    use de_paint::text::LabelStyle;

    /// Scale a ladder token by the shell font scale and colour it. Screens use
    /// this for one-off styles so every text stays on the same helper.
    #[must_use]
    pub fn from_type(ts: TypeStyle, color: [u8; 4]) -> LabelStyle {
        let scaled = crate::chrome::text::scale_type(ts, 1.0, crate::chrome::text::font_scale());
        LabelStyle::from_type(scaled, color)
    }

    #[must_use]
    pub fn body(color: [u8; 4]) -> LabelStyle {
        from_type(BODY, color)
    }
    /// 22/28: the ladder's LABEL is weight 600, the shell's existing label is
    /// weight 400, so keep 400 via `.with()` for pixel parity at scale 1.0.
    #[must_use]
    pub fn label(color: [u8; 4]) -> LabelStyle {
        from_type(LABEL.with(22.0, 28.0, 400), color)
    }
    #[must_use]
    pub fn caption(color: [u8; 4]) -> LabelStyle {
        from_type(CAPTION, color)
    }
    #[must_use]
    pub fn h2(color: [u8; 4]) -> LabelStyle {
        from_type(H2, color)
    }
    /// 104/112 w600 tnum: the ladder's DISPLAY is weight 400, the shell's
    /// existing display is weight 600 tabular, so keep 600 + tnum via
    /// `.with()`/`.tnum()` for parity at scale 1.0.
    #[must_use]
    pub fn display(color: [u8; 4]) -> LabelStyle {
        from_type(DISPLAY.with(104.0, 112.0, 600).tnum(), color)
    }
}

/// Paint `px` centered horizontally at `y`.
pub fn blit_centered(c: &mut Canvas, px: &de_api::Pixels, y: i32) {
    let x = (c.size().w - px.size.w) / 2;
    c.blit(px, Point::new(x, y));
}

/// Draw `s` so its visible glyph (not its text box) is centred in `r`.
/// Used for icon glyphs in buttons and for the letter on a tile.
pub fn draw_ink_centered(c: &mut Canvas, s: &str, st: &paint_text::LabelStyle, r: Rect) {
    let Some(px) = paint_text::label(s, *st, None) else {
        return;
    };
    let (x0, y0, x1, y1) =
        paint_text::ink_bounds(&px).unwrap_or((0, 0, px.width() as i32, px.height() as i32));
    let (w, h) = (px.width() as i32, px.height() as i32);
    c.blit(
        &de_api::Pixels::new(de_api::Size::new(w, h), px.data().to_vec()),
        Point::new(
            r.x + (r.w - (x1 - x0)) / 2 - x0,
            r.y + (r.h - (y1 - y0)) / 2 - y0,
        ),
    );
}

/// Draw a label; returns the rect the pixels occupy.
pub fn draw(
    c: &mut Canvas,
    s: &str,
    st: &paint_text::LabelStyle,
    x: i32,
    y: i32,
    max_w: Option<i32>,
) -> Rect {
    if let Some(px) = paint_text::label(s, *st, max_w) {
        let r = Rect::new(x, y, px.width() as i32, px.height() as i32);
        c.blit(
            &de_api::Pixels::new(de_api::Size::new(r.w, r.h), px.data().to_vec()),
            Point::new(x, y),
        );
        return r;
    }
    Rect::new(x, y, 0, 0)
}

/// Centered label horizontally.
pub fn draw_centered(c: &mut Canvas, s: &str, st: &paint_text::LabelStyle, y: i32) {
    draw_centered_x(c, s, st, c.size().w / 2, y);
}

/// Label centered on `cx` at `y`.
pub fn draw_centered_x(c: &mut Canvas, s: &str, st: &paint_text::LabelStyle, cx: i32, y: i32) {
    if let Some(px) = paint_text::label(s, *st, None) {
        let w = px.width() as i32;
        let h = px.height() as i32;
        c.blit(
            &de_api::Pixels::new(de_api::Size::new(w, h), px.data().to_vec()),
            Point::new(cx - w / 2, y),
        );
    }
}

/// What the status bar paints (M3-T1): built from `ServicesSnapshot` + the
/// clock string the compositor formats (the shell never reads time itself).
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // indicator flags, not a state machine
pub struct StatusInfo {
    pub clock: String,
    /// `None` = no battery present.
    pub battery_pct: Option<u8>,
    pub charging: bool,
    pub battery_full: bool,
    /// Wi-Fi shown when `Some`; the glyph itself encodes on/off today.
    pub wifi: Option<bool>,
    /// Wi-Fi RSSI 0..=100 when known → picks the level glyph.
    pub wifi_strength: Option<u8>,
    /// Cellular slots in slot order; empty hides the whole mobile cluster
    /// (the AOSP `SignalClusterView` region).
    pub cellular: Vec<de_api::services::CellularSlot>,
    /// Ringer mode — icon painted only when not `Normal`.
    pub ringer: de_api::services::RingerMode,
    /// Alarm scheduled → alarm-clock icon.
    pub alarm: bool,
    pub bluetooth: bool,
    pub dnd: bool,
    pub airplane: bool,
    /// Privacy dots (camera/mic in use right now).
    pub privacy_cam: bool,
    pub privacy_mic: bool,
}

impl StatusInfo {
    /// Clock + plain battery text (skeleton/sim convenience).
    #[must_use]
    pub fn new(clock: &str, battery: &str) -> Self {
        Self {
            clock: clock.into(),
            battery_pct: battery.trim_end_matches('%').parse().ok(),
            ..Self::default()
        }
    }

    /// From a live services snapshot (device path).
    #[must_use]
    pub fn from_snapshot(snap: &de_api::services::ServicesSnapshot, clock: &str) -> Self {
        use de_api::services::{BluetoothState, WifiState};
        Self {
            clock: clock.into(),
            battery_pct: snap.battery.percent,
            charging: snap.battery.charging,
            battery_full: snap.battery.full,
            wifi: match snap.wifi {
                WifiState::Connected { .. } | WifiState::Connecting | WifiState::Disconnected => {
                    Some(true)
                }
                WifiState::Disabled => Some(false),
                WifiState::Unknown => None,
            },
            wifi_strength: match snap.wifi {
                WifiState::Connected { strength, .. } => strength,
                _ => None,
            },
            cellular: snap.cellular.clone(),
            ringer: snap.ringer,
            alarm: snap.alarm_set,
            bluetooth: matches!(
                snap.bluetooth,
                BluetoothState::On | BluetoothState::Connected { .. }
            ),
            dnd: snap.dnd,
            airplane: snap.airplane,
            privacy_cam: snap.privacy.camera,
            privacy_mic: snap.privacy.mic,
        }
    }
}

/// Status bar: clock left (tnum), privacy dots beside it, then
/// airplane/DND/BT/Wi-Fi glyphs and the battery block right-aligned.
/// Height and type follow the display size (`status_height`).
pub fn status_bar(c: &mut Canvas, t: &Theme, info: &StatusInfo) {
    status_bar_fg(c, t, info, t.text);
}

/// Status bar over wallpaper/imagery: plum scrim band + cream glyphs so it
/// stays readable on any wallpaper (the light theme's `t.text` is dark plum
/// and disappears on dark wallpapers).
pub fn status_bar_on_wallpaper(c: &mut Canvas, t: &Theme, info: &StatusInfo) {
    let h = status_height(c.size());
    c.fill_rect(
        Rect::new(0, 0, c.size().w, h),
        [0x10, 0x0B, 0x14, 0x59], // plum ~35%
    );
    status_bar_fg(c, t, info, [0xFF, 0xF8, 0xF0, 0xFF]); // cream
}

/// Label style from a de-design type style plus colour.
fn type_style(ts: TypeStyle, color: [u8; 4]) -> paint_text::LabelStyle {
    paint_text::LabelStyle::from_type(ts, color)
}

/// Top y that centres a line box of `line_h` in a `bar_h` bar.
fn centered_y(bar_h: i32, line_h: f32) -> i32 {
    (bar_h - line_h.round() as i32) / 2
}

/// Reference pixel value scaled for the current bar.
fn scaled(base: i32, scale: f32) -> i32 {
    (base as f32 * scale).round() as i32
}

/// Blit `s` so its right edge sits at `x`; returns the new left edge.
fn draw_right(c: &mut Canvas, s: &str, st: &paint_text::LabelStyle, x: i32, y: i32) -> i32 {
    if let Some(px) = paint_text::label(s, *st, None) {
        let w = px.width() as i32;
        c.blit(
            &de_api::Pixels::new(de_api::Size::new(w, px.height() as i32), px.data().to_vec()),
            Point::new(x - w, y),
        );
        return x - w;
    }
    x
}

/// Four rising bars (AOSP `SignalStrength` levels 0..=4); `None` = all dim.
/// Drawn, not a font glyph, so the level actually shows. Geometry comes from
/// the status-bar metrics (reference heights 8/13/18/22, width 5, pitch 7).
fn signal_bars(
    c: &mut Canvas,
    x: i32,
    level: Option<u8>,
    sb: &StatusBarMetrics,
    fg: [u8; 4],
    dim: [u8; 4],
) {
    let lv = level.unwrap_or(0).min(4);
    for (i, h) in sb.signal_bars.iter().enumerate() {
        let col = if (i as u8) < lv { fg } else { dim };
        c.fill_rounded_rect(
            Rect::new(
                x + i as i32 * sb.signal_bar_pitch,
                sb.signal_baseline - h,
                sb.signal_bar_w,
                *h,
            ),
            1.5,
            col,
        );
    }
}

/// Mobile cluster per SIM (`SignalClusterView`), walking right→left from
/// `x`: bars, slot digit (multi-SIM only), `data_type`, `VoLTE` badge.
/// Returns the next free x. Hidden in airplane mode, like Android.
fn cellular_cluster(
    c: &mut Canvas,
    info: &StatusInfo,
    x: i32,
    sb: &StatusBarMetrics,
    fg: [u8; 4],
    dim: [u8; 4],
) -> i32 {
    if info.airplane {
        return x;
    }
    let scale = sb.scale;
    let digit_y = centered_y(sb.height, sb.sim_digit.line_height);
    let badge_y = centered_y(sb.height, sb.badge.line_height);
    let digit_st = type_style(sb.sim_digit, fg);
    let badge_st = type_style(sb.badge, fg);
    let mut x = x;
    for (i, slot) in info.cellular.iter().enumerate().rev() {
        let bars_w = sb.signal_bar_w + 3 * sb.signal_bar_pitch;
        signal_bars(c, x - bars_w, slot.strength, sb, fg, dim);
        x -= bars_w + scaled(6, scale);
        if info.cellular.len() > 1 {
            x = draw_right(c, &(i + 1).to_string(), &digit_st, x, digit_y) - scaled(4, scale);
        }
        if let Some(ty) = &slot.data_type {
            x = draw_right(c, ty, &badge_st, x, badge_y) - scaled(5, scale);
        }
        if slot.volte {
            x = draw_right(c, "VoLTE", &badge_st, x, badge_y) - scaled(10, scale);
        }
    }
    x
}

/// Battery level bucket 0..=6, one per bar glyph (each bar ≈ 14.3 %).
fn battery_level(pct: u8) -> u8 {
    ((u16::from(pct) * 7) / 100).min(6) as u8
}

/// Material icon codepoint for each level: `battery_0_bar`..`battery_6_bar`.
const BATTERY_LEVEL_GLYPHS: [&str; 7] = [
    "\u{ebdc}", "\u{ebd9}", "\u{ebe0}", "\u{ebdd}", "\u{ebe2}", "\u{ebd4}", "\u{ebd2}",
];

/// Glyph for the battery slot: charging wins, then a full battery, else the
/// bar level. Only the glyph and its colour vary; the slot geometry stays.
fn battery_glyph(pct: u8, charging: bool, full: bool) -> &'static str {
    if charging {
        "\u{e1a3}" // battery_charging_full
    } else if full {
        "\u{ebd2}" // battery_6_bar
    } else {
        BATTERY_LEVEL_GLYPHS[usize::from(battery_level(pct))]
    }
}

fn status_bar_fg(c: &mut Canvas, t: &Theme, info: &StatusInfo, fg: [u8; 4]) {
    use de_api::services::RingerMode;
    let w = c.size().w;
    let sb = status_bar_metrics(c.size());
    let bar_h = sb.height;
    let scale = sb.scale;
    let ic = |col: [u8; 4]| paint_text::LabelStyle::icon(sb.icon_px, col);
    let fg_dim = [fg[0], fg[1], fg[2], (u16::from(fg[3]) * 3 / 5) as u8];
    // Left: clock after the 72 px cutout inset.
    let clock_r = draw(
        c,
        &info.clock,
        &type_style(sb.clock, fg),
        tokens::CUTOUT_INSET,
        centered_y(bar_h, sb.clock.line_height),
        None,
    );
    // Privacy dots right after the clock (green camera/mic, §7.17).
    let mut dot_x = clock_r.x + clock_r.w + scaled(12, scale);
    let dot_y = (bar_h - sb.privacy_dot) / 2;
    for active in [info.privacy_cam, info.privacy_mic] {
        if !active {
            continue;
        }
        c.fill_rounded_rect(
            Rect::new(dot_x, dot_y, sb.privacy_dot, sb.privacy_dot),
            999.0,
            t.success,
        );
        dot_x += sb.privacy_dot + scaled(6, scale);
    }
    // Carrier label beside the clock when any SIM reports an operator name
    // (AOSP puts it on the keyguard/expanded shade; the reference phone
    // shows it top-left). Hidden in airplane mode like the mobile cluster.
    let carrier = info
        .cellular
        .iter()
        .map(|s| s.carrier.as_str())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ");
    if !info.airplane && !carrier.is_empty() {
        draw(
            c,
            &carrier,
            &type_style(sb.badge, fg),
            dot_x,
            centered_y(bar_h, sb.badge.line_height),
            Some((w / 2 - dot_x).max(60)),
        );
    }
    // Right edge, right→left: battery, per-SIM clusters (slot N rightmost),
    // wifi, ringer, bt, dnd, airplane, alarm — the AOSP system-icons order.
    let mut x = w - MARGIN;
    if let Some(pct) = info.battery_pct {
        // One colour for the number and glyph, so a low battery reads as a
        // single red unit instead of a red icon beside a plum number.
        let col = if info.charging {
            t.accent
        } else if pct < 15 {
            t.danger
        } else {
            fg
        };
        let label = format!("{pct}");
        x = draw_right(
            c,
            &label,
            &type_style(sb.battery_pct, col),
            x,
            centered_y(bar_h, sb.battery_pct.line_height),
        );
        let g = battery_glyph(pct, info.charging, info.battery_full);
        // Advance by the real glyph raster width plus the existing 8 px gap.
        x = draw_right(c, g, &ic(col), x, sb.icon_y) - 8;
    }
    // Mobile cluster (SignalClusterView), one per SIM — slot 1 leftmost.
    x = cellular_cluster(c, info, x, &sb, fg, fg_dim);
    let wifi_g = match info.wifi_strength {
        Some(0..=25) => "\u{e4ca}",  // wifi_1_bar
        Some(26..=55) => "\u{e4d9}", // wifi_2_bar
        _ => "\u{e63e}",             // wifi (full / unknown level)
    };
    for (show, g, col) in [
        (info.wifi.unwrap_or(false), wifi_g, fg),       // wifi level
        (info.wifi == Some(false), "\u{e648}", fg_dim), // wifi_off
        (info.ringer == RingerMode::Vibrate, "\u{e62d}", fg), // vibration
        (info.ringer == RingerMode::Silent, "\u{e7f6}", fg), // notifications_off
        (info.bluetooth, "\u{e1a7}", fg),               // bluetooth
        (info.dnd, "\u{e644}", fg),                     // do_not_disturb_on
        (info.airplane, "\u{e195}", t.accent),          // airplanemode_active
        (info.alarm, "\u{e855}", fg),                   // alarm
    ] {
        if !show {
            continue;
        }
        // One slot per icon, pitch from StatusBarMetrics; ink centred in it.
        let slot = Rect::new(x - sb.icon_pitch, 0, sb.icon_pitch, bar_h);
        draw_ink_centered(c, g, &ic(col), slot);
        x -= sb.icon_pitch;
    }
}

/// Bottom nav pill hook kept for screen renderers; the single interactive
/// gesture bar is composited live in `DisplayArea::SystemBars` by
/// `nav_bar::gesture_bar_at` so shell screens never show a duplicate bar.
pub fn nav_pill(_c: &mut Canvas, _t: &Theme) {}

/// An app tile for home/drawer/search/recents: icon pixels when the
/// compositor resolved them (`de-apps::icons`), else the shell draws the
/// first-party sand tile + initial.
#[derive(Debug, Clone)]
pub struct IconEntry {
    pub id: String,
    pub label: String,
    pub icon: Option<de_api::Pixels>,
}

impl IconEntry {
    /// Plain labelled tile (golden/sim path — no asset lookup).
    #[must_use]
    pub fn new(id: &str, label: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
        }
    }
}

/// Draw an app icon inside `r`: real pixels when present, else the sand
/// tile + plum initial (same look as `de-apps::icons::tile_icon`).
pub fn draw_app_icon(c: &mut Canvas, t: &Theme, e: &IconEntry, r: Rect) {
    if let Some(px) = &e.icon {
        if px.size.w == r.w && px.size.h == r.h {
            c.blit(px, r.origin());
        } else {
            c.blit_scaled(px, r, 1.0);
        }
    } else {
        c.fill_rounded_rect(
            r,
            tokens::ICON_TILE_RADIUS * (r.w as f32 / 96.0),
            t.icon_tile,
        );
        let letter: String = e
            .label
            .chars()
            .find(|ch| ch.is_alphanumeric())
            .map_or_else(|| "?".into(), |ch| ch.to_uppercase().collect());
        let st = paint_text::LabelStyle {
            size: r.w as f32 * 0.44,
            line_height: r.w as f32 * 0.5,
            weight: 600,
            color: t.icon_glyph,
            ..Default::default()
        };
        draw_ink_centered(c, &letter, &st, r);
    }
}

/// Grouped-card row: 88 px row, `line` divider, label left, value+chevron right.
pub fn settings_row(
    c: &mut Canvas,
    t: &Theme,
    y: i32,
    name: &str,
    value: &str,
    first: bool,
    last: bool,
) {
    let w = c.size().w;
    let r = Rect::new(MARGIN, y, w - MARGIN * 2, 88);
    // Only the group's outer corners are round: the first row paints a
    // rounded block that reaches into the next row, the last one up into the
    // previous row (same fill, so the overlap is invisible).
    let reach = tokens::RADIUS_CARD as i32;
    if first && !last {
        c.fill_rounded_rect(
            Rect::new(r.x, y, r.w, r.h + reach),
            tokens::RADIUS_CARD,
            t.surface1,
        );
    } else if last && !first {
        c.fill_rounded_rect(
            Rect::new(r.x, y - reach, r.w, r.h + reach),
            tokens::RADIUS_CARD,
            t.surface1,
        );
    } else if first && last {
        c.fill_rounded_rect(r, tokens::RADIUS_CARD, t.surface1);
    } else {
        c.fill_rect(r, t.surface1);
    }
    if !first {
        c.fill_rect(Rect::new(r.x + 16, y, r.w - 32, 1), t.line);
    }
    let val_max = (r.w / 2 - 48).max(80);
    let mut val_w = 0;
    if let Some(px) = paint_text::label(value, style::body(t.text3), Some(val_max)) {
        let (vw, vh) = (px.width() as i32, px.height() as i32);
        val_w = vw;
        c.blit(
            &de_api::Pixels::new(de_api::Size::new(vw, vh), px.data().to_vec()),
            Point::new(r.x + r.w - 24 - vw - 24, y + 26),
        );
    }
    let name_max = (r.w - 48 - val_w - 40).max(80);
    draw(
        c,
        name,
        &style::body(t.text),
        r.x + 24,
        y + 26,
        Some(name_max),
    );
    // chevron_right glyph.
    draw_ink_centered(
        c,
        "\u{e5cc}",
        &paint_text::LabelStyle::icon(24.0, t.text3),
        Rect::new(r.x + r.w - 48, y, 32, r.h),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use de_api::services::{CellularSlot, RingerMode, ServicesSnapshot, WifiState};

    #[test]
    fn content_width() {
        assert_eq!(content_w(Size::new(720, 1600)), 672);
        assert_eq!(content_w(Size::new(1080, 2400)), 1032);
    }

    /// Render just the status bar over `t.bg`.
    fn bar_pixels(info: &StatusInfo) -> de_api::Pixels {
        let t = &de_design::tokens::DEFAULT;
        let size = Size::new(720, 1600);
        let mut c = Canvas::filled(Size::new(720, status_height(size)), t.bg);
        status_bar(&mut c, t, info);
        c.into_pixels()
    }

    /// Pixels that differ from the flat background.
    fn ink(px: &de_api::Pixels, bg: [u8; 4]) -> usize {
        px.data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| **p != bg)
            .count()
    }

    fn sim(carrier: &str) -> CellularSlot {
        CellularSlot {
            carrier: carrier.into(),
            data_type: Some("4G+".into()),
            volte: true,
            strength: Some(3),
        }
    }

    #[test]
    fn battery_level_bins_map_to_seven_glyphs() {
        for (pct, level) in [
            (0, 0),
            (14, 0),
            (15, 1),
            (28, 1),
            (29, 2),
            (42, 2),
            (43, 3),
            (57, 3),
            (58, 4),
            (71, 4),
            (72, 5),
            (85, 5),
            (86, 6),
            (100, 6),
        ] {
            assert_eq!(battery_level(pct), level, "{pct}%");
        }
    }

    #[test]
    fn battery_glyph_prefers_charging_then_full() {
        assert_eq!(battery_glyph(5, true, true), "\u{e1a3}");
        assert_eq!(battery_glyph(100, false, true), "\u{ebd2}");
        assert_eq!(battery_glyph(48, false, false), "\u{ebdd}");
        assert_eq!(battery_glyph(5, false, false), "\u{ebdc}");
    }

    fn danger_pixels(px: &de_api::Pixels, danger: [u8; 4]) -> usize {
        px.data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| **p == danger)
            .count()
    }

    fn danger_in(px: &de_api::Pixels, rect: Rect, danger: [u8; 4]) -> usize {
        let (w, h) = (px.size.w, px.size.h);
        let mut n = 0;
        for y in rect.y.max(0)..rect.bottom().min(h) {
            for x in rect.x.max(0)..rect.right().min(w) {
                let i = ((y * w + x) * 4) as usize;
                if px.data[i..i + 4] == danger {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn low_battery_uses_danger_glyph_and_high_battery_does_not() {
        let t = &de_design::tokens::DEFAULT;
        let low = StatusInfo {
            battery_pct: Some(5),
            ..StatusInfo::default()
        };
        let high = StatusInfo {
            battery_pct: Some(95),
            ..StatusInfo::default()
        };
        let low_px = bar_pixels(&low);
        let high_px = bar_pixels(&high);
        assert_ne!(low_px.data, high_px.data, "5% and 95% must differ");
        assert!(
            danger_pixels(&low_px, t.danger) > 0,
            "5% should paint the danger colour"
        );
        assert_eq!(
            danger_pixels(&high_px, t.danger),
            0,
            "95% must not paint the danger colour"
        );

        // The number and glyph must share the danger colour.
        let sb = status_bar_metrics(Size::new(720, 1600));
        let label = paint_text::label("5", type_style(sb.battery_pct, t.danger), None).expect("label");
        let label_rect = Rect::new(
            720 - MARGIN - label.width() as i32,
            centered_y(sb.height, sb.battery_pct.line_height),
            label.width() as i32,
            label.height() as i32,
        );
        let glyph_w = paint_text::label(
            "\u{ebdc}",
            paint_text::LabelStyle::icon(sb.icon_px, t.danger),
            None,
        )
        .expect("glyph")
        .width() as i32;
        let glyph_rect = Rect::new(
            label_rect.x - glyph_w,
            sb.icon_y,
            glyph_w,
            sb.height - sb.icon_y,
        );
        assert!(
            danger_in(&low_px, label_rect, t.danger) > 0,
            "5% label should be danger-coloured"
        );
        assert!(
            danger_in(&low_px, glyph_rect, t.danger) > 0,
            "5% glyph should be danger-coloured"
        );
        assert_eq!(danger_in(&high_px, label_rect, t.danger), 0);
        assert_eq!(danger_in(&high_px, glyph_rect, t.danger), 0);
    }

    #[test]
    fn status_bar_empty_paints_nothing() {
        let t = &de_design::tokens::DEFAULT;
        assert_eq!(ink(&bar_pixels(&StatusInfo::default()), t.bg), 0);
    }

    #[test]
    fn status_bar_new_indicators_paint_ink() {
        let t = &de_design::tokens::DEFAULT;
        let quiet = StatusInfo::new("09:41", "48");
        let quiet_ink = ink(&bar_pixels(&quiet), t.bg);
        let full = StatusInfo {
            cellular: vec![sim("AIS"), sim("TRUE-H")],
            ringer: RingerMode::Vibrate,
            alarm: true,
            wifi_strength: Some(20),
            ..quiet
        };
        let full_ink = ink(&bar_pixels(&full), t.bg);
        // Two SIM clusters + vibrate + alarm + carrier label + level glyph.
        assert!(
            full_ink > quiet_ink + 200,
            "indicators painted little ink: {quiet_ink} -> {full_ink}"
        );
    }

    #[test]
    fn status_bar_each_indicator_toggles() {
        let t = &de_design::tokens::DEFAULT;
        let base = StatusInfo::new("09:41", "48");
        let base_ink = ink(&bar_pixels(&base), t.bg);
        for info in [
            StatusInfo {
                alarm: true,
                ..base.clone()
            },
            StatusInfo {
                ringer: RingerMode::Silent,
                ..base.clone()
            },
            StatusInfo {
                cellular: vec![sim("AIS")],
                ..base.clone()
            },
        ] {
            assert!(
                ink(&bar_pixels(&info), t.bg) > base_ink,
                "hidden indicator painted nothing"
            );
        }
    }

    #[test]
    fn status_bar_airplane_hides_cellular() {
        let info = StatusInfo {
            airplane: true,
            cellular: vec![sim("AIS")],
            ..StatusInfo::new("09:41", "48")
        };
        // Same bar without the SIM must be pixel-identical: airplane mode
        // suppresses the mobile cluster entirely.
        let no_sim = StatusInfo {
            airplane: true,
            ..StatusInfo::new("09:41", "48")
        };
        assert_eq!(bar_pixels(&info).data, bar_pixels(&no_sim).data);
    }

    #[test]
    fn from_snapshot_maps_status_indicators() {
        let snap = ServicesSnapshot {
            wifi: WifiState::Connected {
                ssid: "Rabbiz-5G".into(),
                strength: Some(72),
            },
            cellular: vec![sim("AIS")],
            ringer: RingerMode::Vibrate,
            alarm_set: true,
            ..ServicesSnapshot::default()
        };
        let info = StatusInfo::from_snapshot(&snap, "09:41");
        assert_eq!(info.wifi, Some(true));
        assert_eq!(info.wifi_strength, Some(72));
        assert_eq!(info.cellular.len(), 1);
        assert_eq!(info.cellular[0].carrier, "AIS");
        assert_eq!(info.ringer, RingerMode::Vibrate);
        assert!(info.alarm);
    }

    #[test]
    fn status_height_matches_metrics_at_reference_and_seam_sizes() {
        for (size, ff, expected) in [
            (Size::new(720, 1600), FormFactor::Handset, 56),
            (Size::new(1080, 2400), FormFactor::Tablet, 84),
        ] {
            assert_eq!(status_height(size), expected, "{size:?}");
            assert_eq!(
                status_height(size),
                Metrics::for_display(size, ff).status_bar,
                "chrome bar must match the reserved Metrics status bar at {size:?}"
            );
        }
    }

    #[test]
    fn status_bar_paints_inside_its_bar_at_both_sizes() {
        let t = &de_design::tokens::DEFAULT;
        let full = StatusInfo {
            clock: "09:41".into(),
            battery_pct: Some(48),
            charging: false,
            battery_full: false,
            wifi: Some(true),
            wifi_strength: Some(20),
            cellular: vec![sim("AIS"), sim("TRUE-H")],
            ringer: RingerMode::Vibrate,
            alarm: true,
            bluetooth: true,
            dnd: true,
            privacy_cam: true,
            privacy_mic: true,
            ..StatusInfo::default()
        };
        for size in [Size::new(720, 1600), Size::new(1080, 2400)] {
            let h = status_height(size);
            let mut c = Canvas::filled(Size::new(size.w, h), t.bg);
            status_bar(&mut c, t, &full);
            let px = c.into_pixels();
            let row_is_bg = |y: i32| {
                px.data
                    .chunks_exact(4)
                    .skip((y * px.size.w) as usize)
                    .take(px.size.w as usize)
                    .all(|p| p.iter().eq(t.bg.iter()))
            };
            assert!(row_is_bg(0), "ink above the bar at {size:?}");
            assert!(row_is_bg(h - 1), "ink below the bar at {size:?}");
            assert!(ink(&px, t.bg) > 0, "empty bar at {size:?}");
        }
    }

    #[test]
    fn status_bar_text_fits_inside_the_bar_at_max_font_scale() {
        let t = &de_design::tokens::DEFAULT;
        let size = Size::new(720, 1600);
        let info = StatusInfo {
            clock: "09:41".into(),
            battery_pct: Some(100),
            cellular: vec![sim("AIS"), sim("TRUE-H")],
            wifi: Some(true),
            alarm: true,
            bluetooth: true,
            ..StatusInfo::default()
        };
        crate::chrome::text::with_test_font_scale(1.30, || {
            let sb = status_bar_metrics(size);
            assert_eq!(sb.height, 56, "bar height must not grow with font scale");
            assert!(
                (sb.clock.size - 24.5 * 1.30).abs() < 1e-4,
                "clock must follow font scale, got {}",
                sb.clock.size
            );
            assert!((sb.sim_digit.size - 19.25 * 1.30).abs() < 1e-4);
            assert_eq!(sb.icon_px, status_bar_metrics_at_one(size).icon_px);

            // Every text raster's ink must stay inside the 56 px bar.
            for (label, ts) in [
                (info.clock.as_str(), sb.clock),
                ("100", sb.battery_pct),
                ("1", sb.sim_digit),
                ("4G+", sb.badge),
                ("VoLTE", sb.badge),
            ] {
                let px = paint_text::label(label, type_style(ts, [255; 4]), None)
                    .unwrap_or_else(|| panic!("raster {label}"));
                let (_, top, _, bottom) = paint_text::ink_bounds(&px)
                    .unwrap_or_else(|| panic!("ink {label}"));
                let y = centered_y(sb.height, ts.line_height);
                assert!(
                    y + top >= 0 && y + bottom <= sb.height,
                    "{label}: ink rows {}..{} outside 0..{}",
                    y + top,
                    y + bottom,
                    sb.height
                );
            }

            let mut c = Canvas::filled(Size::new(size.w, sb.height), t.bg);
            status_bar(&mut c, t, &info);
            let px = c.into_pixels();
            let row_is_bg = |y: i32| {
                px.data
                    .chunks_exact(4)
                    .skip((y * px.size.w) as usize)
                    .take(px.size.w as usize)
                    .all(|p| p.iter().eq(t.bg.iter()))
            };
            assert!(row_is_bg(0), "ink above the 56 px bar at 1.30");
            assert!(row_is_bg(sb.height - 1), "ink below the 56 px bar at 1.30");
            assert!(ink(&px, t.bg) > 0);
        });
    }

    fn status_bar_metrics_at_one(size: Size) -> StatusBarMetrics {
        StatusBarMetrics::for_metrics(shell_metrics(size), 1.0)
    }
}
