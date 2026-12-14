//! First-party IDs. Executable names and third-party namespaces are independent.
pub const ROOT: &str = "com.devded.rabbiz";
pub const CORE: &str = "com.devded.rabbiz.core";
pub const DE: &str = "com.devded.rabbiz.de";
pub const APPS: &str = "com.devded.rabbiz.apps";
pub const SDK: &str = "com.devded.rabbiz.sdk";
pub const TASKBAR: &str = "com.devded.rabbiz.de.taskbar";

macro_rules! applications {
    ($($name:ident => $slug:literal $(| $alias:literal)*),+ $(,)?) => {
        $(pub const $name: &str = concat!("com.devded.rabbiz.apps.", $slug);)+
        pub const REGISTERED: &[&str] = &[$($name),+];

        /// Prefer the canonical filename even if an old overlay is still installed.
        #[must_use]
        pub fn aliases(id: &str) -> &[&str] {
            match id.strip_suffix(".desktop").unwrap_or(id) {
                $($name | concat!("rabbiz-", $slug) | concat!("a21s-", $slug) $(| $alias)* =>
                    &[$name, concat!("rabbiz-", $slug), concat!("a21s-", $slug) $(, $alias)*],)+
                C_APP | "rabbiz-c-app" => &[C_APP, "rabbiz-c-app"],
                FLUTTER_APP | "rabbiz-flutter-app" => &[FLUTTER_APP, "rabbiz-flutter-app"],
                WASM_APP | "rabbiz-wasm-app" => &[WASM_APP, "rabbiz-wasm-app"],
                WEATHER | "com.devded.rabbiz-weather" =>
                    &[WEATHER, "com.devded.rabbiz-weather"],
                _ => &[],
            }
        }
    };
}

pub const C_APP: &str = "com.devded.rabbiz.apps.c_app";
pub const FLUTTER_APP: &str = "com.devded.rabbiz.apps.flutter_app";
pub const WASM_APP: &str = "com.devded.rabbiz.apps.wasm_app";
pub const WEATHER: &str = "com.devded.rabbiz.apps.weather";
applications! {
    CALCULATOR => "calculator",
    CAMERA => "camera",
    CLOCK => "clock",
    CONTACTS => "contacts",
    DIALER => "dialer",
    FILES => "files",
    MUSIC => "music",
    NOTES => "notes",
    PDF => "pdf",
    PHOTOS => "photos" | "rabbiz-gallery" | "a21s-gallery",
    SEARCH => "search",
    SETTINGS => "settings",
    SMS => "sms",
    STORE => "store",
    TERMINAL => "terminal",
}

#[must_use]
pub fn canonical(id: &str) -> &str {
    aliases(id).first().copied().unwrap_or(id)
}

/// SDK apps may use their own publisher's namespace. Reserve our non-app branches.
#[must_use]
pub fn valid_app_id(id: &str) -> bool {
    if id.is_empty()
        || id.len() > 255
        || !id.as_bytes()[0].is_ascii_alphanumeric()
        || id.ends_with('.')
        || id.contains("..")
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return false;
    }
    if id.starts_with("com.devded.rabbiz-") {
        return !aliases(id).is_empty();
    }
    if id != ROOT && !id.starts_with("com.devded.rabbiz.") {
        return true;
    }
    id.strip_prefix("com.devded.rabbiz.apps.")
        .is_some_and(|slug| {
            slug.starts_with(|c: char| c.is_ascii_lowercase())
                && slug
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trips_and_preserves_foreign_ids() {
        for &id in REGISTERED {
            assert!(valid_app_id(id));
            for alias in aliases(id) {
                assert_eq!(canonical(alias), id);
                assert_eq!(canonical(&format!("{alias}.desktop")), id);
            }
        }
        for id in [
            "org.kde.dolphin",
            "rabbiz-unknown",
            "com.rabbiz.demo",
            "org.kde.foo.desktop",
        ] {
            assert_eq!(canonical(id), id);
        }
        for bad in [
            ROOT,
            CORE,
            DE,
            SDK,
            APPS,
            "com.devded.rabbiz.apps.9",
            "com.devded.rabbiz.apps.foo-bar",
            "com.devded.rabbiz-other",
            "../foo",
        ] {
            assert!(!valid_app_id(bad));
        }
    }
}
