use super::{Action, Browser, Chrome, ICONS, elide, rect};
use crate::{browser::sidebar::Pin, paint::*, ui::Area};

/// A pin belongs to the browser, not a space. Keep its own scroll position
/// independent of the pages and the tab list below.
#[derive(Default)]
pub(super) struct Grid {
    area: Option<Area>,
    scroll: i32,
    pitch: i32,
    last: Option<(Option<usize>, usize, i32)>,
}

impl Grid {
    pub(super) fn scroll(&mut self, y: i32, delta: i32) -> bool {
        let Some(a) = self.area.filter(|a| y >= a.y && y < a.y + a.h) else { return false };
        let step = (a.h / 2).max(self.pitch);
        self.scroll = self.scroll.saturating_add(delta.clamp(-step, step));
        true
    }
}

impl Chrome {
    pub(super) fn pin_grid(
        &mut self,
        c: &mut Canvas,
        browser: &Browser,
        pins: &[Pin<'_>],
        active: Option<usize>,
        area: Area,
    ) -> i32 {
        self.grid.area = None;
        if pins.is_empty() {
            self.grid.scroll = 0;
            self.grid.last = None;
            return 0;
        }
        let columns = ((area.w - 8 + 21) / 42).max(1) as usize;
        let rows = pins.len().div_ceil(columns) as i32;
        let pitch = ((area.w - 8) / columns as i32).min(area.h.max(26));
        let slots = rows.min((area.h / pitch).clamp(1, 4));
        let height = slots * pitch;
        let focus = if let Some(Action::Pin(url, id)) = &mut self.focus {
            pins.iter().position(|pin| pin.url == url.as_str()).inspect(|&index| *id = pins[index].id)
        } else {
            None
        };
        let current = (active, columns, slots);
        let changed = self.grid.last.replace(current) != Some(current);
        if let Some(index) = focus.or(active.filter(|_| changed)) {
            let row = (index / columns) as i32;
            self.grid.scroll = self.grid.scroll.clamp((row + 1 - slots) * pitch, row * pitch);
        }
        let limit = (rows - slots) * pitch;
        self.grid.scroll = self.grid.scroll.clamp(0, limit);
        let first = (self.grid.scroll / pitch) as usize;
        if limit > 0 {
            self.grid.area = Some(Area { h: height, ..area });
            self.grid.pitch = pitch;
            let thumb = (height * slots / rows).max(8);
            let y = area.y + (height - thumb) * self.grid.scroll / limit;
            c.rounded(area.w - 4, y, 3, thumb, 1, mix(EDGE, DIM, 0.55));
        }
        let edge = |i: i32| 6 + (area.w - 8) * i / columns as i32;
        for (i, pin) in pins.iter().enumerate().skip(first * columns).take(slots as usize * columns) {
            let y = area.y + (i / columns - first) as i32 * pitch;
            let col = (i % columns) as i32;
            let x = edge(col);
            let tile = rect(x, y + 2, edge(col + 1) - x - 4, pitch - 4);
            let selected = active == Some(i);
            let color = if selected { mix(PANEL, MINT, 0.16) } else { mix(PANEL, WHITE, 0.09) };
            c.rounded(x, tile.y, tile.w, tile.h, 7, color);
            let hover = self.control(c, tile, Action::Pin(pin.url.into(), pin.id));
            if selected {
                c.outline(tile, 7, MINT);
            }
            browser.favicon(c, pin.url, pin.title, x + tile.w / 2, y + pitch / 2, 20);
            if hover != Feedback::Idle {
                self.tip = Some((y, pin.title.into()));
            }
        }
        height
    }

    pub(super) fn space_selector(&mut self, c: &mut Canvas, browser: &Browser, row: Area) {
        let spaces = browser.spaces();
        let name = spaces.iter().find(|(id, _)| id == browser.active_space()).map_or("Home", |(_, n)| n.as_str());
        let mid = row.y + row.h / 2;
        let hover = self.control(c, row, Action::Spaces);
        let folded = row.w + 12 == ICONS;
        let mut clipped = folded;
        if folded {
            c.icon(Icon::Layers, 22, mid, 16, SUB);
        } else {
            c.sky(10, mid - 6, 44);
            clipped = elide(c, 62, mid + 4, 13, WHITE, name, row.w - 84);
            c.icon(Icon::Down, row.x + row.w - 13, mid, 15, SUB);
        }
        if clipped && hover != Feedback::Idle {
            self.tip = Some((row.y, format!("Space · {name}")));
        }
    }
}
