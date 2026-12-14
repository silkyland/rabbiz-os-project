use de_design::{DARK, LIGHT};

#[test]
fn overlay_fades_preserve_rgb_and_scale_existing_alpha() {
    for theme in [LIGHT, DARK] {
        assert_eq!(theme.with_opacity(1.5), theme);
        assert_eq!(theme.with_opacity(-1.0).on_wallpaper[3], 0);
        let half = theme.with_opacity(0.5);
        assert_eq!(half.panel_scrim[3], theme.panel_scrim[3] / 2);
        assert_eq!(&half.scrim[..3], &theme.scrim[..3]);
        assert_eq!(half.scrim[3], theme.scrim[3] / 2);
    }
}
