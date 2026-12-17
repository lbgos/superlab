mod source;
use crate::{
    paint::*,
    ui::{Area, Effect, Input},
};
use std::ops::Range;

#[derive(Default)]
pub(crate) struct Editor {
    pub text: String,
    caret: usize,
    select_all: bool,
    column: Option<usize>,
    trailing: bool,
    lines: Vec<Range<usize>>,
    visible: Vec<(i32, Vec<(i32, usize)>)>,
    width: i32,
    source: source::Source,
    reveal: bool,
    pub scroll: i32,
}

impl Editor {
    pub fn new(text: String) -> Self {
        Self { caret: text.len(), text, reveal: true, ..Default::default() }
    }

    /// The character dictated text would follow. None when typing replaces everything.
    pub fn before_caret(&self) -> Option<char> {
        if self.select_all { None } else { self.text.get(..self.caret)?.chars().next_back() }
    }

    pub fn document(text: String) -> Self {
        Self { text, ..Default::default() }
    }

    pub(super) fn jump(&mut self, offset: usize) -> usize {
        self.caret = self.text.floor_char_boundary(offset.min(self.text.len()));
        self.caret
    }

    fn row(&self) -> usize {
        let row = self.lines.partition_point(|l| l.start <= self.caret).saturating_sub(1);
        if self.trailing && row > 0 && self.lines[row - 1].end == self.caret { row - 1 } else { row }
    }

    pub fn click(&mut self, x: i32, y: i32) {
        if let Some((_, points)) = self.visible.iter().min_by_key(|(py, _)| py.abs_diff(y))
            && let Some(&(_, at)) = points.iter().min_by_key(|(px, _)| px.abs_diff(x))
            && self.text.is_char_boundary(at)
        {
            self.caret = at;
            self.trailing = points.last().is_some_and(|p| p.1 == at);
            self.select_all = false;
            self.column = None;
            self.reveal = true;
        }
    }

    // All offsets are byte indices on UTF-8 character boundaries.
    pub fn input(&mut self, event: Input, multiline: bool, editable: bool) -> (bool, Vec<Effect>) {
        // A batch of key events can arrive before the next layout pass.
        if multiline && self.lines.is_empty() && matches!(event, Input::Home | Input::End | Input::Up | Input::Down) {
            let mut start = 0;
            for line in self.text.split('\n') {
                self.lines.push(start..start + line.len());
                start += line.len() + 1;
            }
            self.width = 0;
        }
        let selected = self.select_all;
        let before =
            if selected { 0 } else { self.text[..self.caret].char_indices().next_back().map_or(0, |(i, _)| i) };
        let after = if selected {
            self.text.len()
        } else {
            self.caret + self.text[self.caret..].chars().next().map_or(0, char::len_utf8)
        };
        let mut range = if selected { 0..self.text.len() } else { self.caret..self.caret };
        let mut end = matches!(event, Input::End);
        let select = matches!(event, Input::Shortcut('a'));
        let vertical = matches!(event, Input::Up | Input::Down);
        let mut replacement = None;
        match event {
            Input::Shortcut('a') => {
                self.select_all = true;
                self.caret = self.text.len();
            }
            Input::Shortcut('c') if selected => return (false, vec![Effect::Copy(self.text.clone())]),
            Input::Shortcut('x') if selected && editable && !self.text.is_empty() => {
                let text = std::mem::take(&mut self.text);
                *self = Self::default();
                return (true, vec![Effect::Copy(text), Effect::Redraw]);
            }
            Input::Left => self.caret = before,
            Input::Right => self.caret = after,
            Input::Home => self.caret = self.lines.get(self.row()).map_or(0, |l| l.start),
            Input::End => self.caret = self.lines.get(self.row()).map_or(self.text.len(), |l| l.end),
            Input::Up | Input::Down if multiline && !self.lines.is_empty() => {
                let row = self.row();
                let col =
                    *self.column.get_or_insert_with(|| self.text[self.lines[row].start..self.caret].chars().count());
                let target = if matches!(event, Input::Up) {
                    row.saturating_sub(1)
                } else {
                    (row + 1).min(self.lines.len() - 1)
                };
                let line = &self.lines[target];
                self.caret =
                    line.start + self.text[line.clone()].char_indices().nth(col).map_or(line.len(), |(i, _)| i);
                end = self.caret == line.end;
            }
            Input::Text(s) if editable && !s.is_empty() => {
                replacement = Some(if multiline {
                    s.replace("\r\n", "\n").replace('\r', "\n")
                } else {
                    s.replace(['\n', '\r'], " ")
                })
            }
            Input::Tab if multiline && editable => replacement = Some("  ".into()),
            Input::Enter if multiline && editable => replacement = Some("\n".into()),
            Input::Backspace if editable => {
                range.start = before;
                replacement = Some(String::new())
            }
            Input::Delete if editable => {
                range.end = after;
                replacement = Some(String::new())
            }
            _ => return (false, vec![]),
        }
        if !vertical {
            self.column = None
        }
        self.trailing = end;
        if !select {
            self.select_all = false
        }
        self.reveal = true;
        if let Some(s) = replacement {
            self.caret = range.start + s.len();
            self.text.replace_range(range, &s);
            self.lines.clear();
            self.visible.clear();
            return (true, vec![Effect::Redraw]);
        }
        (false, vec![Effect::Redraw])
    }

    fn line(&mut self, c: &mut Canvas, area: Area, range: Range<usize>, size: i32, focus: bool) {
        let Area { x, y, w, h } = area;
        let mid = y + h / 2;
        let text = &self.text[range.clone()];
        let end = c.measure(size, text).min(w);
        if focus && self.select_all {
            c.rect(x, mid - 10, end, 20, mix(PANEL, MINT, 0.25))
        }
        c.text(x, mid + 5, size, WHITE, text, w);
        let mut points = vec![(x, range.start)];
        let mut pen = x;
        for (i, ch) in text.char_indices() {
            pen += c.measure(size, ch.encode_utf8(&mut [0; 4]));
            points.push((pen, range.start + i + ch.len_utf8()));
        }
        // Keep hit-testing aligned with the renderer's fractional glyph advances.
        if pen > x {
            for (px, _) in &mut points {
                *px = x + ((*px - x) as f32 * end as f32 / (pen - x) as f32).round() as i32;
            }
        }
        self.visible.push((mid, points));
        if focus
            && !self.select_all
            && (range.start..=range.end).contains(&self.caret)
            && (self.lines.is_empty() || self.lines[self.row()].start == range.start)
        {
            c.rect(x + c.measure(size, &self.text[range.start..self.caret]).min(w - 1), mid - 9, 1, 18, MINT);
        }
    }

    pub fn field(&mut self, c: &mut Canvas, a: Area, size: i32, focus: bool, hint: &str) {
        self.visible.clear();
        if self.text.is_empty() {
            c.text(a.x, a.y + a.h / 2 + 5, size, DIM, hint, a.w);
        }
        let mut start = self.caret;
        let mut width = 0;
        for (i, ch) in self.text[..self.caret].char_indices().rev() {
            width += c.measure(size, ch.encode_utf8(&mut [0; 4]));
            if width > a.w - 3 {
                break;
            }
            start = i;
        }
        while start < self.caret && c.measure(size, &self.text[start..self.caret]) > a.w - 2 {
            start += self.text[start..].chars().next().unwrap().len_utf8();
        }
        let mut end = self.caret;
        width = c.measure(size, &self.text[start..end]);
        for ch in self.text[self.caret..].chars() {
            width += c.measure(size, ch.encode_utf8(&mut [0; 4]));
            if width > a.w {
                break;
            }
            end += ch.len_utf8();
        }
        self.line(c, a, start..end, size, focus);
    }

    pub fn body(&mut self, c: &mut Canvas, a: Area, focused: bool) {
        const HEIGHT: i32 = 21;
        if self.lines.is_empty() || self.width != a.w {
            self.width = a.w;
            wrap(c, &self.text, a.w, &mut self.lines);
        }
        self.visible.clear();
        let count = (a.h / HEIGHT).max(1);
        let max = (self.lines.len() as i32 - count).max(0) * HEIGHT;
        self.scroll = self.scroll.clamp(0, max);
        if self.reveal {
            let top = self.row() as i32 * HEIGHT;
            self.scroll = self.scroll.clamp(top - (count - 1) * HEIGHT, top);
            self.reveal = false;
        }
        let first = self.scroll / HEIGHT;
        for i in first..first + count {
            let Some(line) = self.lines.get(i as usize) else { break };
            self.line(c, Area { y: a.y + (i - first) * HEIGHT, h: HEIGHT, ..a }, line.clone(), BODY, focused);
        }
        scrollbar(c, a, self.scroll, max);
    }
}

pub(super) fn wrap(c: &Canvas, text: &str, max_width: i32, lines: &mut Vec<Range<usize>>) {
    lines.clear();
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        while start < end {
            let mut n = 0;
            let mut space = 0;
            let mut width = 0;
            for (i, ch) in text[start..end].char_indices() {
                width += c.measure(BODY, ch.encode_utf8(&mut [0; 4]));
                if width > max_width - 3 && n > 0 {
                    break;
                }
                n = i + ch.len_utf8();
                if ch.is_whitespace() {
                    space = n
                }
            }
            if start + n < end && space > 0 {
                n = space
            }
            while c.measure(BODY, &text[start..start + n]) > max_width - 2 {
                let Some((i, _)) = text[start..start + n].char_indices().next_back() else { break };
                if i == 0 {
                    break;
                }
                n = i;
            }
            if start + n == end {
                break;
            }
            lines.push(start..start + n);
            start += n;
        }
        lines.push(start..end);
        start = end + 1;
    }
}

pub(super) fn scrollbar(c: &mut Canvas, a: Area, scroll: i32, max: i32) {
    if max > 0 && a.h > 20 {
        let h = ((a.h as i64 * a.h as i64) / (max + a.h) as i64).max(16) as i32;
        c.rect(a.x + a.w + 4, a.y + ((a.h - h) as i64 * scroll as i64 / max as i64) as i32, 3, h, mix(BG, DIM, 0.5));
    }
}
