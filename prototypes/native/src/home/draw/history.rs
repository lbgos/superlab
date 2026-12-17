use super::*;
use crate::popup::{
    self, Popup,
    readout::{Marker, Readout, Tip},
};

const DAY: u64 = 86400;

pub(super) fn samples<'a>(cache: &'a HashMap<String, Vec<Sample>>, id: &str, now: u64) -> &'a [Sample] {
    let Some(s) = cache.get(id) else { return &[] };
    &s[s.partition_point(|p| p.at < now.saturating_sub(DAY))..]
}

fn range(samples: &[Sample]) -> (f64, f64) {
    samples.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p.value), hi.max(p.value)))
}

pub(super) struct Chart {
    id: String,
    name: String,
    unit: String,
    plot: Area,
    now: u64,
    lo: f64,
    hi: f64,
    tone: u32,
}

// Samples may be irregular or share a second. Break ties toward the
// newest report, including at the right edge of the plot.
fn nearest(samples: &[Sample], at: f64) -> Option<&Sample> {
    let i = samples.partition_point(|p| p.at as f64 <= at);
    let before = i.checked_sub(1).map(|j| &samples[j]);
    let Some(after) = samples.get(i) else { return before };
    if let Some(before) = before
        && at - (before.at as f64) < after.at as f64 - at
    {
        return Some(before);
    }
    Some(&samples[samples.partition_point(|p| p.at <= after.at) - 1])
}

impl Chart {
    fn point(&self, s: &Sample) -> (f32, f32) {
        let a = self.plot;
        let age = self.now.saturating_sub(s.at).min(DAY);
        let x = (a.x + a.w) as f32 - a.w as f32 * age as f32 / DAY as f32;
        let dy = if self.hi > self.lo { ((self.hi - s.value) / (self.hi - self.lo)) as f32 } else { 0.5 };
        (x, a.y as f32 + dy * a.h as f32)
    }
    pub(super) fn probe(&self, home: &Home, area: Area, x: i32) -> Option<Readout> {
        let a = self.plot;
        let age = (a.x + a.w - x).clamp(0, a.w) as f64 * DAY as f64 / a.w as f64;
        let s = nearest(samples(&home.samples, &self.id, self.now), self.now as f64 - age)?;
        let text = format!("{} · {}", crate::forge::clock(s.at), with_unit(s.value, &self.unit));
        let cursor = x.clamp(a.x, a.x + a.w);
        let (x, y) = self.point(s);
        let x = x.round() as i32;
        let gap = x.abs_diff(cursor) > 3;
        let guide = if gap { cursor } else { x };
        let source = if gap {
            let time = crate::forge::clock(self.now.saturating_sub(age.round() as u64));
            format!("{} · No sample at {time}", self.name)
        } else {
            self.name.clone()
        };
        let tip = Tip::new(text, source);
        let top = a.y.max(area.y);
        let bottom = (a.y + a.h).min(area.y + area.h);
        let plot = Area { y: top, h: (bottom - top).max(0), ..a };
        let marker = Marker { guide, x, y: y.round() as i32, plot, tone: self.tone };
        Some(Readout { area, tip, marker: Some(marker) })
    }
}

fn with_unit(v: f64, unit: &str) -> String {
    if unit.is_empty() { v.to_string() } else { format!("{v} {unit}") }
}

// Keep only plots used in the previous layout. A history reply for one
// sensor must not restroke every other 1,501-point trace on the UI thread.
pub(super) type Traces = HashMap<(String, i32, i32), Trace>;
pub(super) struct Trace {
    pub(super) used: bool,
    image: tiny_skia::Pixmap,
    scale: f32,
    color: u32,
    at: u64,
    samples: Vec<Sample>,
}

// Use the same 24h axis for every sensor, leaving unknown periods blank.
// Keep the original timestamps, including transient peaks within a pixel.
pub(super) fn trend(c: &mut Canvas, hints: &mut Hints, e: &Entity, samples: &[Sample], a: Area, now: u64, tone: u32) {
    use tiny_skia::{Paint, PathBuilder, Stroke, Transform};
    let Some(last) = samples.last().filter(|_| a.w > 0) else { return };
    let (lo, hi) = range(samples);
    let chart =
        Chart { id: e.entity_id.clone(), name: e.name(), unit: e.unit().to_owned(), plot: a, now, lo, hi, tone };
    let point = |s: &Sample| chart.point(s);
    let (x, y) = point(last);
    if samples.len() > 1 {
        let scale = c.scale;
        let px = |v: i32| (v as f32 * scale).round() as i32;
        let (left, top) = (px(a.x - 3), px(a.y - 3));
        let key = (chart.id.clone(), a.w, a.h);
        let color = mix(BG, tone, 1.);
        // Refresh before the 24-hour axis moves by a quarter of a device pixel.
        let valid = hints.traces.get(&key).is_some_and(|t| {
            t.scale == scale
                && t.color == color
                && t.samples == samples
                && t.at.abs_diff(now) * px(a.w) as u64 * 4 < DAY
        });
        if !valid {
            let mut image = tiny_skia::Pixmap::new(px(a.w + 6) as u32, px(a.h + 10) as u32).unwrap();
            let (start, first) = point(&samples[0]);
            let mut path = PathBuilder::new();
            path.move_to(start, first);
            for sample in &samples[1..] {
                let (x, y) = point(sample);
                path.line_to(x, y);
            }
            let transform = Transform::from_scale(scale, scale).post_translate(-(left as f32), -(top as f32));
            let mut paint = Paint::default();
            let mut fill = path.clone();
            let base = (a.y + a.h + 4) as f32;
            fill.line_to(x, base);
            fill.line_to(start, base);
            fill.close();
            let rgb = [(color >> 16) as u8, (color >> 8) as u8, color as u8];
            paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 19);
            image.fill_path(&fill.finish().unwrap(), &paint, Default::default(), transform, None);
            paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
            let stroke = Stroke { width: 1.4, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
            image.stroke_path(&path.finish().unwrap(), &paint, &stroke, transform, None);
            hints
                .traces
                .insert(key.clone(), Trace { used: true, image, scale, color, at: now, samples: samples.to_vec() });
        }
        let trace = hints.traces.get_mut(&key).unwrap();
        trace.used = true;
        c.draw_raster(left, top, &trace.image);
    }
    c.circle(x.round() as i32, y.round() as i32, 2.5, tone);
    hints.chart(Area { x: a.x - 3, y: a.y - 5, w: a.w + 7, h: a.h + 11 }, chart);
}

pub(super) fn value(c: &mut Canvas, a: Area, text: &str, unit: &str, size: i32, tone: u32) {
    let width = (a.w - c.measure(15, unit) - 5).max(a.w / 2);
    let size = if c.measure(size, text) > width { 16 } else { size };
    let base = a.y + a.h / 2 + size / 3;
    let x = c.styled_text(a.x, base, (size, TextStyle::Display), tone, text, width);
    c.text(x + 5, base, 15, SUB, unit, a.x + a.w - x - 5);
}

pub(super) fn facts(e: &Entity, samples: &[Sample]) -> [(String, String); 4] {
    let current = if e.state.parse::<f64>().is_ok_and(f64::is_finite) { e.state.clone() } else { "—".into() };
    if samples.is_empty() {
        let empty = || ("—".to_owned(), String::new());
        return [(current, e.reading()), empty(), empty(), empty()];
    }
    let (lo, hi) = range(samples);
    let average = samples.iter().map(|s| s.value).sum::<f64>() / samples.len() as f64;
    let digits = e.state.split_once('.').map_or(1, |(_, part)| part.len().clamp(1, 6));
    let fact = |v: f64| (format!("{v:.digits$}"), with_unit(v, e.unit()));
    [(current, e.reading()), fact(lo), fact(average), fact(hi)]
}

fn plot(c: &mut Canvas, hints: &mut Hints, a: Area, e: &Entity, samples: &[Sample], now: u64, tone: u32) {
    let border = popup::tone(0x3b4c5b, EDGE);
    c.outline(a, 12, border);
    let cols = if a.w < 500 { 2 } else { 4 };
    let pad = if a.w < 500 { 12 } else { 20 };
    for (i, (name, (text, exact))) in
        ["Current", "Minimum", "Average", "Maximum"].into_iter().zip(facts(e, samples)).enumerate()
    {
        let col = i as i32 % cols;
        let y = a.y + i as i32 / cols * 88;
        let x = a.x + col * a.w / cols;
        if col > 0 {
            c.rect(x, y + 17, 1, 54, border);
        }
        let w = a.w / cols - pad - 6;
        c.text(x + pad, y + 30, 12, SUB, name, w);
        let text = text.as_str();
        if !exact.is_empty() {
            hints.text(Area { x, y, w: a.w / cols, h: 88 }, exact, format!("{name} · {}", e.entity_id));
        }
        value(
            c,
            Area { x: x + pad, y: y + 37, w, h: 32 },
            text,
            if text == "—" { "" } else { e.unit() },
            21,
            if i == 0 { tone } else { WHITE },
        );
    }
    let y = a.y + 88 * (4 / cols);
    c.rect(a.x, y, a.w, 1, border);
    let x = a.x + pad;
    let w = a.w - 2 * pad;
    c.styled_text(x, y + 33, (14, TextStyle::Strong), WHITE, "Last 24 hours", 124);
    if samples.is_empty() {
        c.text(x, y + 120, BODY, DIM, "No history available", w);
        return;
    }
    let interval = if samples.len() >= 3 {
        let dt = samples[1].at.saturating_sub(samples[0].at);
        (dt >= 60 && dt.is_multiple_of(60) && samples.windows(2).all(|p| p[1].at.saturating_sub(p[0].at) == dt))
            .then_some(dt / 60)
    } else {
        None
    };
    let label = interval.map_or_else(|| crate::ui::count(samples.len(), "sample"), |n| format!("{n} min intervals"));
    right(c, x + w, y + 33, 12, SUB, &label, w - 125);
    for dy in [58, 133, 208] {
        c.rect(x, y + dy, w, 1, border);
    }
    hints.text(Area { x, y: y + 10, w, h: 36 }, format!("Last 24 hours · {label}"), &e.entity_id);
    trend(c, hints, e, samples, Area { x, y: y + 62, w: w - 3, h: 141 }, now, tone);
    for i in 0..4 {
        if w < 340 && i % 2 == 1 {
            continue;
        }
        let time = crate::forge::clock(now.saturating_sub(DAY - i * DAY / 4));
        let left = x + i as i32 * (w - 28) / 4;
        c.text(left, y + 231, 12, SUB, time.get(..5).unwrap_or(&time), 46);
        hints.text(Area { x: left, y: y + 213, w: 46, h: 24 }, time, "Local time");
    }
    right(c, x + w, y + 231, 12, SUB, "Now", 40);
    hints.text(Area { x: x + w - 36, y: y + 213, w: 36, h: 24 }, crate::forge::clock(now), "Now");
}

pub(super) fn detail(
    c: &mut Canvas,
    targets: (&mut Hits, &mut Hints),
    page: &mut crate::storage::shared::Page,
    e: &Entity,
    samples: &[Sample],
    (live, status): (bool, &str),
    now: u64,
) {
    let (hits, hints) = targets;
    let attributes = [
        ("min", "Minimum"),
        ("max", "Maximum"),
        ("step", "Step"),
        ("current_temperature", "Current"),
        ("temperature", "Target"),
        ("brightness", "Brightness"),
        ("options", "Options"),
        ("hvac_modes", "Modes"),
    ];
    let chart = e.domain() == "sensor" && (!samples.is_empty() || e.state.parse::<f64>().is_ok_and(f64::is_finite));
    let count = attributes.iter().filter(|(k, _)| e.attributes.get(*k).is_some()).count() as i32;
    let width = if chart { 808 } else { 620 }.min(c.width() - 16);
    let pad = if width < 550 { 14 } else { 24 };
    let w = width - 2 * pad;
    let height = if chart { 424 + if w < 500 { 88 } else { 0 } } else { 110 + count * ROW };
    let popup = Popup::new(c, width, height);
    popup.draw(c, "Home", e.area(), 0, 0);
    hits.clear();
    hints.clear();
    hints.text(Area { h: popup::HEAD, w: popup.frame.w - 42, ..popup.frame }, e.area(), "Home");
    hints.clip(popup.body);
    hits.extend(popup.dismiss().map(|a| (a, Action::Close)));
    c.set_clip(Some(popup.body));
    let top = page.position(popup.body, height - 24, None);
    let x = popup.frame.x + pad;
    let (icon, color) = symbol(e);
    let tone = if live && e.available() { color } else { WARN };
    let mut end = x + w;
    if let Some(last) = samples.last().filter(|_| w >= 420) {
        let age = if now.saturating_sub(last.at) < 60 {
            header::age(last.at)
        } else {
            crate::storage::shared::ago(last.at, true)
        };
        let label = format!("Updated {age}");
        right(c, end, top + 38, 12, SUB, &label, 170);
        end -= c.measure(12, &label) + 10;
        c.dot(end, top + 34, tone);
        let status = if !e.available() { "Unavailable" } else { status };
        hints.text(
            Area { x: end - 8, y: top + 15, w: x + w - end + 8, h: 38 },
            format!("{status} · Updated {}", crate::forge::clock(last.at)),
            &e.entity_id,
        );
        end -= 16;
    }
    c.icon(icon, x + 9, top + 34, 19, tone);
    c.styled_text(x + 28, top + 41, (18, TextStyle::Display), WHITE, &e.name(), end - x - 28);
    hints.text(Area { x, y: top + 14, w: end - x, h: 40 }, e.name(), &e.entity_id);
    if chart {
        plot(c, hints, Area { x, y: top + 66, w, h: height - 84 }, e, samples, now, tone);
    } else {
        hints.text(Area { x, y: top + 54, w, h: ROW }, e.reading(), &e.entity_id);
        c.text(x, top + 76, 22, tone, &e.reading(), w);
        let mut y = top + 108;
        for (key, title) in attributes {
            let Some(v) = e.attributes.get(key) else { continue };
            let text = if let Some(v) = v.as_array() {
                v.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" · ")
            } else {
                v.to_string()
            };
            c.text(x, y, BODY, DIM, title, 88);
            right(c, x + w, y, BODY, WHITE, &text, w - 96);
            hints.text(Area { x, y: y - 18, w, h: ROW }, text, format!("{title} · {}", e.entity_id));
            y += ROW;
        }
    }
    c.set_clip(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_uses_time_even_across_gaps_and_repeated_timestamps() {
        let samples = [
            Sample { at: 1, value: 0. },
            Sample { at: 3, value: 14. },
            Sample { at: 3, value: 15. },
            Sample { at: 100, value: 55.55555 },
        ];
        assert!(nearest(&[], 10.).is_none());
        for (at, expected) in
            [(0., 0.), (1.99, 0.), (2., 15.), (3., 15.), (51., 15.), (51.5, 55.55555), (120., 55.55555)]
        {
            assert_eq!(nearest(&samples, at).unwrap().value, expected);
        }
    }

    #[test]
    fn summary_and_graph_share_the_same_window_even_when_a_sensor_stops_reporting() {
        let e: Entity =
            serde_json::from_value(json!({"entity_id":"sensor.temp","disabled":false,"state":"22.5","attributes":{}}))
                .unwrap();
        let cache = HashMap::from([(
            e.entity_id.clone(),
            vec![Sample { at: 1, value: 90. }, Sample { at: 2, value: 20. }, Sample { at: 100, value: 22.5 }],
        )]);
        let recent = samples(&cache, &e.entity_id, DAY + 2);
        assert_eq!(recent.len(), 2);
        assert_eq!(facts(&e, recent)[2].1, "21.25");
        assert_eq!(facts(&e, recent).map(|p| p.0), ["22.5", "20.0", "21.2", "22.5"]);
        assert_eq!(facts(&e, samples(&cache, &e.entity_id, DAY + 101)).map(|p| p.0), ["22.5", "—", "—", "—"]);
    }
}
