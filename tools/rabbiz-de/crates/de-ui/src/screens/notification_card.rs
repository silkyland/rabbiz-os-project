//! One notification, painted the same way in the shade list and in the
//! heads-up banner: app badge, "app · time" header, bold title, two-line
//! body. Pure painter — the caller owns the surface, the geometry and hits.

use de_api::{Pixels, Point, Rect, Size};
use de_design::tokens::Theme;
use de_design::type_scale::{CAPTION, H2, TITLE};
use de_paint::{text, Canvas};

use crate::chrome::{self, style};

/// Content height with a two-line body (padding included).
pub const CONTENT_H: i32 = 168;
/// Padding around the content.
pub const PAD: i32 = 24;
/// App badge diameter.
pub const BADGE: i32 = 64;
const TEXT_GAP: i32 = 20;

/// Colours the painter needs; the surface behind decides light vs dark ink.
#[derive(Debug, Clone, Copy)]
pub struct Ink {
    pub title: [u8; 4],
    pub body: [u8; 4],
    pub meta: [u8; 4],
    pub badge_fill: [u8; 4],
    pub badge_ink: [u8; 4],
    pub accent: [u8; 4],
}

impl Ink {
    /// Ink for a dark surface (heads-up banner, dark theme).
    #[must_use]
    pub fn on(theme: &Theme) -> Self {
        Self {
            title: theme.text,
            body: theme.text2,
            meta: theme.text3,
            badge_fill: [theme.accent[0], theme.accent[1], theme.accent[2], 0x38],
            badge_ink: theme.accent_hi,
            accent: theme.accent_hi,
        }
    }
}

/// What to paint.
#[derive(Debug, Clone, Copy)]
pub struct CardContent<'a> {
    pub app: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    /// "now", "26 min", "13:21".
    pub when: &'a str,
    pub icon: Option<&'a Pixels>,
}

/// Left edge of the text column for a card starting at `x`.
#[must_use]
pub const fn text_x(x: i32) -> i32 {
    x + PAD + BADGE + TEXT_GAP
}

/// Paint `c` into `rect` (no background).
pub fn paint(canvas: &mut Canvas, rect: Rect, ink: &Ink, c: &CardContent<'_>) {
    let badge = Rect::new(rect.x + PAD, rect.y + PAD, BADGE, BADGE);
    if let Some(px) = c.icon {
        canvas.blit_scaled(px, badge, 1.0);
    } else {
        canvas.fill_rounded_rect(badge, 999.0, ink.badge_fill);
        let initial: String = c
            .app
            .chars()
            .next()
            .map_or_else(String::new, |ch| ch.to_uppercase().collect());
        chrome::draw_ink_centered(
            canvas,
            &initial,
            &style::from_type(H2.with(32.0, 40.0, 700), ink.badge_ink),
            badge,
        );
    }

    let tx = text_x(rect.x);
    let tw = (rect.x + rect.w - PAD - tx).max(1);
    let header = if c.when.is_empty() {
        c.app.to_string()
    } else {
        format!("{} \u{b7} {}", c.app, c.when)
    };
    chrome::draw(
        canvas,
        &header,
        &style::from_type(CAPTION.with(20.0, 26.0, 600), ink.meta),
        tx,
        rect.y + PAD - 4,
        Some(tw),
    );
    let y = rect.y + 46;
    if let Some(px) = text::label_clamped(
        c.title,
        style::from_type(TITLE, ink.title),
        tw,
        1,
    ) {
        let (w, h) = (px.width() as i32, px.height() as i32);
        canvas.blit(
            &Pixels::new(Size::new(w, h), px.data().to_vec()),
            Point::new(tx, y),
        );
    }
    if !c.body.is_empty() {
        if let Some(px) = text::label_clamped(c.body, style::label(ink.body), tw, 2) {
            let (w, h) = (px.width() as i32, px.height() as i32);
            canvas.blit(
                &Pixels::new(Size::new(w, h), px.data().to_vec()),
                Point::new(tx, y + 40),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use de_design::tokens;

    #[test]
    fn paints_inside_rect_and_differs_by_content() {
        let theme = &tokens::DARK;
        let rect = Rect::new(10, 10, 600, CONTENT_H);
        let ink = Ink::on(theme);
        let mut a = Canvas::new(Size::new(640, 200));
        paint(
            &mut a,
            rect,
            &ink,
            &CardContent {
                app: "Messages",
                title: "Alice",
                body: "Are you free for lunch? I found a new place near the station.",
                when: "now",
                icon: None,
            },
        );
        let mut b = Canvas::new(Size::new(640, 200));
        paint(
            &mut b,
            rect,
            &ink,
            &CardContent {
                app: "Mail",
                title: "Bob",
                body: "",
                when: "",
                icon: None,
            },
        );
        let (a, b) = (a.into_pixels(), b.into_pixels());
        assert_ne!(a.data, b.data);
        // Nothing painted left of the rect.
        assert!(a.data[..(9 * 4)].iter().all(|&v| v == 0));
    }

    #[test]
    fn notification_text_stays_inside_the_card_at_max_font_scale() {
        let theme = &tokens::DARK;
        let ink = Ink::on(theme);
        let rect = Rect::new(10, 10, 600, CONTENT_H);
        let content = CardContent {
            app: "Messages",
            title: "Alice",
            body: "Are you free for lunch? I found a new place near the station.",
            when: "now",
            icon: None,
        };
        chrome::text::with_test_font_scale(1.30, || {
            let title = style::from_type(TITLE, ink.title);
            assert!(
                (title.size - 28.0 * 1.30).abs() < 1e-4,
                "card title must follow font scale, got {}",
                title.size
            );
            let body_style = style::label(ink.body);
            assert!(
                (body_style.size - 22.0 * 1.30).abs() < 1e-4,
                "card body must follow font scale, got {}",
                body_style.size
            );
            let mut c = Canvas::new(Size::new(640, 220));
            paint(&mut c, rect, &ink, &content);
            let px = c.into_pixels();
            let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for y in 0..px.size.h {
                for x in 0..px.size.w {
                    if px.data[((y * px.size.w + x) * 4 + 3) as usize] > 8 {
                        x0 = x0.min(x);
                        y0 = y0.min(y);
                        x1 = x1.max(x);
                        y1 = y1.max(y);
                    }
                }
            }
            assert!(x1 >= x0 && y1 >= y0, "card painted nothing");
            assert!(
                x0 >= rect.x && x1 < rect.right() && y0 >= rect.y && y1 < rect.bottom(),
                "ink box {x0},{y0}..{x1},{y1} escapes card {rect:?}"
            );
        });
    }
}
