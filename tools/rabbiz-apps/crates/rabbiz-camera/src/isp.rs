//! Hardware-tuned ISP pipeline for Exynos 850 (Cortex-A55) + RAW10 Bayer sensors.
//!
//! Two distinct paths for performance + quality:
//! - **Preview (30 fps):** 2×2 superpixel GBRG demosaic directly into a portrait
//!   (rotated 90° CW + mirrored for front cam) premultiplied RGBA8 `Pixels` buffer
//!   using a precomputed sRGB + S-curve contrast LUT (zero float ops in inner loop).
//! - **Still capture (HQ):** Full-resolution 5×5 Malvar-He-Cutler edge-aware Bayer
//!   demosaic + thresholded unsharp mask + temporal AWB + sRGB tone curve.
//! - **Closed-loop AE:** Center-weighted or tap-ROI metering that prioritizes
//!   sensor exposure before analogue gain (lowest noise) with smooth deadband.

use de_api::{Pixels, Size};

/// HI1336 10-bit black level pedestal (~64 out of 1023).
pub const BLACK_LEVEL: i32 = 64;

/// Precomputed sRGB + subtle S-curve contrast LUT mapping linear 0..=1023 → 0..=255.
pub struct ToneLut {
    pub table: [u8; 1024],
}

impl ToneLut {
    #[must_use]
    pub fn new() -> Self {
        let mut table = [0u8; 1024];
        for (i, slot) in table.iter_mut().enumerate() {
            let x = (i as f32) / 1023.0;
            // Subtle highlight roll-off (Reinhard-like knee above 0.85)
            let x = if x > 0.85 {
                0.85 + (x - 0.85) / (1.0 + (x - 0.85) * 1.4)
            } else {
                x
            };
            // Standard sRGB transfer
            let srgb = if x <= 0.003_130_8 {
                x * 12.92
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            };
            // Mild S-curve for punchy AOSP-style micro-contrast
            let s = srgb.clamp(0.0, 1.0);
            let contrasted = s * 0.86 + (s * s * (3.0 - 2.0 * s)) * 0.14;
            *slot = (contrasted * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        Self { table }
    }

    #[inline(always)]
    pub fn map(&self, v: i32) -> u8 {
        self.table[v.clamp(0, 1023) as usize]
    }
}

/// Smooth temporal Gray-World AWB state (fixed-point 8.8 gains).
#[derive(Debug, Clone, Copy)]
pub struct AwbState {
    pub r_gain: f32,
    pub b_gain: f32,
}

impl Default for AwbState {
    fn default() -> Self {
        Self {
            r_gain: 1.55,
            b_gain: 1.45,
        }
    }
}

impl AwbState {
    pub fn update(&mut self, r_sum: u64, g_sum: u64, b_sum: u64) {
        if r_sum < 1000 || g_sum < 1000 || b_sum < 1000 {
            return;
        }
        let target_r = (g_sum as f32 / r_sum as f32).clamp(0.85, 2.6);
        let target_b = (g_sum as f32 / b_sum as f32).clamp(0.85, 2.6);
        // Smooth IIR filter so white balance glides without flicker
        self.r_gain = self.r_gain * 0.82 + target_r * 0.18;
        self.b_gain = self.b_gain * 0.82 + target_b * 0.18;
    }

    #[inline]
    pub fn gains_q8(&self) -> (i32, i32) {
        ((self.r_gain * 256.0) as i32, (self.b_gain * 256.0) as i32)
    }
}

/// Closed-loop Auto-Exposure controller (exposure first, then analogue gain).
#[derive(Debug, Clone)]
pub struct AeState {
    pub exposure: i32,
    pub exp_min: i32,
    pub exp_max: i32,
    pub gain: i32,
    pub gain_min: i32,
    pub gain_max: i32,
    /// EV compensation in stops (-2.0 .. +2.0).
    pub ev_comp: f32,
    /// Normalized tap-to-meter point in portrait viewfinder coords (0..1, 0..1).
    pub meter_roi: Option<(f32, f32)>,
    frame_div: u32,
}

impl Default for AeState {
    fn default() -> Self {
        Self {
            exposure: 1200,
            exp_min: 8,
            exp_max: 1520,
            gain: 32,
            gain_min: 0,
            gain_max: 224,
            ev_comp: 0.0,
            meter_roi: None,
            frame_div: 0,
        }
    }
}

impl AeState {
    /// Update AE from measured mean linear green luma (0..=959).
    /// Returns `Some((new_exposure, new_gain))` when sensor registers should update.
    pub fn step(&mut self, mean_luma: f32) -> Option<(i32, i32)> {
        self.frame_div = self.frame_div.wrapping_add(1);
        // Rate-limit I2C writes to every 2nd frame so sensor applies previous setting first
        if !self.frame_div.is_multiple_of(2) {
            return None;
        }
        // Target linear luma (~155/959 ≈ 18% middle gray in linear space, scaled by EV)
        let target = (155.0 * 2.0_f32.powf(self.ev_comp)).clamp(35.0, 520.0);
        let cur = mean_luma.max(4.0);
        let ratio = target / cur;
        // Deadband ±9% prevents AE hunting
        if (0.91..=1.09).contains(&ratio) {
            return None;
        }
        // Damped step (55% toward target per update)
        let damped = 1.0 + (ratio - 1.0) * 0.55;
        let damped = damped.clamp(0.55, 1.85);

        // Total sensitivity = exposure * ((gain + 16) / 16)
        let cur_gain_mult = (self.gain + 16) as f32 / 16.0;
        let cur_total = (self.exposure as f32) * cur_gain_mult;
        let min_total = self.exp_min as f32;
        let max_total = (self.exp_max as f32) * ((self.gain_max + 16) as f32 / 16.0);
        let new_total = (cur_total * damped).clamp(min_total, max_total);

        // Prioritize exposure up to exp_max before raising analogue gain (lowest noise)
        let (new_exp, new_gain) = if new_total <= self.exp_max as f32 {
            (new_total.round() as i32, self.gain_min)
        } else {
            let mult = new_total / (self.exp_max as f32);
            let g = ((mult * 16.0) - 16.0).round() as i32;
            (self.exp_max, g.clamp(self.gain_min, self.gain_max))
        };

        let new_exp = new_exp.clamp(self.exp_min, self.exp_max);
        if (new_exp - self.exposure).abs() < 2 && (new_gain - self.gain).abs() < 2 {
            return None;
        }
        self.exposure = new_exp;
        self.gain = new_gain;
        Some((self.exposure, self.gain))
    }

    /// Approximate ISO equivalent for PRO HUD display (base ISO 100 at gain=0).
    #[must_use]
    pub fn iso(&self) -> u32 {
        (((self.gain + 16) as f32 / 16.0) * 100.0).round() as u32
    }

    /// Approximate shutter speed denominator (1/N s) for PRO HUD display.
    #[must_use]
    pub fn shutter_denom(&self) -> u32 {
        // 1520 lines ≈ 1/30 s
        let denom = (1520.0 * 30.0 / (self.exposure.max(4) as f32)).round() as u32;
        denom.clamp(30, 8000)
    }
}

/// Fast 2×2 superpixel GBRG demosaic into a portrait (rotated 90° CW) premultiplied
/// RGBA8 buffer (`out_w = raw_h / 2`, `out_h = raw_w / 2`), returning `(Pixels, mean_luma)`.
///
/// For `1024×768` raw input, outputs `384×512` portrait RGBA8 in ~1.5 ms on Cortex-A55.
pub fn demosaic_preview_portrait(
    raw16: &[u16],
    raw_w: usize,
    raw_h: usize,
    mirror_x: bool,
    lut: &ToneLut,
    awb: &mut AwbState,
    meter_roi: Option<(f32, f32)>,
) -> (Pixels, f32) {
    let bw = raw_w / 2; // 512
    let bh = raw_h / 2; // 384
    let out_w = bh; // 384 (portrait width)
    let out_h = bw; // 512 (portrait height)
    let mut rgba = vec![0u8; out_w * out_h * 4];

    let (rg_q8, bg_q8) = awb.gains_q8();
    let mut r_sum: u64 = 0;
    let mut g_sum: u64 = 0;
    let mut b_sum: u64 = 0;
    let mut roi_sum: u64 = 0;
    let mut roi_cnt: u64 = 0;

    // Metering region in portrait (out_x, out_y) coords
    let (rcx, rcy, rrad) = if let Some((nx, ny)) = meter_roi {
        (
            (nx * out_w as f32) as i32,
            (ny * out_h as f32) as i32,
            (out_w as i32) / 5,
        )
    } else {
        (out_w as i32 / 2, out_h as i32 / 2, (out_w as i32) / 3)
    };
    let rrad2 = rrad * rrad;

    for by in 0..bh {
        let r0 = (by * 2) * raw_w;
        let r1 = r0 + raw_w;
        // HI1336 is mounted 270° CW (90° CCW): oy = bw - 1 - bx;
        // mirror_x=true (front selfie mirror) uses ox = bh - 1 - by.
        let ox = if mirror_x { bh - 1 - by } else { by };
        let dx_roi = ox as i32 - rcx;
        let dx2 = dx_roi * dx_roi;

        for bx in 0..bw {
            let x = bx * 2;
            // GBRG layout verified on HI1336: (0,0)=G, (0,1)=B, (1,0)=R, (1,1)=G
            let g0 = (raw16[r0 + x] as i32) - BLACK_LEVEL;
            let b = (raw16[r0 + x + 1] as i32) - BLACK_LEVEL;
            let r = (raw16[r1 + x] as i32) - BLACK_LEVEL;
            let g1 = (raw16[r1 + x + 1] as i32) - BLACK_LEVEL;

            let r = r.max(0);
            let g = ((g0 + g1) >> 1).max(0);
            let b = b.max(0);

            // Accumulate AWB stats (skip saturated pixels)
            if r < 900 && g < 900 && b < 900 {
                r_sum += r as u64;
                g_sum += g as u64;
                b_sum += b as u64;
            }

            let oy = bw - 1 - bx; // 270° CW (90° CCW) upright portrait
            let dy_roi = oy as i32 - rcy;
            if dx2 + dy_roi * dy_roi <= rrad2 {
                roi_sum += g as u64;
                roi_cnt += 1;
            }

            let rc = lut.map((r * rg_q8) >> 8);
            let gc = lut.map(g);
            let bc = lut.map((b * bg_q8) >> 8);

            let dst = (oy * out_w + ox) * 4;
            rgba[dst] = rc;
            rgba[dst + 1] = gc;
            rgba[dst + 2] = bc;
            rgba[dst + 3] = 255;
        }
    }

    awb.update(r_sum, g_sum, b_sum);
    let mean_luma = if roi_cnt > 0 {
        roi_sum as f32 / roi_cnt as f32
    } else {
        g_sum as f32 / (bw * bh).max(1) as f32
    };

    (
        Pixels {
            size: Size::new(out_w as i32, out_h as i32),
            data: rgba,
        },
        mean_luma,
    )
}

/// High-quality full-resolution still capture:
/// 5×5 Malvar-He-Cutler edge-aware GBRG Bayer demosaic + thresholded unsharp mask
/// + AWB + sRGB tone curve, rotated 90° CW into portrait `raw_h × raw_w` (`768×1024`).
#[must_use]
pub fn demosaic_still_hq_portrait(
    raw16: &[u16],
    raw_w: usize,
    raw_h: usize,
    mirror_x: bool,
    lut: &ToneLut,
    awb: &AwbState,
) -> Pixels {
    let out_w = raw_h;
    let out_h = raw_w;
    let (rg_q8, bg_q8) = awb.gains_q8();

    // Linear RGB in portrait orientation for clean sharpening before gamma LUT
    let mut lin_r = vec![0i16; out_w * out_h];
    let mut lin_g = vec![0i16; out_w * out_h];
    let mut lin_b = vec![0i16; out_w * out_h];

    let sample = |x: isize, y: isize| -> i32 {
        let cx = x.clamp(0, (raw_w - 1) as isize) as usize;
        let cy = y.clamp(0, (raw_h - 1) as isize) as usize;
        ((raw16[cy * raw_w + cx] as i32) - BLACK_LEVEL).max(0)
    };

    for y in 0..raw_h {
        let yi = y as isize;
        let ox = if mirror_x { raw_h - 1 - y } else { y };
        for x in 0..raw_w {
            let xi = x as isize;
            let c = sample(xi, yi);
            let n = sample(xi, yi - 1);
            let s = sample(xi, yi + 1);
            let w = sample(xi - 1, yi);
            let e = sample(xi + 1, yi);
            let nw = sample(xi - 1, yi - 1);
            let ne = sample(xi + 1, yi - 1);
            let sw = sample(xi - 1, yi + 1);
            let se = sample(xi + 1, yi + 1);
            let nn = sample(xi, yi - 2);
            let ss = sample(xi, yi + 2);
            let ww = sample(xi - 2, yi);
            let ee = sample(xi + 2, yi);

            // GBRG: (even y, even x)=G(B-row), (even y, odd x)=B,
            //       (odd y, even x)=R,         (odd y, odd x)=G(R-row)
            let (r, g, b) = match (y & 1, x & 1) {
                (0, 0) => {
                    // G at B-row, R-col (Malvar-He-Cutler 5×5)
                    let r_v = (5 * c + 4 * (n + s) - (nw + ne + sw + se) - (nn + ss)
                        + ((ww + ee) >> 1))
                        >> 3;
                    let b_v = (5 * c + 4 * (w + e) - (nw + ne + sw + se) - (ww + ee)
                        + ((nn + ss) >> 1))
                        >> 3;
                    (r_v, c, b_v)
                }
                (0, 1) => {
                    // B pixel
                    let g_v = (4 * c + 2 * (n + s + w + e) - (nn + ss + ww + ee)) >> 3;
                    let r_v = (6 * c + 2 * (nw + ne + sw + se) - ((3 * (nn + ss + ww + ee)) >> 1))
                        >> 3;
                    (r_v, g_v, c)
                }
                (1, 0) => {
                    // R pixel
                    let g_v = (4 * c + 2 * (n + s + w + e) - (nn + ss + ww + ee)) >> 3;
                    let b_v = (6 * c + 2 * (nw + ne + sw + se) - ((3 * (nn + ss + ww + ee)) >> 1))
                        >> 3;
                    (c, g_v, b_v)
                }
                _ => {
                    // G at R-row, B-col
                    let r_v = (5 * c + 4 * (w + e) - (nw + ne + sw + se) - (ww + ee)
                        + ((nn + ss) >> 1))
                        >> 3;
                    let b_v = (5 * c + 4 * (n + s) - (nw + ne + sw + se) - (nn + ss)
                        + ((ww + ee) >> 1))
                        >> 3;
                    (r_v, c, b_v)
                }
            };

            let oy = raw_w - 1 - x;
            let idx = oy * out_w + ox;
            lin_r[idx] = ((r.max(0) * rg_q8) >> 8).clamp(0, 1023) as i16;
            lin_g[idx] = g.clamp(0, 1023) as i16;
            lin_b[idx] = ((b.max(0) * bg_q8) >> 8).clamp(0, 1023) as i16;
        }
    }

    // Subtle thresholded 3×3 unsharp mask (amount=0.35, threshold=10 to keep shadows clean)
    let mut rgba = vec![0u8; out_w * out_h * 4];
    for y in 0..out_h {
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(out_h - 1);
        for x in 0..out_w {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(out_w - 1);
            let i = y * out_w + x;

            let sharpen = |buf: &[i16]| -> i32 {
                let c = buf[i] as i32;
                let avg = (buf[ym * out_w + x] as i32
                    + buf[yp * out_w + x] as i32
                    + buf[y * out_w + xm] as i32
                    + buf[y * out_w + xp] as i32)
                    >> 2;
                let diff = c - avg;
                if diff.abs() > 10 {
                    c + ((diff * 9) >> 5) // ~0.28x sharpen
                } else {
                    c
                }
            };

            let dst = i * 4;
            rgba[dst] = lut.map(sharpen(&lin_r));
            rgba[dst + 1] = lut.map(sharpen(&lin_g));
            rgba[dst + 2] = lut.map(sharpen(&lin_b));
            rgba[dst + 3] = 255;
        }
    }

    Pixels {
        size: Size::new(out_w as i32, out_h as i32),
        data: rgba,
    }
}

/// Animated dark test-pattern fallback when no `/dev/video*` is present (e.g. host CI).
#[must_use]
pub fn demo_preview_portrait(tick: u32) -> Pixels {
    let w = 384usize;
    let h = 512usize;
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let r = ((x as u32 + tick * 2) % 256) as u8;
            let g = ((y as u32 + tick) % 256) as u8;
            let b = (((x + y) as u32 / 2) % 256) as u8;
            let i = (y * w + x) * 4;
            data[i] = r / 2 + 24;
            data[i + 1] = g / 2 + 24;
            data[i + 2] = b / 2 + 32;
            data[i + 3] = 255;
        }
    }
    Pixels {
        size: Size::new(w as i32, h as i32),
        data,
    }
}
