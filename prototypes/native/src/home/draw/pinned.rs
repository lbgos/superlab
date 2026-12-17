use super::*;

pub(super) fn button(
    c: &mut Canvas,
    targets: (&mut Hits, &mut Hints),
    a: Area,
    clip: Area,
    id: &str,
    pinned: bool,
    hovered: bool,
) {
    let Some(target) = visible(a, clip) else { return };
    let (hits, hints) = targets;
    let x = a.x + a.w / 2;
    let y = a.y + a.h / 2;
    let hot = hit(c, hits, target, Action::Pin(id.to_owned()));
    if pinned {
        c.rounded(x - 12, y - 12, 24, 24, 6, mix(PANEL, MINT, 0.12));
    }
    if pinned || hovered || hot {
        c.icon(Icon::Pin, x, y, 15, if pinned { MINT } else { SUB });
    }
    hints.text(target, if pinned { "Unpin" } else { "Pin" }, id);
}

pub(super) struct Grid {
    viewport: Area,
    cols: i32,
    gap: i32,
    w: i32,
    h: i32,
    pub height: i32,
}

impl Grid {
    pub fn new(viewport: Area, gap: i32, count: usize) -> Self {
        // Use the fewest columns that still fit the same number of rows.
        let capacity = ((viewport.w + gap) / (360 + gap)).max(1) as usize;
        let rows = count.div_ceil(capacity);
        let cols = count.div_ceil(rows.max(1)).max(1) as i32;
        let w = (viewport.w + gap) / cols - gap;
        let h = if w >= 680 { 178 } else { 238 };
        let height = if rows == 0 { 0 } else { 48 + rows as i32 * (h + gap) - gap };
        Self { viewport, cols, gap, w, h, height }
    }

    pub fn draw(
        &self,
        c: &mut Canvas,
        top: i32,
        home: &Home,
        hits: &mut Hits,
        hints: &mut Hints,
        now: u64,
    ) -> Vec<(Area, usize)> {
        let Self { viewport: a, cols, gap, w, h, .. } = *self;
        let movable = home.pins.len() > 1;
        let mut slots = vec![];
        let end = c.styled_text(a.x, top + 31, (17, TextStyle::Display), WHITE, "Pinned", a.w);
        if movable && end + 154 < a.x + a.w {
            c.text(end + 16, top + 30, 12, DIM, "Drag to reorder", 130);
        }
        for (index, id) in home.pins.iter().enumerate() {
            let x = a.x + index as i32 % cols * (a.w + gap) / cols;
            let y = top + 48 + index as i32 / cols * (h + gap);
            let card = Area { x, y, w, h };
            let Some(target) = visible(card, a) else { continue };
            if movable {
                slots.push((target, index));
            }
            panel(c, card, a);
            hit(c, hits, target, Action::Detail(id.clone()));
            if let Some(e) = home.entity(id) {
                reading(c, hints, card, e, home, now);
            } else {
                hints.text(target, id, "Missing from Home Assistant");
                ellipsis(c, x + 34, y + 34, SUB, id, w - 88);
                c.text(x + 18, y + 84, 18, WARN, "Unavailable", w - 36);
            }
            let source = home.drag.as_ref().is_some_and(|drag| drag.from == index);
            if movable {
                let grip = Area { x: x + 4, y: y + 8, w: 26, h: 42 };
                if let Some(target) = visible(grip, a) {
                    crate::ui::reorder::grip(c, grip.x + 13, grip.y + 21, source);
                    hit(c, hits, target, Action::Drag(index));
                    hints.text(target, "Drag to reorder", id);
                }
            }
            button(c, (hits, hints), Area { x: x + w - 42, y: y + 14, w: 30, h: 30 }, a, id, true, false);
            if source {
                c.outline(card, 10, mix(PANEL, MINT, 0.55));
            } else if let Some(drag) = &home.drag
                && target.contains(drag.cursor.0, drag.cursor.1)
            {
                c.outline(card, 10, MINT);
                if cols == 1 {
                    c.rect(x + 10, if index > drag.from { y + h - 3 } else { y }, w - 20, 3, MINT);
                } else {
                    c.rect(if index > drag.from { x + w - 3 } else { x }, y + 10, 3, h - 20, MINT);
                }
            }
        }
        slots
    }
}

fn reading(c: &mut Canvas, hints: &mut Hints, a: Area, e: &Entity, home: &Home, now: u64) {
    let live = home.live();
    let samples = history::samples(&home.samples, &e.entity_id, now);
    let (icon, color) = symbol(e);
    let tone = if live && e.available() && e.state != "unknown" { color } else { WARN };
    let id = &e.entity_id;
    let name = e.name();
    let wide = a.w >= 680;
    let x = a.x + 16;
    let y = a.y;
    let w = if wide { (a.w * 2 / 5).min(490) - 32 } else { a.w - 32 };
    hints.text(a, format!("{name} · {}", e.reading()), id);
    c.rounded(x + 16, y + 13, 32, 32, 9, mix(PANEL, tone, 0.12));
    c.icon(icon, x + 32, y + 29, 18, tone);
    let label = w - if wide { 58 } else { 91 };
    c.styled_text(x + 58, y + 25, (14, TextStyle::Strong), WHITE, &name, label);
    c.text(x + 58, y + 43, 12, SUB, e.area(), label);
    hints.text(Area { x: x + 58, y: y + 8, w: label, h: 40 }, name, id);

    let numeric = e.state.parse::<f64>().is_ok_and(f64::is_finite);
    let status = if !live {
        home.status().into()
    } else if let Some(last) = samples.last().filter(|_| e.available() && numeric) {
        format!("Updated {}", crate::storage::shared::ago(last.at, true))
    } else {
        String::new()
    };
    let text = if numeric { e.state.clone() } else { e.reading() };
    let unit = if numeric { e.unit() } else { "" };
    let value = Area { x, y: y + 53, w, h: 38 };
    let status_w = c.measure(12, &status);
    let show = c.measure(27, &text) + c.measure(15, unit) + 16 + status_w < w;
    history::value(c, value, &text, unit, 27, if live && e.available() { WHITE } else { WARN });
    hints.text(value, e.reading(), id);
    if show && !status.is_empty() {
        right(c, x + w, y + 80, 12, if live { DIM } else { WARN }, &status, status_w + 1);
        hints.text(Area { x: x + w - status_w, w: status_w, ..value }, status, id);
    }
    let bottom = y + a.h - 55;
    let plot = if wide {
        Area { x: x + w + 36, y: y + 31, w: a.w - w - 108, h: 98 }
    } else {
        Area { x, y: y + 102, w: w - 3, h: 51 }
    };
    if samples.is_empty() {
        let caption = if !numeric {
            id.as_str()
        } else if home.fetching.as_ref() == Some(id) || home.queue.contains(id) {
            "Loading history…"
        } else {
            "No history available"
        };
        let note = Area { y: plot.y, h: plot.h + 15, ..plot };
        c.rounded(note.x, note.y, note.w, note.h, 8, mix(PANEL, tone, 0.055));
        ellipsis(c, note.x + 12, note.y + note.h / 2 + 5, SUB, caption, note.w - 24);
        hints.text(note, caption, id);
        if !numeric {
            let class = if e.class().is_empty() { e.domain() } else { e.class() };
            ellipsis(c, x, bottom + 32, DIM, &display(&class.replace('_', " ")), w);
            return;
        }
    } else {
        for dy in [0, plot.h / 2, plot.h] {
            c.rect(plot.x, plot.y + dy, plot.w, 1, EDGE);
        }
        history::trend(c, hints, e, samples, plot, now, tone);
        let base = plot.y + plot.h + 20;
        c.text(plot.x, base, 11, DIM, "24h ago", 60);
        let count = crate::ui::count(samples.len(), "sample");
        c.text(plot.x + (plot.w - c.measure(11, &count)) / 2, base, 11, DIM, &count, plot.w / 2);
        right(c, plot.x + plot.w, base, 11, DIM, "Now", 34);
    }
    c.rect(x, bottom, w, 1, EDGE);
    for (i, (label, (text, exact))) in
        ["Low", "Average", "High"].into_iter().zip(history::facts(e, samples).into_iter().skip(1)).enumerate()
    {
        let left = x + w * i as i32 / 3;
        let col = w / 3 - 5;
        c.text(left, bottom + 19, 11, DIM, label, col);
        let end = c.styled_text(left, bottom + 39, (14, TextStyle::Strong), WHITE, &text, col);
        if !exact.is_empty() {
            c.text(end + 3, bottom + 39, 11, SUB, e.unit(), left + col - end - 3);
            hints.text(Area { x: left, y: bottom, w: col, h: 54 }, exact, format!("{label} · Last 24 hours"));
        }
    }
}
