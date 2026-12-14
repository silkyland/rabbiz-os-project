//! RabbizOS Camera — AOSP Camera / Aperture-style native Wayland camera app
//! tuned for Samsung Galaxy A21s (Exynos 850 + V4L2 RAW10 SGBRG10).
//!
//! Features:
//! - Full-bleed OLED black canvas with 3:4 portrait live viewfinder (~30 fps)
//! - Top AOSP quick bar: 3×3 Grid, Timer (Off / 3s / 10s), Screen Flash, EV (-2..+2)
//! - Tap-to-meter AE reticle on the viewfinder (re-meters closed-loop sensor AE)
//! - Floating Material You zoom pills (1× / 1.5× / 2×)
//! - Bottom AOSP control deck: PHOTO / PRO mode strip, circular Gallery thumbnail
//!   (opens `rabbiz-photos`), 76dp animated Shutter Ring, Switch Camera button
//! - Headless `--capture <out.png>` CLI mode for automated testing

mod isp;
mod v4l2;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use de_api::{Pixels, Point, Rect, Size};
use de_paint::text::LabelStyle;
use de_paint::{draw_label, encode_png, label, Canvas};
use rabbiz_app_kit::{AppEvent, AppFrame, AppState, TextInputCtl, Theme};

use crate::isp::ToneLut;
use crate::v4l2::{CameraInfo, CameraWorker};

const BG_OLED: [u8; 4] = [0, 0, 0, 255];
const PILL_BG: [u8; 4] = [28, 28, 32, 200];
const PILL_ACTIVE: [u8; 4] = [255, 214, 10, 235]; // AOSP amber-yellow highlight
const WHITE: [u8; 4] = [255, 255, 255, 255];
const WHITE_SOFT: [u8; 4] = [255, 255, 255, 175];
const GRID_LINE: [u8; 4] = [255, 255, 255, 90];
const DARK_TEXT: [u8; 4] = [18, 18, 20, 255];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CamMode {
    Photo,
    Pro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Grid,
    Timer,
    Flash,
    EvToggle,
    EvMinus,
    EvReset,
    EvPlus,
    Zoom1,
    Zoom15,
    Zoom2,
    ModePhoto,
    ModePro,
    Gallery,
    Shutter,
    SwitchCam,
    Viewfinder,
}

struct Layout {
    vf: Rect,
    top_grid: Rect,
    top_timer: Rect,
    top_flash: Rect,
    top_ev: Rect,
    ev_bar: Rect,
    ev_minus: Rect,
    ev_reset: Rect,
    ev_plus: Rect,
    zoom_1: Rect,
    zoom_15: Rect,
    zoom_2: Rect,
    mode_photo: Rect,
    mode_pro: Rect,
    gallery: Rect,
    shutter: Rect,
    switch_cam: Rect,
}

fn compute_layout(size: Size) -> Layout {
    let w = size.w.max(320);
    let h = size.h.max(480);

    // Top bar (AOSP translucent pill row)
    let top_y = (h as f32 * 0.035).round() as i32;
    let btn_h = 48;
    let btn_w = ((w - 48) / 4).clamp(64, 150);
    let gap = ((w - 32 - btn_w * 4) / 3).max(6);
    let x0 = (w - (btn_w * 4 + gap * 3)) / 2;

    let top_grid = Rect::new(x0, top_y, btn_w, btn_h);
    let top_timer = Rect::new(x0 + (btn_w + gap), top_y, btn_w, btn_h);
    let top_flash = Rect::new(x0 + (btn_w + gap) * 2, top_y, btn_w, btn_h);
    let top_ev = Rect::new(x0 + (btn_w + gap) * 3, top_y, btn_w, btn_h);

    // Bottom AOSP control deck
    let deck_h = (h as f32 * 0.22).round().clamp(160.0, 320.0) as i32;
    let deck_y = h - deck_h;

    // 3:4 portrait viewfinder centered between top bar and bottom deck
    let vf_top = top_y + btn_h + 14;
    let vf_avail_h = (deck_y - vf_top - 10).max(160);
    let vf_w = w.min((vf_avail_h * 3) / 4);
    let vf_h = (vf_w * 4) / 3;
    let vf_x = (w - vf_w) / 2;
    let vf_y = vf_top + (vf_avail_h - vf_h) / 2;
    let vf = Rect::new(vf_x, vf_y, vf_w, vf_h);

    // Optional EV adjustment bar just below top bar inside viewfinder
    let ev_bar_w = (w as f32 * 0.68).round() as i32;
    let ev_bar = Rect::new((w - ev_bar_w) / 2, vf.y + 16, ev_bar_w, 52);
    let ev_seg = ev_bar_w / 3;
    let ev_minus = Rect::new(ev_bar.x, ev_bar.y, ev_seg, ev_bar.h);
    let ev_reset = Rect::new(ev_bar.x + ev_seg, ev_bar.y, ev_seg, ev_bar.h);
    let ev_plus = Rect::new(ev_bar.x + ev_seg * 2, ev_bar.y, ev_seg, ev_bar.h);

    // Floating Zoom pills near bottom of viewfinder (AOSP 1x / 1.5x / 2x)
    let zp_w = 64;
    let zp_h = 40;
    let zp_gap = 12;
    let zp_total = zp_w * 3 + zp_gap * 2;
    let zp_x = (w - zp_total) / 2;
    let zp_y = vf.y + vf.h - zp_h - 18;
    let zoom_1 = Rect::new(zp_x, zp_y, zp_w, zp_h);
    let zoom_15 = Rect::new(zp_x + zp_w + zp_gap, zp_y, zp_w, zp_h);
    let zoom_2 = Rect::new(zp_x + (zp_w + zp_gap) * 2, zp_y, zp_w, zp_h);

    // Mode strip at top of bottom deck
    let mode_y = deck_y + 10;
    let mode_w = 104;
    let mode_h = 38;
    let mode_photo = Rect::new(w / 2 - mode_w - 8, mode_y, mode_w, mode_h);
    let mode_pro = Rect::new(w / 2 + 8, mode_y, mode_w, mode_h);

    // 3-column AOSP shutter row
    let row_cy = deck_y + mode_h + (deck_h - mode_h) / 2 + 4;
    let shutter_d = (w as f32 * 0.19).round().clamp(72.0, 128.0) as i32;
    let side_d = (shutter_d as f32 * 0.68).round() as i32;
    let shutter = Rect::new(
        w / 2 - shutter_d / 2,
        row_cy - shutter_d / 2,
        shutter_d,
        shutter_d,
    );
    let side_margin = (w as f32 * 0.14).round() as i32;
    let gallery = Rect::new(
        side_margin - side_d / 2,
        row_cy - side_d / 2,
        side_d,
        side_d,
    );
    let switch_cam = Rect::new(
        w - side_margin - side_d / 2,
        row_cy - side_d / 2,
        side_d,
        side_d,
    );

    Layout {
        vf,
        top_grid,
        top_timer,
        top_flash,
        top_ev,
        ev_bar,
        ev_minus,
        ev_reset,
        ev_plus,
        zoom_1,
        zoom_15,
        zoom_2,
        mode_photo,
        mode_pro,
        gallery,
        shutter,
        switch_cam,
    }
}

fn hit_test(l: &Layout, p: Point, ev_open: bool) -> Option<Hit> {
    if l.top_grid.contains(p) {
        return Some(Hit::Grid);
    }
    if l.top_timer.contains(p) {
        return Some(Hit::Timer);
    }
    if l.top_flash.contains(p) {
        return Some(Hit::Flash);
    }
    if l.top_ev.contains(p) {
        return Some(Hit::EvToggle);
    }
    if ev_open {
        if l.ev_minus.contains(p) {
            return Some(Hit::EvMinus);
        }
        if l.ev_reset.contains(p) {
            return Some(Hit::EvReset);
        }
        if l.ev_plus.contains(p) {
            return Some(Hit::EvPlus);
        }
    }
    if l.zoom_1.contains(p) {
        return Some(Hit::Zoom1);
    }
    if l.zoom_15.contains(p) {
        return Some(Hit::Zoom15);
    }
    if l.zoom_2.contains(p) {
        return Some(Hit::Zoom2);
    }
    if l.mode_photo.contains(p) {
        return Some(Hit::ModePhoto);
    }
    if l.mode_pro.contains(p) {
        return Some(Hit::ModePro);
    }
    if l.gallery.contains(p) {
        return Some(Hit::Gallery);
    }
    if l.shutter.contains(p) {
        return Some(Hit::Shutter);
    }
    if l.switch_cam.contains(p) {
        return Some(Hit::SwitchCam);
    }
    if l.vf.contains(p) {
        return Some(Hit::Viewfinder);
    }
    None
}

fn draw_centered_label(canvas: &mut Canvas, rect: Rect, text: &str, size: f32, color: [u8; 4]) {
    let style = LabelStyle {
        size,
        line_height: size * 1.25,
        weight: 600,
        color,
        ..LabelStyle::default()
    };
    if let Some(px) = label(text, style, Some(rect.w)) {
        let tx = rect.x + (rect.w - px.width() as i32) / 2;
        let ty = rect.y + (rect.h - px.height() as i32) / 2;
        draw_label(canvas, text, Point::new(tx, ty), style, Some(rect.w));
    }
}

fn camera_output_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/rabbiz"));
    let dir = home.join("Pictures").join("Camera");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn next_photo_path() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = camera_output_dir();
    let mut candidate = dir.join(format!("IMG_{ts}.png"));
    let mut n = 1u32;
    while candidate.exists() {
        candidate = dir.join(format!("IMG_{ts}_{n}.png"));
        n += 1;
    }
    candidate
}

fn crop_zoom(pixels: &Pixels, zoom: f32) -> Pixels {
    if zoom <= 1.01 {
        return pixels.clone();
    }
    let sw = pixels.size.w as usize;
    let sh = pixels.size.h as usize;
    let cw = ((sw as f32) / zoom).round().max(32.0) as usize;
    let ch = ((sh as f32) / zoom).round().max(32.0) as usize;
    let x0 = (sw - cw) / 2;
    let y0 = (sh - ch) / 2;
    let mut out = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        let src = ((y0 + y) * sw + x0) * 4;
        let dst = y * cw * 4;
        out[dst..dst + cw * 4].copy_from_slice(&pixels.data[src..src + cw * 4]);
    }
    Pixels {
        size: Size::new(cw as i32, ch as i32),
        data: out,
    }
}

struct CameraApp {
    size: Size,
    cameras: Vec<CameraInfo>,
    cam_idx: usize,
    worker: CameraWorker,
    lut: ToneLut,

    mode: CamMode,
    grid_on: bool,
    timer_secs: u8,
    flash_on: bool,
    ev_open: bool,
    ev_comp: f32,
    zoom: f32,

    last_seq: u64,
    shutter_pressed: bool,
    shutter_flash_ms: f32,
    screen_flash_ms: f32,
    pending_flash_capture: bool,
    timer_remaining_ms: f32,
    meter_reticle: Option<(Point, f32)>,
    toast: Option<(String, f32)>,
    last_thumb: Option<Pixels>,
    last_photo_path: Option<PathBuf>,
    minimize_pending: bool,
}

impl CameraApp {
    fn new() -> Self {
        let cameras = v4l2::discover_cameras();
        let active = cameras.first().cloned();
        let worker = CameraWorker::start(active);
        Self {
            size: Size::new(720, 1600),
            cameras,
            cam_idx: 0,
            worker,
            lut: ToneLut::new(),
            mode: CamMode::Photo,
            grid_on: false,
            timer_secs: 0,
            flash_on: false,
            ev_open: false,
            ev_comp: 0.0,
            zoom: 1.0,
            last_seq: 0,
            shutter_pressed: false,
            shutter_flash_ms: 0.0,
            screen_flash_ms: 0.0,
            pending_flash_capture: false,
            timer_remaining_ms: 0.0,
            meter_reticle: None,
            toast: None,
            last_thumb: None,
            last_photo_path: None,
            minimize_pending: false,
        }
    }

    fn trigger_capture(&mut self) {
        if self.timer_secs > 0 && self.timer_remaining_ms <= 0.0 {
            self.timer_remaining_ms = self.timer_secs as f32 * 1000.0;
            return;
        }
        if self.flash_on && !self.pending_flash_capture {
            self.screen_flash_ms = 220.0;
            self.pending_flash_capture = true;
            return;
        }
        self.capture_now();
    }

    fn capture_now(&mut self) {
        let Some(still) = self.worker.capture_hq_still(&self.lut) else {
            self.toast = Some(("No frame yet".into(), 1400.0));
            return;
        };
        let still = crop_zoom(&still, self.zoom);
        let path = next_photo_path();
        match encode_png(&still) {
            Ok(bytes) => {
                if let Err(err) = fs::write(&path, bytes) {
                    self.toast = Some((format!("Save failed: {err}"), 1800.0));
                } else {
                    self.last_thumb = Some(still);
                    self.last_photo_path = Some(path);
                    self.shutter_flash_ms = 140.0;
                    self.toast = Some(("Saved to Pictures/Camera".into(), 1400.0));
                }
            }
            Err(err) => {
                self.toast = Some((format!("Encode error: {err}"), 1800.0));
            }
        }
    }

    fn switch_camera(&mut self) {
        if self.cameras.len() < 2 {
            self.toast = Some(("1 camera active".into(), 1200.0));
            return;
        }
        self.cam_idx = (self.cam_idx + 1) % self.cameras.len();
        let next = self.cameras[self.cam_idx].clone();
        self.worker = CameraWorker::start(Some(next.clone()));
        self.worker.set_ev(self.ev_comp);
        self.toast = Some((next.card, 1400.0));
    }

    fn open_gallery(&mut self) {
        let mut cmd = Command::new("rabbiz-photos");
        if let Some(ref p) = self.last_photo_path {
            cmd.arg(p);
        }
        let _ = cmd.spawn();
    }
}

impl AppState for CameraApp {
    fn app_id(&self) -> &'static str {
        rabbiz_app_kit::identity::CAMERA
    }

    fn title(&self) -> &'static str {
        "Camera"
    }

    fn needs_tick(&self) -> bool {
        true
    }

    fn take_minimize_request(&mut self) -> bool {
        std::mem::take(&mut self.minimize_pending)
    }

    fn handle_event(&mut self, event: AppEvent, _ti: &TextInputCtl) -> AppFrame {
        let layout = compute_layout(self.size);
        match event {
            AppEvent::TouchDown { pos, .. } => {
                if let Some(hit) = hit_test(&layout, pos, self.ev_open) {
                    if hit == Hit::Shutter {
                        self.shutter_pressed = true;
                        return AppFrame {
                            dirty: true,
                            animating: true,
                            quit: false,
                        };
                    }
                }
                AppFrame {
                    dirty: false,
                    animating: true,
                    quit: false,
                }
            }
            AppEvent::TouchUp { pos, .. } => {
                self.shutter_pressed = false;
                if let Some(hit) = hit_test(&layout, pos, self.ev_open) {
                    match hit {
                        Hit::Grid => self.grid_on = !self.grid_on,
                        Hit::Timer => {
                            self.timer_secs = match self.timer_secs {
                                0 => 3,
                                3 => 10,
                                _ => 0,
                            };
                        }
                        Hit::Flash => self.flash_on = !self.flash_on,
                        Hit::EvToggle => self.ev_open = !self.ev_open,
                        Hit::EvMinus => {
                            self.ev_comp = (self.ev_comp - 0.5).max(-2.0);
                            self.worker.set_ev(self.ev_comp);
                        }
                        Hit::EvReset => {
                            self.ev_comp = 0.0;
                            self.worker.set_ev(0.0);
                        }
                        Hit::EvPlus => {
                            self.ev_comp = (self.ev_comp + 0.5).min(2.0);
                            self.worker.set_ev(self.ev_comp);
                        }
                        Hit::Zoom1 => self.zoom = 1.0,
                        Hit::Zoom15 => self.zoom = 1.5,
                        Hit::Zoom2 => self.zoom = 2.0,
                        Hit::ModePhoto => self.mode = CamMode::Photo,
                        Hit::ModePro => self.mode = CamMode::Pro,
                        Hit::Gallery => self.open_gallery(),
                        Hit::Shutter => self.trigger_capture(),
                        Hit::SwitchCam => self.switch_camera(),
                        Hit::Viewfinder => {
                            let nx = ((pos.x - layout.vf.x) as f32 / layout.vf.w.max(1) as f32)
                                .clamp(0.05, 0.95);
                            let ny = ((pos.y - layout.vf.y) as f32 / layout.vf.h.max(1) as f32)
                                .clamp(0.05, 0.95);
                            self.worker.set_meter_roi(Some((nx, ny)));
                            self.meter_reticle = Some((pos, 1800.0));
                        }
                    }
                    return AppFrame {
                        dirty: true,
                        animating: true,
                        quit: false,
                    };
                }
                AppFrame {
                    dirty: true,
                    animating: true,
                    quit: false,
                }
            }
            AppEvent::TouchCancel { .. } => {
                self.shutter_pressed = false;
                AppFrame {
                    dirty: true,
                    animating: true,
                    quit: false,
                }
            }
            AppEvent::Key { utf8, keysym } => {
                // Space = shutter, G = grid, Esc = quit
                if keysym == 0xff1b {
                    return AppFrame {
                        dirty: false,
                        animating: false,
                        quit: true,
                    };
                }
                if let Some(ref s) = utf8 {
                    match s.as_str() {
                        " " => self.trigger_capture(),
                        "g" | "G" => self.grid_on = !self.grid_on,
                        _ => {}
                    }
                }
                AppFrame {
                    dirty: true,
                    animating: true,
                    quit: false,
                }
            }
            AppEvent::Back => {
                if self.ev_open {
                    self.ev_open = false;
                } else {
                    self.minimize_pending = true;
                }
                AppFrame {
                    dirty: true,
                    animating: true,
                    quit: false,
                }
            }
            AppEvent::Tick(dt) => {
                let dt_ms = dt.as_secs_f32() * 1000.0;
                let mut dirty = false;

                if self.shutter_flash_ms > 0.0 {
                    self.shutter_flash_ms = (self.shutter_flash_ms - dt_ms).max(0.0);
                    dirty = true;
                }
                if self.screen_flash_ms > 0.0 {
                    self.screen_flash_ms = (self.screen_flash_ms - dt_ms).max(0.0);
                    dirty = true;
                    if self.screen_flash_ms <= 0.0 && self.pending_flash_capture {
                        self.pending_flash_capture = false;
                        self.capture_now();
                    }
                }
                if self.timer_remaining_ms > 0.0 {
                    self.timer_remaining_ms = (self.timer_remaining_ms - dt_ms).max(0.0);
                    dirty = true;
                    if self.timer_remaining_ms <= 0.0 {
                        if self.flash_on {
                            self.screen_flash_ms = 220.0;
                            self.pending_flash_capture = true;
                        } else {
                            self.capture_now();
                        }
                    }
                }
                if let Some((pt, rem)) = self.meter_reticle {
                    let next = rem - dt_ms;
                    self.meter_reticle = if next > 0.0 { Some((pt, next)) } else { None };
                    dirty = true;
                }
                if let Some((msg, rem)) = self.toast.take() {
                    let next = rem - dt_ms;
                    if next > 0.0 {
                        self.toast = Some((msg, next));
                    }
                    dirty = true;
                }

                if let Ok(s) = self.worker.shared.lock() {
                    if s.seq != self.last_seq {
                        self.last_seq = s.seq;
                        dirty = true;
                    }
                }
                AppFrame {
                    dirty,
                    animating: true,
                    quit: false,
                }
            }
            _ => AppFrame {
                dirty: false,
                animating: true,
                quit: false,
            },
        }
    }

    fn render(&mut self, canvas: &mut Canvas, _theme: &Theme) {
        self.size = canvas.size();
        let layout = compute_layout(self.size);

        // Screen flash mode (pure white for front-camera selfie fill light)
        if self.screen_flash_ms > 0.0 {
            canvas.clear(WHITE);
            return;
        }

        // Pure OLED black backdrop
        canvas.clear(BG_OLED);

        // 1. Live viewfinder blit (with optional digital zoom)
        let (fps, iso, shutter_denom, card) = {
            if let Ok(s) = self.worker.shared.lock() {
                if let Some(ref px) = s.preview {
                    let zoomed = crop_zoom(px, self.zoom);
                    canvas.blit_scaled(&zoomed, layout.vf, 1.0);
                } else {
                    canvas.fill_rounded_rect(layout.vf, 20.0, [16, 16, 20, 255]);
                    draw_centered_label(canvas, layout.vf, "Starting camera…", 26.0, WHITE_SOFT);
                }
                (s.fps, s.iso, s.shutter_denom, s.card.clone())
            } else {
                (0.0, 100, 30, String::new())
            }
        };

        // 2. 3×3 Rule-of-thirds composition grid
        if self.grid_on {
            for i in 1..3 {
                let gx = layout.vf.x + (layout.vf.w * i) / 3;
                let gy = layout.vf.y + (layout.vf.h * i) / 3;
                canvas.fill_rect(Rect::new(gx, layout.vf.y, 1, layout.vf.h), GRID_LINE);
                canvas.fill_rect(Rect::new(layout.vf.x, gy, layout.vf.w, 1), GRID_LINE);
            }
        }

        // 3. Tap-to-meter AE reticle
        if let Some((pt, _)) = self.meter_reticle {
            let r = 42;
            let ring = Rect::new(pt.x - r, pt.y - r, r * 2, r * 2);
            canvas.fill_rounded_rect(ring, r as f32, [255, 214, 10, 60]);
            let inner = Rect::new(pt.x - r + 3, pt.y - r + 3, (r - 3) * 2, (r - 3) * 2);
            canvas.fill_rounded_rect(inner, (r - 3) as f32, [0, 0, 0, 0]);
            canvas.fill_rounded_rect(Rect::new(pt.x - 4, pt.y - 4, 8, 8), 4.0, PILL_ACTIVE);
        }

        // 4. Shutter pulse feedback
        if self.shutter_flash_ms > 0.0 {
            let alpha = ((self.shutter_flash_ms / 140.0) * 190.0) as u8;
            canvas.fill_rect(layout.vf, [255, 255, 255, alpha]);
        }

        // 5. Timer countdown overlay
        if self.timer_remaining_ms > 0.0 {
            let secs = (self.timer_remaining_ms / 1000.0).ceil() as u32;
            draw_centered_label(canvas, layout.vf, &secs.to_string(), 112.0, WHITE);
        }

        // 6. Top AOSP pill bar (Grid / Timer / Flash / EV)
        let draw_top_btn = |c: &mut Canvas, r: Rect, label: &str, active: bool| {
            let bg = if active { PILL_ACTIVE } else { PILL_BG };
            let fg = if active { DARK_TEXT } else { WHITE };
            c.fill_rounded_rect(r, (r.h / 2) as f32, bg);
            draw_centered_label(c, r, label, 20.0, fg);
        };
        draw_top_btn(canvas, layout.top_grid, "Grid", self.grid_on);
        let timer_lbl = match self.timer_secs {
            3 => "3s",
            10 => "10s",
            _ => "Timer",
        };
        draw_top_btn(canvas, layout.top_timer, timer_lbl, self.timer_secs > 0);
        draw_top_btn(
            canvas,
            layout.top_flash,
            if self.flash_on { "Flash On" } else { "Flash" },
            self.flash_on,
        );
        let ev_lbl = if self.ev_comp.abs() < 0.05 {
            "EV 0".to_string()
        } else {
            format!("EV {:+.1}", self.ev_comp)
        };
        draw_top_btn(
            canvas,
            layout.top_ev,
            &ev_lbl,
            self.ev_open || self.ev_comp.abs() > 0.05,
        );

        // 7. EV adjustment pill bar
        if self.ev_open {
            canvas.fill_rounded_rect(layout.ev_bar, 26.0, [20, 20, 24, 225]);
            draw_centered_label(canvas, layout.ev_minus, "− 0.5", 22.0, WHITE);
            draw_centered_label(canvas, layout.ev_reset, &ev_lbl, 22.0, PILL_ACTIVE);
            draw_centered_label(canvas, layout.ev_plus, "+ 0.5", 22.0, WHITE);
        }

        // 8. PRO mode live telemetry pill (ISO / shutter / fps)
        if self.mode == CamMode::Pro {
            let hud = format!(
                "{card} · ISO {iso} · 1/{shutter_denom}s · {:.0} fps",
                fps
            );
            let hud_r = Rect::new(layout.vf.x + 16, layout.vf.y + 14, layout.vf.w - 32, 34);
            canvas.fill_rounded_rect(hud_r, 17.0, [0, 0, 0, 150]);
            draw_centered_label(canvas, hud_r, &hud, 17.0, WHITE_SOFT);
        }

        // 9. Floating Zoom pills (1× / 1.5× / 2×)
        let draw_zoom = |c: &mut Canvas, r: Rect, txt: &str, active: bool| {
            let bg = if active { PILL_ACTIVE } else { PILL_BG };
            let fg = if active { DARK_TEXT } else { WHITE };
            c.fill_rounded_rect(r, (r.h / 2) as f32, bg);
            draw_centered_label(c, r, txt, 19.0, fg);
        };
        draw_zoom(canvas, layout.zoom_1, "1×", (self.zoom - 1.0).abs() < 0.1);
        draw_zoom(canvas, layout.zoom_15, "1.5×", (self.zoom - 1.5).abs() < 0.1);
        draw_zoom(canvas, layout.zoom_2, "2×", (self.zoom - 2.0).abs() < 0.1);

        // 10. Toast notification
        if let Some((ref msg, _)) = self.toast {
            let tw = (self.size.w as f32 * 0.68).round() as i32;
            let tr = Rect::new((self.size.w - tw) / 2, layout.vf.y + 76, tw, 42);
            canvas.fill_rounded_rect(tr, 21.0, [20, 20, 24, 220]);
            draw_centered_label(canvas, tr, msg, 19.0, WHITE);
        }

        // 11. Bottom AOSP Mode Strip (PHOTO / PRO)
        let draw_mode = |c: &mut Canvas, r: Rect, txt: &str, active: bool| {
            if active {
                c.fill_rounded_rect(r, (r.h / 2) as f32, [42, 42, 48, 255]);
            }
            draw_centered_label(c, r, txt, 19.0, if active { PILL_ACTIVE } else { WHITE_SOFT });
        };
        draw_mode(canvas, layout.mode_photo, "PHOTO", self.mode == CamMode::Photo);
        draw_mode(canvas, layout.mode_pro, "PRO", self.mode == CamMode::Pro);

        // 12. Circular Gallery Thumbnail (Left)
        canvas.fill_rounded_rect(layout.gallery, (layout.gallery.w / 2) as f32, PILL_BG);
        if let Some(ref thumb) = self.last_thumb {
            let inset = Rect::new(
                layout.gallery.x + 4,
                layout.gallery.y + 4,
                layout.gallery.w - 8,
                layout.gallery.h - 8,
            );
            canvas.blit_scaled(thumb, inset, 1.0);
        } else {
            draw_centered_label(canvas, layout.gallery, "Pics", 18.0, WHITE_SOFT);
        }

        // 13. Large AOSP Shutter Ring (Center)
        let outer = layout.shutter;
        canvas.fill_rounded_rect(outer, (outer.w / 2) as f32, WHITE);
        let ring_gap = 6;
        let mid = Rect::new(
            outer.x + ring_gap,
            outer.y + ring_gap,
            outer.w - ring_gap * 2,
            outer.h - ring_gap * 2,
        );
        canvas.fill_rounded_rect(mid, (mid.w / 2) as f32, BG_OLED);
        let pad = if self.shutter_pressed { 14 } else { 10 };
        let inner = Rect::new(
            outer.x + pad,
            outer.y + pad,
            outer.w - pad * 2,
            outer.h - pad * 2,
        );
        canvas.fill_rounded_rect(inner, (inner.w / 2) as f32, WHITE);

        // 14. Circular Switch Camera button (Right)
        canvas.fill_rounded_rect(layout.switch_cam, (layout.switch_cam.w / 2) as f32, PILL_BG);
        draw_centered_label(canvas, layout.switch_cam, "Flip", 20.0, WHITE);
    }
}

fn run_headless_capture(out_path: &str) -> i32 {
    let cams = v4l2::discover_cameras();
    let worker = CameraWorker::start(cams.first().cloned());
    let lut = ToneLut::new();
    // Wait up to 3s for ~10 frames so AE/AWB converges before HQ capture
    let start = std::time::Instant::now();
    loop {
        let seq = worker.shared.lock().map(|s| s.seq).unwrap_or(0);
        if seq >= 12 || start.elapsed() > Duration::from_secs(3) {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let Some(still) = worker.capture_hq_still(&lut) else {
        eprintln!("rabbiz-camera: no frame captured");
        return 1;
    };
    match encode_png(&still) {
        Ok(bytes) => {
            if let Err(err) = fs::write(out_path, bytes) {
                eprintln!("rabbiz-camera: write {out_path} failed: {err}");
                return 1;
            }
            println!(
                "Captured {}x{} HQ photo to {out_path}",
                still.size.w, still.size.h
            );
            0
        }
        Err(err) => {
            eprintln!("rabbiz-camera: PNG encode failed: {err}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pos) = args.iter().position(|a| a == "--capture") {
        let out = args
            .get(pos + 1)
            .map(String::as_str)
            .unwrap_or("/tmp/rabbiz_capture.png");
        std::process::exit(run_headless_capture(out));
    }
    rabbiz_app_kit::run_app(CameraApp::new());
}
