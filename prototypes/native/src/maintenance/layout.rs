// Shared layout and keyboard traversal for the two operator screens.
use crate::paint::*;
use crate::ui::{Area, Input};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

pub const RED: u32 = 0xff898f;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn relative(time: u64) -> String {
    let current = now();
    let delta = time.abs_diff(current);
    let amount = match delta {
        0..60 => format!("{delta}s"),
        60..3600 => format!("{}m", delta / 60),
        3600..86400 => format!("{}h", delta / 3600),
        _ => format!("{}d", delta / 86400),
    };
    if time > current { format!("in {amount}") } else { format!("{amount} ago") }
}

pub fn reauth(status: u16, data: &Value) -> bool {
    status == 403 && data["error"] == "re-authentication required"
}

pub fn error(status: u16, data: &Value) -> String {
    if status == 0 {
        "Server unreachable.".into()
    } else if reauth(status, data) {
        "Token confirmation required. Nothing changed.".into()
    } else {
        data["error"].as_str().map(str::to_owned).unwrap_or_else(|| format!("Request failed ({status})."))
    }
}

struct Item<A> {
    id: A,
    bounds: Area,
    hit: Option<Area>,
}

pub struct Controls<A> {
    pub focus: Option<A>,
    items: Vec<Item<A>>,
    pub(super) offset: i32,
    max: i32,
    reveal: bool,
}

impl<A> Default for Controls<A> {
    fn default() -> Self {
        Self { focus: None, items: vec![], offset: 0, max: 0, reveal: false }
    }
}

impl<A: Copy + Eq> Controls<A> {
    pub fn reset(&mut self) {
        self.focus = None;
        self.items.clear();
        self.reveal = false;
    }

    pub fn select(&mut self, action: A) {
        self.focus = Some(action);
        self.reveal = true;
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<A> {
        self.items.iter().find(|i| i.hit.is_some_and(|a| a.contains(x, y))).map(|i| i.id)
    }

    pub fn input(&mut self, event: Input) -> Option<A> {
        match event {
            Input::Scroll(delta) => self.scroll(delta),
            Input::Up => self.scroll(-2 * ROW),
            Input::Down => self.scroll(2 * ROW),
            Input::Home => self.offset = 0,
            Input::End => self.offset = self.max,
            Input::Blur | Input::Escape => self.focus = None,
            Input::Tab if !self.items.is_empty() => {
                let next = self.items.iter().position(|i| Some(i.id) == self.focus).map_or(0, |i| i + 1);
                self.select(self.items[next % self.items.len()].id);
            }
            Input::Enter => {
                return self.focus.filter(|a| self.items.iter().any(|i| &i.id == a && i.hit.is_some()));
            }
            _ => {}
        }
        None
    }

    fn scroll(&mut self, delta: i32) {
        self.offset = self.offset.saturating_add(delta).clamp(0, self.max);
    }

    pub fn draw(&mut self, c: &mut Canvas, area: Area, draw: impl FnMut(&mut Page<A>)) {
        self.draw_on(c, area, BG, draw);
    }

    pub fn draw_on(&mut self, c: &mut Canvas, area: Area, surface: u32, mut draw: impl FnMut(&mut Page<A>)) {
        let mark = c.mark();
        let pad = 16;
        let w = (area.w - pad * 2).max(1);
        for pass in 0..2 {
            self.items.clear();
            let mut page = Page {
                c,
                x: area.x + pad,
                w,
                y: area.y - self.offset,
                small: w < 640,
                top: area.y,
                bottom: area.y + area.h,
                controls: self,
            };
            draw(&mut page);
            let mut jump = None;
            let bottom = page.y;
            self.max = (bottom + self.offset + 12 - area.y - area.h).max(0);
            if self.reveal {
                if let Some(item) = self.items.iter().find(|i| Some(i.id) == self.focus)
                    && item.hit.is_none()
                {
                    // Leave room for the entire focused field, even in a short viewport.
                    let margin = (area.h - item.bounds.h).clamp(0, area.h / 3);
                    jump = Some(item.bounds.y + area.h / 3 - margin);
                }
                self.reveal = false;
            }
            let next = (self.offset + jump.map_or(0, |y| y - area.y - area.h / 3)).clamp(0, self.max);
            if next == self.offset || pass == 1 {
                break;
            }
            self.offset = next;
            c.rewind(mark);
            c.rect(area.x, area.y, area.w, area.h, surface);
        }
        if self.max > 0 {
            let h = ((area.h as f32).powi(2) / (area.h + self.max) as f32) as i32;
            let h = h.max(20).min(area.h);
            let y = area.y + ((area.h - h) as f32 * self.offset as f32 / self.max as f32) as i32;
            c.rect(area.x + area.w - 5, y, 3, h, mix(EDGE, DIM, 0.5));
        }
    }
}

pub struct Page<'a, A> {
    pub c: &'a mut Canvas,
    pub x: i32,
    pub w: i32,
    pub y: i32,
    pub small: bool,
    top: i32,
    bottom: i32,
    controls: &'a mut Controls<A>,
}

pub fn area(x: i32, y: i32, w: i32, h: i32) -> Area {
    Area { x, y, w, h }
}

// Keep arbitrary unbroken paths, hashes and multiline payloads fully readable.
pub fn wrap<'a>(c: &Canvas, value: &'a str, width: i32) -> Vec<&'a str> {
    let mut lines = Vec::new();
    for mut rest in value.split('\n') {
        while !rest.is_empty() {
            let mut end = rest
                .floor_char_boundary((width.max(1) as usize).min(rest.len()))
                .max(rest.chars().next().unwrap().len_utf8());
            if c.measure(BODY, &rest[..end]) > width - 1 {
                let mut lo = 0;
                while lo + 1 < end {
                    let mid = rest.ceil_char_boundary((lo + end) / 2);
                    if mid == end {
                        break;
                    }
                    if c.measure(BODY, &rest[..mid]) < width { lo = mid } else { end = mid }
                }
                end = lo.max(rest.chars().next().unwrap().len_utf8());
                if let Some(i) = rest[..end].rfind(' ') {
                    end = i + 1;
                }
            }
            if end == rest.len() {
                break;
            }
            lines.push(&rest[..end]);
            rest = &rest[end..];
        }
        lines.push(rest);
    }
    lines
}

impl<A: Copy + Eq> Page<'_, A> {
    pub fn text(&mut self, x: i32, y: i32, w: i32, size: i32, ink: u32, label: &str) {
        if y - size >= self.top && y + 4 <= self.bottom && w > 0 {
            self.c.text(x, y, size, ink, label, w);
        }
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, ink: u32) {
        let start = y.max(self.top);
        self.c.rect(x, start, w, (y + h).min(self.bottom) - start, ink);
    }

    /// Paints through the canvas directly, clipped to the scrolling region.
    pub(super) fn clipped(&mut self, paint: impl FnOnce(&mut Canvas)) {
        self.c.set_clip(Some(area(self.x, self.top, self.w, self.bottom - self.top)));
        paint(self.c);
        self.c.set_clip(None);
    }

    pub(super) fn visible(&self, y: i32, h: i32) -> bool {
        y >= self.top && y + h <= self.bottom
    }

    pub fn icon(&mut self, x: i32, y: i32, icon: Icon, ink: u32) {
        if y > self.top && y + 16 <= self.bottom {
            self.c.icon(icon, x + 5, y + 5, 16, ink);
        }
    }

    pub fn rule(&mut self) {
        self.rect(self.x, self.y, self.w, 1, EDGE);
    }

    pub fn lines(&mut self, x: i32, y: i32, w: i32, ink: u32, label: &str) -> i32 {
        let lines = wrap(self.c, label, w);
        for (i, line) in lines.iter().enumerate() {
            self.text(x, y + 14 + i as i32 * 18, w, BODY, ink, line);
        }
        lines.len() as i32 * 18
    }

    pub fn message(&mut self, ink: u32, label: &str) {
        self.y += 5;
        self.y += self.lines(self.x, self.y, self.w, ink, label) + 5;
    }

    pub fn heading(&mut self, title: &str, sub: &str) {
        let offset = self.c.measure(15, title) + 12;
        self.y += 22;
        self.text(self.x, self.y, self.w, 15, WHITE, title);
        if self.c.measure(BODY, sub) > self.w - offset {
            self.y += 4 + self.lines(self.x, self.y + 4, self.w, SUB, sub);
        } else {
            self.text(self.x + offset, self.y, self.w - offset, BODY, SUB, sub);
        }
        self.y += 10;
    }

    pub fn control(&mut self, id: A, a: Area) -> bool {
        let top = a.y.max(self.top);
        let h = (a.y + a.h).min(self.bottom) - top;
        let hit = (h > 0 && (h == a.h || a.h > self.bottom - self.top)).then_some(area(a.x, top, a.w, h));
        self.controls.items.push(Item { id, bounds: a, hit });
        let Some(visible) = hit else { return false };
        let focused = self.controls.focus == Some(id);
        let feedback = self.c.control(visible, 4);
        if focused {
            let ink = mix(BG, MINT, 0.75);
            self.rect(a.x, a.y, a.w, 2, ink);
            self.rect(a.x, a.y + a.h - 2, a.w, 2, ink);
            self.rect(a.x, a.y, 2, a.h, ink);
            self.rect(a.x + a.w - 2, a.y, 2, a.h, ink);
        }
        focused || feedback != Feedback::Idle
    }

    pub fn button(&mut self, a: Area, id: Option<A>, label: &str, ink: u32) {
        let enabled = id.is_some();
        let muted = |color| if enabled { color } else { mix(BG, color, 0.45) };
        if a.y >= self.top && a.y + a.h <= self.bottom && a.w > 8 {
            let fill = if ink == MINT { MINT } else { PANEL };
            let border = if ink == MINT {
                MINT
            } else if ink == RED {
                mix(BG, RED, 0.6)
            } else {
                mix(PANEL, WHITE, 0.20)
            };
            self.c.rounded(a.x, a.y, a.w, a.h, 5, muted(border));
            self.c.rounded(a.x + 1, a.y + 1, a.w - 2, a.h - 2, 4, muted(fill));
        }
        if let Some(id) = id {
            self.control(id, a);
        }
        if a.y >= self.top && a.y + a.h <= self.bottom {
            let dx = ((a.w - self.c.measure(BODY, label)) / 2).max(0);
            self.text(
                a.x + dx,
                baseline(a.y, a.h, BODY),
                a.w - dx,
                BODY,
                if ink == MINT { BG } else { muted(ink) },
                label,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_diff_and_paths_fit_without_losing_utf8_or_blank_lines() {
        let mut c = Canvas::new();
        c.start(1230, 704, 1.375);
        for line in ["café  Привіт   ".repeat(40), "a".repeat(4000), "🧰🚀".repeat(80)] {
            let fragments = wrap(&c, &line, 268);
            assert_eq!(fragments.concat(), line);
            assert!(fragments.iter().all(|s| c.measure(BODY, s) <= 268));
        }
        assert_eq!(wrap(&c, "a\n\n  b\n", 268), ["a", "", "  b", ""]);
    }
}
