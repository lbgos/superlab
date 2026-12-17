use crate::{paint::*, settings::config::Face, ui::Area};
use std::rc::Rc;

mod inline;
mod table;
#[cfg(test)]
mod tests;
pub(crate) mod wrap;

use inline::{Run, inline};
use wrap::Overflow;

pub(crate) enum Link<'a> {
    Wiki(&'a str),
    Href(&'a str),
}

type Resolver<'a> = dyn Fn(Link<'_>) -> Option<String> + 'a;

#[derive(Clone, Copy)]
enum Style {
    Body,
    Date,
    Marker,
    Quote,
    Completed,
    Heading(i32),
    Header,
    Cell,
    Fence,
}

impl Style {
    fn font(self, run: &Run) -> (i32, TextStyle) {
        if run.code || matches!(self, Self::Fence | Self::Date) {
            return (13, TextStyle::Mono);
        }
        let size = match self {
            Self::Heading(size) => size,
            Self::Header => 13,
            Self::Cell => 14,
            _ => 15,
        };
        let style = if matches!(self, Self::Heading(_)) {
            TextStyle::Display
        } else if run.strong || matches!(self, Self::Header) {
            TextStyle::Strong
        } else if run.emphasis {
            TextStyle::Emphasis
        } else {
            TextStyle::Normal
        };
        (size, style)
    }

    fn height(self) -> i32 {
        match self {
            Self::Heading(size) => size + 8,
            Self::Header | Self::Fence | Self::Date => 20,
            Self::Cell => 22,
            _ => 24,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Align {
    #[default]
    Left,
    Center,
    Right,
}

enum Paint {
    Rule,
    Quote,
    Panel,
    Task(bool),
    Text { value: String, font: (i32, TextStyle), style: Style, code: bool, link: Option<Rc<str>> },
}

struct Piece {
    area: Area,
    paint: Paint,
}

pub(super) struct Layout {
    width: i32,
    scale: f32,
    face: Face,
    height: i32,
    pieces: Vec<Piece>,
    overflows: Vec<Overflow>,
    anchors: Vec<Anchor>,
}

struct Anchor {
    byte: usize,
    top: i32,
    piece: usize,
    table: Option<table::Frame>,
}

impl Layout {
    pub(super) fn position(&self, scroll: i32) -> (usize, i32) {
        let index = self.anchors.partition_point(|a| a.top <= scroll).saturating_sub(1);
        self.anchors.get(index).map_or((0, 0), |a| (a.byte, scroll - a.top))
    }

    fn rule(&mut self, y: i32) {
        self.pieces.push(Piece { area: Area { x: 0, y, w: self.width, h: 1 }, paint: Paint::Rule });
    }

    fn align(&mut self, first: usize, free: i32, align: Align) {
        if align == Align::Left {
            return;
        }
        let delta = if align == Align::Right { free } else { free / 2 };
        for p in &mut self.pieces[first..] {
            p.area.x += delta;
        }
    }

    fn flow(&mut self, c: &Canvas, area: Area, style: Style, align: Align, runs: Vec<Run>) -> i32 {
        let h = style.height();
        let (mut x, mut y) = (area.x, area.y);
        let measure = if matches!(style, Style::Heading(_)) && runs.len() == 1 {
            balanced_width(c, style.font(&runs[0]), runs[0].text, area.w)
        } else {
            area.w
        };
        let right = area.x + measure;
        let mut first = self.pieces.len();
        let mut previous_code = false;
        let mut runs = runs.into_iter().peekable();
        while let Some(run) = runs.next() {
            let font = style.font(&run);
            let pad = if run.code { 5 } else { 0 };
            let mut rest = run.text;
            if previous_code && run.code {
                x += 4;
            }
            previous_code = run.code;
            // Keep closing punctuation attached to a styled span.
            let suffix = runs
                .peek()
                .and_then(|next| {
                    let n = next.text.chars().take_while(|ch| ",.;:!?)]".contains(*ch)).count();
                    (n > 0).then(|| c.fit_text(style.font(next), &next.text[..n], i32::MAX).1)
                })
                .unwrap_or(0);
            while !rest.is_empty() {
                if x == area.x {
                    rest = rest.trim_start();
                    if rest.is_empty() {
                        break;
                    }
                }
                let reserve =
                    if suffix > 0 && c.fit_text(font, rest, right - x - pad * 2).0 == rest.len() { suffix } else { 0 };
                let room = right - x - pad * 2 - reserve;
                let measure = measure - pad * 2 - reserve;
                let n = if run.code && x != area.x && c.fit_text(font, rest, room).0 < rest.len() {
                    0
                } else {
                    wrap::prefix(c, font, rest, room, measure)
                };
                if n > 0 {
                    let fragment = &rest[..n];
                    let w = c.fit_text(font, fragment, i32::MAX).1 + pad * 2;
                    self.pieces.push(Piece {
                        area: Area { x, y, w, h },
                        paint: Paint::Text {
                            value: fragment.into(),
                            font,
                            style,
                            code: run.code,
                            link: run.link.clone(),
                        },
                    });
                    x += w;
                    rest = rest[n..].trim_start();
                }
                if !rest.is_empty() {
                    self.align(first, (right - x).max(0), align);
                    first = self.pieces.len();
                    x = area.x;
                    y += h;
                }
            }
        }
        self.align(first, (right - x).max(0), align);
        y + h
    }

    // Only intrinsically wide blocks get a local horizontal viewport.
    fn overflow(&mut self, first: usize, top: i32, bottom: i32) -> i32 {
        let pieces = &mut self.pieces[first..];
        let extent = pieces.iter().map(|p| p.area.x + p.area.w).max().unwrap_or_default();
        if extent <= self.width {
            return bottom;
        }
        for p in pieces {
            p.area.y += 24;
        }
        self.overflows.push(Overflow {
            top: top + 24,
            bottom: bottom + 24,
            max: extent - self.width,
            ..Default::default()
        });
        bottom + 24
    }

    pub(crate) fn new(c: &Canvas, text: &str, width: i32, resolve: &Resolver<'_>) -> Self {
        let mut out = Self {
            width,
            scale: c.scale,
            face: appearance().font,
            height: 0,
            pieces: vec![],
            overflows: vec![],
            anchors: vec![],
        };
        let mut lines = text.lines().peekable();
        let mut y = 0;
        let mut gap = 0;
        while let Some(line) = lines.next() {
            let s = line.trim();
            if s.is_empty() {
                gap = gap.max(16);
                continue;
            }
            let heading = heading(s);
            let fence = fence(s);
            let table = lines.peek().and_then(|next| table::header(s, next));
            let list = list_item(s);
            if y > 0 {
                y += if heading.is_some() {
                    if width < 560 { 18 } else { 24 }
                } else if fence.is_some() || table.is_some() || s.starts_with('>') {
                    gap.max(12)
                } else if list.is_some() {
                    gap.max(3)
                } else {
                    gap
                };
            }
            out.anchors.push(Anchor {
                byte: line.as_ptr() as usize - text.as_ptr() as usize,
                top: y,
                piece: out.pieces.len(),
                table: None,
            });
            gap = 0;
            let mut area = Area { x: 0, y, w: width, h: 0 };
            let first = out.pieces.len();
            if let Some((fence, ticks)) = fence {
                out.pieces.push(Piece { area, paint: Paint::Panel });
                y += 12;
                for src in lines.by_ref() {
                    let trimmed = src.trim();
                    if trimmed.len() >= ticks && trimmed.bytes().all(|b| b == fence) {
                        break;
                    }
                    let literal = src.replace('\t', "    ");
                    let font = (13, TextStyle::Mono);
                    let w = c.fit_text(font, &literal, i32::MAX).1;
                    let h = Style::Fence.height();
                    if literal.is_empty() {
                        y += h;
                        continue;
                    }
                    out.pieces.push(Piece {
                        area: Area { x: 14, y, w, h },
                        paint: Paint::Text { value: literal, font, style: Style::Fence, code: false, link: None },
                    });
                    y += h;
                }
                y += 12;
                out.pieces[first].area.h = y - area.y;
                y = out.overflow(first, area.y, y);
                gap = 16;
                continue;
            }
            if let Some(header) = table {
                lines.next();
                y = out.table(c, resolve, y, header, &mut lines);
                gap = 16;
                continue;
            }
            if matches!(s, "---" | "***" | "___") {
                out.rule(y + 8);
                y += 17;
                continue;
            }
            let mut content = s;
            let mut style = Style::Body;
            if let Some((size, body)) = heading {
                style = Style::Heading(size);
                content = body;
                if let Some((date, title)) = dated(body) {
                    area.y =
                        out.flow(c, area, Style::Date, Align::Left, vec![Run { text: date, ..Default::default() }]) + 4;
                    content = title;
                }
                gap = 12;
            } else if let Some(body) = s.strip_prefix('>') {
                content = body.trim_start();
                style = Style::Quote;
                area.x = 16;
                gap = 12;
            } else if let Some((marker, body)) = list {
                let indent = indent(line, width);
                let marker_w = c.measure(15, marker);
                let marker_area = Area { x: indent, y, w: marker_w, h: 24 };
                match marker {
                    "[x]" | "[ ]" => out
                        .pieces
                        .push(Piece { area: Area { w: 14, ..marker_area }, paint: Paint::Task(marker == "[x]") }),
                    _ => {
                        out.flow(
                            c,
                            marker_area,
                            Style::Marker,
                            Align::Left,
                            vec![Run { text: marker, ..Run::default() }],
                        );
                    }
                }
                area.x = indent + if marker.starts_with('[') { 24 } else { 20.max(marker_w + 7) };
                content = body;
                if marker == "[x]" {
                    style = Style::Completed;
                }
                gap = if marker.starts_with('[') {
                    3
                } else if indent > 0 {
                    4
                } else {
                    10
                };
            }
            area.w = (width - area.x).max(1);
            let mut runs = inline(resolve, content);
            if matches!(style, Style::Body)
                && let Some(first) = runs.first_mut()
                && !first.code
                && first.link.is_none()
                && let Some((key, value)) = first.text.split_once(": ")
                && key.len() <= 22
                && key.starts_with(char::is_alphabetic)
                && key.chars().all(|ch| ch.is_alphanumeric() || ch == ' ')
            {
                let label = &first.text[..key.len() + 1];
                first.text = &first.text[first.text.len() - value.len() - 1..];
                runs.insert(0, Run { text: label, strong: true, ..Default::default() });
            }
            y = out.flow(c, area, style, Align::Left, runs);
            if matches!(style, Style::Quote) {
                out.pieces.push(Piece { area: Area { x: 0, y: area.y, w: 2, h: y - area.y }, paint: Paint::Quote });
            }
            y = out.overflow(first, area.y, y);
        }
        out.height = y;
        out
    }
}

// Use the shortest measure that keeps the same number of heading lines.
// This avoids stranding the last word of a long title at narrow widths.
fn balanced_width(c: &Canvas, font: (i32, TextStyle), text: &str, width: i32) -> i32 {
    if text.len() > 512 || c.fit_text(font, text, width).0 == text.len() {
        return width;
    }
    let lines = |w| {
        let mut rest = text;
        let mut count = 0;
        while !rest.is_empty() && count < 7 {
            let n = wrap::prefix(c, font, rest, w, w);
            if c.fit_text(font, &rest[..n], w).0 < n {
                return 7;
            }
            rest = rest[n..].trim_start();
            count += 1;
        }
        count
    };
    let count = lines(width);
    if count >= 7 {
        return width;
    }
    let (mut min, mut max) = (width / 2, width);
    while min < max {
        let mid = (min + max) / 2;
        if lines(mid) > count {
            min = mid + 1;
        } else {
            max = mid;
        }
    }
    max
}

pub(crate) fn plain_line(text: &str) -> String {
    let mut code = false;
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix('>').unwrap_or(line).trim_start();
        if line.is_empty() {
            continue;
        }
        if fence(line).is_some() {
            code = !code;
            continue;
        }
        if code {
            return line.to_owned();
        }
        if matches!(line, "---" | "***" | "___") {
            continue;
        }
        let body = list_item(line).map_or(line, |(_, body)| body);
        let body = heading(body).map_or(body, |(_, body)| body);
        return inline(&|_| None, body).into_iter().map(|run| run.text).collect();
    }
    String::new()
}

#[test]
fn plain_line_keeps_the_first_visible_text_without_markdown() {
    assert_eq!(plain_line("\n> ## Done **today**\n> next line"), "Done today");
    assert_eq!(plain_line("- [x] [Report](https://example.org) for `team_notes`"), "Report for team_notes");
    assert_eq!(plain_line("```rust\na_b * c\n```"), "a_b * c");
    assert_eq!(plain_line("#123 and C#"), "#123 and C#");
}

pub(super) fn heading(s: &str) -> Option<(i32, &str)> {
    let level = s.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&level) || !s[level..].starts_with(char::is_whitespace) {
        return None;
    }
    let content = s[level..].trim_start();
    let stripped = content.trim_end_matches('#');
    let content = if stripped.ends_with(char::is_whitespace) { stripped.trim_end() } else { content };
    let size = match level {
        1 => 26,
        2 => 19,
        _ => 18,
    };
    Some((size, content))
}

fn dated(body: &str) -> Option<(&str, &str)> {
    let date = body.get(..10)?;
    if !date.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() }) {
        return None;
    }
    let title = body[10..].strip_prefix(char::is_whitespace)?.trim_start();
    let title = ["— ", "– ", "- "].iter().find_map(|sep| title.strip_prefix(sep)).unwrap_or(title).trim_start();
    (!title.is_empty()).then_some((date, title))
}

pub(super) fn fence(s: &str) -> Option<(u8, usize)> {
    let ch = *s.as_bytes().first()?;
    let ticks = s.bytes().take_while(|&b| b == ch).count();
    (matches!(ch, b'`' | b'~') && ticks >= 3 && (ch != b'`' || !s[ticks..].contains('`'))).then_some((ch, ticks))
}

pub(super) fn indent(line: &str, width: i32) -> i32 {
    let spaces: i32 = line.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum();
    (spaces / 2 * 20).min(width / 3)
}

pub(super) fn list_item(s: &str) -> Option<(&str, &str)> {
    let (marker, body) =
        if let Some(body) = s.strip_prefix(['-', '*', '+']).and_then(|s| s.strip_prefix(char::is_whitespace)) {
            ("•", body.trim_start())
        } else {
            let n = s.bytes().take_while(u8::is_ascii_digit).count();
            if !(1..=9).contains(&n) {
                return None;
            }
            let body = s[n..].strip_prefix(['.', ')'])?.strip_prefix(char::is_whitespace)?;
            (&s[..n + 1], body.trim_start())
        };
    if let Some(task @ ("[ ]" | "[x]" | "[X]")) = body.get(..3)
        && (body.len() == 3 || body[3..].starts_with(char::is_whitespace))
    {
        return Some((if task == "[ ]" { "[ ]" } else { "[x]" }, body[3..].trim_start()));
    }
    Some((marker, body))
}

pub(crate) struct TextRun<'a> {
    pub index: usize,
    pub value: &'a str,
    pub area: Area,
    pub font: (i32, TextStyle),
}

impl Piece {
    fn draw<A>(
        &self,
        c: &mut Canvas,
        viewport: Area,
        (offset, scroll): (i32, i32),
        hits: &mut Vec<(Area, A)>,
        link_action: &impl Fn(String) -> A,
        draw: impl FnOnce(&mut Canvas, Area, i32, u32),
    ) {
        let Area { x, y, w, h } = self.area;
        let offset = if matches!(self.paint, Paint::Rule | Paint::Panel) { 0 } else { offset };
        let (x, y) = (viewport.x + x - offset, viewport.y + y - scroll);
        let left = x.max(viewport.x);
        let right = (x + w).min(viewport.x + viewport.w);
        let top = y.max(viewport.y);
        let bottom = (y + h).min(viewport.y + viewport.h);
        if right <= left || bottom <= top {
            return;
        }
        match &self.paint {
            Paint::Rule => c.rect(x, y, w, h, EDGE),
            Paint::Quote => c.rect(x, y, w, h, SERIES[1]),
            Paint::Task(done) => {
                let y = y + 5;
                if *done {
                    c.rounded(x, y, 14, 14, 3, MINT);
                    c.icon(Icon::Check, x + 7, y + 7, 16, BG);
                } else {
                    c.outline(Area { x: x + 1, y: y + 1, w: 12, h: 12 }, 2, DIM);
                }
            }
            Paint::Panel => {
                // Bound shape rasterization even for very long code blocks.
                let start = y.max(top - 6);
                let area = Area { x: x + 1, y: start + 1, w: w - 2, h: (y + h).min(bottom + 6) - start - 2 };
                c.rounded(area.x, area.y, area.w, area.h, 8, PANEL);
                c.outline(area, 8, EDGE);
            }
            Paint::Text { font, style, code, link, .. } => {
                let pad = if *code { 5 } else { 0 };
                if *code {
                    c.rounded(x, y + (h - 20) / 2, w, 20, 3, mix(BG, SERIES[1], 0.09))
                }
                let color = if let Some(url) = link {
                    let hit = Area { x: left, y: top, w: right - left, h: bottom - top };
                    c.control(hit, 3);
                    hits.push((hit, link_action(url.to_string())));
                    MINT
                } else if *code {
                    SERIES[4]
                } else if matches!(style, Style::Fence) {
                    mix(SUB, WHITE, 0.65)
                } else if font.1 == TextStyle::Strong || matches!(style, Style::Heading(_)) {
                    WHITE
                } else {
                    match style {
                        Style::Date | Style::Marker => MINT,
                        Style::Quote => SUB,
                        Style::Completed => DIM,
                        _ => mix(SUB, WHITE, 0.6),
                    }
                };
                draw(
                    c,
                    Area { x: x + pad, y, w: w - pad * 2, h },
                    baseline(y, h, if *code { 15 } else { font.0 }),
                    color,
                );
            }
        }
    }
}

impl Layout {
    pub(crate) fn fits(&self, c: &Canvas, width: i32) -> bool {
        self.width == width && self.scale == c.scale && self.face == appearance().font
    }

    pub(crate) fn height(&self) -> i32 {
        self.height
    }

    pub(crate) fn scroll_at(&self, (at, delta): (usize, i32)) -> i32 {
        let index = self.anchors.partition_point(|a| a.byte <= at).saturating_sub(1);
        self.anchors.get(index).map_or(0, |a| a.top + delta)
    }

    pub(crate) fn draw<A>(
        &self,
        c: &mut Canvas,
        a: Area,
        scroll: i32,
        hits: &mut Vec<(Area, A)>,
        link: impl Fn(String) -> A,
        pan: impl Fn(usize, i32) -> A,
    ) {
        self.draw_with(c, a, scroll, hits, (link, pan), |c, run, base, ink| {
            c.styled_text(run.area.x, base, run.font, ink, run.value, run.area.w);
        });
    }

    pub(crate) fn runs(&self) -> impl Iterator<Item = TextRun<'_>> {
        self.pieces.iter().enumerate().filter_map(|(index, piece)| {
            let Paint::Text { value, font, code, .. } = &piece.paint else { return None };
            let pad = if *code { 5 } else { 0 };
            let area = Area { x: piece.area.x + pad, w: piece.area.w - 2 * pad, ..piece.area };
            Some(TextRun { index, value, area, font: *font })
        })
    }

    pub(crate) fn draw_with<A>(
        &self,
        c: &mut Canvas,
        a: Area,
        scroll: i32,
        hits: &mut Vec<(Area, A)>,
        (link, pan): (impl Fn(String) -> A, impl Fn(usize, i32) -> A),
        mut draw: impl FnMut(&mut Canvas, TextRun<'_>, i32, u32),
    ) {
        c.set_clip(Some(a));
        // Rows within one table can overlap vertically. Cull at block boundaries.
        let first = self.anchors.partition_point(|b| b.top <= scroll).saturating_sub(1);
        let start = self.anchors.get(first).map_or(0, |b| b.piece);
        let end = self.anchors[first..].iter().find(|b| b.top >= scroll + a.h).map_or(self.pieces.len(), |b| b.piece);
        for block in self.anchors[first..].iter().take_while(|b| b.top < scroll + a.h) {
            if let Some(frame) = &block.table {
                frame.draw(c, a, scroll);
            }
        }
        let mut overflow = self.overflows.iter().peekable();
        for (i, piece) in self.pieces[start..end].iter().enumerate() {
            while overflow.peek().is_some_and(|t| piece.area.y >= t.bottom) {
                overflow.next();
            }
            let mut dx = 0;
            if let Some(block) = overflow.peek().filter(|t| piece.area.y >= t.top) {
                dx = block.offset;
                if !block.pages.is_empty() && !matches!(piece.paint, Paint::Rule) {
                    let page = block.pages.partition_point(|p| p.start < dx);
                    if !block.pages[page].contains(&piece.area.x) {
                        continue;
                    }
                }
            }
            piece.draw(c, a, (dx, scroll), hits, &link, |c, area, base, ink| {
                if let Paint::Text { value, font, .. } = &piece.paint {
                    draw(c, TextRun { index: start + i, value, area, font: *font }, base, ink);
                }
            });
        }
        for (index, t) in self.overflows.iter().enumerate() {
            t.controls(c, a, scroll, |dir| pan(index, dir), hits);
        }
        c.set_clip(None);
    }
}

pub(super) fn is_table(line: &str, next: &str) -> bool {
    table::header(line, next).is_some()
}
