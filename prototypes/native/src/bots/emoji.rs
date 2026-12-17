use crate::paint::*;
use std::{cell::RefCell, collections::HashMap};
use tiny_skia::{Pixmap, Transform};

fn svg(ch: char) -> Option<&'static [u8]> {
    Some(match ch {
        '🌈' => include_bytes!("emoji/1f308.svg"),
        '🌍' => include_bytes!("emoji/1f30d.svg"),
        '🌙' => include_bytes!("emoji/1f319.svg"),
        '🌞' => include_bytes!("emoji/1f31e.svg"),
        '🌟' => include_bytes!("emoji/1f31f.svg"),
        '🎉' => include_bytes!("emoji/1f389.svg"),
        '🐱' => include_bytes!("emoji/1f431.svg"),
        '🐶' => include_bytes!("emoji/1f436.svg"),
        '👀' => include_bytes!("emoji/1f440.svg"),
        '👋' => include_bytes!("emoji/1f44b.svg"),
        '👌' => include_bytes!("emoji/1f44c.svg"),
        '👍' => include_bytes!("emoji/1f44d.svg"),
        '👎' => include_bytes!("emoji/1f44e.svg"),
        '👏' => include_bytes!("emoji/1f44f.svg"),
        '💙' => include_bytes!("emoji/1f499.svg"),
        '💚' => include_bytes!("emoji/1f49a.svg"),
        '💛' => include_bytes!("emoji/1f49b.svg"),
        '💜' => include_bytes!("emoji/1f49c.svg"),
        '💡' => include_bytes!("emoji/1f4a1.svg"),
        '💪' => include_bytes!("emoji/1f4aa.svg"),
        '💯' => include_bytes!("emoji/1f4af.svg"),
        '💻' => include_bytes!("emoji/1f4bb.svg"),
        '📁' => include_bytes!("emoji/1f4c1.svg"),
        '📅' => include_bytes!("emoji/1f4c5.svg"),
        '📌' => include_bytes!("emoji/1f4cc.svg"),
        '📎' => include_bytes!("emoji/1f4ce.svg"),
        '📝' => include_bytes!("emoji/1f4dd.svg"),
        '🔍' => include_bytes!("emoji/1f50d.svg"),
        '🔑' => include_bytes!("emoji/1f511.svg"),
        '🔒' => include_bytes!("emoji/1f512.svg"),
        '🔥' => include_bytes!("emoji/1f525.svg"),
        '🔴' => include_bytes!("emoji/1f534.svg"),
        '😀' => include_bytes!("emoji/1f600.svg"),
        '😁' => include_bytes!("emoji/1f601.svg"),
        '😂' => include_bytes!("emoji/1f602.svg"),
        '😃' => include_bytes!("emoji/1f603.svg"),
        '😄' => include_bytes!("emoji/1f604.svg"),
        '😅' => include_bytes!("emoji/1f605.svg"),
        '😉' => include_bytes!("emoji/1f609.svg"),
        '😊' => include_bytes!("emoji/1f60a.svg"),
        '😍' => include_bytes!("emoji/1f60d.svg"),
        '😎' => include_bytes!("emoji/1f60e.svg"),
        '😘' => include_bytes!("emoji/1f618.svg"),
        '😢' => include_bytes!("emoji/1f622.svg"),
        '😭' => include_bytes!("emoji/1f62d.svg"),
        '😮' => include_bytes!("emoji/1f62e.svg"),
        '😱' => include_bytes!("emoji/1f631.svg"),
        '🙂' => include_bytes!("emoji/1f642.svg"),
        '🙌' => include_bytes!("emoji/1f64c.svg"),
        '🙏' => include_bytes!("emoji/1f64f.svg"),
        '🚀' => include_bytes!("emoji/1f680.svg"),
        '🛠' => include_bytes!("emoji/1f6e0.svg"),
        '🟡' => include_bytes!("emoji/1f7e1.svg"),
        '🟢' => include_bytes!("emoji/1f7e2.svg"),
        '🤔' => include_bytes!("emoji/1f914.svg"),
        '🤖' => include_bytes!("emoji/1f916.svg"),
        '🤝' => include_bytes!("emoji/1f91d.svg"),
        '🤣' => include_bytes!("emoji/1f923.svg"),
        '🥰' => include_bytes!("emoji/1f970.svg"),
        '🦊' => include_bytes!("emoji/1f98a.svg"),
        '🧡' => include_bytes!("emoji/1f9e1.svg"),
        '‼' => include_bytes!("emoji/203c.svg"),
        '⏰' => include_bytes!("emoji/23f0.svg"),
        '☀' => include_bytes!("emoji/2600.svg"),
        '⚠' => include_bytes!("emoji/26a0.svg"),
        '⚡' => include_bytes!("emoji/26a1.svg"),
        '✅' => include_bytes!("emoji/2705.svg"),
        '✨' => include_bytes!("emoji/2728.svg"),
        '❌' => include_bytes!("emoji/274c.svg"),
        '❓' => include_bytes!("emoji/2753.svg"),
        '❗' => include_bytes!("emoji/2757.svg"),
        '❤' => include_bytes!("emoji/2764.svg"),
        '⭐' => include_bytes!("emoji/2b50.svg"),
        _ => return None,
    })
}

pub(super) fn draw(c: &mut Canvas, ch: char, x: i32, y: i32, size: i32) {
    thread_local! {
        static CACHE: RefCell<HashMap<(char, u32), Pixmap>> = RefCell::default();
    }
    let Some(data) = svg(ch) else {
        c.icon(Icon::Star, x, y, size, SUB);
        return;
    };
    let px = (size as f32 * c.scale).round().max(1.) as u32;
    CACHE.with_borrow_mut(|cache| {
        if cache.len() >= 256 {
            cache.clear();
        }
        let image = cache.entry((ch, px)).or_insert_with(|| {
            let tree = resvg::usvg::Tree::from_data(data, &Default::default()).expect("embedded Twemoji");
            let mut image = Pixmap::new(px, px).unwrap();
            let scale = px as f32 / tree.size().width();
            resvg::render(&tree, Transform::from_scale(scale, scale), &mut image.as_mut());
            image
        });
        let origin = |v: i32| (v as f32 * c.scale - px as f32 * 0.5).round() as i32;
        c.frame.draw_pixmap(
            origin(x),
            origin(y),
            image.as_ref(),
            &Default::default(),
            Transform::identity(),
            c.clip.as_ref(),
        );
    });
}

pub(super) fn pictograph(ch: char) -> bool {
    matches!(ch, '\u{1f000}'..='\u{1faff}' | '\u{2600}'..='\u{27bf}' | '‼' | '⏰' | '⭐' | '⌚' | '⏳' | '⬛' | '⬜')
        && !matches!(ch, '✓' | '✔' | '✗' | '✘')
}

// Keep selectors, skin tones and joined pictographs in the same caret interval.
pub(super) fn units(mut text: &str) -> impl Iterator<Item = (&str, Option<char>)> {
    std::iter::from_fn(move || {
        let ch = text.chars().next()?;
        let mut end = ch.len_utf8();
        let emoji = pictograph(ch);
        if emoji {
            loop {
                let rest = text[end..]
                    .trim_start_matches(|c| matches!(c, '\u{fe0e}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}'));
                end = text.len() - rest.len();
                let Some(next) =
                    rest.strip_prefix('\u{200d}').and_then(|t| t.chars().next()).filter(|c| pictograph(*c))
                else {
                    break;
                };
                end += '\u{200d}'.len_utf8() + next.len_utf8();
            }
        }
        let unit = &text[..end];
        text = &text[end..];
        Some((unit, emoji.then_some(ch)))
    })
}

pub(super) fn width(c: &Canvas, font: (i32, TextStyle), text: &str, height: i32) -> i32 {
    if !text.contains(pictograph) {
        return c.fit_text(font, text, i32::MAX).1;
    }
    let mut start = 0;
    let mut width = 0;
    let mut at = 0;
    for (unit, icon) in units(text) {
        if icon.is_some() {
            width += c.fit_text(font, &text[start..at], i32::MAX).1 + height;
            start = at + unit.len();
        }
        at += unit.len();
    }
    width + c.fit_text(font, &text[start..], i32::MAX).1
}

// Markdown measures font glyphs before the inline painter runs. Reserve the missing
// advance in that layout only. Remove the spacer before selecting or drawing.
pub(super) fn for_layout<'a>(c: &Canvas, text: &'a str) -> std::borrow::Cow<'a, str> {
    if !text.contains(pictograph) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    for (unit, icon) in units(text) {
        out.push_str(unit);
        if icon.is_some() {
            let gap = 24 - c.measure(15, unit);
            out.push(if gap >= 12 {
                'M'
            } else if gap >= 6 {
                'n'
            } else {
                'i'
            });
        }
    }
    out.into()
}

pub(super) fn append_plain(out: &mut String, text: &str) {
    if !text.contains(pictograph) {
        out.push_str(text);
        return;
    }
    let mut parts = units(text).peekable();
    while let Some((unit, icon)) = parts.next() {
        out.push_str(unit);
        if icon.is_some() {
            parts.next_if(|(s, _)| matches!(*s, "M" | "n" | "i"));
        }
    }
}

pub(super) fn inline(c: &mut Canvas, run: crate::markdown::TextRun<'_>, base: i32, ink: u32) {
    let crate::markdown::TextRun { value, area, font, .. } = run;
    if !value.contains(pictograph) {
        c.styled_text(area.x, base, font, ink, value, i32::MAX);
        return;
    }
    let mut x = area.x;
    let mut start = 0;
    let mut at = 0;
    for (unit, icon) in units(value) {
        if let Some(ch) = icon {
            if at > start {
                x = c.styled_text(x, base, font, ink, &value[start..at], i32::MAX);
            }
            draw(c, ch, x + area.h / 2, area.y + area.h / 2, area.h);
            x += area.h;
            start = at + unit.len();
        }
        at += unit.len();
    }
    if start < value.len() {
        c.styled_text(x, base, font, ink, &value[start..], i32::MAX);
    }
}
