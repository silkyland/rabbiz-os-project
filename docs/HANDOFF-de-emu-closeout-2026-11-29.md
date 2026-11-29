# DE lane handoff — emulator closeout, 2026-11-29

Lane `de`, device `any` (host emulator only). Evidence level: **L0 host-tested / L1 emulator-tested**. **No device deploy was performed; do not claim A21s success from this handoff.**

## Emulator gate

`python3 scripts/de_emu_e2e.py --no-build` completed with **48/48 passing assertions and 20 PNG evidence frames** in `build/de-emu-e2e/` (`results.json`, `compositor.log`, `contact-sheet.jpg`). The matrix covers:

- boot keyguard and swipe unlock
- first-run language selection and persisted `language: en`
- Home, Drawer, Recents, card restore, and deterministic Home gestures
- Notes and Calculator launch/focus
- English and Thai OSK opening, layout switching, and key commits
- Thai mock notification HUN, shade persistence, and no HUN/panel duplicate
- Quick Settings keyboard focus and Tab+Enter activation of the Desktop tile
- Desktop Mode on/off and auto-landscape restoration
- explicit landscape/portrait rotation
- foreground-app Immersive Mode: both compositor status bar and gesture bar hide while app content remains visible
- volume OSD, power-button lock, and unlock after power lock

The script is now maintained at `scripts/de_emu_e2e.py` with dynamic loopback ports, isolated HOME/XDG state, `--no-build`, and `--out`; `docs/EMULATOR.md` documents the workflow.

## Host gate

`./scripts/check.sh` completed with `CHECK_RC=0`. Within it, `scripts/de_test_host.sh` printed `host gate: PASS`; every golden scene reported `diff=0.0000%`, including lock, drawer, recents, panels, first_run, settings, and morph open/close. The same check covers the rabbiz-de workspace, rabbiz-apps workspace, rabbiz-osk host crates, and rabbiz-sdk workspace.

`cargo fmt --all --manifest-path tools/rabbiz-de/Cargo.toml -- --check` also passes (only the existing stable-rustfmt unstable-option warnings are printed when not suppressed).

## What is in the uncommitted tree

The tree is intentionally still uncommitted for owner/lane sequencing: 188 tracked files modified plus the new handoff, accessibility/interaction modules, and `scripts/de_emu_e2e.py`. Major areas:

| Area | State |
|---|---|
| Shell accessibility | Native AccessKit/AT-SPI tree for compositor-owned surfaces; Home, Drawer, Search, and Quick Settings expose semantic controls/actions/focus |
| App accessibility | `rabbiz-app-kit` semantic snapshot validation, focus ordering, Unix/AT-SPI bridge; Clock, Calculator, Music, Search and shell surfaces have the deepest coverage |
| Touch interaction | Shared `PressController` semantics: activate only the same armed touch, cancel on outside movement or compositor touch-cancel |
| Quick Settings | Keyboard focus is rendered and invalidated correctly; Tab/Shift+Tab traversal and Enter activation reach the Desktop tile |
| First run / Home | Language selection persists; curated home layout and refreshed goldens match the intended visual changes |
| IPC/emulator state | `get_state` reports `native_output`, orientation/form-factor state, `theme_mode`, `panel`, `notification_count`, and `language`; Tier-2 viewer control payloads are covered by wire tests |
| Notifications | Mock emulator notifications survive server polling/merge, and opening the shade retires the HUN duplicate |
| Immersive mode | App content remains visible while both compositor system bars hide only for a foreground immersive app; shell surfaces keep their navigation affordance |
| Emulator tooling | Tier-2 E2E workflow matrix plus viewer compact-layout, coordinate-mapping, device-preset, and theme-control fixes |
| SDK test correctness | QEMU host-forwarding test now asserts the actual loopback-only `127.0.0.1` forwarding contract instead of the stale wildcard form |

## Defects fixed during closeout

1. `ShellStateSnapshot` test construction missed the newly added state fields, breaking `de-config` tests.
2. The theme rollback test could lose a race with the IPC bind test because `bind_at` temporarily tightens the process-wide umask; test directories now restore owner-traversable permissions before use.
3. The emulator matrix relied on a medium-rise bottom gesture plus timing-dependent velocity. That gesture is intentionally Recents, so the matrix now uses a deliberate large-rise Home gesture where Home is the expected destination.
4. Immersive mode previously hid only the status overlay while the gesture pill remained visible; both CPU captures and GPU rendering now apply the same foreground-app policy.
5. QEMU SDK dry-run test expected stale wildcard host forwarding even though the implementation correctly binds loopback.

## Golden review decision

The large golden updates were reviewed as intentional visual changes, not blindly blessed noise: first-run language buttons, real curated Home/Drawer icons, notification/media shade content, Quick Settings layout/focus, Recents/morph content, and status-bar metrics all changed deliberately. Small uniform diffs in scenes such as power/shade/status come from the shared chrome metrics. `de-api/src/orientation.rs` has rustfmt-only test formatting noise; no frozen API or behavior changed.

## Explicitly not done

- **No on-device validation.** Next lane step is `scripts/device_session.sh`, then device verification of Quick Settings, keyguard, XWayland, Desktop Mode, soak, and boot matrix.
- AOSP transient immersive bars are still not complete: apps cannot yet swipe-reveal hidden bars temporarily exactly like `WindowInsetsController`; this closeout validates the existing manual emulator/IPC immersive mode only.
- M6 hardening/default-session migration remains open: no 10/10 cold-boot result, no 30-minute RSS/CMA/thermal soak, no frame pacing/direct-scanout measurements, and `rabbiz-de` is still not flipped to the default session.
- Platform gaps remain outside this emulator closeout: modem/telephony, suspend/power, audio stability, sandboxing, portals/secret-service deployment.
