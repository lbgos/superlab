use super::*;

pub(super) struct Grid<'a> {
    viewport: Area,
    rooms: Vec<Room<'a>>,
    head: i32,
    row: i32,
    pub height: i32,
}

struct Room<'a> {
    area: Area,
    title: String,
    entities: Vec<&'a Entity>,
    missing: usize,
}

impl<'a> Grid<'a> {
    pub fn new(
        viewport: Area,
        wide: bool,
        gap: i32,
        entities: &'a [Entity],
        query: &str,
        figures: &[energy::Figure],
    ) -> Self {
        let row = if wide { ((viewport.h + 48) / 16 - 27).clamp(32, 42) } else { 36 };
        let head = if wide { 47 } else { 42 };
        let mut rooms = vec![];
        for group in entities.chunk_by(|a, b| a.area() == b.area()) {
            let area = group[0].area();
            let matching = area.to_lowercase().contains(query);
            let filtered: Vec<_> = group
                .iter()
                .filter(|e| area != "Unassigned" || !figures.iter().any(|f| f.entity.entity_id == e.entity_id))
                .filter(|e| {
                    matching
                        || e.name().to_lowercase().contains(query)
                        || e.entity_id.contains(query)
                        || e.state.to_lowercase().contains(query)
                })
                .collect();
            // Large unassigned lists should not occupy one tall, mostly empty screen.
            let size = if area == "Unassigned" { 12 } else { group.len() };
            let parts = filtered.len().div_ceil(size);
            for (i, chunk) in filtered.chunks(size).enumerate() {
                let title = if parts > 1 { format!("{area} · {}/{}", i + 1, parts) } else { area.to_owned() };
                let mut items = chunk.to_vec();
                items.sort_by_key(|e| !e.available());
                let missing = items.iter().filter(|e| !e.available()).count();
                let rules = items.chunk_by(|a, b| kind(a) == kind(b)).count().saturating_sub(1) as i32;
                let h = head + 15 + row * items.len() as i32 + rules * 13;
                rooms.push(Room { area: Area { h, ..viewport }, title, entities: items, missing });
            }
        }
        let cols = ((viewport.w + gap) / (460 + gap)).min(rooms.len() as i32).max(1);
        let mut bottoms = vec![0; cols as usize];
        for room in &mut rooms {
            let (column, bottom) = bottoms.iter_mut().enumerate().min_by_key(|(_, y)| **y).unwrap();
            room.area.x += column as i32 * (viewport.w + gap) / cols;
            room.area.y = *bottom;
            room.area.w = (viewport.w + gap) / cols - gap;
            *bottom += room.area.h + gap;
        }
        let height = (bottoms.into_iter().max().unwrap_or(0) - gap).max(0);
        Self { viewport, rooms, row, head, height }
    }

    pub fn draw(&self, c: &mut Canvas, start: i32, home: &Home, hits: &mut Hits, hints: &mut Hints, now: u64) {
        let viewport = self.viewport;
        if self.rooms.is_empty() {
            let text = if home.query.text.is_empty() { "No entities" } else { "No matching entities" };
            c.text(viewport.x, start + 24, BODY, DIM, text, viewport.w);
            hints.text(Area { y: start, h: 32, w: c.measure(BODY, text), ..viewport }, text, "Home Assistant");
        }
        for room in &self.rooms {
            let a = Area { y: start + room.area.y, ..room.area };
            if visible(a, viewport).is_none() {
                continue;
            }
            panel(c, a, viewport);
            let pad = if a.w < 400 { 10 } else { 17 };
            let head = Area { x: a.x + pad, y: a.y + 1, w: a.w - 2 * pad, h: self.head };
            if let Some(target) = visible(head, viewport) {
                let mid = head.y + head.h / 2;
                let mut end = head.x + head.w;
                let total = room.entities.len();
                let summary = format!(
                    "{total} {} · {} unavailable",
                    if total == 1 { "entity" } else { "entities" },
                    room.missing
                );
                hints.text(target, &room.title, &summary);
                if room.missing > 0 {
                    let text = format!("{} unavailable", room.missing);
                    right(c, end, mid + 4, 12, DIM, &text, 130);
                    end -= c.measure(12, &text);
                    hints.text(Area { x: end, w: head.x + head.w - end, ..target }, text, &room.title);
                    end -= 12;
                }
                let x = c.styled_text(head.x, mid + 5, (15, TextStyle::Display), WHITE, &room.title, end - head.x - 34);
                c.text(x + 9, mid + 4, 12, DIM, &total.to_string(), 32);
                hints.text(
                    Area { x: x + 6, w: 32, ..target },
                    total.to_string(),
                    format!("{} · {summary}", room.title),
                );
                c.rect(head.x, head.y + head.h - 1, head.w, 1, EDGE);
            }
            let mut y = head.y + head.h + 4;
            for (i, group) in room.entities.chunk_by(|a, b| kind(a) == kind(b)).enumerate() {
                if i > 0 {
                    c.rect(head.x, y + 6, head.w, 1, EDGE);
                    y += 13;
                }
                for e in group {
                    let area = Area { x: head.x - 7, y, w: head.w + 14, h: self.row };
                    if let Some(target) = visible(area, viewport) {
                        let content = Area { x: head.x, w: head.w - 30, ..area };
                        let hovered = item(c, home, (hits, hints), e, content, target, now);
                        let button = Area { x: head.x + head.w - 26, y: y + self.row / 2 - 13, w: 26, h: 26 };
                        pinned::button(
                            c,
                            (hits, hints),
                            button,
                            viewport,
                            &e.entity_id,
                            home.pins.contains(&e.entity_id),
                            hovered,
                        );
                    }
                    y += self.row;
                }
            }
        }
    }
}

fn kind(e: &Entity) -> u8 {
    if !e.available() { 2 } else { u8::from(e.control().is_some()) }
}

fn item(
    c: &mut Canvas,
    home: &Home,
    targets: (&mut Hits, &mut Hints),
    e: &Entity,
    a: Area,
    target: Area,
    now: u64,
) -> bool {
    let (hits, hints) = targets;
    let mid = a.y + a.h / 2;
    let base = mid + 5;
    let end = a.x + a.w;
    let id = &e.entity_id;
    let (icon, tone) = symbol(e);
    let enabled = home.live() && e.available() && home.pending.is_none();
    let failed = home.failed.as_ref() == Some(id);
    let name = e.name();
    let reading = e.reading();
    let source = if failed {
        format!("Control failed · {id}")
    } else if !home.live() {
        format!("{} · {id}", home.status())
    } else {
        id.clone()
    };
    hints.text(target, format!("{name} · {reading}"), &source);
    let mut hovered = hit(c, hits, target, Action::Detail(id.clone()));
    let ink = if failed {
        WARN
    } else if e.available() && home.live() && e.is_reading() {
        tone
    } else {
        DIM
    };
    c.icon(if failed { Icon::Warning } else { icon }, a.x + 8, mid, 16, ink);
    let x = a.x + 27;
    let mut stop = end;
    if !e.available() {
        right(c, end, base, 12, DIM, "Unavailable", 100);
        stop -= 86;
        hints.text(Area { x: stop, w: 86, ..target }, &reading, &source);
    } else if let Some(edit) = home.edit.as_ref().filter(|v| &v.id == id) {
        let width = if a.w < 420 { 162 } else { 218 };
        let left = end - width;
        let numeric = edit.choices.is_empty();
        let text = if numeric { format!("{} {}", edit.value, e.unit()) } else { edit.value.clone() };
        c.rect(left, mid + 13, width - 34, 1, MINT);
        for (pos, icon, action) in [
            (left, if numeric { Icon::Minus } else { Icon::Left }, Action::Adjust(-1)),
            (end - 62, if numeric { Icon::Plus } else { Icon::Right }, Action::Adjust(1)),
            (end - 28, Icon::Check, Action::Apply),
        ] {
            c.icon(icon, pos + 14, mid, 16, MINT);
            hovered |= hit(c, hits, Area { x: pos, w: 28, ..target }, action);
        }
        right(c, end - 64, base, BODY, MINT, &text, width - 94);
        hints.text(Area { x: left, w: width, ..target }, text, &source);
        stop = left;
        if a.w >= 510 {
            right(c, left - 10, base, BODY, SUB, &e.reading(), 100);
            stop -= 110;
            hints.text(Area { x: stop, w: 110, ..target }, &reading, &source);
        }
    } else if let Some(action) = e.control() {
        let active = if enabled { MINT } else { DIM };
        let w = match e.domain() {
            "switch" | "light" if matches!(e.state.as_str(), "on" | "off") => {
                let on = e.state == "on";
                right(c, end - 40, mid + 4, 12, if on { active } else { DIM }, &e.reading(), 36);
                c.rounded(end - 30, mid - 8, 30, 17, 8, if on { active } else { mix(PANEL, WHITE, 0.19) });
                c.circle(end - if on { 9 } else { 21 }, mid, 5.5, if on { mix(BG, MINT, 0.15) } else { SUB });
                70
            }
            "select" => {
                let w = (c.measure(12, &e.state) + 36).clamp(106, (a.w / 2).max(106));
                let button = Area { x: end - w, y: mid - 13, w, h: 26 };
                c.rounded(button.x, button.y, w, 26, 6, mix(PANEL, WHITE, 0.055));
                c.outline(button, 6, mix(PANEL, WHITE, 0.15));
                c.text(button.x + 10, mid + 4, 12, if enabled { WHITE } else { DIM }, &e.state, w - 34);
                c.icon(Icon::Down, end - 15, mid, 13, DIM);
                w
            }
            _ => {
                let w = c.measure(BODY, action) + 12;
                right(c, end, base, BODY, active, action, w);
                let max = (a.w / 3).min(174);
                let state = e.reading();
                right(c, end - w - 4, base, BODY, SUB, &state, max);
                stop -= c.measure(BODY, &state).min(max) + 4;
                w
            }
        };
        if enabled {
            let button = Area { x: end - w, y: mid - 13, w, h: 26 };
            if let Some(control) = visible(button, target) {
                hovered |= hit(c, hits, control, Action::Control(id.clone()));
            }
        }
        stop -= w;
        hints.text(Area { x: stop, w: end - stop, ..target }, &reading, &source);
    } else {
        if e.limited {
            right(c, stop, base, 12, WARN, "Limited", 54);
            stop -= 58;
            hints.text(Area { x: stop, w: 58, ..target }, "Limited", format!("Controls unavailable · {id}"));
        }
        let numeric = e.state.parse::<f64>().is_ok_and(f64::is_finite);
        let ink = if e.state == "unknown" { DIM } else { WHITE };
        let text = e.reading();
        let w = (c.measure(14, &text) + 8).clamp(82, (a.w / 2).max(82));
        if numeric {
            let unit = c.measure(12, e.unit()).min(w / 2);
            right(c, stop, base, 12, SUB, e.unit(), unit);
            let edge = stop - unit - if unit > 0 { 4 } else { 0 };
            let style = (14, TextStyle::Strong);
            let (_, len) = c.fit_text(style, &e.state, edge - stop + w);
            c.styled_text(edge - len, base, style, ink, &e.state, len);
        } else {
            right(c, stop, base, BODY, ink, &text, w);
        }
        stop -= w;
        hints.text(Area { x: stop, w, ..target }, &reading, &source);
        let samples = history::samples(&home.samples, id, now);
        if numeric && !samples.is_empty() {
            let w = (a.w * 39 / 100).min(stop - x - 110);
            if w >= 40 {
                let chart = Area { x: stop - w - 10, y: mid - 9, w: w - 4, h: 18 };
                history::trend(c, hints, e, samples, chart, now, if home.live() { tone } else { DIM });
                stop = chart.x;
            }
        }
    }
    hints.text(Area { x, w: c.measure(BODY, &name).min(stop - x - 9), ..target }, &name, &source);
    ellipsis(c, x, base, if e.available() { mix(PANEL, WHITE, 0.88) } else { DIM }, &name, stop - x - 9);
    hovered
}
