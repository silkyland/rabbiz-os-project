//! `de-ui` — the in-process shell screens (P0–P20), shared chrome, and
//! interaction/navigation/i18n primitives.

pub mod chrome;
pub mod interaction;
pub mod media;
pub mod screens;

// Re-export module paths at crate root so internal and downstream imports stay concise.
pub use chrome::{menu, nav_bar};
pub use interaction::{
    gestures, hun, i18n, nav, pager, press, pull, quick_switch, transitions, universal_search,
};
pub use screens::{
    boot, desktop_chrome, drawer, error, first_run, home, hun_banner, launch_morph, lock,
    lock_bouncer, media_card, notification_card, notification_groups, osd, panels, power, qs,
    recents, rotate_pill, screenshot, search, settings, shade, status, taskbar,
};
