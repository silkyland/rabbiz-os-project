//! P6 shade skeleton: notification center + quick settings on one sheet
//! (phone width stacks them; QS sub-sheets live in `qs.rs`).

use de_api::{Pixels, Point, Rect, Size};
use de_design::tokens::{self, Theme};
use de_paint::{text, Canvas};

use crate::chrome::{self, style};
use crate::i18n::Strings;

/// The six Quick Settings tiles in the shade header row.
const QS_TILES: [&str; 6] = [
    "qs.wifi",
    "qs.bluetooth",
    "qs.dnd",
    "qs.airplane",
    "qs.rotate",
    "qs.battery_saver",
];
/// Horizontal breathing room kept between a caption and its tile edge.
const CAPTION_INSET: i32 = 4;
const TILE_GAP: i32 = 16;

/// Sheet rect and tile width for the shade at `size`.
fn shade_geometry(size: Size) -> (Rect, i32) {
    let sheet = Rect::new(
        chrome::MARGIN / 2,
        chrome::status_height(size) + 8,
        size.w - chrome::MARGIN,
        (size.h * 3 / 5).min(900),
    );
    let tile = (sheet.w - 64 - 5 * TILE_GAP) / 6;
    (sheet, tile)
}

/// Left x of tile `index` in the shade header row.
fn tile_x(sheet: Rect, tile: i32, index: usize) -> i32 {
    sheet.x + 32 + index as i32 * (tile + TILE_GAP)
}

/// One caption raster, ellipsized with "…" to fit inside its own tile.
fn caption_pixels(label: &str, tile: i32, st: text::LabelStyle) -> Option<Pixels> {
    let max_w = (tile - CAPTION_INSET * 2).max(1);
    let px = text::label_fitted(label, st, max_w)?;
    Some(Pixels::new(
        Size::new(px.width() as i32, px.height() as i32),
        px.data().to_vec(),
    ))
}

/// Full shade: scrim + sheet with QS grid at top and notification rows below.
#[must_use]
pub fn render(size: Size, s: &Strings, t: &Theme, clock: &str) -> de_api::Pixels {
    let mut c = Canvas::filled(size, t.bg);
    chrome::status_bar(&mut c, t, &chrome::StatusInfo::new(clock, ""));
    c.fill_rect(Rect::new(0, 0, size.w, size.h), t.scrim);
    let (sheet, tile) = shade_geometry(size);
    c.fill_rounded_rect(sheet, tokens::RADIUS_SHEET, t.surface1);
    for (i, k) in QS_TILES.iter().enumerate() {
        let tx = tile_x(sheet, tile, i);
        c.fill_rounded_rect(
            Rect::new(tx, sheet.y + 24, tile, tile),
            tokens::RADIUS_CHIP,
            t.surface3,
        );
        if let Some(px) = caption_pixels(s.get(k), tile, style::caption(t.text2)) {
            let x = tx + (tile - px.size.w) / 2;
            c.blit(&px, Point::new(x, sheet.y + 24 + tile + 8));
        }
    }
    let mut y = sheet.y + 24 + tile + 48;
    for _ in 0..3 {
        c.fill_rounded_rect(
            Rect::new(sheet.x + 16, y, sheet.w - 32, 112),
            tokens::RADIUS_ROW,
            t.glass,
        );
        y += 112 + 12;
        if y + 112 > sheet.y + sheet.h - 16 {
            break;
        }
    }
    chrome::nav_pill(&mut c, t);
    c.into_pixels()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Locale;

    fn ink_x_range(px: &Pixels) -> Option<(i32, i32)> {
        let (mut x0, mut x1) = (px.size.w, -1);
        for y in 0..px.size.h {
            for x in 0..px.size.w {
                if px.data[((y * px.size.w + x) * 4 + 3) as usize] > 8 {
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                }
            }
        }
        (x1 >= 0).then_some((x0, x1 + 1))
    }

    #[test]
    fn qs_tile_captions_stay_inside_their_tiles() {
        for font_scale in [1.0, 1.30] {
            chrome::text::with_test_font_scale(font_scale, || {
                let t = &tokens::DEFAULT;
                let st = style::caption(t.text2);
                assert!(
                    (st.size - 20.0 * font_scale).abs() < 1e-4,
                    "caption style must follow font scale {font_scale}"
                );
                for locale in [Locale::En, Locale::Th] {
                    let s = Strings::load(locale);
                    for size in [Size::new(720, 1600), Size::new(1080, 2400)] {
                        let (sheet, tile) = shade_geometry(size);
                        let caption_y = sheet.y + 24 + tile + 8;
                        assert!(caption_y > 0);
                        for (i, key) in QS_TILES.iter().enumerate() {
                            let tx = tile_x(sheet, tile, i);
                            let tile_rect = Rect::new(tx, sheet.y + 24, tile, tile);
                            let label = s.get(key);
                            let px = caption_pixels(label, tile, st)
                                .unwrap_or_else(|| panic!("no raster for {locale:?} {key}"));
                            let (ink_x0, ink_x1) = ink_x_range(&px)
                                .unwrap_or_else(|| panic!("no ink for {locale:?} {key}"));
                            let left = tx + (tile - px.size.w) / 2 + ink_x0;
                            let right = tx + (tile - px.size.w) / 2 + ink_x1;
                            assert!(
                                left >= tile_rect.x && right <= tile_rect.right(),
                                "{locale:?} {size:?} @ {font_scale} {key} ({label:?}): ink {left}..{right} escapes tile {}..{}",
                                tile_rect.x,
                                tile_rect.right()
                            );
                            if i + 1 < QS_TILES.len() {
                                let next_x = tile_x(sheet, tile, i + 1);
                                assert!(
                                    right < next_x,
                                    "{locale:?} {size:?} @ {font_scale} {key}: ink reaches next tile at {next_x}"
                                );
                            }
                        }
                    }
                }
            });
        }
    }
}
