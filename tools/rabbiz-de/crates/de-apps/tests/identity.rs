use std::path::Path;

use de_apps::{catalog::Catalog, launch::resolve_default_for_mime, mime::MimeApps};
use de_config::{identity, Prefs};

#[test]
fn shipped_catalog_resolves_each_alias_once_and_opens_legacy_mime_defaults() {
    let share = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../rootfs-overlay/usr/share");
    let catalog = Catalog::scan_dirs(&[share.join("applications")], &[]);
    for &id in identity::REGISTERED {
        let entry = catalog.find(id).expect("installed first-party app");
        assert_eq!(entry.id, id);
        assert_eq!(entry.icon, id);
        assert_eq!(catalog.all().iter().filter(|e| e.id == id).count(), 1);
        for alias in identity::aliases(id) {
            assert_eq!(catalog.find(alias), Some(entry));
        }
    }
    let prefs = Prefs::from_json(
        r#"{"homeLayoutInitialized":true,"homeOrder":["a21s-camera","rabbiz-gallery"],
            "dock":["rabbiz-camera"],"hiddenApps":["rabbiz-notes"]}"#,
    )
    .unwrap();
    assert_eq!(
        catalog.home_order(&prefs),
        [catalog.find(identity::PHOTOS).unwrap()]
    );
    assert_eq!(
        catalog.dock(&prefs),
        [catalog.find(identity::CAMERA).unwrap()]
    );
    assert!(!catalog.visible(&prefs).any(|e| e.id == identity::NOTES));
    let mut mime = MimeApps::default();
    mime.parse("[Default Applications]\napplication/x-old-pdf=rabbiz-pdf.desktop\n");
    let chosen = resolve_default_for_mime("application/x-old-pdf", catalog.all(), &mime).unwrap();
    assert_eq!(catalog.find(&chosen).unwrap().id, identity::PDF);
}
