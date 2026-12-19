//! Status-bar geometry derived from AOSP SystemUI dimensions.
//!
//! Each AOSP dp/sp value is first expressed in the 720×1600 reference pixels
//! (1 dp = 1.75 px at 280 dpi) and then multiplied by [`Metrics::scale`], the
//! same reference-scaling rule every other shell surface uses. The bar height
//! stays cutout-driven at 32 dp (56 px, scaled to 84 px at the 1080×2400 seam).

use crate::metrics::Metrics;
use crate::type_scale::{TypeStyle, STATUS_BADGE, STATUS_CLOCK};

/// Reference pixels per dp at the 720×1600, 280 dpi handset.
const REF_PX_PER_DP: f32 = 1.75;

/// AOSP system icon drawn size: 15 dp.
const ICON_DP: f32 = 15.0;
/// AOSP system icon intrinsic box / pitch: 17 dp.
const ICON_PITCH_DP: f32 = 17.0;
/// AOSP battery glyph height: 13 sp.
const BATTERY_GLYPH_SP: f32 = 13.0;
/// AOSP ongoing-activity privacy dot: 6 dp.
const PRIVACY_DOT_DP: f32 = 6.0;
/// Signal bars: AOSP `SignalDrawable` 20/24 of the 15 dp icon; bar heights are
/// the whole-pixel reference set derived from that viewport.
const SIGNAL_BARS_REF: [f32; 4] = [8.0, 13.0, 18.0, 22.0];
const SIGNAL_BAR_W_REF: f32 = 5.0;
const SIGNAL_BAR_PITCH_REF: f32 = 7.0;
/// Baseline sits 16 reference px above the bar bottom (40 / 60).
const SIGNAL_BASELINE_INSET_REF: f32 = 16.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatusBarMetrics {
    /// Painted bar height in px (`Metrics::status_bar`, 56 / 84).
    pub height: i32,
    /// Reference scale applied to every field (1.0 at 720×1600).
    pub scale: f32,
    /// System icon glyph size in px (15 dp reference, 26.25 / 39.375).
    pub icon_px: f32,
    /// Center-to-center pitch between system icon slots (17 dp, 30 / 45).
    pub icon_pitch: i32,
    /// Top of the vertically centred icon band.
    pub icon_y: i32,
    /// Clock / battery percentage style (14 sp, 24.5 / 36.75).
    pub clock: TypeStyle,
    /// Battery percentage: same appearance as the clock.
    pub battery_pct: TypeStyle,
    /// AOSP battery glyph height in px (13 sp, 23 / 34).
    pub battery_glyph_h: i32,
    /// SIM slot digit style (11 sp, 19.25 / 28.875).
    pub sim_digit: TypeStyle,
    /// 4G+ / VoLTE badge style (11 sp, 19.25 / 28.875).
    pub badge: TypeStyle,
    /// Ongoing-activity privacy dot diameter (6 dp, 11 / 16).
    pub privacy_dot: i32,
    /// Four signal-bar heights (8, 13, 18, 22 at the reference size).
    pub signal_bars: [i32; 4],
    /// Signal-bar width (5 / 8).
    pub signal_bar_w: i32,
    /// Signal-bar pitch (7 / 11).
    pub signal_bar_pitch: i32,
    /// Baseline the signal bars stand on (bar height − 16 dp: 40 / 60).
    pub signal_baseline: i32,
}

impl StatusBarMetrics {
    /// Build status-bar metrics for `m` with the user's `font_scale`. Only
    /// clock/badge text styles grow; bar height, icon glyphs, signal bars and
    /// gaps stay on the layout scale.
    #[must_use]
    pub fn for_metrics(m: Metrics, font_scale: f32) -> Self {
        let s = m.scale;
        let text_scale = m.text_scale(font_scale);
        let icon_px = ICON_DP * REF_PX_PER_DP * s;
        let height = m.status_bar;
        let clock = scaled_type(STATUS_CLOCK, text_scale);
        let badge = scaled_type(STATUS_BADGE, text_scale);
        Self {
            height,
            scale: s,
            icon_px,
            icon_pitch: px(ICON_PITCH_DP * REF_PX_PER_DP * s),
            icon_y: (height - px(icon_px)) / 2,
            clock,
            battery_pct: clock,
            battery_glyph_h: px(BATTERY_GLYPH_SP * REF_PX_PER_DP * s),
            sim_digit: badge,
            badge,
            privacy_dot: px(PRIVACY_DOT_DP * REF_PX_PER_DP * s),
            signal_bars: SIGNAL_BARS_REF.map(|h| px(h * s)),
            signal_bar_w: px(SIGNAL_BAR_W_REF * s),
            signal_bar_pitch: px(SIGNAL_BAR_PITCH_REF * s),
            signal_baseline: height - px(SIGNAL_BASELINE_INSET_REF * s),
        }
    }
}

fn px(value: f32) -> i32 {
    value.round() as i32
}

fn scaled_type(ts: TypeStyle, scale: f32) -> TypeStyle {
    TypeStyle {
        size: ts.size * scale,
        line_height: ts.line_height * scale,
        ..ts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::FormFactor;
    use crate::type_scale::TABLET_SCALE;
    use de_api::Size;

    fn reference() -> StatusBarMetrics {
        StatusBarMetrics::for_metrics(
            Metrics::for_display(Size::new(720, 1600), FormFactor::Handset),
            1.0,
        )
    }

    fn seam() -> StatusBarMetrics {
        StatusBarMetrics::for_metrics(
            Metrics::for_display(Size::new(1080, 2400), FormFactor::Tablet),
            1.0,
        )
    }

    #[test]
    fn reference_and_seam_match_aosp_sizes() {
        let r = reference();
        let s = seam();
        assert_eq!(r.scale, 1.0);
        assert_eq!(s.scale, TABLET_SCALE);

        assert_eq!((r.height, s.height), (56, 84));
        assert_eq!(r.icon_px, 26.25);
        assert_eq!(s.icon_px, 39.375);
        assert_eq!((r.icon_pitch, s.icon_pitch), (30, 45));
        assert_eq!((r.icon_y, s.icon_y), (15, 22));

        assert_eq!((r.clock.size, s.clock.size), (24.5, 36.75));
        assert_eq!((r.clock.line_height, s.clock.line_height), (30.0, 45.0));
        assert_eq!((r.battery_pct.size, s.battery_pct.size), (24.5, 36.75));
        assert_eq!((r.battery_glyph_h, s.battery_glyph_h), (23, 34));

        assert_eq!((r.sim_digit.size, s.sim_digit.size), (19.25, 28.875));
        assert_eq!((r.badge.size, s.badge.size), (19.25, 28.875));

        assert_eq!((r.privacy_dot, s.privacy_dot), (11, 16));
        assert_eq!(r.signal_bars, [8, 13, 18, 22]);
        assert_eq!(s.signal_bars, [12, 20, 27, 33]);
        assert_eq!(r.signal_bars.iter().max(), Some(&22));
        assert_eq!(s.signal_bars.iter().max(), Some(&33));
        assert_eq!((r.signal_bar_w, s.signal_bar_w), (5, 8));
        assert_eq!((r.signal_bar_pitch, s.signal_bar_pitch), (7, 11));
        assert_eq!((r.signal_baseline, s.signal_baseline), (40, 60));
    }

    #[test]
    fn font_scale_grows_text_only() {
        let m = Metrics::for_display(Size::new(720, 1600), FormFactor::Handset);
        let base = StatusBarMetrics::for_metrics(m, 1.0);
        let big = StatusBarMetrics::for_metrics(m, 1.30);
        assert_eq!(big.height, base.height);
        assert_eq!(big.icon_px, base.icon_px);
        assert_eq!(big.icon_pitch, base.icon_pitch);
        assert_eq!(big.signal_bars, base.signal_bars);
        assert_eq!(big.privacy_dot, base.privacy_dot);
        assert!((big.clock.size - base.clock.size * 1.30).abs() < 1e-4);
        assert!((big.clock.line_height - base.clock.line_height * 1.30).abs() < 1e-4);
        assert!((big.sim_digit.size - base.sim_digit.size * 1.30).abs() < 1e-4);
        assert_eq!(big.clock.weight, base.clock.weight);
        assert_eq!(big.clock.tnum, base.clock.tnum);
    }
}
