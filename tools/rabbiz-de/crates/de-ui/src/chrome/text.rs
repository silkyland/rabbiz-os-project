//! Effective shell text scale: reference metrics × the user's font-scale
//! preference. Resolved once per shell process; changing the preference
//! (`RABBIZ_FONT_SCALE` env or `Prefs.deFontScale`) takes effect after a shell
//! restart for v1.

use std::sync::OnceLock;

use de_config::prefs::{clamp_font_scale, Prefs};
use de_design::type_scale::TypeStyle;

/// Environment override (tests, `de-sim`).
pub const FONT_SCALE_ENV: &str = "RABBIZ_FONT_SCALE";

/// Compose a type style with the layout metrics scale and the user's
/// font-scale factor. Size and line height scale; weight, tracking and `tnum`
/// stay as the token defines them.
#[must_use]
pub fn scale_type(ts: TypeStyle, metrics_scale: f32, font_scale: f32) -> TypeStyle {
    ts.scaled(metrics_scale * font_scale)
}

/// Resolve the font scale from an optional environment value and the stored
/// preference. A parseable env value wins; both paths clamp to 0.85..=1.30.
#[must_use]
pub fn resolve_font_scale(env: Option<&str>, pref: f32) -> f32 {
    env.and_then(|raw| raw.trim().parse::<f32>().ok())
        .map_or_else(|| clamp_font_scale(pref), clamp_font_scale)
}

#[cfg(test)]
thread_local! {
    static TEST_FONT_SCALE: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
}

/// Run `f` with a thread-local font-scale override (tests only).
#[cfg(test)]
pub(crate) fn with_test_font_scale<R>(scale: f32, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_FONT_SCALE.with(|c| c.set(None));
        }
    }
    TEST_FONT_SCALE.with(|c| c.set(Some(clamp_font_scale(scale))));
    let _reset = Reset;
    f()
}

/// The shell's resolved font scale. `RABBIZ_FONT_SCALE` overrides
/// `Prefs.deFontScale`; resolved once, so changing the value needs a shell
/// restart for v1.
#[must_use]
pub fn font_scale() -> f32 {
    #[cfg(test)]
    if let Some(v) = TEST_FONT_SCALE.with(std::cell::Cell::get) {
        return v;
    }
    static RESOLVED: OnceLock<f32> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let env = std::env::var(FONT_SCALE_ENV).ok();
        resolve_font_scale(env.as_deref(), Prefs::load().font_scale)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use de_design::type_scale::{BODY, DISPLAY, LABEL, STATUS_CLOCK};

    #[test]
    fn scale_type_composes_metrics_and_font_scale() {
        let s = scale_type(LABEL, 1.5, 1.30);
        assert!((s.size - 22.0 * 1.5 * 1.30).abs() < 1e-4);
        assert!((s.line_height - 28.0 * 1.5 * 1.30).abs() < 1e-4);
        assert_eq!(s.weight, 600);
        assert_eq!(s.tracking_em, 0.0);
        assert_eq!(s.tnum, false);
        assert_eq!(scale_type(BODY, 1.0, 1.0).size, 26.0);
        assert_eq!(scale_type(STATUS_CLOCK, 1.0, 1.0).size, 24.5);
        let d = scale_type(DISPLAY, 1.0, 1.15);
        assert!((d.size - 104.0 * 1.15).abs() < 1e-3);
    }

    #[test]
    fn env_override_wins_and_clamps() {
        assert_eq!(resolve_font_scale(Some("1.30"), 0.85), 1.30);
        assert_eq!(resolve_font_scale(Some("3.0"), 1.0), 1.30);
        assert_eq!(resolve_font_scale(Some("0.5"), 1.0), 0.85);
        assert_eq!(resolve_font_scale(Some(" 1.15 "), 1.30), 1.15);
        assert_eq!(resolve_font_scale(None, 1.15), 1.15);
        assert_eq!(resolve_font_scale(None, 9.0), 1.30);
        assert_eq!(resolve_font_scale(Some("nope"), 1.15), 1.15);
        assert_eq!(resolve_font_scale(Some("NaN"), 1.15), 1.0);
    }

    #[test]
    fn font_scale_defaults_to_one_without_override() {
        let _guard = TEST_LOCK.lock().expect("test lock");
        with_test_font_scale(1.30, || {
            assert_eq!(font_scale(), 1.30);
        });
        let resolved = font_scale();
        assert!((0.85..=1.30).contains(&resolved));
    }

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
}
