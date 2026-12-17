//! Native, non-modal readouts and a one-action menu that snapshots the
//! clipboard text at button-down, even if the underlying data refreshes.
use crate::{
    paint::*,
    ui::{Area, Effect},
};

#[derive(Clone, PartialEq)]
pub struct Tip {
    pub text: String,
    pub source: String,
}

impl Tip {
    pub fn new(text: impl Into<String>, source: impl Into<String>) -> Self {
        Self { text: text.into(), source: source.into() }
    }
}

#[derive(PartialEq)]
pub struct Marker {
    // A guide can follow the pointer through missing history. The dot
    // always stays at the position of an actual observation.
    pub guide: i32,
    pub x: i32,
    pub y: i32,
    pub plot: Area,
    pub tone: u32,
}

#[derive(PartialEq)]
pub struct Readout {
    pub tip: Tip,
    pub area: Area,
    pub marker: Option<Marker>,
}

fn place(c: &Canvas, at: (i32, i32), w: i32, h: i32, gap: i32) -> Area {
    let axis = |pos: i32, size: i32, limit: i32| {
        let next = if pos + gap + size + 4 <= limit { pos + gap } else { pos - gap - size };
        next.clamp(4, (limit - size - 4).max(4))
    };
    Area { x: axis(at.0, w, c.width()), y: axis(at.1, h, c.height()), w, h }
}

impl Readout {
    pub fn draw(&self, c: &mut Canvas, cursor: (i32, i32)) {
        let anchor = if let Some(m) = &self.marker {
            let Area { y, h, .. } = m.plot;
            c.save_readout(Area { x: m.x - 7, y: y - 7, w: 15, h: h + 14 });
            if m.guide != m.x {
                c.save_readout(Area { x: m.guide - 1, y, w: 3, h });
            }
            c.rect(m.guide, y, 1, h, mix(PANEL, WHITE, 0.6));
            if (y..=y + h).contains(&m.y) {
                c.circle(m.x, m.y, 5., PANEL);
                c.circle(m.x, m.y, 3.5, m.tone);
            }
            (m.guide, y + h / 2)
        } else {
            cursor
        };
        let width = (c.width() - 32).clamp(1, 480);
        let mut lines = vec![];
        let mut w = 0;
        for (s, size, ink) in [(&self.tip.text, 13, WHITE), (&self.tip.source, 12, SUB)] {
            let mut rest = s.as_str();
            while !rest.is_empty() && (lines.len() as i32 + 1) * 18 + 24 <= c.height() {
                let (mut n, _) = c.fit_text((size, TextStyle::Normal), rest, width);
                if n == 0 {
                    break;
                }
                if n < rest.len()
                    && let Some(i) = rest[..n].rfind(' ')
                    && i > 0
                {
                    n = i;
                }
                w = w.max(c.measure(size, &rest[..n]));
                lines.push((&rest[..n], size, ink));
                rest = rest[n..].trim_start();
            }
        }
        if lines.is_empty() {
            return;
        }
        let frame = place(c, anchor, w + 22, lines.len() as i32 * 18 + 14, 14);
        c.readout_panel(frame);
        for (i, (line, size, ink)) in lines.into_iter().enumerate() {
            c.text(frame.x + 11, baseline(frame.y + 7 + i as i32 * 18, 18, size), size, ink, line, w + 1);
        }
    }
}

pub struct CopyMenu {
    anchor: (i32, i32),
    copy: String,
    button: Option<Area>,
}

impl CopyMenu {
    pub fn new(x: i32, y: i32, copy: String) -> Self {
        Self { anchor: (x, y), copy, button: None }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.button.is_some_and(|a| a.contains(x, y))
    }
    pub fn accept(self) -> Vec<Effect> {
        vec![Effect::Copy(self.copy), Effect::Redraw]
    }
    pub fn draw(&mut self, c: &mut Canvas) {
        let frame = place(c, self.anchor, 148, ROW + 12, 0);
        super::menu(c, frame);
        let a = Area { x: frame.x + 6, y: frame.y + 6, w: frame.w - 12, h: ROW };
        self.button = Some(a);
        c.control(a, 5);
        let base = baseline(a.y, a.h, BODY);
        c.text(a.x + 8, base, BODY, WHITE, "Copy", 64);
        c.text(a.x + a.w - 53, base, 12, SUB, "Ctrl+C", 51);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn fractional_readout_damage_restores_the_frame_without_trails() {
        let mut c = Canvas::new();
        c.start(720, 480, 1.3333);
        let mut buf = vec![0; 720 * 480];
        c.compose(&mut buf, 0, false, Instant::now());
        let clean = buf.clone();
        let row = Area { x: 14, y: 12, w: 460, h: 58 };
        for x in [120, 130, 460] {
            c.begin_readout(Some(row));
            let marker = Marker { guide: x, x, y: 30, plot: row, tone: MINT };
            Readout { tip: Tip::new("12:00:01 · 42.031 %", "Sensor"), area: row, marker: Some(marker) }
                .draw(&mut c, (x, 30));
            assert!(c.compose(&mut buf, 1, true, Instant::now()).is_some());
            let mut expected = clean.clone();
            c.copy_to(&mut expected);
            assert!(expected == buf);
        }
        c.begin_readout(None);
        assert!(c.compose(&mut buf, 1, true, Instant::now()).is_some());
        assert!(clean == buf);
        let frame = place(&c, (c.width() - 1, c.height() - 1), 200, 64, 14);
        assert!(frame.x >= 0 && frame.y >= 0 && frame.x + frame.w <= c.width() && frame.y + frame.h <= c.height());
    }
}
