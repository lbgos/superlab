use super::Area;
use crate::paint::{Canvas, DIM, MINT};
use std::time::{Duration, Instant};

struct Drag {
    id: String,
    start: i32,
    position: (i32, i32),
    moved: bool,
    next: Option<Instant>,
}

/// Drag geometry follows the painted list, including offscreen rows. IDs,
/// rather than list offsets, survive live refreshes and changes in row height.
#[derive(Default)]
pub(crate) struct Reorder {
    rows: Vec<(String, Area)>,
    drag: Option<Drag>,
}

impl Reorder {
    pub fn clear_rows(&mut self) {
        self.rows.clear();
    }

    pub fn row(&mut self, id: &str, area: Area) {
        self.rows.push((id.to_owned(), area));
    }

    pub fn begin(&mut self, id: String, y: i32) {
        self.drag = Some(Drag { id, start: y, position: (0, y), moved: false, next: None });
    }

    pub fn active(&self) -> bool {
        self.drag.is_some()
    }

    pub fn moved(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.moved)
    }

    pub fn source(&self, id: &str) -> bool {
        self.drag.as_ref().is_some_and(|d| d.id == id)
    }

    pub fn cancel(&mut self) {
        self.drag = None;
    }

    pub fn hover(&mut self, x: i32, y: i32) {
        if let Some(d) = &mut self.drag {
            d.position = (x, y);
            d.moved |= d.start.abs_diff(y) >= 5;
        }
    }

    // Scrolling is input, so it works even with animations turned off.
    pub fn scroll(&mut self, body: Area, scroll: &mut i32, max: i32) {
        let Some(d) = self.drag.as_mut().filter(|d| d.moved) else { return };
        let (x, y) = d.position;
        let edge = (body.h / 4).clamp(0, 32);
        let step = if !body.contains(x, y) {
            0
        } else if y < body.y + edge && *scroll > 0 {
            -10
        } else if y >= body.y + body.h - edge && *scroll < max {
            10
        } else {
            0
        };
        if step == 0 {
            d.next = None;
        } else if d.next.is_none() {
            *scroll = (*scroll + step).clamp(0, max);
            d.next = Some(Instant::now() + Duration::from_millis(16));
        }
    }

    pub fn deadline(&mut self, now: Instant, redraw: &mut bool) -> Option<Instant> {
        let d = self.drag.as_mut()?;
        if d.next.is_some_and(|due| due <= now) {
            d.next = None;
            *redraw = true;
        }
        d.next
    }

    fn target(&self, body: Area) -> Option<(usize, usize)> {
        let d = self.drag.as_ref().filter(|d| d.moved)?;
        let (x, y) = d.position;
        if !body.contains(x, y) {
            return None;
        }
        let from = self.rows.iter().position(|(id, _)| *id == d.id)?;
        let to = self.rows.iter().position(|(_, area)| y < area.y + area.h).unwrap_or(self.rows.len() - 1);
        (from != to).then_some((from, to))
    }

    pub fn marker(&self, c: &mut Canvas, body: Area) {
        if let Some((from, to)) = self.target(body) {
            let row = self.rows[to].1;
            let y = row.y + if to > from { row.h } else { 0 };
            let y = y.clamp(body.y, body.y + (body.h - 2).max(0));
            c.rect(body.x, y, body.w, 2, MINT);
        }
    }

    pub fn finish_list(&mut self, x: i32, y: i32, body: Area) -> Option<Vec<String>> {
        let order: Vec<_> = self.rows.iter().map(|(id, _)| id.clone()).collect();
        self.finish(x, y, body, &order)
    }

    pub fn finish(&mut self, x: i32, y: i32, body: Area, order: &[String]) -> Option<Vec<String>> {
        self.hover(x, y);
        let target = self.target(body);
        self.cancel();
        let (from, to) = target?;
        // Swap only visible neighbours, leaving filtered-out items in their original slots.
        let mut ids = order.to_vec();
        let mut at = from;
        while at != to {
            let next = if at < to { at + 1 } else { at - 1 };
            let slot = |row: usize| order.iter().position(|id| *id == self.rows[row].0);
            ids.swap(slot(at)?, slot(next)?);
            at = next;
        }
        Some(ids)
    }
}

pub(crate) fn grip(c: &mut Canvas, x: i32, y: i32, active: bool) {
    for dx in [-2, 2] {
        for dy in [-4, 0, 4] {
            c.circle(x + dx, y + dy, 1.2, if active { MINT } else { DIM });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: Area = Area { x: 5, y: 50, w: 100, h: 300 };

    fn rows() -> Reorder {
        let mut drag = Reorder::default();
        for (id, y, h) in [("a", 55, 92), ("b", 147, 70), ("c", 217, 115)] {
            drag.row(id, Area { y, h, ..BODY });
        }
        drag
    }

    #[test]
    fn reorders_both_ways_without_moving_hidden_items() {
        let mut drag = rows();
        let order = ["a", "hidden", "b", "c"].map(String::from);
        drag.begin("a".into(), 75);
        assert_eq!(drag.finish(30, 340, BODY, &order).unwrap(), ["b", "hidden", "c", "a"]);
        drag.begin("c".into(), 230);
        assert_eq!(drag.finish(30, 50, BODY, &order).unwrap(), ["c", "hidden", "a", "b"]);
    }

    #[test]
    fn ignores_clicks_outside_drops_and_vanished_sources() {
        let mut drag = rows();
        for (x, y) in [(44, 82), (44, 102), (0, 180), (50, 352)] {
            drag.begin("a".into(), 80);
            assert!(drag.finish_list(x, y, BODY).is_none());
            assert!(!drag.active());
        }
        drag.begin("missing".into(), 80);
        assert!(drag.finish_list(44, 150, BODY).is_none());
    }

    #[test]
    fn edge_scroll_is_bounded_and_stops_on_cancel() {
        let mut drag = rows();
        let mut offset = 1;
        drag.begin("b".into(), 175);
        drag.hover(20, 52);
        drag.scroll(BODY, &mut offset, 90);
        assert_eq!(offset, 0);
        let mut redraw = false;
        drag.deadline(Instant::now() + Duration::from_secs(1), &mut redraw);
        assert!(redraw);
        drag.hover(20, 348);
        drag.scroll(BODY, &mut offset, 90);
        assert!(offset > 0);
        drag.cancel();
        assert!(drag.deadline(Instant::now(), &mut redraw).is_none());
    }
}
