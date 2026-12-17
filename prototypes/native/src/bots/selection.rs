use super::{Area, Transcript};
use crate::bots::emoji;
use crate::{
    markdown::{Layout, TextRun},
    paint::*,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Plain {
    pub text: String,
    pub spans: Vec<std::ops::Range<usize>>,
}

impl Plain {
    pub fn markdown(layout: &Layout) -> Self {
        let mut result = Self::default();
        let mut previous: Option<Area> = None;
        for run in layout.runs() {
            if let Some(last) = previous {
                if run.area.y >= last.y + last.h {
                    result.text.push(
                        if layout.position(run.area.y).0 != layout.position(last.y).0 || run.font.1 == TextStyle::Mono {
                            '\n'
                        } else {
                            ' '
                        },
                    );
                } else if run.area.x > last.x + last.w
                    && !result.text.ends_with(char::is_whitespace)
                    && !run.value.starts_with(char::is_whitespace)
                {
                    result.text.push(' ');
                }
            }
            let start = result.text.len();
            emoji::append_plain(&mut result.text, run.value);
            result.spans.resize(run.index + 1, start..result.text.len());
            previous = Some(run.area);
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Point {
    slot: usize,
    byte: usize,
}

struct Line {
    area: Area,
    slot: usize,
    points: Vec<(i32, usize)>,
}

impl Line {
    fn nearest(&self, x: i32) -> Point {
        let i = self.points.partition_point(|(px, _)| *px < x);
        let at =
            if i > 0 && (i == self.points.len() || self.points[i - 1].0.abs_diff(x) <= self.points[i].0.abs_diff(x)) {
                i - 1
            } else {
                i
            };
        Point { slot: self.slot, byte: self.points[at].1 }
    }
}

#[derive(Default)]
pub(in crate::bots) struct Selection {
    visible: Vec<Line>,
    viewport: Option<Area>,
    range: Option<(Point, Point)>,
    held: bool,
    last: Option<(Instant, i32, i32)>,
}

impl Selection {
    pub fn frame(&mut self, viewport: Area) {
        self.viewport = Some(viewport);
        self.visible.clear();
    }

    pub fn clear(&mut self) {
        self.range = None;
        self.last = None;
        self.held = false;
    }

    pub fn release(&mut self) {
        self.held = false;
    }

    pub fn active(&self) -> bool {
        self.bounds().is_some()
    }

    fn bounds(&self) -> Option<(Point, Point)> {
        let (a, b) = self.range?;
        (a != b).then_some((a.min(b), a.max(b)))
    }

    pub fn drag(&mut self, x: i32, y: i32) -> bool {
        if !self.held {
            return false;
        }
        let Some((_, end)) = self.range.as_mut() else { return false };
        let Some(line) = self.visible.iter().min_by_key(|line| {
            let Area { x: left, y: top, w, h } = line.area;
            (y.abs_diff(y.clamp(top, top + h - 1)), x.abs_diff(x.clamp(left, left + w)))
        }) else {
            return false;
        };
        let next = line.nearest(x);
        if *end == next {
            return false;
        }
        *end = next;
        self.last = None;
        true
    }

    pub(super) fn paint(&mut self, c: &mut Canvas, slot: usize, start: usize, run: TextRun<'_>, base: i32, ink: u32) {
        let TextRun { value, area, font, .. } = run;
        let mut pen = 0;
        let mut points = Vec::with_capacity(value.len().min(2048) + 1);
        points.push((0, start));
        let mut byte = start;
        for (unit, icon) in emoji::units(value) {
            pen += if icon.is_some() { area.h } else { c.fit_text(font, unit, i32::MAX).1 };
            byte += unit.len();
            points.push((pen, byte));
        }
        let width = emoji::width(c, font, value, area.h);
        for (px, _) in &mut points {
            *px = area.x + (*px as f32 * width as f32 / pen.max(1) as f32).round() as i32;
        }
        if let Some((lo, hi)) = self.bounds()
            && (lo.slot..=hi.slot).contains(&slot)
        {
            let pos = |at: usize| points[points.partition_point(|(_, i)| *i < at).min(points.len() - 1)].0;
            let left = if slot == lo.slot { pos(lo.byte) } else { area.x };
            let right = if slot == hi.slot { pos(hi.byte) } else { area.x + width };
            if left < right {
                c.rect(left, area.y, right - left, area.h, mix(PANEL, MINT, 0.36));
            }
        }
        let ink = if ink == SERIES[4] {
            MINT
        } else if ink == mix(SUB, WHITE, 0.6) {
            WHITE
        } else {
            ink
        };
        crate::bots::emoji::inline(c, run, base, ink);
        self.visible.push(Line { slot, area: Area { w: width, ..area }, points });
    }
}

impl Transcript {
    pub(in crate::bots) fn press(&mut self, x: i32, y: i32) -> bool {
        let s = &mut self.selection;
        if !s.viewport.is_some_and(|a| a.contains(x, y)) {
            return false;
        }
        let Some(line) = s.visible.iter().find(|l| l.area.contains(x, y)) else { return false };
        let at = line.nearest(x);
        let now = Instant::now();
        let double = s.last.is_some_and(|(when, px, py)| {
            now.duration_since(when) < Duration::from_millis(450) && px.abs_diff(x) <= 4 && py.abs_diff(y) <= 4
        });
        if double {
            let Some(text) = self.rows.get(at.slot).and_then(|row| row.item.plain()) else { return false };
            let index = line.points.partition_point(|(px, _)| *px <= x).saturating_sub(1);
            let byte = line.points[index].1;
            let Some(ch) = text.get(byte..).and_then(|s| s.chars().next()) else { return false };
            let word = |c: char| c.is_alphanumeric() || c == '_';
            let mut lo = byte;
            let mut hi = line.points[index + 1].1;
            if word(ch) {
                lo -= text[..lo].chars().rev().take_while(|c| word(*c)).map(char::len_utf8).sum::<usize>();
                hi += text[hi..].chars().take_while(|c| word(*c)).map(char::len_utf8).sum::<usize>();
            }
            s.range = Some((Point { byte: lo, ..at }, Point { byte: hi, ..at }));
            s.last = None;
            s.held = false;
        } else {
            s.range = Some((at, at));
            s.last = Some((now, x, y));
            s.held = true;
        }
        true
    }

    pub(in crate::bots) fn includes(&self, index: usize) -> bool {
        self.selection
            .bounds()
            .and_then(|(lo, hi)| self.rows.get(lo.slot..=hi.slot))
            .is_some_and(|rows| rows.iter().any(|row| row.index == index))
    }

    pub(in crate::bots) fn message_text(&self, index: usize) -> Option<&str> {
        self.rows.iter().find(|row| row.index == index)?.item.plain()
    }

    pub(in crate::bots) fn select_message(&mut self, index: usize) {
        if let Some((slot, row)) = self.rows.iter().enumerate().find(|(_, row)| row.index == index)
            && let Some(text) = row.item.plain()
        {
            self.selection.range = Some((Point { slot, byte: 0 }, Point { slot, byte: text.len() }));
        }
    }

    pub(in crate::bots) fn selected_text(&self) -> Option<String> {
        let (lo, hi) = self.selection.bounds()?;
        let mut parts = vec![];
        for slot in lo.slot..=hi.slot {
            let Some(text) = self.rows.get(slot)?.item.plain() else { continue };
            let start = if slot == lo.slot { lo.byte } else { 0 };
            let end = if slot == hi.slot { hi.byte } else { text.len() };
            let piece = text.get(start..end)?;
            if !piece.is_empty() {
                parts.push(piece);
            }
        }
        (!parts.is_empty()).then(|| parts.join("\n"))
    }
}

#[test]
fn emoji_have_one_line_high_hit_box_and_copy_original_spaces_and_selectors() {
    use super::{Conversation, Message};
    let mut c = Canvas::new();
    c.start(500, 500, 1.);
    let mut t = Transcript::default();
    let text = "A 🚀 ❤️ 👍🌙Mini";
    let mut chat = Conversation::default();
    for from in ["owner", "bot"] {
        chat.messages.push(Message {
            id: from.into(),
            from: from.into(),
            text: Some(text.into()),
            kind: "text".into(),
            ..Default::default()
        });
    }
    t.paint(&mut c, Area { x: 0, y: 0, w: 500, h: 500 }, &chat, &[], (None, &Default::default()), &mut vec![]);
    for slot in 0..2 {
        let line = t.selection.visible.iter().find(|l| l.slot == slot).unwrap();
        let pos = |byte| line.points.iter().find(|p| p.1 == byte).unwrap().0;
        assert!(pos("A 🚀".len()) - pos("A ".len()) >= line.area.h - 1);
        assert!(pos("A 🚀 ".len()) > pos("A 🚀".len()));
        assert_eq!(line.points.len(), 13);
        t.select_message(slot);
        assert!(t.selected_text().as_deref() == Some(text));
    }
}
