# Rabbiz Core, DE and Apps

See [Rabbiz identity and migration](IDENTITY.md) for the shared namespace and launcher rules.

Both consumers depend on Core. They communicate at runtime over Wayland and the [control socket](DE-IPC.md). Each workspace owns its manifest and lockfile.

| Workspace | Owns | Allowed local dependencies |
| --- | --- | --- |
| [Core](../tools/rabbiz-core/Cargo.toml) | Frozen geometry and input API, design, paint, embedded fonts and wallpapers, preferences, device profiles, keyboard discovery and IPC messages | Other Core crates listed in the [dependency rules](DE-SEAMS.md) |
| [DE](../tools/rabbiz-de/Cargo.toml) | Compositor, shell, services, protocol permissions, desktop CLI and simulator | Core and explicitly listed DE crates |
| [Apps](../tools/rabbiz-apps/Cargo.toml) | Native clients, test harness and toolkit | Core and `rabbiz-app-kit`. The kit cannot import an app. |

The DE crate `de-core` runs the compositor. The DE crate `de-apps` handles desktop integration. Neither belongs in a client binary. Apps and SDK use the Cargo alias `de-config` for `rabbiz-config`. DE's `de-config` re-exports those same types and adds flags and privileged protocol policy. This keeps existing Rust imports, preferences and IPC messages compatible. The SDK also uses the App Kit. The standalone camera tool uses Core directly.

## Development loop

Run these commands from the repository root. Start with the narrowest test for the change.

```sh
cargo test --locked --manifest-path tools/rabbiz-core/Cargo.toml --workspace
cargo test --locked --manifest-path tools/rabbiz-apps/Cargo.toml -p rabbiz-calculator
cargo test --locked --manifest-path tools/rabbiz-apps/Cargo.toml --workspace
./scripts/de_test_host.sh
./scripts/check.sh
```

The first three commands work without Smithay. Core profile tests read the repository's `devices/` fixtures. The DE host script prepares patched Smithay, checks all three dependency graphs, tests Core and host-compatible desktop crates, then compares simulator scenes with goldens. For direct DE Cargo commands on a new checkout run `python3 tools/rabbiz-de/scripts/prepare_smithay.py` once. It uses the Cargo cache first and verifies the pinned archive before extraction.

## Extending the system

- For a new [app](BASE-APPS.md), add a workspace member in Apps. Put reusable client controls in the kit. Test with the harness before adding a desktop launcher.
- For a new preference, define its default and backward-compatible decoding in Core's `rabbiz-config`. Exercise an old file and a round trip. Keep permission checks and command execution in DE.
- For new drawing behavior, add a tested primitive to `de-paint` or a token to `de-design`. Keep shell interaction in `de-ui`. Changes to the frozen [API](DE-SEAMS.md) require sign-off.
- For a new Core or DE crate, update [the dependency checker](../tools/rabbiz-de/scripts/check_seams.py) and run its negative tests. A new app inherits the client rule automatically. Run Cargo in each affected workspace to refresh lockfiles after changing dependencies.
