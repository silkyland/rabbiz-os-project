//! M3-T7: prefs file behaviour — legacy seeding, atomic save, backup, no
//! legacy writes.

use rabbiz_config::prefs::Prefs;

#[test]
fn defaults_match_decision_14() {
    let p = Prefs::default();
    assert_eq!(p.accent, "copper");
    assert_eq!(p.wallpaper_id, "ember");
    assert_eq!(p.theme_mode, "light");
    assert!(p.hidden_apps.is_empty() && p.dock.is_empty());
}

#[test]
fn seeds_from_legacy_once_and_never_writes_it() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("rabbiz-shell").join("prefs.json");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy,
        r#"{"wallpaperId":"dusk","accentId":"crimson","lightTheme":false}"#,
    )
    .unwrap();

    let own = dir.path().join("rabbiz-de").join("prefs.json");
    let p = Prefs::load_from(&own, &legacy);
    assert_eq!(p.wallpaper_id, "dusk");
    assert_eq!(p.accent, "crimson");
    // Legacy dark default does NOT override the Cream Glass light default.
    assert_eq!(p.theme_mode, "light");

    // Saving the DE prefs must not touch the legacy file.
    let before = std::fs::read_to_string(&legacy).unwrap();
    let mut p2 = p.clone();
    p2.pin_dock("rabbiz-calculator");
    p2.save_to(&own).unwrap();
    assert_eq!(std::fs::read_to_string(&legacy).unwrap(), before);
}

#[test]
fn seeds_dock_and_home_order_from_sibling_desktop_json() {
    let dir = tempfile::tempdir().unwrap();
    let shell = dir.path().join("rabbiz-shell");
    std::fs::create_dir_all(&shell).unwrap();
    std::fs::write(shell.join("prefs.json"), r"{}").unwrap();
    std::fs::write(
        shell.join("desktop.json"),
        r#"{"version":1,
            "desktop":["org.kde.index","a21s-clock","a21s-terminal"],
            "dock":["a21s-dialer","a21s-sms","a21s-settings","google-chrome"]}"#,
    )
    .unwrap();

    let p = Prefs::load_from(
        &dir.path().join("rabbiz-de").join("prefs.json"),
        &shell.join("prefs.json"),
    );
    // Legacy ids canonicalize; retired browser wrapper ids map to native
    // google-chrome; third-party ids pass through.
    assert_eq!(
        p.dock,
        vec![
            "com.devded.rabbiz.apps.dialer",
            "com.devded.rabbiz.apps.sms",
            "com.devded.rabbiz.apps.settings",
            "google-chrome"
        ]
    );
    assert_eq!(
        p.home_order,
        vec![
            "org.kde.index",
            "com.devded.rabbiz.apps.clock",
            "com.devded.rabbiz.apps.terminal"
        ]
    );
}

#[test]
fn unknown_wallpaper_id_passes_through_loader_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("prefs.json");
    std::fs::write(&legacy, r#"{"wallpaperId":"nebula"}"#).unwrap();
    let p = Prefs::load_from(&dir.path().join("own.json"), &legacy);
    assert_eq!(p.wallpaper_id, "nebula"); // loader (de-paint) falls back to ember
}

#[test]
fn save_is_atomic_and_backs_up() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("prefs.json");

    let mut p = Prefs::default();
    p.pin_dock("com.devded.rabbiz.apps.files");
    p.save_to(&own).unwrap();
    assert!(own.exists());
    assert!(!own.with_extension("json.tmp").exists());
    // First write has nothing to back up.
    assert!(!own.with_extension("json.bak").exists());

    p.set_hidden("org.kde.dolphin", true);
    p.save_to(&own).unwrap();
    let bak = own.with_extension("json.bak");
    assert!(bak.exists());
    let restored = Prefs::from_json(&std::fs::read_to_string(&bak).unwrap()).unwrap();
    assert_eq!(restored.dock, vec!["com.devded.rabbiz.apps.files"]);
    assert!(!restored.is_hidden("org.kde.dolphin"));

    let again = Prefs::from_json(&std::fs::read_to_string(&own).unwrap()).unwrap();
    assert!(again.is_hidden("org.kde.dolphin"));
}

#[test]
fn dock_pin_dedupes_and_caps_at_six() {
    let mut p = Prefs::default();
    for i in 0..8 {
        p.pin_dock(&format!("app{i}"));
    }
    // Full dock refuses new pins (you unpin first, like iOS/Android).
    assert_eq!(p.dock.len(), 6);
    assert_eq!(p.dock[0], "app0");
    assert_eq!(p.dock[5], "app5");
    assert!(!p.dock.iter().any(|d| d == "app7"));

    // Re-pin an existing entry moves it to the end.
    p.pin_dock("app1");
    assert_eq!(p.dock.iter().filter(|d| *d == "app1").count(), 1);
    assert_eq!(p.dock[5], "app1");

    // Unpin frees a slot.
    p.unpin_dock("app0");
    p.pin_dock("app9");
    assert_eq!(p.dock[5], "app9");
}

#[test]
fn json_roundtrip_uses_de_keys() {
    let mut p = Prefs::default();
    p.pin_dock("rabbiz-calculator");
    p.set_hidden("foo", true);
    let text = p.to_json();
    assert!(text.contains("\"deAccent\""));
    assert!(text.contains("\"deWallpaperId\""));
    assert!(text.contains("\"hiddenApps\""));
    let back = Prefs::from_json(&text).unwrap();
    assert_eq!(back, p);
}

#[test]
fn mixed_identity_migration_is_stable_and_preserves_the_backup() {
    use rabbiz_config::identity::{CAMERA, CLOCK, PHOTOS, WEATHER};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("prefs.json");
    let input = r#"{"homeLayoutInitialized":true,
      "homeOrder":["a21s-clock","org.kde.dolphin","rabbiz-clock","rabbiz-gallery"],
      "dock":["rabbiz-camera","com.devded.rabbiz.apps.camera","com.devded.rabbiz-weather"],
      "hiddenApps":["a21s-camera","rabbiz-camera","third.party"]}"#;
    std::fs::write(&file, input).unwrap();
    let mut p = Prefs::load_from(&file, &dir.path().join("legacy.json"));
    assert_eq!(p.home_order, [CLOCK, "org.kde.dolphin", PHOTOS]);
    assert_eq!(p.dock, [CAMERA, WEATHER]);
    assert!(p.is_hidden(CAMERA) && p.is_hidden("third.party"));
    p.set_hidden("rabbiz-camera", false);
    assert!(!p.is_hidden("a21s-camera"));
    p.save_to(&file).unwrap();
    assert_eq!(
        std::fs::read_to_string(file.with_extension("json.bak")).unwrap(),
        input
    );
    let saved = std::fs::read_to_string(file).unwrap();
    assert_eq!(Prefs::from_json(&saved).unwrap().to_json(), saved);
}
