//! First-run language setup, rendered and hit-tested from one adaptive layout.

use de_api::{Rect, Size};
use de_design::tokens::{self, Theme};
use de_paint::Canvas;

use crate::chrome::{self, style};
use crate::i18n::{Locale, Strings};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Thai,
    English,
    Finish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub title_y: i32,
    pub language_y: i32,
    pub thai: Rect,
    pub english: Rect,
    pub finish: Rect,
}

#[must_use]
pub fn layout(size: Size, form_factor: de_design::motion::FormFactor) -> Layout {
    let metrics = de_design::metrics::Metrics::for_display(size, form_factor);
    let margin = metrics.page_margin;
    let width = (size.w - margin * 2).max(0);
    let compact = size.h < 900;
    let top_min = metrics.status_bar + metrics.px(24);
    let row_h = metrics.px(if compact { 64 } else { 80 });
    let gap = metrics.px(if compact { 16 } else { 24 });
    let finish_h = metrics.px(72);
    let bottom = metrics.gesture_bar + metrics.px(24);
    let finish_y = (size.h - bottom - finish_h).max(top_min + metrics.px(132) + row_h * 2 + gap);
    let title_gap = metrics.px(64);
    let choice_gap = metrics.px(132);
    let card_w = width.min(metrics.px(640));
    let x = (size.w - card_w) / 2;
    let group_h = choice_gap + row_h * 2 + gap;
    let group_bottom = finish_y - metrics.px(32);
    let content_y = ((top_min + group_bottom - group_h) / 2).max(top_min);
    let row_x = x;
    let row_w = card_w;
    Layout {
        title_y: content_y,
        language_y: content_y + title_gap,
        thai: Rect::new(row_x, content_y + choice_gap, row_w, row_h),
        english: Rect::new(row_x, content_y + choice_gap + row_h + gap, row_w, row_h),
        finish: Rect::new(x, finish_y, card_w, finish_h),
    }
}

#[must_use]
pub fn hit_test(
    size: Size,
    form_factor: de_design::motion::FormFactor,
    pos: de_api::Point,
) -> Option<Hit> {
    let l = layout(size, form_factor);
    if l.thai.contains(pos) {
        Some(Hit::Thai)
    } else if l.english.contains(pos) {
        Some(Hit::English)
    } else if l.finish.contains(pos) {
        Some(Hit::Finish)
    } else {
        None
    }
}

fn scaled_style(mut style: de_paint::text::LabelStyle, scale: f32) -> de_paint::text::LabelStyle {
    style.size *= scale;
    style.line_height *= scale;
    style
}

#[must_use]
pub fn render(
    size: Size,
    s: &Strings,
    t: &Theme,
    form_factor: de_design::motion::FormFactor,
    selected: Locale,
    save_error: bool,
) -> de_api::Pixels {
    let mut c = Canvas::filled(size, t.bg);
    let metrics = de_design::metrics::Metrics::for_display(size, form_factor);
    let l = layout(size, form_factor);
    let mut title_style = style::h2(t.text);
    title_style.size *= metrics.scale;
    title_style.line_height *= metrics.scale;
    chrome::draw_centered(&mut c, s.get("first_run.title"), &title_style, l.title_y);
    let mut language_style = style::body(t.text2);
    language_style.size *= metrics.scale;
    language_style.line_height *= metrics.scale;
    chrome::draw_centered(
        &mut c,
        s.get("first_run.language"),
        &language_style,
        l.language_y,
    );
    for (r, lang, locale) in [
        (l.thai, "ไทย", Locale::Th),
        (l.english, "English", Locale::En),
    ] {
        let is_selected = selected == locale;
        c.fill_rounded_rect(
            r,
            tokens::RADIUS_ROW * metrics.scale,
            if is_selected { t.accent } else { t.surface1 },
        );
        chrome::draw_centered_x(
            &mut c,
            lang,
            &scaled_style(
                style::label(if is_selected {
                    t.text_on_accent
                } else {
                    t.text
                }),
                metrics.scale,
            ),
            r.x + r.w / 2,
            r.y + (r.h - 28) / 2,
        );
    }
    c.fill_rounded_rect(l.finish, tokens::RADIUS_PILL, t.accent);
    chrome::draw_centered_x(
        &mut c,
        s.get("first_run.finish"),
        &scaled_style(style::label(t.text_on_accent), metrics.scale),
        l.finish.x + l.finish.w / 2,
        l.finish.y + metrics.px(20),
    );
    if save_error {
        chrome::draw_centered(
            &mut c,
            s.get("first_run.save_error"),
            &scaled_style(style::label(t.danger), metrics.scale),
            l.finish.y - metrics.px(24),
        );
    }
    c.into_pixels()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_fit_in_portrait_and_landscape_and_do_not_overlap() {
        for size in [Size::new(720, 1600), Size::new(1600, 720)] {
            let l = layout(size, de_design::motion::FormFactor::Handset);
            assert!(l.thai.x >= 0 && l.thai.x + l.thai.w <= size.w);
            assert!(l.english.x >= 0 && l.english.x + l.english.w <= size.w);
            assert!(l.finish.x >= 0 && l.finish.x + l.finish.w <= size.w);
            assert!(l.thai.y + l.thai.h < l.english.y);
            assert!(l.english.y + l.english.h < l.finish.y);
        }
    }

    #[test]
    fn hit_test_matches_visible_language_and_finish_controls() {
        let size = Size::new(720, 1600);
        let form_factor = de_design::motion::FormFactor::Handset;
        let l = layout(size, form_factor);
        assert_eq!(
            hit_test(size, form_factor, l.thai.center()),
            Some(Hit::Thai)
        );
        assert_eq!(
            hit_test(size, form_factor, l.english.center()),
            Some(Hit::English)
        );
        assert_eq!(
            hit_test(size, form_factor, l.finish.center()),
            Some(Hit::Finish)
        );
        assert_eq!(hit_test(size, form_factor, de_api::Point::new(1, 1)), None);
    }

    #[test]
    fn tablet_layout_scales_targets_and_remains_inside_display() {
        let size = Size::new(1600, 2560);
        let form_factor = de_design::motion::FormFactor::Tablet;
        let l = layout(size, form_factor);
        assert!(l.thai.w >= 960);
        assert!(l.thai.h >= 120);
        assert!(l.finish.y + l.finish.h <= size.h);
        assert_eq!(
            hit_test(size, form_factor, l.finish.center()),
            Some(Hit::Finish)
        );
    }
}
