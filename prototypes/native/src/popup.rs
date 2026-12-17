//! Shared native dialog frame. Coordinates, including the backdrop, are window-relative.
pub(crate) mod readout;
use crate::{paint::*, ui::Area};

pub const HEAD: i32 = 48;

// T3's dark surfaces. Honor explicit light, background and theme choices.
pub fn tone(dark: u32, fallback: u32) -> u32 {
    use crate::settings::config::{Background, Theme};
    if !light() && appearance().theme == Theme::Obsidian && appearance().canvas == Background::Tinted {
        dark
    } else {
        fallback
    }
}

pub fn surface() -> u32 {
    tone(0x17212b, PANEL)
}

// Cache just the two rounded ends. A full-window coverage mask would evict
// the other shapes and be rasterized again on every keystroke.
fn panel(c: &mut Canvas, a: Area, r: i32, color: u32) {
    let Area { x, y, w, h } = a;
    c.rounded(x, y, w, r * 2, r, color);
    c.rounded(x, y + h - r * 2, w, r * 2, r, color);
    c.rect(x, y + r, w, h - r * 2, color);
}

fn rim() -> u32 {
    tone(0x52677a, mix(PANEL, WHITE, 0.28))
}

pub fn control() -> u32 {
    tone(0x2f3d4b, mix(PANEL, WHITE, 0.08))
}

/// Menus take pointer input without obscuring the rest of the window.
pub fn menu(c: &mut Canvas, frame: Area) {
    c.set_bounds(None);
    c.modal();
    c.behind_popup(false);
    c.floating_panel(frame);
}

/// A modal dialog obscures the page behind it.
pub fn surround(c: &mut Canvas, frame: Area) {
    let Area { x, y, w, h } = frame;
    c.set_clip(None);
    trace!("popup begin {}x{}", w, h);
    c.backdrop(frame);
    trace!("popup surface");
    let edge = rim();
    // Fill only the border, never a second full opaque window.
    c.rounded(x, y, w, 32, 16, edge);
    c.rounded(x, y + h - 32, w, 32, 16, edge);
    c.rect(x, y + 16, 1, h - 32, edge);
    c.rect(x + w - 1, y + 16, 1, h - 32, edge);
    let inner = Area { x: x + 1, y: y + 1, w: w - 2, h: h - 2 };
    panel(c, inner, 15, surface());
}

pub fn button(c: &mut Canvas, area: Area, label: &str, primary: bool) {
    let Area { x, y, w, h } = area;
    c.rounded(x, y, w, h, 6, if primary { MINT } else { control() });
    if !primary {
        c.outline(area, 6, rim());
    }
    c.control(area, 6);
    let font = (13, if primary { TextStyle::Strong } else { TextStyle::Normal });
    let left = x + (w - c.fit_text(font, label, w).1) / 2;
    c.styled_text(left, baseline(y, h, 13), font, if primary { BG } else { WHITE }, label, w);
}

pub struct Popup {
    pub frame: Area,
    pub body: Area,
    pub close: Area,
    window: Area,
}

/// Detail lists flow down each column. Keep a wrapped fact and its control
/// together, and return to a single column when two controls would collide.
pub struct Columns {
    pub width: i32,
    pub pad: i32,
    pub step: i32,
    pub frame: i32,
}

impl Columns {
    pub fn compact(c: &Canvas) -> Self {
        let frame = (c.width() - 24).clamp(1, 612);
        let pad = if frame < 500 { 16 } else { 24 };
        Self { width: frame - 2 * pad, pad, step: 0, frame }
    }

    pub fn new(c: &Canvas, preferred: i32) -> Self {
        let room = (c.width() - if c.width() >= 800 { 80 } else { 16 }).max(1);
        let frame = preferred.max(808).min(room);
        let pad = if frame < 500 { 16 } else { 24 };
        let (width, step) = if frame >= 808 && c.width() >= 1760 {
            let width = (frame - 2 * pad - 40) / 2;
            (width, width + 40)
        } else {
            (frame - 2 * pad, 0)
        };
        Self { width, pad, step, frame }
    }

    pub fn layout(&self, heights: impl ExactSizeIterator<Item = i32>, split: Option<usize>) -> (i32, Vec<Area>) {
        let n = heights.len();
        let split = if self.step == 0 { n } else { split.unwrap_or(n.div_ceil(2)) };
        let mut y = [0, 0];
        let slots = heights
            .enumerate()
            .map(|(i, h)| {
                let col = usize::from(i >= split);
                let area = Area { x: self.pad + col as i32 * self.step, y: y[col], w: self.width, h };
                y[col] += h;
                area
            })
            .collect();
        (y[0].max(y[1]), slots)
    }
}

impl Popup {
    pub fn compact(c: &Canvas, content: i32) -> Self {
        let mut popup = Self::new(c, Columns::compact(c).frame, content + 28);
        popup.body.y += 28;
        popup.body.h = (popup.body.h - 28).max(0);
        popup.close.x -= 10;
        popup.close.y += 14;
        popup
    }

    pub fn draw_compact(&self, c: &mut Canvas, title: &str, action: i32, avatar: impl FnOnce(&mut Canvas, i32, i32)) {
        c.set_clip(None);
        c.backdrop(self.frame);
        panel(c, self.frame, 28, mix(PANEL, MINT, 0.025));
        let left = self.frame.x + 22;
        let mid = self.close.y + 16;
        avatar(c, left, mid);
        c.styled_text(left + 52, mid + 6, (18, TextStyle::Strong), WHITE, title, self.close.x - action - left - 60);
        c.circle(self.close.x + 16, mid, 17., mix(PANEL, MINT, 0.12));
        c.control(self.close, 16);
        c.icon(Icon::Close, self.close.x + 16, mid, 16, SUB);
    }

    pub fn settings(c: &Canvas) -> Self {
        let inset = |length: i32| if length < 700 { 8 } else { length * 7 / 100 };
        Self::center(c, (c.width() - 2 * inset(c.width())).min(1260), (c.height() - 2 * inset(c.height())).min(830))
    }

    pub fn new(c: &Canvas, width: i32, content: i32) -> Self {
        let height = (content + HEAD + 8).min(960).min(c.height() - if c.height() >= 600 { 80 } else { 16 });
        Self::center(c, width, height)
    }

    // Browser navigation must remain available while a site is asking a question.
    pub fn browser(c: &Canvas, area: Area, width: i32, content: i32) -> Self {
        let mut popup = Self::new(c, width, content);
        let dx = (area.x + 12 - popup.frame.x).max(0);
        popup.frame.x += dx;
        popup.body.x += dx;
        popup.close.x += dx;
        popup
    }

    fn center(c: &Canvas, w: i32, h: i32) -> Self {
        let window = Area { x: 0, y: 0, w: c.width(), h: c.height() };
        let w = w.min(window.w - 16).max(1);
        let h = h.max(1);
        let x = (window.w - w) / 2;
        let y = (window.h - h) / 2;
        let frame = Area { x, y, w, h };
        let body = Area { x: x + 1, y: y + HEAD, w: w - 2, h: (h - HEAD - 8).max(0) };
        let close = Area { x: x + w - 38, y: y + 8, w: 32, h: 32 };
        Self { frame, body, close, window }
    }

    pub fn dialog(c: &Canvas, content: i32) -> Self {
        Self::new(c, (c.width() - 24).min(500), content + 52)
    }

    pub fn footer(&self, c: &mut Canvas, accept: &str) -> [Area; 2] {
        let Area { x, y, w, h } = self.frame;
        c.rect(x + 1, y + h - 60, w - 2, 1, tone(0x354552, EDGE));
        let width = c.fit_text((13, TextStyle::Strong), accept, w).1 + 26;
        let ok = Area { x: x + w - 22 - width, y: y + h - 45, w: width, h: 31 };
        let cancel = Area { x: ok.x - 78, w: 68, ..ok };
        button(c, cancel, "Cancel", false);
        button(c, ok, accept, true);
        [cancel, ok]
    }

    pub fn dismiss(&self) -> [Area; 5] {
        let Area { x, y, w, h } = self.frame;
        [
            self.close,
            Area { h: y, ..self.window },
            Area { y: y + h, h: self.window.h - y - h, ..self.window },
            Area { x: 0, y, w: x, h },
            Area { x: x + w, y, w: self.window.w - x - w, h },
        ]
    }

    pub fn draw(&self, c: &mut Canvas, parent: &str, title: &str, nav: i32, action: i32) {
        let Area { x, y, w, h } = self.frame;
        surround(c, self.frame);
        let edge = rim();
        let inner = Area { x: x + 1, y: y + 1, w: w - 2, h: h - 2 };
        if nav > 0 {
            let color = tone(0x1e2d3b, mix(PANEL, WHITE, 0.045));
            panel(c, Area { w: nav - 1, ..inner }, 15, color);
            c.rect(x + nav - 16, y + 1, 16, h - 2, color);
            c.rect(x + nav, y + 1, 1, h - 2, edge);
        }
        c.rect(x + nav + 1, y + HEAD - 1, w - nav - 2, 1, edge);
        let mut lead = x + nav + 20;
        let end = self.close.x - action - 6;
        let base = baseline(y, HEAD, 14);
        if !parent.is_empty()
            && end - lead > 180
            && c.measure(14, parent) + c.fit_text((14, TextStyle::Strong), title, i32::MAX).1 + 34 <= end - lead
        {
            lead = c.text(lead, base, 14, SUB, parent, end - lead) + 12;
            lead = c.text(lead, base, 14, SUB, "/", 12) + 12;
        }
        c.styled_text(lead, base, (14, TextStyle::Strong), WHITE, title, end - lead);
        c.control(self.close, 8);
        c.icon(Icon::Close, self.close.x + 16, y + HEAD / 2, 16, SUB);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menus_capture_input_without_changing_pixels_outside_the_shadow() {
        let mut c = Canvas::new();
        let frame = Area { x: 78, y: 46, w: 184, h: 72 };
        for _ in 0..2 {
            c.start(360, 180, 1.);
            for x in (0..360).step_by(2) {
                c.rect(x, 0, 1, 180, WHITE);
            }
            let before = c.frame.clone();
            c.control(Area { x: 0, y: 0, w: 40, h: 28 }, 4);
            c.behind_popup(true);
            menu(&mut c, frame);
            c.control(frame, 5);
            for (i, pixel) in c.frame.pixels().iter().enumerate() {
                if !(72..268).contains(&(i % 360)) || !(42..126).contains(&(i / 360)) {
                    assert_eq!(*pixel, before.pixels()[i]);
                }
            }
            assert_ne!(c.frame.pixel(90, 60), before.pixel(90, 60));
            assert_ne!(c.frame.pixel(90, 120), before.pixel(90, 120));
            c.hover(Some((12, 12)));
            assert!(!c.hot());
            c.hover(Some((90, 60)));
            assert!(c.hot());
        }
    }

    #[test]
    fn frame_is_centered_and_only_backdrop_and_close_dismiss() {
        let mut c = Canvas::new();
        for (w, h, scale) in [(3440, 1440, 1.333), (1720, 1440, 1.333), (1920, 1080, 1.), (340, 280, 1.)] {
            c.start(w, h, scale);
            let p = Popup::settings(&c);
            if w >= 1920 {
                let cols = Columns::new(&c, 560);
                assert_eq!(cols.frame, 808);
                assert_eq!((cols.width, cols.step), (360, 400));
            }
            if w >= 1720 {
                assert_eq!(p.frame.w, 1260.min(c.width() - 2 * (c.width() * 7 / 100)));
                assert_eq!(p.frame.h, 830.min(c.height() - 2 * (c.height() * 7 / 100)));
            }
            let a = p.frame;
            assert!((c.width() - 2 * a.x - a.w).abs() <= 1 && (c.height() - 2 * a.y - a.h).abs() <= 1);
            for x in [0, a.x - 1, a.x, a.x + a.w / 2, a.x + a.w - 1, a.x + a.w, c.width() - 1, p.close.x] {
                for y in [0, a.y - 1, a.y, a.y + a.h / 2, a.y + a.h - 1, a.y + a.h, c.height() - 1, p.close.y] {
                    assert_eq!(
                        p.dismiss().iter().any(|r| r.contains(x, y)),
                        !a.contains(x, y) || p.close.contains(x, y)
                    );
                }
            }
        }
    }
}
