mod hints;
mod history;
mod pinned;
pub(super) use hints::Hints;
mod room;
use super::*;
use crate::{
    paint::*,
    shell::header,
    storage::shared::{ellipsis, right},
};

type Hits = Vec<(Area, Action)>;

fn hit(c: &mut Canvas, hits: &mut Hits, a: Area, action: Action) -> bool {
    let radius = match action {
        Action::Detail(_) if a.h > 48 => 10,
        Action::Detail(_) | Action::Search => 7,
        _ => 5,
    };
    hits.push((a, action));
    c.control(a, radius.min(a.h / 2)) != Feedback::Idle
}

fn visible(a: Area, viewport: Area) -> Option<Area> {
    let y = a.y.max(viewport.y);
    let h = (a.y + a.h).min(viewport.y + viewport.h) - y;
    (h > 0).then_some(Area { y, h, ..a })
}

// Keep the cached rounded shapes small even for areas with hundreds of entities.
fn panel(c: &mut Canvas, a: Area, viewport: Area) {
    let Area { x, y, w, h } = a;
    for top in [y, y + h - 20] {
        c.rounded(x, top, w, 20, 10, EDGE);
        c.rounded(x + 1, top + 1, w - 2, 18, 9, PANEL);
    }
    if let Some(mid) = visible(Area { y: y + 10, h: h - 20, ..a }, viewport) {
        c.rect(x, mid.y, w, mid.h, EDGE);
        c.rect(x + 1, mid.y, w - 2, mid.h, PANEL);
    }
}

pub(super) fn symbol(e: &Entity) -> (Icon, u32) {
    match e.domain() {
        "light" => (Icon::Bulb, MINT),
        "switch" => (Icon::Toggle, MINT),
        "number" | "select" => (Icon::Sliders, MINT),
        "climate" => (Icon::Thermometer, MINT),
        "scene" | "button" => (Icon::Play, MINT),
        _ => match (e.class(), e.unit()) {
            ("battery", _) => (Icon::Battery, MINT),
            ("temperature", _) | (_, "°C" | "°F") => (Icon::Thermometer, MINT),
            ("humidity" | "moisture" | "water", _) => (Icon::Drop, SERIES[4]),
            ("illuminance", _) | (_, "lx" | "klx") => (Icon::Sun, SERIES[5]),
            ("power" | "energy" | "voltage" | "current", _) | (_, "W" | "kW" | "kWh" | "Wh") => {
                (Icon::Power, SERIES[2])
            }
            ("carbon_dioxide" | "wind_speed" | "pm25" | "pm10" | "aqi", _) | (_, "ppm" | "µg/m³") => {
                (Icon::Air, SERIES[1])
            }
            ("connectivity", _) => (Icon::Network, SERIES[4]),
            _ => (Icon::Activity, SERIES[1]),
        },
    }
}

fn strip(home: &mut Home, hints: &mut Hints, c: &mut Canvas, page: Area, pad: i32) -> Area {
    let h = header::strip(c, page);
    let mid = page.y + h / 2;
    let x = if page.x == 0 { 50 } else { page.x + pad };
    let end = page.x + page.w - pad;
    let title = c.styled_text(x, mid + 7, (19, TextStyle::Display), WHITE, "Home", 65);
    let header = |x, w| Area { x, y: mid - 14, w, h: 28 };
    hints.text(header(x, title - x), "Home", "Home Assistant");
    let narrow = page.w < 570;
    let tone = if home.live() {
        MINT
    } else if home.outage_since().is_some() {
        WARN
    } else {
        DIM
    };
    let mut reason = home.reason();
    let mut status = home.status().to_owned();
    if let Some(since) = home.outage_since() {
        let age = header::now().saturating_sub(since);
        if age < 60 {
            status.push_str(&format!(" · {age}s"));
        } else {
            status.push_str(&format!(" · {}m", age / 60));
        }
    }
    let refresh = Area { x: end - 22, y: mid - 14, w: 28, h: 28 };
    c.icon(Icon::Reload, end - 8, mid, 16, SUB);
    hit(c, &mut home.hits, refresh, Action::Refresh);
    hints.text(refresh, "Refresh", "Home Assistant");
    let mut left = end - 32;
    if page.w > 650 && home.checked != 0 {
        left -= c.measure(12, "00:00:00");
        c.text(left, mid + 4, 12, DIM, &crate::forge::clock(home.checked), 66);
        hints.text(header(left, end - 32 - left), crate::forge::clock(home.checked), "Last checked · Home Assistant");
        left -= 14;
    }
    if let Some(outage) = home.snapshot.as_ref().and_then(|s| s.outage.as_ref())
        && home.connection == Connection::Verified
    {
        let detailed = format!("{} · {}", status, outage.reason);
        if left - title > c.measure(12, &detailed) + 220 {
            status = detailed;
            reason = "Showing cached readings · Controls disabled".into();
        }
    }
    let status_end = left;
    let width = c.measure(12, &status);
    if left - title > width + 144 {
        left -= width;
        c.text(left, mid + 4, 12, tone, &status, width);
        left -= 10;
    }
    c.dot(left, mid, tone);
    hints.text(header(left - 9, status_end - left + 16), status, reason);
    left -= 20;
    let w = (left - title - 12).clamp(44, 234);
    let field = Area { x: left - w, y: mid - 14, w, h: 29 };
    c.rounded(field.x, field.y, w, field.h, 7, PANEL);
    c.outline(field, 7, if home.searching { MINT } else { EDGE });
    hit(c, &mut home.hits, field, Action::Search);
    c.icon(Icon::Search, field.x + 17, mid, 15, DIM);
    let clear = !home.query.text.is_empty();
    let text = Area { x: field.x + 34, w: w - if clear { 60 } else { 40 }, ..field };
    home.query.field(c, text, 12, home.searching, "Search entities");
    if clear {
        hints.text(text, &home.query.text, "Entity search");
        hints.text(Area { x: left - 26, w: 26, ..field }, "Clear search", "");
        c.icon(Icon::Close, left - 13, mid, 13, SUB);
        hit(c, &mut home.hits, Area { x: left - 26, w: 26, ..field }, Action::Clear);
    }
    if let Some(s) = &home.snapshot
        && !narrow
    {
        let count = s.entities.chunk_by(|a, b| a.area() == b.area()).filter(|g| g[0].area() != "Unassigned").count();
        let areas = crate::ui::count(count, "area");
        let missing = s.entities.iter().filter(|e| !e.available()).count();
        let status = format!(
            "{} {} · {missing} unavailable",
            s.entities.len() - missing,
            if home.live() { "live" } else { "cached" }
        );
        if title + 54 + c.measure(BODY, &areas) < field.x {
            c.rect(title + 17, mid - 13, 1, 26, EDGE);
            let end = c.text(title + 35, mid + 5, BODY, SUB, &areas, 110) + 18;
            hints.text(header(title + 35, end - title - 45), areas, "Home Assistant");
            if end + c.measure(BODY, &status) + 12 < field.x {
                hints.text(header(end, c.measure(BODY, &status)), &status, "Home Assistant entities");
                c.text(end, mid + 5, BODY, DIM, &status, field.x - end);
            }
        }
    }
    Area { x: page.x + pad, y: page.y + h, w: page.w - pad * 2, h: page.h - h }
}

fn metric(c: &mut Canvas, hints: &mut Hints, f: &energy::Figure, a: Area, samples: &[Sample], home: &Home, now: u64) {
    let live = home.live();
    let e = f.entity;
    hints.text(a, format!("{} · {}", e.name(), e.reading()), &e.entity_id);
    let a = Area { w: a.w - 24, ..a };
    let (icon, tone) = f.icon();
    let wide = a.w >= 430;
    let pad = if wide { 20 } else { 14 };
    let x = a.x + pad;
    let mid = a.y + a.h / 2;
    let size = if wide { 25 } else { 23 };
    let ink = if live && e.available() { tone } else { WARN };
    let (caption, exact) = if live { f.caption(samples) } else { (home.status().to_owned(), None) };
    let (value, unit) = if !e.available() || e.state == "unknown" { ("—", "") } else { (e.state.as_str(), e.unit()) };
    let mut width = a.w - 2 * pad;
    if !samples.is_empty() && a.w >= 216 {
        let start = (a.w * if wide { 42 } else { 51 } / 100)
            .max((c.measure(size, value) + c.measure(15, unit) + pad + 14).min(a.w - 92));
        width = start - pad - 8;
        let height = if wide { 48 } else { 32 };
        let chart = Area { x: a.x + start, y: mid - height / 2 - 8, w: a.w - start - pad, h: height };
        history::trend(c, hints, e, samples, chart, now, ink);
        let base = chart.y + height + 18;
        c.text(chart.x, base, 10, DIM, "24h ago", 50);
        hints.text(
            Area { x: chart.x, y: base - 11, w: 46, h: 15 },
            crate::forge::clock(now.saturating_sub(86400)),
            "24h ago",
        );
        hints.text(Area { x: chart.x + chart.w - 28, y: base - 11, w: 28, h: 15 }, crate::forge::clock(now), "Now");
        right(c, chart.x + chart.w, base, 10, DIM, "Now", 32);
    }
    let column = |y, h| Area { x, y, w: width, h };
    hints.text(column(mid - 42, 25), e.name(), &e.entity_id);
    hints.text(column(mid - 17, 34), e.reading(), &e.entity_id);
    hints.text(column(mid + 17, 26), exact.as_deref().unwrap_or(&caption), &e.entity_id);
    c.icon(icon, x + 8, mid - 28, 18, ink);
    let style = (if wide { 13 } else { 12 }, TextStyle::Strong);
    let room = width - 22;
    let label = if c.fit_text(style, &f.label, room).0 < f.label.len() { f.short_label() } else { &f.label };
    let (count, _) = c.fit_text(style, label, room);
    if count < label.len() {
        let end = c.styled_text(x + 24, mid - 24, style, WHITE, label, room - 14);
        c.text(end, mid - 24, 12, WHITE, "…", 14);
    } else {
        c.styled_text(x + 24, mid - 24, style, WHITE, label, room);
    }
    history::value(c, Area { x, y: mid - 17, w: width, h: 34 }, value, unit, size, if live { WHITE } else { WARN });
    c.text(x, mid + 32, 12, if icon == Icon::Battery { ink } else { SUB }, &caption, width);
}

pub(super) fn page(home: &mut Home, c: &mut Canvas, page: Area, hints: &mut Hints) {
    home.hits.clear();
    home.slots.clear();
    let wide = page.w >= 1900;
    let pad = if wide {
        24
    } else if page.w >= 600 {
        18
    } else {
        12
    };
    let a = strip(home, hints, c, page, pad);
    hints.clip(a);
    if home.snapshot.is_none() {
        return;
    }
    let now = header::now();
    let status = (home.live(), home.status());
    overview(home, c, hints, a, now, wide);
    if let Some(id) = &home.detail
        && let Some(e) = home.snapshot.as_ref().and_then(|s| s.entities.iter().find(|e| &e.entity_id == id))
    {
        history::detail(
            c,
            (&mut home.hits, hints),
            &mut home.detail_page,
            e,
            history::samples(&home.samples, id, now),
            status,
            now,
        );
    }
}

fn overview(home: &mut Home, c: &mut Canvas, hints: &mut Hints, a: Area, now: u64, wide: bool) {
    let s = home.snapshot.as_ref().unwrap();
    let live = home.live();
    let query = home.query.text.trim().to_lowercase();
    let mut figures =
        if query.is_empty() { energy::figures(s, home.highlights.as_deref().unwrap_or_default()) } else { vec![] };
    let flow = if live && a.w >= 620 { energy::flow(&figures) } else { None };
    figures.retain(|f| !home.pins.contains(&f.entity.entity_id));
    let cols = (a.w / 260).max(1).min(figures.len().max(1) as i32);
    let rows = (figures.len() as i32 + cols - 1) / cols;
    let height = if wide {
        130
    } else if a.w < 500 {
        94
    } else {
        117
    };
    let gap = if wide { 16 } else { 12 };
    let section = if wide { 53 } else { 47 };
    let pins = pinned::Grid::new(a, gap, if query.is_empty() { home.pins.len() } else { 0 });
    let grid = room::Grid::new(a, wide, gap, &s.entities, &query, &figures);
    let top = if wide { 20 } else { 16 };
    let metrics = pins.height + if rows > 0 { section } else { 0 };
    let start = metrics + rows * height + if flow.is_some() { 32 } else { 0 };
    let show_rooms = grid.height > 0 || figures.is_empty();
    let full = start + if show_rooms { section + grid.height } else { 0 } + top;
    home.scroll = home.scroll.min((full - a.h).max(0));
    let y = a.y - home.scroll;
    c.set_clip(Some(a));
    if pins.height > 0 {
        let mut hits = std::mem::take(&mut home.hits);
        home.slots = pins.draw(c, y, home, &mut hits, hints, now);
        home.hits = hits;
    }
    if rows > 0 {
        let mid = y + pins.height + section / 2 + 2;
        c.styled_text(a.x, mid + 6, (17, TextStyle::Display), WHITE, "Highlights", a.w);
        let bar = Area { y: y + metrics, h: rows * height, ..a };
        panel(c, bar, a);
        for (i, f) in figures.iter().enumerate() {
            let col = i as i32 % cols;
            let row = i as i32 / cols;
            let count = cols.min(figures.len() as i32 - row * cols);
            let x = a.x + a.w * col / count;
            let slot = Area { x, y: bar.y + row * height, w: a.x + a.w * (col + 1) / count - x, h: height };
            let Some(target) = visible(slot, a) else { continue };
            if col > 0 {
                c.rect(slot.x, slot.y + 14, 1, height - 28, mix(PANEL, WHITE, 0.13));
            }
            if row > 0 {
                c.rect(slot.x + 14, slot.y, slot.w - 28, 1, EDGE);
            }
            let id = &f.entity.entity_id;
            let hovered = hit(c, &mut home.hits, target, Action::Detail(id.clone()));
            metric(c, hints, f, slot, history::samples(&home.samples, id, now), home, now);
            let button = Area { x: slot.x + slot.w - 34, y: slot.y + slot.h / 2 - 42, w: 28, h: 28 };
            pinned::button(c, (&mut home.hits, hints), button, a, id, false, hovered);
        }
    }
    if let Some((from, to)) = flow {
        let text = format!("{}    →    {}", from.join("    +    "), to.join("    +    "));
        ellipsis(c, a.x, y + start - 8, SUB, &text, a.w);
        hints.text(
            Area { y: y + start - 30, h: 32, w: c.measure(BODY, &text).min(a.w), ..a },
            text,
            "Home Assistant · Power flow",
        );
    }
    if show_rooms {
        let mid = y + start + section / 2 + 2;
        c.styled_text(
            a.x,
            mid + 6,
            (17, TextStyle::Display),
            WHITE,
            if query.is_empty() { "Rooms" } else { "Results" },
            120,
        );
        hints.text(
            Area { y: mid - 14, h: 28, w: 80, ..a },
            if query.is_empty() { "Rooms" } else { "Results" },
            "Home Assistant",
        );
        hints.text(
            Area { x: a.x + a.w - 92, y: mid - 14, w: 92, h: 28 },
            "24h history",
            "Hover a chart to inspect a sample",
        );
        c.icon(Icon::Activity, a.x + a.w - 80, mid, 14, DIM);
        right(c, a.x + a.w, mid + 4, 12, DIM, "24h history", 75);
        let mut hits = std::mem::take(&mut home.hits);
        grid.draw(c, y + start + section, home, &mut hits, hints, now);
        home.hits = hits;
    }
    c.set_clip(None);
    scrollbar(c, a, home.scroll, full);
}

fn scrollbar(c: &mut Canvas, a: Area, scroll: i32, full: i32) {
    if full > a.h {
        let thumb = (a.h * a.h / full).max(24);
        let offset = i64::from(scroll) * i64::from(a.h - thumb) / i64::from(full - a.h);
        c.rect(c.width() - 5, a.y + offset as i32, 3, thumb, EDGE);
    }
}

pub(super) struct Menu {
    x: i32,
    y: i32,
    copy: crate::popup::readout::CopyMenu,
    id: Option<String>,
    rows: Option<Area>,
}

impl Menu {
    pub(super) fn new(x: i32, y: i32, copy: String, id: Option<String>) -> Self {
        let copy = crate::popup::readout::CopyMenu::new(x, y, copy);
        Self { x, y, copy, id, rows: None }
    }

    pub(super) fn contains(&self, x: i32, y: i32) -> bool {
        self.copy.contains(x, y) || self.rows.is_some_and(|a| a.contains(x, y))
    }

    pub(super) fn copy_at(&self, x: i32, y: i32) -> bool {
        self.copy.contains(x, y) || self.rows.is_some_and(|a| a.contains(x, y) && y < a.y + ROW)
    }

    pub(super) fn pin_at(self, x: i32, y: i32) -> Option<String> {
        self.id.filter(|_| self.rows.is_some_and(|a| a.contains(x, y) && y >= a.y + ROW))
    }

    pub(super) fn accept(self) -> Vec<Effect> {
        self.copy.accept()
    }

    pub(super) fn draw(&mut self, c: &mut Canvas, pins: &[String]) {
        let Some(id) = &self.id else { return self.copy.draw(c) };
        let w = 148;
        let h = 2 * ROW + 12;
        let x = self.x.clamp(4, (c.width() - w - 4).max(4));
        let y = self.y.clamp(4, (c.height() - h - 4).max(4));
        crate::popup::menu(c, Area { x, y, w, h });
        let rows = Area { x: x + 6, y: y + 6, w: w - 12, h: h - 12 };
        self.rows = Some(rows);
        let row = Area { h: ROW, ..rows };
        c.control(row, 5);
        let base = baseline(row.y, ROW, BODY);
        c.text(row.x + 8, base, BODY, WHITE, "Copy", 64);
        c.text(row.x + row.w - 53, base, 12, SUB, "Ctrl+C", 51);
        c.control(Area { y: row.y + ROW, ..row }, 5);
        c.text(row.x + 8, base + ROW, BODY, WHITE, if pins.contains(id) { "Unpin" } else { "Pin" }, 88);
    }
}
