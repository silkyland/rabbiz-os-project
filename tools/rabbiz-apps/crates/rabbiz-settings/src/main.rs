//! RabbizOS Settings — a small, honest settings app over the real backends:
//! `de-config::Prefs` (`~/.config/rabbiz-de/prefs.json`, atomic writes) for
//! persisted desktop prefs, sysfs backlight / `wpctl` / `nmcli` /
//! `bluetoothctl` for controls that apply immediately.
//!
//! Honesty contract: prefs are loaded by the compositor once at session
//! start, so wallpaper/theme/DND/timeout/keyboard changes are saved but
//! only take effect on the next desktop session — the footer says so.

mod cli;
mod model;
mod system;

use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use de_api::{Pixels, Point, Size};
use de_config::keyboards::{discover_keyboards, KeyboardInfo};
use de_config::Prefs;
use de_paint::text;
use rabbiz_app_kit::{
    icons, ui, widgets, AccessibilitySnapshot, AccessibleAction, AccessibleActionRequest,
    AccessibleNode, AccessibleRole, AccessibleState, AppEvent, AppFrame, AppState, Canvas,
    FocusOrder, Rect, TextBuffer, TextInputCtl, Theme,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose;

use model::{clamp_scroll, Facts, Hit, KbFact, Open, Placed, View};

/// Throttle for `wpctl` writes during a volume drag (process spawn per move
/// would swamp the frame thread).
const VOLUME_WRITE_INTERVAL: Duration = Duration::from_millis(120);

enum Drag {
    /// Finger down, not yet classified (waiting to see if it becomes a scroll).
    Pending,
    /// Vertical scroll in progress.
    Scroll,
    /// Slider drag in progress.
    Slider,
}

struct Touch {
    id: i32,
    start: Point,
    last: Point,
    hit: Hit,
    drag: Drag,
}

struct SettingsApp {
    prefs: Prefs,
    keyboards: Vec<KeyboardInfo>,
    open: Open,
    scroll: i32,
    content_h: i32,
    size: Size,
    top: i32,
    status: String,
    pressed: Option<Hit>,
    touch: Option<Touch>,
    brightness: Option<f32>,
    volume: Option<(f32, bool)>,
    wifi: Option<bool>,
    wifi_ssid: Option<String>,
    wifi_nets: Vec<system::WifiNet>,
    wifi_scanning: bool,
    wifi_pass_ssid: Option<String>,
    wifi_pass: TextBuffer,
    wifi_pass_focused: bool,
    bt: Option<bool>,
    bt_device: Option<String>,
    bt_devs: Vec<system::BtDev>,
    bt_scanning: bool,
    last_volume_write: Instant,
    wallpaper_px: Vec<(String, Pixels)>,
    radio_tx: Sender<(system::Radio, Option<bool>)>,
    radio_rx: Receiver<(system::Radio, Option<bool>)>,
    net_tx: Sender<system::NetEvent>,
    net_rx: Receiver<system::NetEvent>,
    /// "Search settings" query — filters rows by title (see model::layout).
    query: TextBuffer,
    search_focused: bool,
    /// Last rendered search-pill rect (hit-tested ahead of placed rows).
    search_rect: Rect,
    /// Semantic Back reached the settings root; consumed once by the runtime.
    minimize_pending: bool,
    /// Stable keyboard/AT-SPI focus traversal order for visible semantic controls.
    focus_order: FocusOrder,
    /// Focus rings appear after keyboard or AT-SPI focus movement, not merely
    /// because the first control exists in the traversal order.
    keyboard_focus_visible: bool,
}

const A11Y_ROOT_ID: u64 = 1;
const A11Y_CONTENT_ID: u64 = 2;
const A11Y_PASSWORD_DIALOG_ID: u64 = 3;
const A11Y_SEARCH_FIELD_ID: u64 = 10;
const A11Y_SEARCH_CLEAR_ID: u64 = 11;
const A11Y_SECTION_CONNECTIVITY_ID: u64 = 200;
const A11Y_SECTION_NOTIFICATIONS_ID: u64 = 201;
const A11Y_SECTION_SOUND_ID: u64 = 202;
const A11Y_SECTION_DISPLAY_ID: u64 = 203;
const A11Y_SECTION_PERSONALIZATION_ID: u64 = 204;
const A11Y_SECTION_SYSTEM_ID: u64 = 205;
const A11Y_WIFI_PICK_BASE: u64 = 10_000;
const A11Y_BT_PICK_BASE: u64 = 20_000;
const A11Y_WALLPAPER_PICK_BASE: u64 = 30_000;
const A11Y_TIMEOUT_PICK_BASE: u64 = 40_000;
const A11Y_SEARCH_ENGINE_PICK_BASE: u64 = 50_000;
const A11Y_KEYBOARD_PICK_BASE: u64 = 60_000;
const A11Y_TEXT_SIZE_PICK_BASE: u64 = 70_000;

/// Semantic control geometry derived from the same `Hit`/layout rows used by
/// touch and rendering. IDs remain stable across visibility/order changes.
#[derive(Debug, Clone)]
struct A11yControl {
    id: u64,
    parent: u64,
    hit: Hit,
    rect: Rect,
    role: AccessibleRole,
    name: String,
    value: Option<String>,
    enabled: bool,
    focused: bool,
    selected: bool,
    checked: Option<bool>,
    expanded: Option<bool>,
    actions: Vec<AccessibleAction>,
}

fn a11y_hit_id(hit: Hit) -> Option<u64> {
    match hit {
        Hit::None | Hit::SearchField | Hit::SearchClear => None,
        Hit::DarkTheme => Some(100),
        Hit::Brightness => Some(101),
        Hit::TextSizeToggle => Some(105),
        Hit::ReducedMotion => Some(106),
        Hit::Volume => Some(102),
        Hit::Mute => Some(103),
        Hit::Dnd => Some(104),
        Hit::Wifi => Some(110),
        Hit::WifiNetworksToggle => Some(111),
        Hit::WifiRescan => Some(112),
        Hit::WifiForget => Some(113),
        Hit::WifiPassField => Some(114),
        Hit::WifiPassConnect => Some(115),
        Hit::WifiPassCancel => Some(116),
        Hit::Bluetooth => Some(120),
        Hit::BtDevicesToggle => Some(121),
        Hit::BtRescan => Some(122),
        Hit::WallpaperToggle => Some(130),
        Hit::TimeoutToggle => Some(140),
        Hit::SearchEngineToggle => Some(150),
        Hit::KeyboardToggle => Some(160),
        Hit::OskHaptic => Some(161),
        Hit::OskSound => Some(162),
        Hit::ThirdParty => Some(163),
        Hit::WifiPick(i) => Some(A11Y_WIFI_PICK_BASE + i as u64),
        Hit::BtPick(i) => Some(A11Y_BT_PICK_BASE + i as u64),
        Hit::WallpaperPick(i) => Some(A11Y_WALLPAPER_PICK_BASE + i as u64),
        Hit::TimeoutPick(sec) => Some(A11Y_TIMEOUT_PICK_BASE + u64::from(sec)),
        Hit::TextSizePick(pct) => Some(A11Y_TEXT_SIZE_PICK_BASE + u64::from(pct)),
        Hit::SearchEnginePick(i) => Some(A11Y_SEARCH_ENGINE_PICK_BASE + i as u64),
        Hit::KeyboardPick(i) => Some(A11Y_KEYBOARD_PICK_BASE + i as u64),
    }
}

fn parse_slider_value(value: &str) -> Option<f32> {
    let trimmed = value.trim().trim_end_matches('%').trim();
    let raw: f32 = trimmed.parse().ok()?;
    let frac = if raw > 1.0 { raw / 100.0 } else { raw };
    Some(frac.clamp(0.0, 1.0))
}

fn a11y_section_id(name: &str) -> Option<u64> {
    match name {
        "Connectivity" => Some(A11Y_SECTION_CONNECTIVITY_ID),
        "Notifications" => Some(A11Y_SECTION_NOTIFICATIONS_ID),
        "Sound" => Some(A11Y_SECTION_SOUND_ID),
        "Display" => Some(A11Y_SECTION_DISPLAY_ID),
        "Personalization" => Some(A11Y_SECTION_PERSONALIZATION_ID),
        "System" => Some(A11Y_SECTION_SYSTEM_ID),
        _ => None,
    }
}

fn union_rects(rects: impl IntoIterator<Item = Rect>) -> Rect {
    let mut iter = rects.into_iter().filter(|rect| !rect.is_empty());
    let Some(first) = iter.next() else {
        return Rect::new(0, 0, 0, 0);
    };
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.right(), first.bottom());
    for rect in iter {
        x0 = x0.min(rect.x);
        y0 = y0.min(rect.y);
        x1 = x1.max(rect.right());
        y1 = y1.max(rect.bottom());
    }
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

impl SettingsApp {
    fn new() -> Self {
        let prefs = Prefs::load();
        let keyboards = discover_keyboards(prefs.allow_third_party_keyboards);
        // Hardware reads once at startup (~0.5 s worst case for bluetoothctl);
        // radio toggles afterwards report back over the channel.
        let (wifi, bt) = system::poll_radios();
        let wifi_ssid = if wifi == Some(true) {
            system::active_wifi_ssid()
        } else {
            None
        };
        let bt_device = if bt == Some(true) {
            system::active_bt_device()
        } else {
            None
        };
        let brightness = system::backlight_level()
            .map(|(raw, max)| (raw as f32 / max.max(1) as f32).clamp(0.0, 1.0));
        let volume = system::volume();
        let wallpaper_px = de_paint::wallpaper::IDS
            .iter()
            .map(|id| {
                (
                    (*id).to_string(),
                    de_paint::wallpaper::wallpaper(None, id, Size::new(112, 84)),
                )
            })
            .collect();
        let (radio_tx, radio_rx) = channel();
        let (net_tx, net_rx) = channel();
        Self {
            prefs,
            keyboards,
            open: Open::default(),
            scroll: 0,
            content_h: 0,
            size: Size::ZERO,
            top: ui::TOP_SAFE + 96,
            status: String::new(),
            pressed: None,
            touch: None,
            brightness,
            volume,
            wifi,
            wifi_ssid,
            wifi_nets: Vec::new(),
            wifi_scanning: false,
            wifi_pass_ssid: None,
            wifi_pass: TextBuffer::new(),
            wifi_pass_focused: false,
            bt,
            bt_device,
            bt_devs: Vec::new(),
            bt_scanning: false,
            last_volume_write: Instant::now() - VOLUME_WRITE_INTERVAL,
            wallpaper_px,
            radio_tx,
            radio_rx,
            net_tx,
            net_rx,
            query: TextBuffer::new(),
            search_focused: false,
            search_rect: Rect::new(0, 0, 0, 0),
            minimize_pending: false,
            focus_order: FocusOrder::default(),
            keyboard_focus_visible: false,
        }
    }

    fn open_section(&mut self, section: &str) {
        match section {
            "wifi" => {
                self.open.wifi = true;
                if self.wifi == Some(true) {
                    self.wifi_scanning = true;
                    system::scan_wifi_async(true, self.net_tx.clone());
                }
            }
            "bluetooth" | "bt" => {
                self.open.bluetooth = true;
                if self.bt == Some(true) {
                    self.bt_scanning = true;
                    system::scan_bt_async(true, self.net_tx.clone());
                }
            }
            "keyboard" => self.open.keyboard = true,
            _ => {}
        }
    }

    fn drain_net(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.net_rx.try_recv() {
            changed = true;
            match ev {
                system::NetEvent::WifiScanned(nets, active) => {
                    self.wifi_nets = nets;
                    self.wifi_ssid = active;
                    self.wifi_scanning = false;
                }
                system::NetEvent::WifiAction(msg) => {
                    self.status = msg;
                }
                system::NetEvent::BtScanned(devs, active) => {
                    self.bt_devs = devs;
                    self.bt_device = active;
                    self.bt_scanning = false;
                }
                system::NetEvent::BtAction(msg) => {
                    self.status = msg;
                }
            }
        }
        changed
    }

    fn reload_kbs(&mut self) {
        self.keyboards = discover_keyboards(self.prefs.allow_third_party_keyboards);
    }

    fn facts(&self) -> Facts {
        Facts {
            dark: self.prefs.theme_mode.trim() == "dark",
            brightness: self.brightness,
            volume: self.volume.map(|v| v.0),
            muted: self.volume.map(|v| v.1).unwrap_or(false),
            dnd: self.prefs.do_not_disturb,
            wifi: self.wifi,
            wifi_ssid: self.wifi_ssid.clone(),
            wifi_nets: self.wifi_nets.clone(),
            wifi_scanning: self.wifi_scanning,
            wifi_pass_ssid: self.wifi_pass_ssid.clone(),
            wifi_pass_text: self.wifi_pass.as_str().to_string(),
            wifi_pass_focused: self.wifi_pass_focused,
            bt: self.bt,
            bt_device: self.bt_device.clone(),
            bt_devs: self.bt_devs.clone(),
            bt_scanning: self.bt_scanning,
            wallpaper: self.prefs.wallpaper_id.clone(),
            timeout_sec: self.prefs.screen_timeout_sec,
            font_scale: self.prefs.font_scale,
            reduced_motion: self.prefs.reduced_motion,
            search_engine: self.prefs.search_engine.clone(),
            keyboard_name: self
                .keyboards
                .iter()
                .find(|k| k.id == self.prefs.keyboard_id)
                .map(|k| k.name.clone())
                .unwrap_or_else(|| self.prefs.keyboard_id.clone()),
            osk_haptic: self.prefs.osk_haptic,
            osk_sound: self.prefs.osk_sound,
            third_party: self.prefs.allow_third_party_keyboards,
            keyboards: self
                .keyboards
                .iter()
                .map(|k| KbFact {
                    name: k.name.clone(),
                    installed: k.installed,
                    active: k.id == self.prefs.keyboard_id,
                })
                .collect(),
        }
    }

    /// Layout + hit-test share one code path — never hardcode canvas size.
    fn placed(&self) -> (Vec<Placed>, i32) {
        model::layout(
            self.size,
            self.top,
            self.scroll,
            &self.open,
            &self.facts(),
            self.query.as_str(),
        )
    }

    fn hit_at(&self, pos: Point) -> Hit {
        // The search pill is chrome above the placed rows — check it first.
        if self.search_rect.contains(pos) {
            return match widgets::SearchPill::hit(self.search_rect, pos, !self.query.is_empty()) {
                Some(widgets::SearchHit::Clear) => Hit::SearchClear,
                _ => Hit::SearchField,
            };
        }
        let (rows, _) = self.placed();
        // Pills are dense (58 px pitch) so their touch targets expand to the
        // device's minimum and resolve overlaps by nearest centre.
        let metrics = ui::device_metrics(self.size);
        model::hit_placed(&rows, pos, self.size, metrics)
    }

    fn viewport_h(&self) -> i32 {
        (self.size.h - self.top - ui::BOTTOM_SAFE).max(0)
    }

    /// Apply radio-toggle results reported by worker threads.
    fn drain_radio(&mut self) {
        while let Ok((r, state)) = self.radio_rx.try_recv() {
            match r {
                system::Radio::Wifi => self.wifi = state,
                system::Radio::Bt => self.bt = state,
            }
        }
    }

    /// Persist prefs atomically (de-config's `Prefs::save` → tmp+rename+.bak)
    /// and surface the outcome honestly.
    fn save_prefs(&mut self, msg: String) {
        self.status = match self.prefs.save() {
            Ok(()) => msg,
            Err(e) => format!("Couldn't save settings: {e}"),
        };
    }

    /// Push the current query back to the IME/OSK after an edit.
    fn after_search_edit(&mut self, ti: &TextInputCtl) {
        self.scroll = 0;
        ti.set_surrounding(self.query.as_str(), self.query.cursor());
    }

    fn unfocus_search(&mut self, ti: &TextInputCtl) {
        if self.search_focused {
            self.search_focused = false;
            ti.deactivate();
        }
    }

    /// Consume one semantic Back layer without ever quitting the process.
    fn system_back(&mut self, ti: &TextInputCtl) -> bool {
        if self.wifi_pass_focused {
            self.wifi_pass_ssid = None;
            self.wifi_pass.clear();
            self.wifi_pass_focused = false;
            ti.deactivate();
            return true;
        }
        if self.search_focused {
            self.unfocus_search(ti);
            return true;
        }
        if !self.query.is_empty() {
            self.query.clear();
            self.scroll = 0;
            return true;
        }
        if self.open.wifi
            || self.open.bluetooth
            || self.open.wallpaper
            || self.open.timeout
            || self.open.search_engine
            || self.open.keyboard
        {
            self.open = Open::default();
            self.wifi_pass_ssid = None;
            self.wifi_pass_focused = false;
            return true;
        }
        false
    }

    fn activate(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            Hit::SearchField => {
                if !self.search_focused {
                    self.search_focused = true;
                    ti.activate(ContentPurpose::Normal);
                }
                ti.set_surrounding(self.query.as_str(), self.query.cursor());
            }
            Hit::SearchClear => {
                self.query.clear();
                self.after_search_edit(ti);
            }
            Hit::DarkTheme => {
                let dark = self.prefs.theme_mode.trim() != "dark";
                self.prefs.theme_mode = if dark { "dark" } else { "light" }.into();
                let _ = write_theme_file(&self.prefs.theme_mode);
                self.save_prefs(format!(
                    "Theme: {} — applies on next launch",
                    if dark { "dark" } else { "light" }
                ));
            }
            Hit::Mute => {
                let now = !self.volume.map(|v| v.1).unwrap_or(false);
                if system::set_muted(now) {
                    self.volume = system::volume();
                    self.status = if now {
                        "Muted".into()
                    } else {
                        "Unmuted".into()
                    };
                } else {
                    self.status = "No audio control found".into();
                }
            }
            Hit::Dnd => {
                self.prefs.do_not_disturb = !self.prefs.do_not_disturb;
                self.save_prefs(format!(
                    "Do Not Disturb {} — applies on next launch",
                    if self.prefs.do_not_disturb {
                        "on"
                    } else {
                        "off"
                    }
                ));
            }
            Hit::Wifi | Hit::Bluetooth => {
                let (state, radio, name) = match hit {
                    Hit::Wifi => (self.wifi, system::Radio::Wifi, "Wi-Fi"),
                    _ => (self.bt, system::Radio::Bt, "Bluetooth"),
                };
                match state {
                    Some(cur) => {
                        let on = !cur;
                        // Optimistic flip; the worker re-polls and reports the
                        // truth, correcting us if the command failed.
                        match radio {
                            system::Radio::Wifi => self.wifi = Some(on),
                            system::Radio::Bt => self.bt = Some(on),
                        }
                        system::toggle_radio(radio, on, self.radio_tx.clone());
                        self.status = format!("Turning {name} {}…", if on { "on" } else { "off" });
                    }
                    None => self.status = format!("{name} state unknown"),
                }
            }
            Hit::WifiNetworksToggle => {
                self.open.wifi = !self.open.wifi;
                if self.open.wifi && self.wifi == Some(true) {
                    self.wifi_scanning = true;
                    system::scan_wifi_async(true, self.net_tx.clone());
                } else {
                    self.wifi_pass_ssid = None;
                    self.wifi_pass_focused = false;
                }
            }
            Hit::WifiRescan => {
                self.wifi_scanning = true;
                self.status = "Scanning Wi-Fi…".into();
                system::scan_wifi_async(true, self.net_tx.clone());
            }
            Hit::WifiForget => {
                if let Some(ssid) = self.wifi_ssid.clone() {
                    self.status = format!("Forgetting {ssid}…");
                    system::forget_wifi_async(ssid, self.net_tx.clone());
                }
            }
            Hit::WifiPick(i) => {
                if let Some(net) = self.wifi_nets.get(i).cloned() {
                    if net.active {
                        self.status = format!("Already connected to {}", net.ssid);
                    } else if net.saved || !net.secured {
                        self.wifi_pass_ssid = None;
                        self.wifi_pass_focused = false;
                        self.status = format!("Connecting to {}…", net.ssid);
                        system::connect_wifi_async(net.ssid, None, self.net_tx.clone());
                    } else {
                        self.wifi_pass_ssid = Some(net.ssid.clone());
                        self.wifi_pass.clear();
                        self.wifi_pass_focused = true;
                        self.search_focused = false;
                        self.status = format!("Enter password for {}", net.ssid);
                    }
                }
            }
            Hit::WifiPassField => {
                self.wifi_pass_focused = true;
                self.search_focused = false;
            }
            Hit::WifiPassConnect => {
                if let Some(ssid) = self.wifi_pass_ssid.take() {
                    let pw = self.wifi_pass.as_str().to_string();
                    self.wifi_pass.clear();
                    self.wifi_pass_focused = false;
                    self.status = format!("Connecting to {ssid}…");
                    system::connect_wifi_async(ssid, Some(pw), self.net_tx.clone());
                }
            }
            Hit::WifiPassCancel => {
                self.wifi_pass_ssid = None;
                self.wifi_pass.clear();
                self.wifi_pass_focused = false;
            }
            Hit::BtDevicesToggle => {
                self.open.bluetooth = !self.open.bluetooth;
                if self.open.bluetooth && self.bt == Some(true) {
                    self.bt_scanning = true;
                    system::scan_bt_async(true, self.net_tx.clone());
                }
            }
            Hit::BtRescan => {
                self.bt_scanning = true;
                self.status = "Scanning Bluetooth…".into();
                system::scan_bt_async(true, self.net_tx.clone());
            }
            Hit::BtPick(i) => {
                if let Some(dev) = self.bt_devs.get(i).cloned() {
                    self.status = if dev.connected {
                        format!("Disconnecting {}…", dev.name)
                    } else {
                        format!("Connecting to {}…", dev.name)
                    };
                    system::toggle_bt_device_async(
                        dev.mac,
                        dev.name,
                        dev.connected,
                        self.net_tx.clone(),
                    );
                }
            }
            Hit::WallpaperToggle => self.open.wallpaper = !self.open.wallpaper,
            Hit::WallpaperPick(i) => {
                if let Some(id) = de_paint::wallpaper::IDS.get(i) {
                    self.prefs.wallpaper_id = (*id).to_string();
                    self.save_prefs(format!(
                        "Wallpaper: {} — applies on next launch",
                        model::wallpaper_name(id)
                    ));
                }
            }
            Hit::TimeoutToggle => self.open.timeout = !self.open.timeout,
            Hit::TimeoutPick(sec) => {
                self.prefs.screen_timeout_sec = sec;
                self.save_prefs(format!(
                    "Screen timeout: {} — applies on next launch",
                    model::timeout_label(sec)
                ));
            }
            Hit::TextSizeToggle => self.open.text_size = !self.open.text_size,
            Hit::TextSizePick(pct) => {
                self.prefs.font_scale = f32::from(pct) / 100.0;
                let msg = if std::env::var("RABBIZ_FONT_SCALE").is_ok() {
                    format!(
                        "Text size: {pct}% — saved; RABBIZ_FONT_SCALE overrides it this session"
                    )
                } else {
                    format!("Text size: {pct}% — applies on next launch")
                };
                self.save_prefs(msg);
            }
            Hit::ReducedMotion => {
                self.prefs.reduced_motion = !self.prefs.reduced_motion;
                let state = if self.prefs.reduced_motion { "on" } else { "off" };
                let msg = if std::env::var("RABBIZ_REDUCED_MOTION").is_ok() {
                    format!(
                        "Remove animations: {state} — saved; RABBIZ_REDUCED_MOTION overrides it this session"
                    )
                } else {
                    format!("Remove animations: {state} — applies on next launch")
                };
                self.save_prefs(msg);
            }
            Hit::SearchEngineToggle => self.open.search_engine = !self.open.search_engine,
            Hit::SearchEnginePick(idx) => {
                if let Some((id, label, _)) = de_config::prefs::SEARCH_ENGINES.get(idx) {
                    self.prefs.search_engine = (*id).to_string();
                    self.save_prefs(format!("Search engine: {label}"));
                }
            }
            Hit::KeyboardToggle => self.open.keyboard = !self.open.keyboard,
            Hit::OskHaptic => {
                self.prefs.osk_haptic = !self.prefs.osk_haptic;
                self.save_prefs(format!(
                    "Keypress vibration: {}",
                    if self.prefs.osk_haptic { "on" } else { "off" }
                ));
            }
            Hit::OskSound => {
                self.prefs.osk_sound = !self.prefs.osk_sound;
                self.save_prefs(format!(
                    "Keypress sound: {}",
                    if self.prefs.osk_sound { "on" } else { "off" }
                ));
            }
            Hit::ThirdParty => {
                self.prefs.allow_third_party_keyboards = !self.prefs.allow_third_party_keyboards;
                if !self.prefs.allow_third_party_keyboards {
                    self.prefs.keyboard_id = "rabbiz-osk".into();
                }
                self.save_prefs(format!(
                    "3rd-party keyboards: {} — applies on next launch",
                    if self.prefs.allow_third_party_keyboards {
                        "allowed"
                    } else {
                        "blocked"
                    }
                ));
                self.reload_kbs();
            }
            Hit::KeyboardPick(i) => {
                if let Some(kb) = self.keyboards.get(i) {
                    if kb.installed {
                        self.prefs.keyboard_id = kb.id.clone();
                        self.save_prefs(format!("Keyboard: {} — applies on next launch", kb.name));
                    } else {
                        self.status = format!("{} is not installed", kb.name);
                    }
                }
            }
            _ => {}
        }
    }

    /// Slider fraction under `x` for `hit`, using the live layout.
    fn slider_frac_at(&self, hit: Hit, x: i32) -> Option<f32> {
        let (rows, _) = self.placed();
        let p = rows.iter().find(|p| p.hit == hit)?;
        Some(model::slider_frac(x, model::slider_track(p.rect)))
    }

    /// Live slider apply (brightness writes sysfs directly; volume is
    /// throttled and committed on release).
    fn apply_slider(&mut self, hit: Hit, x: i32) {
        let Some(f) = self.slider_frac_at(hit, x) else {
            return;
        };
        match hit {
            Hit::Brightness => {
                if system::set_brightness_frac(f) {
                    self.brightness = Some(f);
                } else {
                    self.status = "No backlight control found".into();
                }
            }
            Hit::Volume => {
                // Optimistic display; real write throttled below.
                self.volume = Some((f, false));
                if self.last_volume_write.elapsed() >= VOLUME_WRITE_INTERVAL
                    && system::set_volume_frac(f)
                {
                    self.last_volume_write = Instant::now();
                }
            }
            _ => {}
        }
    }

    /// Final slider commit on release.
    fn commit_slider(&mut self, hit: Hit) {
        match hit {
            Hit::Brightness => {
                self.brightness = system::backlight_level()
                    .map(|(raw, max)| (raw as f32 / max.max(1) as f32).clamp(0.0, 1.0));
            }
            Hit::Volume => {
                if let Some((f, _)) = self.volume {
                    let _ = system::set_volume_frac(f);
                }
                self.volume = system::volume();
            }
            _ => {}
        }
    }

    /// Semantic controls for the active settings screen. The Wi-Fi password
    /// prompt is a transient modal layer: while it is present, background
    /// controls are intentionally omitted until Connect/Cancel/Back closes it.
    fn a11y_controls(&self) -> Vec<A11yControl> {
        if self.size.w <= 0 || self.size.h <= 0 || self.search_rect.is_empty() {
            return Vec::new();
        }
        let password_modal = self.wifi_pass_ssid.is_some();
        let mut out = Vec::new();
        if !password_modal {
            let focused = (self.keyboard_focus_visible
                && self.focus_order.focused() == Some(A11Y_SEARCH_FIELD_ID))
                || self.search_focused;
            out.push(A11yControl {
                id: A11Y_SEARCH_FIELD_ID,
                parent: A11Y_CONTENT_ID,
                hit: Hit::SearchField,
                rect: self.search_rect,
                role: AccessibleRole::TextField,
                name: "Search settings".into(),
                value: (!self.query.is_empty()).then(|| self.query.as_str().to_string()),
                enabled: true,
                focused,
                selected: false,
                checked: None,
                expanded: None,
                actions: vec![
                    AccessibleAction::Focus,
                    AccessibleAction::Activate,
                    AccessibleAction::SetValue,
                ],
            });
            if !self.query.is_empty() {
                let focused = self.keyboard_focus_visible
                    && self.focus_order.focused() == Some(A11Y_SEARCH_CLEAR_ID);
                out.push(A11yControl {
                    id: A11Y_SEARCH_CLEAR_ID,
                    parent: A11Y_CONTENT_ID,
                    hit: Hit::SearchClear,
                    rect: widgets::SearchPill::clear_rect(self.search_rect),
                    role: AccessibleRole::Button,
                    name: "Clear search".into(),
                    value: None,
                    enabled: true,
                    focused,
                    selected: false,
                    checked: None,
                    expanded: None,
                    actions: vec![AccessibleAction::Focus, AccessibleAction::Activate],
                });
            }
        }

        let (rows, _) = model::layout_all(
            self.size,
            self.top,
            self.scroll,
            &self.open,
            &self.facts(),
            self.query.as_str(),
        );
        let mut current_section = A11Y_CONTENT_ID;
        for p in rows {
            if let View::Section(name) = &p.view {
                current_section = a11y_section_id(name).unwrap_or(A11Y_CONTENT_ID);
                continue;
            }
            if password_modal
                && !matches!(
                    p.hit,
                    Hit::WifiPassField | Hit::WifiPassConnect | Hit::WifiPassCancel
                )
            {
                continue;
            }
            let Some(id) = a11y_hit_id(p.hit) else {
                continue;
            };
            let (
                role,
                name,
                value,
                enabled,
                selected,
                checked,
                expanded,
                mut actions,
            ) = match &p.view {
                View::Switch {
                    title,
                    sub,
                    on,
                    unknown,
                    ..
                } => (
                    AccessibleRole::Checkbox,
                    (*title).to_string(),
                    sub.clone(),
                    !unknown,
                    false,
                    Some(*on),
                    None,
                    vec![AccessibleAction::Focus, AccessibleAction::Toggle],
                ),
                View::Slider { title, frac, value, .. } => (
                    AccessibleRole::Slider,
                    (*title).to_string(),
                    Some(value.clone()),
                    frac.is_some(),
                    false,
                    None,
                    None,
                    vec![
                        AccessibleAction::Focus,
                        AccessibleAction::Increment,
                        AccessibleAction::Decrement,
                        AccessibleAction::SetValue,
                    ],
                ),
                View::Nav {
                    title,
                    value,
                    open,
                    ..
                } => (
                    AccessibleRole::Button,
                    (*title).to_string(),
                    Some(value.clone()),
                    true,
                    false,
                    None,
                    Some(*open),
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ),
                View::Swatch {
                    name, selected, ..
                } => (
                    AccessibleRole::Button,
                    format!("Wallpaper: {name}"),
                    None,
                    true,
                    *selected,
                    None,
                    None,
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ),
                View::Pill { label, selected } => (
                    AccessibleRole::Button,
                    (*label).to_string(),
                    None,
                    true,
                    *selected,
                    None,
                    None,
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ),
                View::KeyRow {
                    name,
                    installed,
                    active,
                } => (
                    AccessibleRole::Button,
                    name.clone(),
                    Some(if *active {
                        "Active".into()
                    } else if *installed {
                        "Available".into()
                    } else {
                        "Not installed".into()
                    }),
                    *installed,
                    *active,
                    None,
                    None,
                    vec![AccessibleAction::Focus, AccessibleAction::Activate],
                ),
                View::TextField {
                    placeholder,
                    value,
                    ..
                } => (
                    AccessibleRole::TextField,
                    placeholder.clone(),
                    (!value.is_empty()).then(|| "•".repeat(value.chars().count())),
                    true,
                    false,
                    None,
                    None,
                    vec![
                        AccessibleAction::Focus,
                        AccessibleAction::Activate,
                        AccessibleAction::SetValue,
                    ],
                ),
                _ => continue,
            };
            if matches!(p.hit, Hit::WifiPassCancel) {
                actions.push(AccessibleAction::Dismiss);
            }
            let focused = (self.keyboard_focus_visible && self.focus_order.focused() == Some(id))
                || (self.wifi_pass_focused && p.hit == Hit::WifiPassField);
            out.push(A11yControl {
                id,
                parent: if password_modal {
                    A11Y_PASSWORD_DIALOG_ID
                } else {
                    current_section
                },
                hit: p.hit,
                rect: p.rect,
                role,
                name,
                value,
                enabled,
                focused,
                selected,
                checked,
                expanded,
                actions,
            });
        }
        out
    }

    fn sync_accessibility_focus(&mut self) {
        let ids = self
            .a11y_controls()
            .into_iter()
            .filter(|control| control.enabled && control.actions.contains(&AccessibleAction::Focus))
            .map(|control| control.id);
        self.focus_order.set_ids(ids);
        if self.search_focused {
            let _ = self.focus_order.focus(A11Y_SEARCH_FIELD_ID);
        } else if self.wifi_pass_focused {
            if let Some(id) = a11y_hit_id(Hit::WifiPassField) {
                let _ = self.focus_order.focus(id);
            }
        }
    }

    fn focused_a11y_control(&self) -> Option<A11yControl> {
        let focused = self.focus_order.focused()?;
        self.a11y_controls()
            .into_iter()
            .find(|control| control.id == focused)
    }

    /// Apply the text-input side of semantic focus without activating the
    /// control itself. Moving away from a text field ends IME focus but keeps
    /// the surrounding password/search layer and its committed text intact.
    fn apply_focus_text_state(&mut self, hit: Hit, ti: &TextInputCtl) {
        match hit {
            Hit::SearchField => {
                self.wifi_pass_focused = false;
                self.search_focused = true;
                ti.activate(ContentPurpose::Normal);
                ti.set_surrounding(self.query.as_str(), self.query.cursor());
            }
            Hit::WifiPassField => {
                self.search_focused = false;
                self.wifi_pass_focused = true;
                ti.activate(ContentPurpose::Password);
                ti.set_surrounding(self.wifi_pass.as_str(), self.wifi_pass.cursor());
            }
            _ => {
                let had_text_focus = self.search_focused || self.wifi_pass_focused;
                self.search_focused = false;
                self.wifi_pass_focused = false;
                if had_text_focus {
                    ti.deactivate();
                }
            }
        }
    }

    /// Keep a keyboard-focused row inside the scroll viewport. Coordinates
    /// are already viewport-space, so the delta can be computed directly.
    fn ensure_focus_visible(&mut self) {
        if self.size.w <= 0 || self.size.h <= 0 {
            return;
        }
        let Some(control) = self.focused_a11y_control() else {
            return;
        };
        if matches!(control.hit, Hit::SearchField | Hit::SearchClear) {
            return;
        }
        let top = self.top;
        let bottom = self.size.h - ui::BOTTOM_SAFE;
        let mut scroll = self.scroll;
        if control.rect.y < top {
            scroll -= top - control.rect.y + 8;
        } else if control.rect.bottom() > bottom {
            scroll += control.rect.bottom() - bottom + 8;
        }
        self.scroll = clamp_scroll(scroll, self.content_h, self.viewport_h());
    }

    fn move_keyboard_focus(&mut self, reverse: bool, ti: &TextInputCtl) -> bool {
        self.sync_accessibility_focus();
        let ids: Vec<u64> = self
            .a11y_controls()
            .into_iter()
            .filter(|control| control.enabled && control.actions.contains(&AccessibleAction::Focus))
            .map(|control| control.id)
            .collect();
        if ids.is_empty() {
            return false;
        }
        let id = if !self.keyboard_focus_visible {
            if self.search_focused || self.wifi_pass_focused {
                // A touch/AT-SPI focus already established the current text
                // control even though no keyboard ring was visible yet; Tab
                // should move onward instead of spending one press reselecting it.
                self.focus_order.next(reverse).expect("nonempty focus ids")
            } else {
                let id = if reverse {
                    *ids.last().expect("nonempty focus ids")
                } else {
                    ids[0]
                };
                let _ = self.focus_order.focus(id);
                id
            }
        } else {
            self.focus_order.next(reverse).expect("nonempty focus ids")
        };
        self.keyboard_focus_visible = true;
        if let Some(control) = self
            .a11y_controls()
            .into_iter()
            .find(|control| control.id == id)
        {
            self.apply_focus_text_state(control.hit, ti);
        }
        self.ensure_focus_visible();
        true
    }

    fn activate_focused_control(&mut self, ti: &TextInputCtl) -> bool {
        if !self.keyboard_focus_visible {
            return false;
        }
        self.sync_accessibility_focus();
        let Some(control) = self.focused_a11y_control() else {
            return false;
        };
        if !control.enabled {
            return true;
        }
        let activatable = control.actions.contains(&AccessibleAction::Activate)
            || control.actions.contains(&AccessibleAction::Toggle);
        if activatable {
            self.activate(control.hit, ti);
            self.sync_accessibility_focus();
            self.ensure_focus_visible();
        }
        activatable
    }

    fn set_slider_fraction(&mut self, hit: Hit, frac: f32) -> bool {
        if !matches!(hit, Hit::Brightness | Hit::Volume) {
            return false;
        }
        let (rows, _) = model::layout_all(
            self.size,
            self.top,
            self.scroll,
            &self.open,
            &self.facts(),
            self.query.as_str(),
        );
        let Some(row) = rows.iter().find(|row| row.hit == hit) else {
            return false;
        };
        let track = model::slider_track(row.rect);
        let x = track.x + (frac.clamp(0.0, 1.0) * track.w as f32).round() as i32;
        self.apply_slider(hit, x);
        self.commit_slider(hit);
        true
    }

    fn step_focused_slider(&mut self, delta: f32) -> bool {
        let Some(control) = self.focused_a11y_control() else {
            return false;
        };
        if control.role != AccessibleRole::Slider || !control.enabled {
            return false;
        }
        let Some(current) = (match control.hit {
            Hit::Brightness => self.brightness,
            Hit::Volume => self.volume.map(|v| v.0),
            _ => None,
        }) else {
            return false;
        };
        self.set_slider_fraction(control.hit, (current + delta).clamp(0.0, 1.0))
    }

    fn draw_accessibility_focus_ring(&self, canvas: &mut Canvas, theme: &Theme) {
        if !self.keyboard_focus_visible {
            return;
        }
        let Some(control) = self.focused_a11y_control() else {
            return;
        };
        let r = control.rect;
        if r.is_empty() || r.bottom() < 0 || r.y > self.size.h {
            return;
        }
        let w = 3;
        canvas.fill_rect(Rect::new(r.x, r.y, r.w, w), theme.accent);
        canvas.fill_rect(Rect::new(r.x, r.bottom() - w, r.w, w), theme.accent);
        canvas.fill_rect(Rect::new(r.x, r.y, w, r.h), theme.accent);
        canvas.fill_rect(Rect::new(r.right() - w, r.y, w, r.h), theme.accent);
    }
}

impl AppState for SettingsApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::SETTINGS
    }
    fn title(&self) -> &'static str {
        "Settings"
    }

    fn handle_event(&mut self, event: AppEvent, ti: &TextInputCtl) -> AppFrame {
        self.drain_radio();
        match event {
            AppEvent::Back => {
                if self.system_back(ti) {
                    AppFrame {
                        dirty: true,
                        animating: self.wifi_scanning || self.bt_scanning,
                        ..Default::default()
                    }
                } else {
                    self.minimize_pending = true;
                    AppFrame::default()
                }
            }
            AppEvent::TouchDown { id, pos } => {
                if self.touch.is_some() {
                    return AppFrame {
                        dirty: true,
                        ..Default::default()
                    };
                }
                let hit = self.hit_at(pos);
                // Touch interaction hides the keyboard-only focus ring; the next
                // Tab starts a fresh visible keyboard traversal session.
                self.keyboard_focus_visible = false;
                // Tap outside the search pill drops search focus (query kept).
                if !matches!(hit, Hit::SearchField | Hit::SearchClear) {
                    self.unfocus_search(ti);
                }
                self.pressed = (hit != Hit::None).then_some(hit);
                let mut drag = Drag::Pending;
                if matches!(hit, Hit::Brightness | Hit::Volume) {
                    self.apply_slider(hit, pos.x);
                    drag = Drag::Slider;
                }
                self.touch = Some(Touch {
                    id,
                    start: pos,
                    last: pos,
                    hit,
                    drag,
                });
                AppFrame {
                    dirty: true,
                    ..Default::default()
                }
            }
            AppEvent::TouchMove { id, pos } => {
                // Classify under a short borrow, then act on `self`.
                enum Act {
                    Scroll(i32),
                    Slider(Hit, i32),
                    None,
                }
                let act = {
                    let Some(t) = self.touch.as_mut() else {
                        return AppFrame::default();
                    };
                    if t.id != id {
                        return AppFrame::default();
                    }
                    match t.drag {
                        // Decide scroll vs tap once the finger has moved enough.
                        Drag::Pending => {
                            if (pos.y - t.start.y).abs() > 10 {
                                t.drag = Drag::Scroll;
                                let dy = pos.y - t.last.y;
                                t.last = pos;
                                Act::Scroll(dy)
                            } else {
                                Act::None
                            }
                        }
                        Drag::Scroll => {
                            let dy = pos.y - t.last.y;
                            t.last = pos;
                            Act::Scroll(dy)
                        }
                        Drag::Slider => Act::Slider(t.hit, pos.x),
                    }
                };
                match act {
                    Act::Scroll(dy) => {
                        self.scroll =
                            clamp_scroll(self.scroll - dy, self.content_h, self.viewport_h());
                    }
                    Act::Slider(hit, x) => self.apply_slider(hit, x),
                    Act::None => {}
                }
                AppFrame {
                    dirty: true,
                    ..Default::default()
                }
            }
            AppEvent::TouchUp { id, pos: _ } => {
                let Some(t) = self.touch.take() else {
                    return AppFrame::default();
                };
                if t.id != id {
                    // Put it back — a different finger lifted.
                    self.touch = Some(t);
                    return AppFrame::default();
                }
                let was_pressed = self.pressed.take();
                let was_pass_focused = self.wifi_pass_focused;
                match t.drag {
                    Drag::Pending => {
                        if was_pressed == Some(t.hit) && t.hit != Hit::None {
                            self.activate(t.hit, ti);
                        }
                    }
                    Drag::Slider => self.commit_slider(t.hit),
                    Drag::Scroll => {}
                }
                if self.wifi_pass_focused && !was_pass_focused {
                    ti.activate(ContentPurpose::Password);
                    ti.set_surrounding(self.wifi_pass.as_str(), self.wifi_pass.cursor());
                } else if !self.wifi_pass_focused && was_pass_focused && !self.search_focused {
                    ti.deactivate();
                }
                AppFrame {
                    dirty: true,
                    animating: self.wifi_scanning || self.bt_scanning,
                    ..Default::default()
                }
            }
            AppEvent::TouchCancel { id, .. } => {
                let Some(t) = self.touch.as_ref() else {
                    return AppFrame::default();
                };
                if t.id != id {
                    return AppFrame::default();
                }
                self.touch = None;
                self.pressed = None;
                AppFrame {
                    dirty: true,
                    animating: self.wifi_scanning || self.bt_scanning,
                    ..Default::default()
                }
            }
            AppEvent::Key { keysym, utf8 } => {
                // Tab and ISO_Left_Tab (the keysym normally produced for
                // Shift+Tab) traverse semantic controls even while a text
                // field is active, matching desktop keyboard expectations.
                if matches!(keysym, 0xff09 | 0xfe20) {
                    let reverse = keysym == 0xfe20;
                    self.move_keyboard_focus(reverse, ti);
                    return AppFrame {
                        dirty: true,
                        animating: self.wifi_scanning || self.bt_scanning,
                        ..Default::default()
                    };
                }
                if !self.wifi_pass_focused
                    && !self.search_focused
                    && matches!(keysym, 0xff0d | 0xff8d | 0x20)
                    && self.activate_focused_control(ti)
                {
                    return AppFrame {
                        dirty: true,
                        animating: self.wifi_scanning || self.bt_scanning,
                        ..Default::default()
                    };
                }
                if self.wifi_pass_focused {
                    match keysym {
                        0xff1b => {
                            self.wifi_pass_ssid = None;
                            self.wifi_pass.clear();
                            self.wifi_pass_focused = false;
                            ti.deactivate();
                        }
                        0xff0d => {
                            if let Some(ssid) = self.wifi_pass_ssid.take() {
                                let pw = self.wifi_pass.as_str().to_string();
                                self.wifi_pass.clear();
                                self.wifi_pass_focused = false;
                                ti.deactivate();
                                self.status = format!("Connecting to {ssid}…");
                                system::connect_wifi_async(ssid, Some(pw), self.net_tx.clone());
                            }
                        }
                        0xff08 => {
                            self.wifi_pass.backspace();
                            ti.set_surrounding(self.wifi_pass.as_str(), self.wifi_pass.cursor());
                        }
                        _ => {
                            if let Some(s) = utf8.filter(|s| !s.is_empty()) {
                                self.wifi_pass.insert(&s);
                                ti.set_surrounding(self.wifi_pass.as_str(), self.wifi_pass.cursor());
                            }
                        }
                    }
                    return AppFrame {
                        dirty: true,
                        animating: self.wifi_scanning || self.bt_scanning,
                        ..Default::default()
                    };
                }
                if self.search_focused {
                    match keysym {
                        // Esc / Enter drop focus (the query stays put).
                        0xff1b | 0xff0d => self.unfocus_search(ti),
                        0xff08 => {
                            self.query.backspace();
                            self.after_search_edit(ti);
                        }
                        0xff51 => {
                            self.query.move_left();
                            ti.set_surrounding(self.query.as_str(), self.query.cursor());
                        }
                        0xff53 => {
                            self.query.move_right();
                            ti.set_surrounding(self.query.as_str(), self.query.cursor());
                        }
                        _ => {
                            if let Some(s) = utf8 {
                                if !s.is_empty() {
                                    self.query.insert(&s);
                                    self.after_search_edit(ti);
                                }
                            }
                        }
                    }
                    return AppFrame {
                        dirty: true,
                        ..Default::default()
                    };
                } else if keysym == 0xff1b {
                    if !self.query.is_empty() {
                        self.query.clear();
                        self.scroll = 0;
                        return AppFrame {
                            dirty: true,
                            ..Default::default()
                        };
                    }
                    if self.open.wifi
                        || self.open.bluetooth
                        || self.open.wallpaper
                        || self.open.timeout
                        || self.open.search_engine
                        || self.open.keyboard
                    {
                        self.open = Open::default();
                        self.wifi_pass_ssid = None;
                        self.wifi_pass_focused = false;
                        return AppFrame {
                            dirty: true,
                            ..Default::default()
                        };
                    }
                    return AppFrame {
                        quit: true,
                        ..Default::default()
                    };
                }
                AppFrame::default()
            }
            AppEvent::TextCommit(s) => {
                if self.wifi_pass_focused {
                    self.wifi_pass.insert(&s);
                    ti.set_surrounding(self.wifi_pass.as_str(), self.wifi_pass.cursor());
                } else if self.search_focused {
                    self.query.insert(&s);
                    self.after_search_edit(ti);
                }
                AppFrame {
                    dirty: true,
                    ..Default::default()
                }
            }
            AppEvent::TextBackspace(n) => {
                if self.wifi_pass_focused {
                    for _ in 0..n {
                        self.wifi_pass.backspace();
                    }
                    ti.set_surrounding(self.wifi_pass.as_str(), self.wifi_pass.cursor());
                } else if self.search_focused {
                    for _ in 0..n {
                        self.query.backspace();
                    }
                    self.after_search_edit(ti);
                }
                AppFrame {
                    dirty: true,
                    ..Default::default()
                }
            }
            AppEvent::Tick(_) => {
                let changed = self.drain_net();
                AppFrame {
                    dirty: changed,
                    animating: self.wifi_scanning || self.bt_scanning,
                    ..Default::default()
                }
            }
            _ => AppFrame::default(),
        }
    }

    fn accessibility_snapshot(&self) -> Option<AccessibilitySnapshot> {
        if self.size.w <= 0 || self.size.h <= 0 {
            return None;
        }
        let controls = self.a11y_controls();
        if controls.is_empty() {
            return None;
        }
        let mut nodes = Vec::with_capacity(controls.len() + 2);
        nodes.push(AccessibleNode {
            id: A11Y_ROOT_ID,
            parent: None,
            role: AccessibleRole::Window,
            name: self.title().into(),
            value: None,
            bounds: Rect::new(0, 0, self.size.w, self.size.h),
            state: AccessibleState {
                enabled: true,
                ..AccessibleState::default()
            },
            actions: Vec::new(),
        });
        nodes.push(AccessibleNode {
            id: A11Y_CONTENT_ID,
            parent: Some(A11Y_ROOT_ID),
            role: AccessibleRole::Group,
            name: "Settings controls".into(),
            value: None,
            bounds: Rect::new(0, self.top, self.size.w, self.viewport_h()),
            state: AccessibleState {
                enabled: true,
                ..AccessibleState::default()
            },
            actions: Vec::new(),
        });
        if self.wifi_pass_ssid.is_some() {
            let dialog_bounds = union_rects(controls.iter().map(|control| control.rect));
            nodes.push(AccessibleNode {
                id: A11Y_PASSWORD_DIALOG_ID,
                parent: Some(A11Y_CONTENT_ID),
                role: AccessibleRole::Dialog,
                name: self
                    .wifi_pass_ssid
                    .as_ref()
                    .map(|ssid| format!("Wi-Fi password for {ssid}"))
                    .unwrap_or_else(|| "Wi-Fi password".into()),
                value: None,
                bounds: dialog_bounds,
                state: AccessibleState {
                    enabled: true,
                    ..AccessibleState::default()
                },
                actions: Vec::new(),
            });
        } else {
            let (rows, _) = model::layout_all(
                self.size,
                self.top,
                self.scroll,
                &self.open,
                &self.facts(),
                self.query.as_str(),
            );
            for row in rows {
                let View::Section(name) = &row.view else {
                    continue;
                };
                let Some(id) = a11y_section_id(name) else {
                    continue;
                };
                if !controls.iter().any(|control| control.parent == id) {
                    continue;
                }
                nodes.push(AccessibleNode {
                    id,
                    parent: Some(A11Y_CONTENT_ID),
                    role: AccessibleRole::Group,
                    name: (*name).into(),
                    value: None,
                    bounds: row.rect,
                    state: AccessibleState {
                        enabled: true,
                        ..AccessibleState::default()
                    },
                    actions: Vec::new(),
                });
            }
        }
        nodes.extend(controls.into_iter().map(|control| AccessibleNode {
            id: control.id,
            parent: Some(control.parent),
            role: control.role,
            name: control.name,
            value: control.value,
            bounds: control.rect,
            state: AccessibleState {
                enabled: control.enabled,
                focused: control.focused,
                selected: control.selected,
                checked: control.checked,
                expanded: control.expanded,
            },
            actions: control.actions,
        }));
        let snapshot = AccessibilitySnapshot {
            root: A11Y_ROOT_ID,
            nodes,
        };
        snapshot.validate().ok()?;
        Some(snapshot)
    }

    fn handle_accessibility_request(
        &mut self,
        request: AccessibleActionRequest,
        ti: &TextInputCtl,
    ) -> AppFrame {
        self.sync_accessibility_focus();
        let Some(control) = self
            .a11y_controls()
            .into_iter()
            .find(|control| control.id == request.target_node)
        else {
            return AppFrame::default();
        };
        if !control.enabled {
            return AppFrame::default();
        }

        let focus_control = |this: &mut Self| {
            if control.actions.contains(&AccessibleAction::Focus) {
                let _ = this.focus_order.focus(control.id);
                this.keyboard_focus_visible = true;
                this.apply_focus_text_state(control.hit, ti);
                this.ensure_focus_visible();
            }
        };

        let handled = match request.action {
            AccessibleAction::Focus => {
                focus_control(self);
                true
            }
            AccessibleAction::Activate | AccessibleAction::Toggle => {
                if control.actions.contains(&AccessibleAction::Activate)
                    || control.actions.contains(&AccessibleAction::Toggle)
                {
                    focus_control(self);
                    self.activate(control.hit, ti);
                    self.sync_accessibility_focus();
                    self.ensure_focus_visible();
                    true
                } else {
                    false
                }
            }
            AccessibleAction::Dismiss => {
                if control.hit == Hit::WifiPassCancel {
                    focus_control(self);
                    self.activate(control.hit, ti);
                    true
                } else {
                    false
                }
            }
            AccessibleAction::Increment | AccessibleAction::Decrement => {
                if control.role == AccessibleRole::Slider {
                    focus_control(self);
                    let delta = if request.action == AccessibleAction::Increment {
                        0.05
                    } else {
                        -0.05
                    };
                    self.step_focused_slider(delta)
                } else {
                    false
                }
            }
            AccessibleAction::SetValue => {
                let Some(value) = request.value else {
                    return AppFrame::default();
                };
                match control.hit {
                    Hit::SearchField => {
                        focus_control(self);
                        self.query.clear();
                        self.query.insert(&value);
                        self.scroll = 0;
                        ti.set_surrounding(self.query.as_str(), self.query.cursor());
                        true
                    }
                    Hit::WifiPassField => {
                        focus_control(self);
                        self.wifi_pass.clear();
                        self.wifi_pass.insert(&value);
                        ti.set_surrounding(self.wifi_pass.as_str(), self.wifi_pass.cursor());
                        true
                    }
                    Hit::Brightness | Hit::Volume => {
                        if let Some(frac) = parse_slider_value(&value) {
                            focus_control(self);
                            self.set_slider_fraction(control.hit, frac)
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            }
        };
        AppFrame {
            dirty: handled,
            animating: self.wifi_scanning || self.bt_scanning,
            ..Default::default()
        }
    }

    fn needs_tick(&self) -> bool {
        self.wifi_scanning || self.bt_scanning
    }

    fn take_minimize_request(&mut self) -> bool {
        std::mem::take(&mut self.minimize_pending)
    }

    fn render(&mut self, canvas: &mut Canvas, theme: &Theme) {
        self.drain_radio();
        self.drain_net();
        let size = canvas.size();
        self.size = size;
        let head_end = ui::draw_header(canvas, theme, "Settings", "");
        let pill = Rect::new(
            ui::MARGIN,
            head_end - 4,
            (size.w - ui::MARGIN * 2).max(0),
            widgets::SearchPill::HEIGHT,
        );
        widgets::SearchPill::render(
            canvas,
            pill,
            theme,
            self.query.as_str(),
            "Search settings",
            self.search_focused,
        );
        self.search_rect = pill;
        self.top = pill.bottom() + 12;
        let (rows, content_h) = self.placed();
        self.content_h = content_h;
        self.scroll = clamp_scroll(self.scroll, content_h, self.viewport_h());
        self.sync_accessibility_focus();
        for p in &rows {
            self.draw_row(canvas, theme, p);
        }
        self.draw_accessibility_focus_ring(canvas, theme);
        // AOSP search: a friendly empty state when nothing matches.
        let filtering = !self.query.as_str().trim().is_empty();
        let has_pref = rows.iter().any(|p| {
            matches!(
                p.view,
                View::Switch { .. } | View::Slider { .. } | View::Nav { .. } | View::KeyRow { .. }
            )
        });
        if filtering && !has_pref {
            widgets::EmptyState::render(
                canvas,
                Rect::new(0, self.top, size.w.max(0), self.viewport_h()),
                theme,
                icons::SEARCH,
                "No results",
                &format!("No settings match “{}”", self.query.as_str()),
            );
        }
        let track = Rect::new(size.w - 8, self.top, 6, self.viewport_h());
        ui::scrollbar(canvas, theme, track, self.scroll, content_h);
        widgets::Toast::render(canvas, size, ui::BOTTOM_SAFE, theme, &self.status);
    }
}

impl SettingsApp {
    /// Unified right-edge value gutter inside a card row (value text ends
    /// `GUTTER` px before the row's right edge; chevron/switch share it).
    const GUTTER: i32 = 150;

    fn draw_row(&self, canvas: &mut Canvas, theme: &Theme, p: &Placed) {
        let pressed = self.pressed == Some(p.hit);
        let cy = p.rect.y + p.rect.h / 2;
        let text_x = p.rect.x + model::TEXT_X;
        let icon_cx = p.rect.x + model::ICON_X + model::ICON_W / 2;
        let radius = if p.round_top || p.round_bot {
            de_design::tokens::RADIUS_CARD
        } else {
            0.0
        };
        let press = |c: &mut Canvas| {
            if pressed {
                ui::press_overlay(c, theme, p.rect, radius, 0.10);
            }
        };
        match &p.view {
            View::CardBg => ui::draw_card(canvas, theme, p.rect, false),
            View::Hairline => {
                ui::divider_inset(
                    canvas,
                    theme,
                    text_x,
                    p.rect.right() - model::TRAIL_PAD,
                    p.rect.y,
                );
            }
            View::Section(name) => {
                ui::draw_text(
                    canvas,
                    name,
                    &ui::styled(17.0, 600, theme.text2),
                    p.rect.x + 16,
                    p.rect.y + 12,
                    Some(p.rect.w - 32),
                );
            }
            View::TextField {
                placeholder,
                value,
                focused,
            } => {
                let box_r = p.rect.inset(12);
                canvas.fill_rounded_rect(box_r, 14.0, theme.surface2);
                if *focused {
                    ui::stroke_rounded(canvas, theme, box_r, 14.0, theme.accent, 2);
                }
                let shown = if value.is_empty() {
                    placeholder.as_str()
                } else {
                    value.as_str()
                };
                let col = if value.is_empty() {
                    theme.text3
                } else {
                    theme.text
                };
                ui::draw_text(
                    canvas,
                    shown,
                    &ui::body(col),
                    box_r.x + 16,
                    box_r.y + (box_r.h - 28) / 2,
                    Some((box_r.w - 32).max(16)),
                );
            }
            View::Note(text) => {
                ui::draw_centered(canvas, text, &ui::caption(theme.text2), p.rect);
            }
            View::Switch {
                icon,
                title,
                sub,
                on,
                unknown,
            } => {
                let ghost = *unknown;
                let tcol = if ghost { theme.text3 } else { theme.text };
                icon_centered(
                    canvas,
                    icon,
                    24.0,
                    if ghost { theme.text3 } else { theme.text2 },
                    icon_cx,
                    cy,
                );
                let gutter = Self::GUTTER.max(96);
                let text_w = (p.rect.right() - gutter - text_x).max(8);
                if let Some(s) = sub {
                    ui::draw_text(
                        canvas,
                        title,
                        &ui::body(tcol),
                        text_x,
                        cy - 28,
                        Some(text_w),
                    );
                    ui::draw_text(
                        canvas,
                        s,
                        &ui::caption(theme.text3),
                        text_x,
                        cy + 4,
                        Some(text_w),
                    );
                } else {
                    ui::draw_text(
                        canvas,
                        title,
                        &ui::body(tcol),
                        text_x,
                        cy - 14,
                        Some(text_w),
                    );
                }
                // Trailing switch — ghosted styling when the state is unknown
                // (AOSP disables the control instead of faking "off").
                let sw = Rect::new(
                    p.rect.right() - model::TRAIL_PAD - widgets::ToggleSwitch::WIDTH,
                    cy - widgets::ToggleSwitch::HEIGHT / 2,
                    widgets::ToggleSwitch::WIDTH,
                    widgets::ToggleSwitch::HEIGHT,
                );
                if ghost {
                    canvas.fill_rounded_rect(sw, 16.0, ui::with_alpha(theme.surface2, 0x99));
                    canvas.fill_rounded_rect(
                        Rect::new(sw.x + 4, sw.y + 4, 24, 24),
                        12.0,
                        theme.surface3,
                    );
                } else {
                    widgets::ToggleSwitch::render(canvas, sw, theme, *on);
                }
                press(canvas);
            }
            View::Slider {
                icon,
                title,
                frac,
                value,
            } => {
                let known = frac.is_some();
                let tcol = if known { theme.text } else { theme.text3 };
                icon_centered(
                    canvas,
                    icon,
                    24.0,
                    if known { theme.text2 } else { theme.text3 },
                    icon_cx,
                    p.rect.y + 40,
                );
                let gutter = 96;
                ui::draw_text(
                    canvas,
                    title,
                    &ui::body(tcol),
                    text_x,
                    p.rect.y + 24,
                    Some(p.rect.right() - gutter - text_x),
                );
                // Value in the shared right gutter, right-aligned.
                let vr = Rect::new(
                    p.rect.right() - model::TRAIL_PAD - gutter,
                    p.rect.y,
                    gutter,
                    56,
                );
                ui::draw_text_right(
                    canvas,
                    value,
                    &ui::label(if known { theme.text2 } else { theme.text3 }),
                    vr,
                    0,
                );
                let track = model::slider_track(p.rect);
                if let Some(f) = frac {
                    let active = matches!(
                        &self.touch,
                        Some(t) if matches!(t.drag, Drag::Slider) && t.hit == p.hit
                    );
                    widgets::slider(canvas, theme, track, *f, active);
                } else {
                    // Unavailable control: groove only, no thumb.
                    let cy2 = track.y + track.h / 2;
                    canvas.fill_rounded_rect(
                        Rect::new(track.x, cy2 - 4, track.w, 8),
                        4.0,
                        theme.surface2,
                    );
                }
                press(canvas);
            }
            View::Nav {
                icon,
                title,
                value,
                open,
            } => {
                icon_centered(canvas, icon, 24.0, theme.text2, icon_cx, cy);
                let trail = p.rect.right() - model::TRAIL_PAD;
                // Chevron shares the gutter; value text is right-aligned
                // just before it (same edge as the slider/switch gutter).
                let chev_icon = if *open {
                    icons::EXPAND_LESS
                } else {
                    icons::CHEVRON_RIGHT
                };
                icon_centered(canvas, chev_icon, 24.0, theme.text3, trail - 14, cy);
                let value_w = Self::GUTTER;
                let vr = Rect::new(trail - 30 - value_w, p.rect.y, value_w, p.rect.h);
                ui::draw_text_right(canvas, value, &ui::caption(theme.text3), vr, 0);
                ui::draw_text(
                    canvas,
                    title,
                    &ui::body(theme.text),
                    text_x,
                    cy - 14,
                    Some((vr.x - 12 - text_x).max(8)),
                );
                press(canvas);
            }
            View::Swatch {
                index,
                name,
                selected,
            } => {
                let id = de_paint::wallpaper::IDS.get(*index).copied().unwrap_or("");
                if let Some((_, px)) = self.wallpaper_px.iter().find(|(k, _)| k == id) {
                    // Aspect-correct (previews are 112x84 = 4:3), centered in
                    // the space above the name strip.
                    let avail_w = p.rect.w - 16;
                    let avail_h = p.rect.h - 50;
                    let pw = avail_w.min(avail_h * 4 / 3);
                    let ph = pw * 3 / 4;
                    let preview = Rect::new(
                        p.rect.x + 8 + (avail_w - pw) / 2,
                        p.rect.y + 6 + (avail_h - ph) / 2,
                        pw,
                        ph,
                    );
                    canvas.blit_scaled(px, preview, 1.0);
                    if *selected {
                        // M3 accent outline around the chosen swatch.
                        ui::stroke_rounded(canvas, theme, preview.inset(-3), 14.0, theme.accent, 3);
                    }
                }
                let name_col = if *selected { theme.accent } else { theme.text };
                ui::draw_centered(
                    canvas,
                    name,
                    &ui::caption(name_col),
                    Rect::new(p.rect.x + 4, p.rect.y + p.rect.h - 32, p.rect.w - 8, 24),
                );
                if pressed {
                    ui::press_overlay(canvas, theme, p.rect, 16.0, 0.10);
                }
            }
            View::Pill { label, selected } => {
                widgets::chip(canvas, theme, p.rect, label, *selected, pressed);
            }
            View::KeyRow {
                name,
                installed,
                active,
            } => {
                let enabled = *installed;
                let ncol = if enabled { theme.text } else { theme.text3 };
                let check_cx = p.rect.right() - model::TRAIL_PAD - 12;
                let text_w = (check_cx - 20 - text_x).max(8);
                if enabled || *active {
                    ui::draw_text(canvas, name, &ui::body(ncol), text_x, cy - 14, Some(text_w));
                } else {
                    ui::draw_text(canvas, name, &ui::body(ncol), text_x, cy - 28, Some(text_w));
                    ui::draw_text(
                        canvas,
                        "Not installed",
                        &ui::caption(theme.text3),
                        text_x,
                        cy + 4,
                        Some(text_w),
                    );
                }
                // Radio-style trailing: filled check for the active keyboard.
                icon_centered(
                    canvas,
                    if *active {
                        icons::RADIO_BUTTON_CHECKED
                    } else {
                        icons::RADIO_BUTTON_UNCHECKED
                    },
                    24.0,
                    if *active { theme.accent } else { theme.text3 },
                    check_cx,
                    cy,
                );
                press(canvas);
            }
        }
    }
}

/// Rasterize + blit a Material icon with its ink bounds centered on (cx, cy).
fn icon_centered(c: &mut Canvas, codepoint: &str, size: f32, color: [u8; 4], cx: i32, cy: i32) {
    if let Some(px) = text::icon(codepoint, size, color) {
        let (x0, y0, x1, y1) =
            text::ink_bounds(&px).unwrap_or((0, 0, px.width() as i32, px.height() as i32));
        c.blit(
            &Pixels::new(
                Size::new(px.width() as i32, px.height() as i32),
                px.data().to_vec(),
            ),
            Point::new(cx - (x0 + x1) / 2, cy - (y0 + y1) / 2),
        );
    }
}

/// Write the `dark|light` mode file the DE reads at startup
/// (`de-design::theme::mode_file`), atomically. Shared by the GUI toggle
/// and the `--cli set deTheme` / `settings_set` path.
pub(crate) fn write_theme_file(mode: &str) -> std::io::Result<()> {
    let path = de_design::theme::mode_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{mode}\n"))?;
    std::fs::rename(&tmp, &path)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pos) = args.iter().position(|a| a == "--cli") {
        std::process::exit(cli::run(&args[pos + 1..]));
    }
    if args.iter().any(|a| a == "--mcp") {
        rabbiz_app_kit::mcp::serve(cli::TOOLS, "rabbiz-settings", "0.1.0");
    }
    let mut app = SettingsApp::new();
    if let Some(pos) = args.iter().position(|a| a == "--open") {
        if let Some(sec) = args.get(pos + 1) {
            app.open_section(sec);
        }
    }
    rabbiz_app_kit::run_app(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn touch_cancel_clears_slider_touch_without_release_commit() {
        let mut h = TestHarness::new(SettingsApp::new());
        let pos = Point::new(360, 500);
        h.send(AppEvent::TouchDown { id: 9, pos });
        h.state_mut().touch = Some(Touch {
            id: 9,
            start: pos,
            last: pos,
            hit: Hit::Brightness,
            drag: Drag::Slider,
        });
        h.state_mut().pressed = Some(Hit::Brightness);

        assert!(h.cancel_touch(9).is_some());
        assert!(h.state().touch.is_none());
        assert_eq!(h.state().pressed, None);
    }

    /// Render-evidence shots: run this test, keep the PNGs, then compare
    /// against the pre-restyle frames (`settings-before-*.png`).
    #[test]
    fn harness_renders_settings_and_saves_shots() {
        let mut h = TestHarness::new(SettingsApp::new());
        h.save_png(std::path::Path::new(
            "/tmp/rabbiz-shots/settings-after-main.png",
        ))
        .expect("settings-after-main.png");

        h.state_mut().open.wallpaper = true;
        h.state_mut().open.timeout = true;
        h.state_mut().open.keyboard = true;
        h.save_png(std::path::Path::new(
            "/tmp/rabbiz-shots/settings-after-expanded.png",
        ))
        .expect("settings-after-expanded.png");
        h.state_mut().open = Open::default();

        // Every placed row stays inside the panel bounds.
        let (rows, _h) = h.state().placed();
        for p in &rows {
            assert!(p.rect.y + p.rect.h > 0 && p.rect.y < h.size().h);
        }

        // Search pill focuses on tap, filters rows on IME commit.
        let pill = h.state().search_rect;
        h.tap(Point::new(pill.x + pill.w / 2, pill.y + pill.h / 2));
        assert!(h.state().search_focused);
        h.type_text("bright");
        h.save_png(std::path::Path::new(
            "/tmp/rabbiz-shots/settings-after-search.png",
        ))
        .expect("settings-after-search.png");
        let (rows, _) = h.state().placed();
        let titles: Vec<&str> = rows
            .iter()
            .filter_map(|p| match &p.view {
                View::Slider { title, .. }
                | View::Switch { title, .. }
                | View::Nav { title, .. } => Some(*title),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["Brightness"]);
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvGuard {
        key: &'static str,
        old: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let old = std::env::var_os(key);
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn temp_config_home(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rabbiz-settings-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("temp config dir");
        dir
    }

    fn tap_hit(h: &mut TestHarness<SettingsApp>, hit: Hit) {
        let (rows, _) = h.state().placed();
        let row = rows
            .iter()
            .find(|p| p.hit == hit)
            .unwrap_or_else(|| panic!("row for {hit:?}"));
        h.tap(Point::new(
            row.rect.x + row.rect.w / 2,
            row.rect.y + row.rect.h / 2,
        ));
    }

    #[test]
    fn text_size_row_toggles_and_persists_presets_in_temp_config() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_config_home("text-size");
        let _xdg = EnvGuard::set("XDG_CONFIG_HOME", Some(dir.to_str().expect("utf8 temp dir")));
        let _font_env = EnvGuard::set("RABBIZ_FONT_SCALE", None);

        let mut h = TestHarness::new(SettingsApp::new()).with_size(Size::new(720, 4000));
        h.state_mut().prefs.font_scale = 1.0;
        let _ = h.render();
        assert!(!h.state().open.text_size);

        tap_hit(&mut h, Hit::TextSizeToggle);
        assert!(h.state().open.text_size, "row tap expands the picker");

        tap_hit(&mut h, Hit::TextSizePick(130));
        assert_eq!(Prefs::load().font_scale, 1.30);
        assert!(
            h.state().status.contains("applies on next launch"),
            "status was {:?}",
            h.state().status
        );
        assert!(h.state().status.contains("130%"));
        let row = h
            .state()
            .placed()
            .0
            .into_iter()
            .find(|p| p.hit == Hit::TextSizeToggle)
            .expect("text size row");
        match row.view {
            View::Nav { ref value, open, .. } => {
                assert_eq!(value, "130%");
                assert!(open);
            }
            other => panic!("unexpected view {other:?}"),
        }

        tap_hit(&mut h, Hit::TextSizePick(100));
        assert_eq!(Prefs::load().font_scale, 1.0);
        assert!(h.state().status.contains("applies on next launch"));
        assert!(!h.state().status.contains("RABBIZ_FONT_SCALE"));

        // saved file lives inside the temp dir, not the real prefs
        let saved = std::fs::read_to_string(Prefs::path()).expect("saved prefs.json");
        assert!(saved.contains("\"deFontScale\""), "{saved}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_size_status_reports_env_override_but_still_saves() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_config_home("text-size-env");
        let _xdg = EnvGuard::set("XDG_CONFIG_HOME", Some(dir.to_str().expect("utf8 temp dir")));
        let _font_env = EnvGuard::set("RABBIZ_FONT_SCALE", Some("1.15"));

        let mut h = TestHarness::new(SettingsApp::new()).with_size(Size::new(720, 4000));
        h.state_mut().open.text_size = true;
        let _ = h.render();
        tap_hit(&mut h, Hit::TextSizePick(130));
        assert_eq!(Prefs::load().font_scale, 1.30, "row still saves the choice");
        assert!(
            h.state().status.contains("RABBIZ_FONT_SCALE overrides it this session"),
            "status was {:?}",
            h.state().status
        );
        assert!(h.state().status.contains("saved"));
        assert!(!h.state().status.contains("applies on next launch"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reduced_motion_row_order_a11y_and_toggle_persists_in_temp_config() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_config_home("reduced-motion");
        let _xdg = EnvGuard::set("XDG_CONFIG_HOME", Some(dir.to_str().expect("utf8 temp dir")));
        let _motion_env = EnvGuard::set("RABBIZ_REDUCED_MOTION", None);

        let mut h = TestHarness::new(SettingsApp::new()).with_size(Size::new(720, 4000));
        h.state_mut().prefs.reduced_motion = false;
        let _ = h.render();

        fn display_rows(h: &TestHarness<SettingsApp>) -> Vec<Placed> {
            let (rows, _) = model::layout_all(
                h.state().size,
                h.state().top,
                h.state().scroll,
                &h.state().open,
                &h.state().facts(),
                h.state().query.as_str(),
            );
            let start = rows
                .iter()
                .position(|p| matches!(p.view, View::Section("Display")))
                .expect("Display section");
            let end = rows[start + 1..]
                .iter()
                .position(|p| matches!(p.view, View::Section(_)))
                .map_or(rows.len(), |i| start + 1 + i);
            rows[start..end].to_vec()
        }

        fn display_titles(rows: &[Placed]) -> Vec<&'static str> {
            rows.iter()
                .filter_map(|p| match &p.view {
                    View::Switch { title, .. }
                    | View::Slider { title, .. }
                    | View::Nav { title, .. } => Some(*title),
                    _ => None,
                })
                .collect()
        }

        // Closed: Dark theme, Brightness, Text size, Remove animations.
        let closed = display_rows(&h);
        assert_eq!(
            display_titles(&closed),
            ["Dark theme", "Brightness", "Text size", "Remove animations"]
        );
        let content: Vec<&Placed> = closed
            .iter()
            .filter(|p| !matches!(p.view, View::CardBg | View::Hairline | View::Section(_)))
            .collect();
        let ts_closed = content
            .iter()
            .position(|p| p.hit == Hit::TextSizeToggle)
            .expect("text size row");
        let rm_closed = content
            .iter()
            .position(|p| p.hit == Hit::ReducedMotion)
            .expect("remove animations row");
        assert_eq!(rm_closed, ts_closed + 1, "directly after Text size");
        assert_eq!(rm_closed, content.len() - 1, "last row of Display card");
        let switch = content[rm_closed];
        assert!(matches!(
            &switch.view,
            View::Switch { icon, title, sub, on: false, unknown: false }
                if *icon == icons::ACCESSIBILITY
                    && *title == "Remove animations"
                    && sub.as_deref() == Some("Skip scale and expansion motion")
        ));

        // Accessibility tree exposes the switch in the Display section.
        let snapshot = h.accessibility_snapshot().expect("closed snapshot");
        assert_eq!(snapshot.validate(), Ok(()));
        let rm_id = a11y_hit_id(Hit::ReducedMotion).expect("reduced motion id");
        let node = snapshot
            .nodes
            .iter()
            .find(|n| n.id == rm_id)
            .expect("reduced motion node");
        assert_eq!(node.parent, Some(A11Y_SECTION_DISPLAY_ID));
        assert_eq!(node.role, AccessibleRole::Checkbox);
        assert_eq!(node.name, "Remove animations");
        assert_eq!(
            node.value.as_deref(),
            Some("Skip scale and expansion motion")
        );
        assert_eq!(node.state.checked, Some(false));
        assert!(node.actions.contains(&AccessibleAction::Toggle));
        assert!(node.actions.contains(&AccessibleAction::Focus));
        assert_eq!(node.bounds, switch.rect);

        // Expanded Text size: four pills sit between Text size and Remove animations.
        h.state_mut().open.text_size = true;
        let _ = h.render();
        let open = display_rows(&h);
        assert_eq!(
            display_titles(&open),
            ["Dark theme", "Brightness", "Text size", "Remove animations"]
        );
        let ts_open = open
            .iter()
            .position(|p| p.hit == Hit::TextSizeToggle)
            .expect("text size row open");
        let rm_open = open
            .iter()
            .position(|p| p.hit == Hit::ReducedMotion)
            .expect("remove animations row open");
        let pill_idxs: Vec<usize> = open
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(p.view, View::Pill { .. }))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(pill_idxs.len(), 4);
        assert!(pill_idxs.iter().all(|&i| ts_open < i && i < rm_open));
        let open_snapshot = h.accessibility_snapshot().expect("open snapshot");
        assert_eq!(open_snapshot.validate(), Ok(()));
        assert!(open_snapshot.nodes.iter().any(|n| n.id == rm_id));

        // Toggling on saves prefs and updates the visible/a11y state.
        tap_hit(&mut h, Hit::ReducedMotion);
        assert!(h.state().prefs.reduced_motion);
        assert!(Prefs::load().reduced_motion, "pref persisted");
        assert!(
            h.state().status.contains("Remove animations: on"),
            "status was {:?}",
            h.state().status
        );
        assert!(h.state().status.contains("applies on next launch"));
        assert!(!h.state().status.contains("RABBIZ_REDUCED_MOTION"));
        let saved = std::fs::read_to_string(Prefs::path()).expect("saved prefs.json");
        assert!(saved.contains("\"deReducedMotion\": true"), "{saved}");
        let _ = h.render();
        let on_snapshot = h.accessibility_snapshot().expect("on snapshot");
        let on_node = on_snapshot
            .nodes
            .iter()
            .find(|n| n.id == rm_id)
            .expect("on node");
        assert_eq!(on_node.state.checked, Some(true));
        let row = h
            .state()
            .placed()
            .0
            .into_iter()
            .find(|p| p.hit == Hit::ReducedMotion)
            .expect("reduced motion row");
        assert!(matches!(row.view, View::Switch { on: true, .. }));

        // Toggling off persists false.
        tap_hit(&mut h, Hit::ReducedMotion);
        assert!(!h.state().prefs.reduced_motion);
        assert!(!Prefs::load().reduced_motion);
        assert!(h.state().status.contains("Remove animations: off"));
        let saved = std::fs::read_to_string(Prefs::path()).expect("saved prefs.json");
        assert!(saved.contains("\"deReducedMotion\": false"), "{saved}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_size_renders_closed_and_expanded_shots() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_config_home("text-size-shots");
        let _xdg = EnvGuard::set("XDG_CONFIG_HOME", Some(dir.to_str().expect("utf8 temp dir")));
        let _font_env = EnvGuard::set("RABBIZ_FONT_SCALE", None);
        let mut h = TestHarness::new(SettingsApp::new());
        h.state_mut().prefs.font_scale = 1.0;
        let _ = h.render();

        let closed = std::path::Path::new("/tmp/rabbiz-shots/settings-text-size-closed-720x1600.png");
        h.save_png(closed).expect("closed png");
        let closed_px = h.render();

        h.state_mut().open.text_size = true;
        let _ = h.render();
        let expanded_px = h.render();
        let expanded = std::path::Path::new("/tmp/rabbiz-shots/settings-text-size-expanded-720x1600.png");
        h.save_png(expanded).expect("expanded png");

        // Four pills are visible inside the viewport and inside the card.
        let (rows, _) = h.state().placed();
        let pills: Vec<&Placed> = rows
            .iter()
            .filter(|p| matches!(p.view, View::Pill { .. }))
            .collect();
        assert_eq!(pills.len(), 4, "all four pills visible without scrolling");
        let (all, _) = model::layout_all(
            h.state().size,
            h.state().top,
            h.state().scroll,
            &h.state().open,
            &h.state().facts(),
            h.state().query.as_str(),
        );
        let card = {
            let start = all
                .iter()
                .position(|p| matches!(p.view, View::Section("Display")))
                .expect("Display section");
            all[start..]
                .iter()
                .find_map(|p| match p.view {
                    View::CardBg => Some(p.rect),
                    _ => None,
                })
                .expect("Display card")
        };
        for p in &pills {
            assert!(p.rect.x >= card.x && p.rect.right() <= card.right());
            assert!(p.rect.y >= card.y && p.rect.bottom() <= card.bottom());
            assert!(p.rect.x >= 0 && p.rect.right() <= h.size().w);
            assert!(p.rect.y >= h.state().top && p.rect.bottom() <= h.size().h - ui::BOTTOM_SAFE);
        }
        // Title and value never collide on the Nav row (value is right-aligned in the gutter).
        let row = rows
            .iter()
            .find(|p| p.hit == Hit::TextSizeToggle)
            .expect("text size row");
        let text_x = row.rect.x + model::TEXT_X;
        let value_x = row.rect.right() - model::TRAIL_PAD - 30 - SettingsApp::GUTTER;
        let title_w = value_x - 12 - text_x;
        assert!(
            title_w >= 160,
            "title column too narrow for 'Text size': {title_w}px"
        );
        assert_eq!(row.rect.h, model::ROW_H);
        // Selected chip differs visibly from an unselected one, and expanded differs from closed.
        let fit_selected = pills
            .iter()
            .find(|p| matches!(&p.view, View::Pill { selected: true, .. }))
            .expect("selected pill");
        let unselected = pills
            .iter()
            .find(|p| matches!(&p.view, View::Pill { selected: false, .. }))
            .expect("unselected pill");
        let sample = |px: &Pixels, r: Rect| {
            let x = r.x + 10;
            let y = r.y + 10;
            let at = ((y * px.size.w + x) * 4) as usize;
            [px.data[at], px.data[at + 1], px.data[at + 2], px.data[at + 3]]
        };
        assert_ne!(
            sample(&expanded_px, fit_selected.rect),
            sample(&expanded_px, unselected.rect),
            "selected chip fill should differ from unselected outline"
        );
        assert_ne!(closed_px.data, expanded_px.data);
        let _ = std::fs::remove_dir_all(&dir);
    }
}


#[cfg(test)]
mod accessibility_tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    fn focused_node(snapshot: &AccessibilitySnapshot) -> Option<&AccessibleNode> {
        snapshot.nodes.iter().find(|node| node.state.focused)
    }

    #[test]
    fn accessibility_tree_is_valid_labeled_and_uses_layout_rects() {
        let mut h = TestHarness::new(SettingsApp::new());
        let _ = h.render();
        let snapshot = h.accessibility_snapshot().expect("settings snapshot");
        assert_eq!(snapshot.validate(), Ok(()));

        let search = snapshot
            .nodes
            .iter()
            .find(|node| node.id == A11Y_SEARCH_FIELD_ID)
            .expect("search node");
        assert_eq!(search.role, AccessibleRole::TextField);
        assert_eq!(search.name, "Search settings");
        assert_eq!(search.bounds, h.state().search_rect);

        let dark_id = a11y_hit_id(Hit::DarkTheme).expect("dark id");
        let dark = snapshot
            .nodes
            .iter()
            .find(|node| node.id == dark_id)
            .expect("dark theme node");
        let (rows, _) = model::layout_all(
            h.state().size,
            h.state().top,
            h.state().scroll,
            &h.state().open,
            &h.state().facts(),
            h.state().query.as_str(),
        );
        let placed = rows
            .iter()
            .find(|row| row.hit == Hit::DarkTheme)
            .expect("dark theme row");
        assert_eq!(dark.bounds, placed.rect);
        assert_eq!(dark.parent, Some(A11Y_SECTION_DISPLAY_ID));
        assert_eq!(dark.role, AccessibleRole::Checkbox);
        assert!(dark.actions.contains(&AccessibleAction::Toggle));
        assert!(snapshot.nodes.iter().all(|node| {
            node.actions.is_empty() || !node.name.trim().is_empty()
        }));

        let timeout_pick = a11y_hit_id(Hit::TimeoutPick(30)).expect("timeout id");
        assert!(!snapshot.nodes.iter().any(|node| node.id == timeout_pick));
        h.state_mut().open.timeout = true;
        let _ = h.render();
        let expanded = h.accessibility_snapshot().expect("expanded snapshot");
        assert!(expanded.nodes.iter().any(|node| node.id == timeout_pick));
    }

    #[test]
    fn accessibility_keyboard_tab_shift_tab_moves_and_draws_visible_focus() {
        let mut h = TestHarness::new(SettingsApp::new());
        let _ = h.render();
        h.key(0xff09, None);
        let snapshot = h.accessibility_snapshot().expect("snapshot after tab");
        assert_eq!(
            focused_node(&snapshot).map(|node| node.id),
            Some(A11Y_SEARCH_FIELD_ID)
        );
        assert!(h.state().search_focused);
        assert!(h.ime_active());

        h.key(0xff09, None);
        let snapshot = h.accessibility_snapshot().expect("snapshot after second tab");
        let focused = focused_node(&snapshot).expect("focused control").clone();
        assert_ne!(focused.id, A11Y_SEARCH_FIELD_ID);
        assert!(!h.state().search_focused);
        assert!(h.state().keyboard_focus_visible);

        let accent = h.theme().accent;
        let px = h.render();
        let x = (focused.bounds.x + 1).clamp(0, px.size.w - 1);
        let y = (focused.bounds.y + 1).clamp(0, px.size.h - 1);
        let at = ((y * px.size.w + x) * 4) as usize;
        assert_eq!(&px.data[at..at + 3], &accent[..3]);

        h.key(0xfe20, None);
        let snapshot = h
            .accessibility_snapshot()
            .expect("snapshot after shift-tab");
        assert_eq!(
            focused_node(&snapshot).map(|node| node.id),
            Some(A11Y_SEARCH_FIELD_ID)
        );
    }

    #[test]
    fn accessibility_enter_and_space_activate_focused_control() {
        let mut h = TestHarness::new(SettingsApp::new());
        let _ = h.render();
        let wallpaper = a11y_hit_id(Hit::WallpaperToggle).expect("wallpaper id");
        assert!(h.state_mut().focus_order.focus(wallpaper));
        h.state_mut().keyboard_focus_visible = true;

        h.key(0x20, Some(" "));
        assert!(h.state().open.wallpaper);
        h.key(0xff0d, None);
        assert!(!h.state().open.wallpaper);
    }

    #[test]
    fn accessibility_reverse_initial_focus_is_scrolled_into_view() {
        let mut h = TestHarness::new(SettingsApp::new());
        // Force overflow even when the default display fits every section.
        h.set_size(de_api::Size::new(720, 640));
        let _ = h.render();
        assert!(h.state().content_h > h.state().viewport_h());
        h.key(0xfe20, None);
        assert!(h.state().scroll > 0);
        let snapshot = h.accessibility_snapshot().expect("reverse focus snapshot");
        let focused = focused_node(&snapshot).expect("focused control");
        assert!(focused.bounds.y >= h.state().top);
        assert!(focused.bounds.bottom() <= h.size().h - ui::BOTTOM_SAFE);
    }

    #[test]
    fn accessibility_action_routes_through_existing_dispatch_and_set_value() {
        let mut h = TestHarness::new(SettingsApp::new());
        let _ = h.render();
        let ti = TextInputCtl::headless();
        let wallpaper = a11y_hit_id(Hit::WallpaperToggle).expect("wallpaper id");
        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: wallpaper,
                action: AccessibleAction::Activate,
                value: None,
            },
            &ti,
        );
        assert!(frame.dirty);
        assert!(h.state().open.wallpaper);

        let frame = h.state_mut().handle_accessibility_request(
            AccessibleActionRequest {
                target_node: A11Y_SEARCH_FIELD_ID,
                action: AccessibleAction::SetValue,
                value: Some("bright".into()),
            },
            &ti,
        );
        assert!(frame.dirty);
        assert_eq!(h.state().query.as_str(), "bright");
        assert!(h.state().search_focused);
        let snapshot = h.accessibility_snapshot().expect("filtered snapshot");
        let dark_id = a11y_hit_id(Hit::DarkTheme).expect("dark id");
        let brightness_id = a11y_hit_id(Hit::Brightness).expect("brightness id");
        assert!(!snapshot.nodes.iter().any(|node| node.id == dark_id));
        assert!(snapshot.nodes.iter().any(|node| node.id == brightness_id));
    }

    #[test]
    fn accessibility_password_prompt_limits_tree_to_modal_controls() {
        let mut h = TestHarness::new(SettingsApp::new());
        h.state_mut().wifi = Some(true);
        h.state_mut().open.wifi = true;
        h.state_mut().wifi_pass_ssid = Some("test-ssid".into());
        h.state_mut().wifi_pass.insert("secret");
        let _ = h.render();
        let snapshot = h.accessibility_snapshot().expect("password modal snapshot");
        assert_eq!(snapshot.validate(), Ok(()));
        let mut ids: Vec<u64> = snapshot
            .nodes
            .iter()
            .filter(|node| !node.actions.is_empty())
            .map(|node| node.id)
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![114, 115, 116]);
        assert!(snapshot.nodes.iter().any(|node| {
            node.id == A11Y_PASSWORD_DIALOG_ID && node.role == AccessibleRole::Dialog
        }));
        assert!(snapshot
            .nodes
            .iter()
            .filter(|node| !node.actions.is_empty())
            .all(|node| node.parent == Some(A11Y_PASSWORD_DIALOG_ID)));
        let password = snapshot
            .nodes
            .iter()
            .find(|node| node.id == 114)
            .expect("password field");
        assert_eq!(password.value.as_deref(), Some("••••••"));
        assert!(!snapshot.nodes.iter().any(|node| {
            node.value.as_deref().is_some_and(|value| value.contains("secret"))
        }));
        assert!(!snapshot
            .nodes
            .iter()
            .any(|node| node.id == A11Y_SEARCH_FIELD_ID));
    }

    #[test]
    fn accessibility_text_size_row_and_presets() {
        let mut h = TestHarness::new(SettingsApp::new());
        let _ = h.render();
        let toggle_id = a11y_hit_id(Hit::TextSizeToggle).expect("text size id");
        let closed = h.accessibility_snapshot().expect("closed snapshot");
        assert_eq!(closed.validate(), Ok(()));
        let node = closed
            .nodes
            .iter()
            .find(|node| node.id == toggle_id)
            .expect("text size node");
        assert_eq!(node.parent, Some(A11Y_SECTION_DISPLAY_ID));
        assert_eq!(node.role, AccessibleRole::Button);
        assert_eq!(node.name, "Text size");
        assert_eq!(node.value.as_deref(), Some("100%"));
        assert!(node.actions.contains(&AccessibleAction::Activate));
        assert!(node.actions.contains(&AccessibleAction::Focus));
        assert_eq!(node.state.expanded, Some(false));
        for (pct, label) in model::TEXT_SIZE_OPTIONS {
            let id = a11y_hit_id(Hit::TextSizePick(*pct)).expect("pick id");
            assert!(!closed.nodes.iter().any(|n| n.id == id), "pill {label} hidden when closed");
        }

        h.state_mut().open.text_size = true;
        let _ = h.render();
        let open = h.accessibility_snapshot().expect("open snapshot");
        assert_eq!(open.validate(), Ok(()));
        let toggle = open
            .nodes
            .iter()
            .find(|node| node.id == toggle_id)
            .expect("expanded text size node");
        assert_eq!(toggle.state.expanded, Some(true));
        for (pct, label) in model::TEXT_SIZE_OPTIONS {
            let id = a11y_hit_id(Hit::TextSizePick(*pct)).expect("pick id");
            let pill = open
                .nodes
                .iter()
                .find(|n| n.id == id)
                .unwrap_or_else(|| panic!("pill {label} present"));
            assert_eq!(pill.parent, Some(A11Y_SECTION_DISPLAY_ID));
            assert_eq!(pill.role, AccessibleRole::Button);
            assert_eq!(pill.name, *label);
            assert_eq!(pill.state.selected, *pct == 100);
            assert!(pill.actions.contains(&AccessibleAction::Activate));
        }
    }
}

#[cfg(test)]
mod semantic_back_regression_tests {
    use super::*;
    use rabbiz_app_kit::TestHarness;

    #[test]
    fn back_cancels_password_closes_panel_then_minimizes() {
        let mut h = TestHarness::new(SettingsApp::new());
        h.state_mut().open.wifi = true;
        h.state_mut().wifi_pass_focused = true;
        h.state_mut().wifi_pass_ssid = Some("test-ssid".into());

        h.back();
        assert!(!h.state().wifi_pass_focused);
        assert!(h.state().wifi_pass_ssid.is_none());
        assert!(h.state().open.wifi);
        assert!(!h.minimize_requested());

        h.back();
        assert!(!h.state().open.wifi);
        assert!(!h.minimize_requested());

        h.back();
        assert!(h.minimize_requested());
        assert!(!h.quit_requested());
    }
}
