use super::*;
use crate::{
    notes::{
        Action, preview,
        wrap::{Overflow, prefix},
    },
    settings::config::Face,
};

#[derive(Default)]
pub(super) struct Source {
    rows: Vec<Row>,
    blocks: Vec<Overflow>,
    height: i32,
    scale: f32,
    face: Face,
}

struct Row {
    area: Area,
    font: (i32, TextStyle),
    block: Option<usize>,
    number: usize,
}

impl Source {
    fn layout(c: &Canvas, text: &str, width: i32, lines: &mut Vec<Range<usize>>) -> Self {
        let mut out = Source { scale: c.scale, face: appearance().font, ..Default::default() };
        lines.clear();
        let mut src = text.split('\n').peekable();
        let mut start = 0;
        let mut y = 0;
        let mut number = 1;
        while let Some(line) = src.next() {
            let s = line.trim();
            let heading = preview::heading(s);
            let list = preview::list_item(line.trim_start());
            let fence = preview::fence(s);
            let table = src.peek().is_some_and(|next| preview::is_table(s, next));
            let first = lines.len();
            let mut top = y;
            if fence.is_some() || table {
                let font = (13, TextStyle::Mono);
                let mut row = line;
                loop {
                    let w = c.fit_text(font, row, i32::MAX).1;
                    lines.push(start..start + row.len());
                    out.rows.push(Row { area: Area { x: 0, y, w, h: 22 }, font, block: None, number });
                    number += 1;
                    y += 22;
                    start += row.len() + 1;
                    if let Some((ch, ticks)) = fence {
                        if lines.len() > first + 1 && row.trim().len() >= ticks && row.trim().bytes().all(|b| b == ch) {
                            break;
                        }
                    } else if !src.peek().is_some_and(|s| s.contains('|')) {
                        break;
                    }
                    let Some(next) = src.next() else {
                        break;
                    };
                    row = next;
                }
            } else {
                let (font, h) = if let Some((size, _)) = heading {
                    if y > 0 {
                        y += 6;
                    }
                    ((size, TextStyle::Display), size + 8)
                } else if s.is_empty() {
                    ((13, TextStyle::Normal), 15)
                } else {
                    ((15, TextStyle::Normal), 24)
                };
                top = y;
                let end = start + line.len();
                let hanging =
                    list.map_or(0, |(_, body)| c.fit_text(font, &line[..line.len() - body.len()], width / 3).1);
                let mut x = 0;
                loop {
                    let text = &text[start..end];
                    let room = (width - x - 2).max(1);
                    let n = prefix(c, font, text, room, room);
                    let n = n + text[n..].len() - text[n..].trim_start().len();
                    let w = c.fit_text(font, &text[..n], i32::MAX).1;
                    lines.push(start..start + n);
                    out.rows.push(Row { area: Area { x, y, w, h }, font, block: None, number });
                    y += h;
                    start += n;
                    if start == end {
                        break;
                    }
                    x = hanging;
                }
                number += 1;
                start += 1;
            }
            let rows = &mut out.rows[first..];
            let extent = rows.iter().map(|r| r.area.x + r.area.w).max().unwrap_or_default();
            if extent > width + 2 {
                for r in rows {
                    r.area.y += 24;
                    r.block = Some(out.blocks.len());
                }
                y += 24;
                out.blocks.push(Overflow { top: top + 24, bottom: y, max: extent - width + 2, ..Default::default() });
            }
        }
        out.height = y;
        out
    }
}

// Highlight byte ranges on the original line so wrapping never drops syntax
// or changes the offsets used for editing and links.
fn syntax(line: &str, start: usize, style: TextStyle, out: &mut Vec<(Range<usize>, u32)>) {
    out.clear();
    let s = line.trim_start();
    let mut at = line.len() - s.len();
    if style == TextStyle::Mono {
        if preview::fence(s).is_some() {
            out.push((start..start + line.len(), MINT));
        }
        return;
    }
    if s.starts_with('>') {
        out.push((start..start + line.len(), mix(SUB, SERIES[1], 0.24)));
        return;
    }
    if style == TextStyle::Display {
        let end = line.len() - s.trim_start_matches('#').len();
        out.push((start + at..start + end, DIM));
        at = end;
    } else if let Some((_, body)) = preview::list_item(s) {
        let end = line.len() - body.len();
        out.push((start + at..start + end, MINT));
        at = end;
    }
    while let Some(pos) = line[at..].find(['*', '[', '`']) {
        at += pos;
        let rest = &line[at..];
        let (open, close) = if rest.starts_with("[[") {
            ("[[", "]]")
        } else if rest.starts_with("**") {
            ("**", "**")
        } else if rest.starts_with('`') {
            ("`", "`")
        } else if rest.starts_with('[') {
            ("[", "]")
        } else {
            at += 1;
            continue;
        };
        if let Some(len) = rest[open.len()..].find(close) {
            let end = at + open.len() + len + close.len();
            out.push((start + at..start + end, MINT));
            at = end;
        } else {
            at += open.len();
        }
    }
}

impl Editor {
    pub(in crate::notes) fn location(&self) -> (usize, usize) {
        let lead = &self.text[..self.caret];
        (lead.matches('\n').count() + 1, lead.rsplit('\n').next().unwrap().chars().count() + 1)
    }

    pub(in crate::notes) fn pan(&mut self, index: usize, dir: i32) {
        if let Some(block) = self.source.blocks.get_mut(index) {
            block.pan(self.width, dir);
        }
    }

    pub(in crate::notes) fn position(&self) -> Option<(usize, i32)> {
        let i = self.source.rows.partition_point(|r| r.area.y <= self.scroll).saturating_sub(1);
        let at = self.lines.get(i)?.start;
        let start = self.text[..at].rfind('\n').map_or(0, |n| n + 1);
        let first = self.lines.partition_point(|l| l.start < start);
        Some((start, self.scroll - self.source.rows.get(first)?.area.y))
    }

    pub(in crate::notes) fn source(
        &mut self,
        c: &mut Canvas,
        a: Area,
        focus: bool,
        position: Option<(usize, i32)>,
        hits: &mut Vec<(Area, Action)>,
        remote: bool,
    ) {
        if a.w < 40 || a.h <= 0 {
            return;
        }
        if self.lines.is_empty()
            || self.width != a.w
            || self.source.scale != c.scale
            || self.source.face != appearance().font
        {
            self.width = a.w;
            self.source = Source::layout(c, &self.text, a.w, &mut self.lines);
        }
        self.visible.clear();
        let max = (self.source.height + 8 - a.h).max(0);
        let caret = self.row();
        if let Some((at, delta)) = position {
            let index = self.lines.partition_point(|l| l.start <= at).saturating_sub(1);
            self.scroll = self.source.rows[index].area.y + delta;
        } else if self.reveal {
            let row = &self.source.rows[caret];
            let r = row.area;
            self.scroll = self.scroll.clamp(r.y + r.h.min(a.h) - a.h, r.y);
            if let Some(index) = row.block {
                let block = &mut self.source.blocks[index];
                let x = r.x + c.fit_text(row.font, &self.text[self.lines[caret].start..self.caret], i32::MAX).1;
                block.offset = block.offset.clamp(x - a.w + 2, x).min(block.max);
            }
        }
        self.reveal = false;
        self.scroll = self.scroll.clamp(0, max);
        let first = self.source.rows.partition_point(|r| r.area.y + r.area.h <= self.scroll);
        let visible = self.source.rows.iter().enumerate().skip(first).take_while(|(_, r)| r.area.y < self.scroll + a.h);
        let gap = if c.width() <= 1725 { 13 } else { 18 };
        c.set_bounds(Some(Area { x: a.x - 45, w: a.w + 45, ..a }));
        for (i, r) in visible.clone() {
            let y = a.y + r.area.y - self.scroll;
            let active = focus && !self.select_all && caret == i;
            if active {
                c.rect(a.x - 8, y, a.w + 8, r.area.h, mix(BG, MINT, 0.12));
            }
            if i == 0 || self.source.rows[i - 1].number != r.number {
                let n = r.number.to_string();
                let ink = if focus && r.number == self.source.rows[caret].number { MINT } else { mix(BG, WHITE, 0.5) };
                c.text(a.x - gap - c.measure(11, &n), baseline(y, r.area.h, 11), 11, ink, &n, 36);
            }
        }
        c.set_bounds(Some(a));
        let mut spans = Vec::new();
        for (i, r) in visible {
            let Area { x, y, w, h } = r.area;
            let y = a.y + y - self.scroll;
            let x = a.x + x - r.block.map_or(0, |b| self.source.blocks[b].offset);
            let line = &self.lines[i];
            let ink = match r.font.1 {
                TextStyle::Mono => mix(SUB, WHITE, 0.35),
                TextStyle::Display => WHITE,
                _ => mix(SUB, WHITE, 0.6),
            };
            if focus && self.select_all {
                c.rect(x, y, w, h, mix(PANEL, MINT, 0.25));
            }
            let base = baseline(y, h, r.font.0);
            let mut pen = x;
            let mut points = vec![(x, line.start)];
            if i == first || self.source.rows[i - 1].number != r.number {
                let start = self.text[..line.start].rfind('\n').map_or(0, |n| n + 1);
                let full = self.text[start..].split('\n').next().unwrap();
                syntax(full, start, r.font.1, &mut spans);
            }
            let mut at = line.start;
            while at < line.end {
                let idx = spans.partition_point(|(range, _)| range.end <= at);
                let (to, color) = match spans.get(idx) {
                    Some((range, color)) if range.start <= at => (range.end.min(line.end), *color),
                    Some((range, _)) => (range.start.min(line.end), ink),
                    None => (line.end, ink),
                };
                let part = &self.text[at..to];
                at = to;
                let end = c.styled_text(pen, base, r.font, color, part, i32::MAX);
                let start = points.last().unwrap().1;
                let mut px = pen;
                for (j, ch) in part.char_indices() {
                    px += c.fit_text(r.font, ch.encode_utf8(&mut [0; 4]), i32::MAX).1;
                    points.push((px, start + j + ch.len_utf8()));
                }
                if px > pen {
                    for (p, _) in points.iter_mut().rev().take(part.chars().count()) {
                        *p = pen + ((*p - pen) as f32 * (end - pen) as f32 / (px - pen) as f32).round() as i32;
                    }
                }
                pen = end;
            }
            if focus && !self.select_all && caret == i {
                let cx = points.iter().find(|p| p.1 == self.caret).map_or(x, |p| p.0);
                c.rect(cx.min(a.x + a.w - 1), y + 2, 1, h - 4, MINT);
            }
            self.visible.push((y + h / 2, points));
        }
        for (i, block) in self.source.blocks.iter().enumerate() {
            block.controls(c, a, self.scroll, |dir| Action::PanSource(i, dir, remote), hits);
        }
        c.set_clip(None);
        scrollbar(c, Area { w: a.w + 8, ..a }, self.scroll, max);
    }
}

#[test]
fn source_ranges_cover_utf8_once_and_fenced_lines_pan() {
    let c = Canvas::new();
    let src = "- A longer list with café and теплий and /field/first_measurements\n```\n    report(long_name, some_other_argument)\n```";
    let mut lines = vec![];
    let layout = Source::layout(&c, src, 154, &mut lines);
    assert_eq!(lines.iter().map(|r| &src[r.clone()]).collect::<String>(), src.replace('\n', ""));
    assert!(layout.rows[1].area.x > 0);
    assert_eq!(layout.blocks.len(), 1);
    assert!(lines.iter().any(|r| &src[r.clone()] == "    report(long_name, some_other_argument)"));
}

#[test]
fn wrapped_rows_share_numbers_and_columns_count_characters() {
    let c = Canvas::new();
    let mut editor = Editor::new("- Я **a long sentence to wrap** \n\n```\nabc\n```\nКиїв".into());
    let source = Source::layout(&c, &editor.text, 90, &mut editor.lines);
    assert_eq!(source.rows[1].number, 1);
    assert_eq!(source.rows.last().unwrap().number, 6);
    assert_eq!(editor.location(), (6, 5));
}
