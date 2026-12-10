# RabbizOS Roadmap

> Source of truth for sequencing. Detail lives in [docs/PLAN.md](docs/PLAN.md), [devices/xiaomi/muyu/docs/muyu-stock-backup-and-plan.md](devices/xiaomi/muyu/docs/muyu-stock-backup-and-plan.md), and [devices/samsung/a21s/docs/a21s-power-battery-modem-plan.md](devices/samsung/a21s/docs/a21s-power-battery-modem-plan.md); architecture in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Last updated: 2026-12-10. A21s Steam client work is historical and deferred; Muyu has a separate future Zaviya-based native Linux port goal.

## Status

| Milestone | Name | Status | Effort | Depends on |
|---|---|---|---|---|
| M0 (R1) | Bootloader Unlock & Host Toolchain Setup (`SM-A217F`) | done | S | — |
| M1 (R1) | Build & Boot `uniLoader` + Mainline Linux (`7.3.0`) | done | M | M0 (R1) |
| M2 (R1) | Native Rootfs, `decon`/`dsi` Display & `Panfrost`/`PanVK` | done | L | M1 (R1) |
| M3 (R1) | Archived A21s Steam client experiment (Big Picture UI only; no game rendered) | archived (partial) | L | M2 (R1) |
| M3.5 | SCSC Wi-Fi (`wlan0`), Bluetooth (`hci0`) & NetworkManager | done | L | M2 (R1) |
| M3.6 | Internal Speaker Audio (`abox` Calliope DSP, `sma1303`/`aud3004x`, PipeWire/UCM) | wip | L | M3.5 |
| M4 (R1) | Phase 2 — Xiaomi Pad 7 Pro (`muyu` / `SM8635`) Zaviya-based Linux port | todo | L | — |
| M5 | Power, Battery (`s2mu106`), Thermal (`TMU`) & Suspend | todo | M | M3.5 |
| M6 | Cellular Modem (`cpif` + `pmu-cp`) & Voice Call (`oFono`) | todo | L | M5 |
| M7 | Native touch-first desktop environment (`rabbiz-de`) | wip | L | M3.5 |

## Milestone details

### M0 (R1)–M2 (R1): A21s Native Linux bring-up — done
- **Evidence:** Commits `0a4c0b5`, `a9d3c96`, `26c2bfc`; `devices/samsung/a21s/docs/a21s-pit.txt`, `devices/samsung/a21s/docs/a21s-mainline-boot.md`, `devices/samsung/a21s/docs/a21s-native-gpu.md`.

### M3 (R1): A21s Steam client experiment — archived (partial)
- The native ARM64 Steam client rendered its Big Picture UI in Weston, but no game rendered successfully; the original M3 game exit criterion was not met ([session notes](docs/a21s-game-results.md), [historical integration record](docs/ARCHITECTURE.md)). This experiment is historical, not current A21s support.

### M3.5: SCSC Wi-Fi, Bluetooth & NetworkManager — done
- **Objective:** Enable onboard WLBT Wi-Fi (`wlan0`), Bluetooth (`hci0`), and NetworkManager connectivity.
- **Exit criteria:** `wlan0` connects via `NetworkManager`, SSH over Wi-Fi works, and `hci0` registers cleanly. Steam UI detection was a historical acceptance check, not a current support claim.
- **Tasks:**
  - [x] Fix `SM_MSG_START_REQ` SoC reset (`clk_ignore_unused` + `wifibt_if` at `0xb0000000` in `exynos850-a217f.dts`).
  - [x] Port `socs/exynos850/drivers/scsc/bt/` (`scsc_bt.ko`) to Mainline 7.3 (`h4_recv_skb`, `scsc_bt_copy_{to,from}_buf`, `mxman_stop` guard) — commit `cc6eb14`.
  - [x] Configure `NetworkManager` (`unmanaged` `usb0`, `wifi.scan-rand-mac-address=no`); the Steam client log check was a historical acceptance check, not current support.
  - [x] Enable kernel HID stack (`CONFIG_UHID`, `CONFIG_HIDRAW`, `CONFIG_INPUT_JOYDEV`, `CONFIG_HID_{MICROSOFT,PLAYSTATION,NINTENDO,STEAM}`, `CONFIG_JOYSTICK_XPAD`), rebuild/flash `boot-avb.img`, and remove the temporary `xbox-ble-uinput` bridge — [docs/a21s-ble-gamepad.md](docs/a21s-ble-gamepad.md).
- **Notes (2026-11-14):** `p2p0` still appears as `disconnected` in `nmcli`; harmless so far, can be marked `unmanaged` if needed. BlueZ `5.88` + PipeWire/WirePlumber userspace installed; the temporary Xbox BLE `uinput` bridge was later removed after enabling the kernel HID/UHID stack.

### M3.6: Internal Speaker Audio — wip
- **Objective:** Play audio through the built-in speaker via the ABOX Calliope DSP, exposed to PipeWire as the default sink.
- **Exit criteria:** `aplay -D plughw:1,100` and PipeWire produce clean audio on a good boot, repeatably, without wedging the DSP. Steam playback remains deferred with Steam support.
- **Detail:** [devices/samsung/a21s/docs/a21s-audio-abox-plan.md](devices/samsung/a21s/docs/a21s-audio-abox-plan.md); playback and boot fixes in [devices/samsung/a21s/docs/HANDOFF.md](devices/samsung/a21s/docs/HANDOFF.md) §0.3–§0.4.
- **Tasks:**
  - [x] Port ABOX to Mainline 7.3 (`socs/exynos850/drivers/abox/`), DT fragment, `calliope_*` firmware, topology (`RC#1–#11`).
  - [x] Speaker + earpiece playback verified once (music heard) — `abox_ion.c` `dma_get_sgtable()` fix.
  - [x] `s2mpu12` PMIC rails → `sma1303` amp powered and responding.
  - [x] UCM2 for `Exynos3830-Madera`, default sink persisted, `abox-audio.service`.
  - [x] Route speaker playback with `ASRC3=0` to avoid the Calliope data abort.
  - [x] Cap ABOX buffers at 256 KiB and disable WirePlumber's Pro Audio probe for this card.
  - [x] Map the Calliope firmware scatter-gather table to fix the noncontiguous DMA allocation boot failure.
  - [ ] Verify repeated cold boots and PipeWire playback. Steam playback can be checked if Steam support is restored later.

### M4 (R1): Xiaomi Pad 7 Pro (`muyu` / `SM8635`) — todo
- **Objective:** Unlock HyperOS bootloader on `muyu` (`ac9c8ddc`), port the native Linux kernel/DTB/Turnip stack, and adapt Zaviya's ARM64 Steam/FEX/Proton userspace to the device. This is a separate future target from the deferred A21s Steam experiment.
- **Detail:** See [devices/xiaomi/muyu/docs/muyu-stock-backup-and-plan.md](devices/xiaomi/muyu/docs/muyu-stock-backup-and-plan.md).
- **Tasks:**
  - [x] Stock Fastboot ROM (`OS3.0.303.0.WOYMIXM`) + ADB `device-info` backed up locally (`backups/xiaomi-pad-7-pro/`, gitignored).
  - [ ] `M4-R1-T1`: Submit HyperOS bootloader unlock via Xiaomi Community and unlock `muyu` via `fastboot`.
  - [ ] `M4-R1-T2`: Port/adapt `hashtagbasit/Zaviya` kernel/DTB/Turnip stack and Steam/FEX/Proton userspace for `SM8635` (`muyu`), then test boot.

### M5: Power, Battery (`s2mu106`), Thermal & Suspend — todo
- **Objective:** Reduce idle power, expose battery/charging through `upower`, enable thermal throttling and sleep/wake.
- **Detail:** See [devices/samsung/a21s/docs/a21s-power-battery-modem-plan.md](devices/samsung/a21s/docs/a21s-power-battery-modem-plan.md).
- **Tasks:**
  - [ ] Switch both CPU frequency policies to `schedutil` (was observed `schedutil` on 2026-11-18, now `performance` again — userspace-owned per udev rule; [finding](devices/samsung/a21s/findings/2026-11-18-thermal-cpuidle-cpufreq-state.md)).
  - [x] Verify `cpuidle` residency — **zero idle states registered**: the DT declares no `idle-states`, CPUs only get WFI ([finding](devices/samsung/a21s/findings/2026-11-18-thermal-cpuidle-cpufreq-state.md)).
  - [x] Fuel Gauge + Charger via `power_supply` + `upower` — both visible in upower, real charge/discharge logged ([interface doc](devices/samsung/a21s/docs/a21s-power-supply-interface.md)). MFD port not done; FG rename patch pending a boot-able kernel.
  - [x] Read Exynos TMU temperatures with per-sensor eFuse trim and cross-check with ACPM on the A21s. [Calibration finding](devices/samsung/a21s/findings/2026-11-18-tmu-efuse-temperature.md).
  - [x] Boot-test the new A21s DTB — flashed 2026-11-18: three zones live with passive 80 °C CPU trips bound to cpufreq cooling devices + 95 °C criticals ([finding](devices/samsung/a21s/findings/2026-11-18-flash-thermal-fg-dsi-live.md)). Passive cooling under load still to be exercised.
  - [x] Verify backlight control — single sysfs node `13070000.dsi.0`, 0–255 DCS `0x51`, [interface doc](devices/samsung/a21s/docs/a21s-backlight-interface.md).
  - [ ] Suspend-to-RAM — untested; queued behind the device lock.

### M6: Cellular Modem (`cpif`) & Voice Call — todo
- **Objective:** Enable Exynos 850 Baseband (`CP`) for SIM, 4G Data, SMS, and Voice Calls.
- **Detail:** See [devices/samsung/a21s/docs/a21s-power-battery-modem-plan.md](devices/samsung/a21s/docs/a21s-power-battery-modem-plan.md).
- **Tasks:**
  - [ ] Port `drivers/soc/samsung/cpif/` + `pmu-cp.c` + reserve `cp_shmem` without colliding with `0xb0000000`.
  - [ ] Integrate `libsamsung-ipc` / `oFono` + ABOX/Bluetooth HFP voice audio routing.

### M7: Native touch-first desktop environment (`rabbiz-de`) — wip
- **Objective:** Deliver the native Rust Wayland DE with a touch-first home surface, app launching, notification/quick-settings panels, windows and system apps.
- **Current implementation:** `tools/rabbiz-de/`, `tools/rabbiz-apps/` and `tools/rabbiz-osk/`. The old QML shell in `shell/` is a legacy prototype; its `Rabbiz.Components` module was split into current modules, and its seven QML apps were removed in the 2026-11-20 cut-over ([BASE-APPS.md](docs/BASE-APPS.md), [architecture history](docs/ARCHITECTURE.md)).
- **A21s session status:** `rabbiz-de` is not yet the default session; labwc remains the default/fallback until M6-T7 in [docs/DE-PLAN.md](docs/DE-PLAN.md) is accepted.
- **Current plan:** [docs/DE-PLAN.md](docs/DE-PLAN.md). The earlier [docs/DESKTOP-SHELL.md](docs/DESKTOP-SHELL.md) describes the legacy QML-shell prototype.
- **Legacy M7 v1 history:** The QML shell and its app-layer/deployment milestones were verified on the A21s; implementation and deployment notes remain in [docs/a21s-phone-shell.md](docs/a21s-phone-shell.md) and [docs/HANDOFF-DESKTOP-SHELL.md](docs/HANDOFF-DESKTOP-SHELL.md).
- **Legacy tasks:**
  - [x] Skeleton + design tokens + service contracts (lead)
  - [x] Session/compositor/deploy infra + labwc config (W1)
  - [x] HomeScreen + AppDrawer + TaskSwitcher + NavBar gestures (W2)
  - [x] Shade + QuickSettings + Network/Bluetooth/Brightness services + Settings app (W3)
  - [x] Dialer app + Telephony facade (demo mode) (W4)
  - [x] SMS app (W5)
  - [x] StatusBar + notification daemon/shade list (W6)
  - [x] Shade regrouped One UI 7-style: category sections (Conversations/Devices/Apps/Promotions), per-app group cards, vertical brightness/volume, action grid (2026-11-16, deployed + verified on the A21s, docs/a21s-phone-shell.md § Shade UI)
  - [x] On-device deployment & bring-up: install 44 packages, enable `rabbiz-session.service`, verify `labwc` + `quickshell` + all 7 `a21s-*` apps + `brightnessctl` + `wpctl status` on `DSI-1`
  - [ ] **M7 v2 (legacy plan: [docs/DESKTOP-SHELL.md](docs/DESKTOP-SHELL.md))**: M7.0 retrofit modules → M7.1 launch slice → M7.2 desktop contract → M7.3 desktop surface → M7.4 replace base apps → M7.5 form factors → M7.6 close morph → M7.7 mouse/kbd/gamepad → M7.8 Settings v2 → M7.9 gestures (core done) → M7.10 home drag & drop → M7.11 clipboard → M7.12 on-screen keyboard rework (plan §12). M7.0/7.1/7.2/7.4 were recorded as done for the QML prototype; its branch no longer exists, the app implementation has since moved to Rust, and nested-Weston Steam integration is historical/deferred. Current session migration is tracked in [docs/DE-PLAN.md](docs/DE-PLAN.md).
  - [ ] Real telephony backend when M6 lands (`Telephony.backend` hook / ModemManager `mmcli` path in `tools/rabbiz-apps/crates/rabbiz-dialer/src/backend.rs`)

## Open questions

- [ ] Which exact clock gate requires `clk_ignore_unused` for WLBT (`SM_MSG_START_REQ`)? — resolve by auditing `exynos850` clock tree / `scsc_platform_mif` clock requests so `clk_ignore_unused` can be removed.
- [ ] Does `decon`/`dsi` + `scsc_mx` survive Suspend-to-RAM (`echo mem > /sys/power/state`) cleanly? — resolve by testing suspend/resume in `M5`.

## Risks

| Risk | Likelihood | Impact | Mitigation / rollback |
|---|---|---|---|
| `clk_ignore_unused` keeps unused SoC clocks powered | high | medium | Temporary until WLBT clock gate is explicitly claimed (`M5`). |
| No thermal throttling (`/sys/class/thermal/` empty) under load | medium | high | Avoid sustained heavy 3D load until `TMU` is enabled (`M5`). |
| `cp_shmem` memory reservation overlaps `wifibt_if` (`0xb0000000`) | medium | high | Audit vendor memory map before enabling `cpif` (`M6`). |
| Stock `boot.img` / `vbmeta` restore needed | low | medium | Keep stock `SM-A217F` `AP` tar ready for Heimdall/Odin. |

## Deferred

- **A21s Steam client integration** — project notes record its removal from the A21s setup on 2026-11-16; no game rendered successfully, and support remains deferred until the CMA leak ([finding](devices/samsung/a21s/docs/FINDINGS-hw-render.md) F2) is fixed. FEX and `steamos-session` references remain in the repository overlay for compatibility/history and do not mean Steam is currently supported on A21s. The Muyu Zaviya-based Linux port remains a separate future milestone (M4).
