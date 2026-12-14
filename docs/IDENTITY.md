# Rabbiz identity

The [Core registry](../tools/rabbiz-core/crates/rabbiz-config/src/identity.rs) defines the IDs shared by the [Rust workspaces](RABBIZ-LAYERS.md). Each workspace records its identity in Cargo's `workspace.metadata.rabbiz.id`.

| Scope | ID |
| --- | --- |
| Core | `com.devded.rabbiz.core` |
| Desktop | `com.devded.rabbiz.de` |
| Application family | `com.devded.rabbiz.apps` |
| Camera | `com.devded.rabbiz.apps.camera` |
| SDK | `com.devded.rabbiz.sdk` |

## Adding an app

1. Register its slug in Core's `applications!` list. Use a lowercase ASCII letter followed by lowercase letters, digits or underscores. Return the corresponding `rabbiz_app_kit::identity` constant from `AppState::app_id`.
2. Add the crate in Apps. For Camera the binary stays `rabbiz-camera`. Use `com.devded.rabbiz.apps.camera` for the Wayland app ID, desktop filename stem, StartupWMClass and icon stem. Install the visible entry and a hidden `rabbiz-camera.desktop` alias with the same Exec. Register aliases in the legacy shell's AppCatalog. Use the canonical filename for MIME defaults.
3. Run `python3 scripts/check_rabbiz_identity.py` and `./scripts/check.sh`. The DE integration test reads the shipped desktop entries and resolves the old MIME and layout IDs. Both the repository checks and CI run the identity audit.

The SDK generates names under `com.devded.rabbiz.apps` by default. Independent publishers should supply their own reverse-domain ID. Existing manifests with explicit publisher IDs, including old `com.rabbiz.*` projects, keep their IDs. A name is not proof of publisher ownership or authorization.

## Upgrades and rollback

- Install the updated DE and application launchers together. The apps deploy script stages icons and both launcher names alongside the corresponding binaries. The full rootfs overlay also updates system MIME defaults. The DE can launch older installations by looking up registered aliases in each XDG directory.
- Core normalizes known IDs while reading preferences, preserving order and keeping the first occurrence. The next normal save writes canonical values and backs up the previous JSON as `prefs.json.bak`. Reading alone does not rewrite files. Restore the backup before a downgrade if the old desktop cannot read the new IDs.
- The legacy QML shell migrates installed aliases with their custom labels and glyphs. The SDK uses the canonical data, config or cache directory if present, otherwise reuses an existing alias directory. When both exist, the old directory remains untouched. No automatic file merge occurs.
- The catalog accepts `a21s-*` and `rabbiz-*` aliases for registered clients, the Gallery aliases for Photos and `com.devded.rabbiz-weather` for Weather. The SDK recognizes the old C, Flutter and WASM fallback IDs. No wildcard migration of publisher IDs occurs.
- Executables, Cargo package names, systemd units, existing socket paths, OSK compatibility interfaces and device contracts remain stable.
