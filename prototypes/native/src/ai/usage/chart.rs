use super::*;
use crate::paint::{EDGE, PANEL};

fn scale(peak: u64) -> (u64, u64) {
    if peak == 0 {
        return (1, 1);
    }
    let raw = peak as f64 / 3.;
    let unit = 10f64.powf(raw.log10().floor());
    let step = [1., 1.5, 2., 2.5, 3., 4., 5., 6., 8., 10.]
        .into_iter()
        .map(|v| v * unit)
        .find(|v| *v >= raw && v.fract() == 0.)
        .unwrap_or(1.) as u64;
    (peak.div_ceil(step).saturating_mul(step), step)
}

fn hour(t: u64) -> String {
    format!("{:02}:00", t / 3600 % 24)
}

/// One unbroken run of buckets: straight segments between the points the hub reported, so the
/// line never shows a peak or a dip that is not in the data.
fn trace(c: &mut Canvas, points: &[(f32, f32)], base: i32, ink: u32, fill: bool) {
    use tiny_skia::{Paint, PathBuilder, Stroke, Transform};
    let (x, y) = points[0];
    if points.len() == 1 {
        c.dot(x as i32, y as i32, ink);
        return;
    }
    let mut path = PathBuilder::new();
    path.move_to(x, y);
    for &(x, y) in &points[1..] {
        path.line_to(x, y);
    }
    let ink = mix(BG, ink, 1.);
    let mut paint = Paint::default();
    let transform = Transform::from_scale(c.scale, c.scale);
    let rgb = [(ink >> 16) as u8, (ink >> 8) as u8, ink as u8];
    if fill {
        let mut area = path.clone();
        area.line_to(points.last().unwrap().0, base as f32);
        area.line_to(x, base as f32);
        area.close();
        paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 20);
        c.frame.fill_path(&area.finish().unwrap(), &paint, Default::default(), transform, None);
    }
    paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 240);
    let stroke = Stroke { width: 1.7, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
    c.frame.stroke_path(&path.finish().unwrap(), &paint, &stroke, transform, None);
}

fn tick(n: u64) -> String {
    let s = compact(n);
    s.replace(".00", "").replace(".0M", "M")
}

impl Usage {
    pub fn hover(&mut self, x: i32, y: i32) {
        self.probe = self.plot.and_then(|(r, n)| {
            r.contains(x, y).then(|| ((x - r.x) as f64 * (n - 1) as f64 / r.w as f64).round() as usize)
        });
    }

    pub fn input(&mut self, event: Input) -> Vec<Effect> {
        let Some((_, n)) = self.plot else {
            return vec![];
        };
        let before = self.probe;
        let j = before.unwrap_or(n - 1);
        match event {
            Input::Left => self.probe = Some(j.saturating_sub(1)),
            Input::Right => self.probe = Some((j + 1).min(n - 1)),
            Input::Home => self.probe = Some(0),
            Input::End => self.probe = Some(n - 1),
            Input::Blur | Input::Escape => self.probe = None,
            _ => {}
        }
        if self.probe != before { vec![Effect::Redraw] } else { vec![] }
    }

    pub(super) fn draw_chart(&self, p: &mut Page, r: Area, v: &Period, newest: Option<u64>) -> Area {
        let plot = Area { x: r.x + 54, y: r.y + 48, w: r.w - 56, h: r.h - 80 };
        if r.y + r.h < p.top || r.y > p.c.height() {
            return plot;
        }
        let step = match v.step_secs {
            3600 => "hour".into(),
            86400 => "day".into(),
            n if n % 3600 == 0 => format!("{} hours", n / 3600),
            60 => "minute".into(),
            n => format!("{} minutes", n / 60),
        };
        let name = if self.metric == 2 { "Failed requests" } else { METRICS[self.metric] };
        let title = format!("{name} per {step}");
        let size = if r.w < 400 { 14 } else { 17 };
        let end = p.text(r.x, r.y + 20, r.w, size, WHITE, &title);
        let from = v.from.max(v.oldest_at.unwrap_or_default());
        let range = format!("{} – {}  ·  UTC", date(from), date(p.now.min(v.at(v.buckets) - 1)));
        let range = match newest {
            Some(at) if self.cached => header::age(at),
            _ => range,
        };
        let available = r.x + r.w - end - 12;
        p.right(
            r.x + r.w,
            r.y + 20,
            available,
            12,
            if self.cached { WARN } else { DIM },
            if p.c.measure(12, &range) <= available { &range } else { "UTC" },
        );
        let mut note = format!("{range}\nCLIProxy · logged keys only");
        if let Some(t) = newest {
            note.push_str(&format!(" · latest {}", relative(t, p.now)));
        }
        p.hints.push((Area { h: 30, ..r }, note));
        let last = v.buckets - 1;
        let lines: Vec<_> = v
            .series
            .iter()
            .enumerate()
            .filter(|(_, s)| self.selected.is_none() || self.selected == s.model)
            .map(|(i, s)| (i, s, (0..v.buckets).map(|j| s.bucket(j).value(self.metric)).collect::<Vec<_>>()))
            .collect();
        let peak = lines.iter().flat_map(|(_, _, a)| a).copied().max().unwrap_or_default();
        let (max, spacing) = scale(peak);
        let left = plot.x;
        let base = plot.y + plot.h;
        let x = |j: usize| left as f32 + plot.w as f32 * j as f32 / last.max(1) as f32;
        let y = |n: u64| base as f32 - plot.h as f32 * n as f32 / max as f32;
        for i in 0..=max / spacing {
            let n = i * spacing;
            let row = y(n).round() as i32;
            p.c.rect(left, row, plot.w, 1, EDGE);
            p.right(left - 10, row + 4, 46, 12, DIM, &tick(n));
        }
        let hourly = v.step_secs < 86400 && v.step_secs * v.buckets as u64 <= 172800;
        let ticks: Vec<_> =
            (0..v.buckets).filter(|&j| v.at(j).is_multiple_of(if hourly { 21600 } else { 86400 })).collect();
        let count = (plot.w / 72).clamp(2, 6) as usize;
        for &j in ticks.iter().step_by(ticks.len().div_ceil(count).max(1)) {
            let label = if hourly { hour(v.at(j)) } else { date(v.at(j)) };
            let len = p.c.measure(12, &label);
            let pos = (x(j).round() as i32 - len / 2).max(left).min(r.x + r.w - len);
            p.text(pos, base + 24, len + 2, 12, DIM, &label);
        }
        let (first, now) = (v.oldest_at.unwrap_or_default(), p.now);
        let known = |j: usize| v.at(j) + v.step_secs > first && v.at(j) <= now;
        for (i, s, values) in lines.iter().rev() {
            if values.iter().all(|v| *v == 0) {
                continue;
            }
            // A bucket before the log begins or after now holds no reading: the line breaks there.
            let points: Vec<_> = values.iter().enumerate().map(|(j, n)| (j, (x(j), y(*n)))).collect();
            for run in points.chunk_by(|a, b| known(a.0) == known(b.0)).filter(|run| known(run[0].0)) {
                let run: Vec<_> = run.iter().map(|point| point.1).collect();
                trace(p.c, &run, base, s.color(*i), s.model.is_some());
            }
        }
        let Some(j) = self.probe.filter(|j| *j <= last) else { return plot };
        let x = x(j).round() as i32;
        p.c.rect(x, plot.y, 1, plot.h, DIM);
        let t = v.at(j);
        let mut when = date(t);
        if v.step_secs < 86400 {
            when.push_str(&format!("  {}–{}", hour(t), hour(t + v.step_secs)));
        }
        if j == last {
            when.push_str("  ·  so far");
        }
        let w = r.w.min(300);
        let left = (if x < r.x + r.w / 2 { x + 12 } else { x - w - 12 }).clamp(r.x, r.x + r.w - w);
        let mut rows: Vec<_> = lines
            .iter()
            .map(|(i, s, values)| {
                let name = s.model.as_deref().unwrap_or("Other models");
                (*i, *s, values[j], page::lines(p.c, w - 112, name))
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.2));
        let h = 34
            + 23 * i32::from(self.selected.is_none())
            + rows.iter().map(|row| 5 + 18 * row.3.len() as i32).sum::<i32>();
        let mut top = plot.y.min(p.c.height() - h - 4).max(p.top + 4);
        p.c.rounded(left, top, w, h, 6, EDGE);
        p.c.rounded(left + 1, top + 1, w - 2, h - 2, 5, PANEL);
        p.text(left + 10, top + 20, w - 20, 13, WHITE, &when);
        top += 23;
        let mut total = 0;
        for (i, s, value, label) in rows {
            total += value;
            p.icon(v.provider(s), left + 9, top + 5, s.color(i));
            for (i, line) in label.iter().enumerate() {
                p.text(left + 31, top + 18 + 18 * i as i32, w - 112, BODY, SUB, line);
            }
            p.right(left + w - 10, top + 18, 68, 13, WHITE, &formatted(self.metric, value));
            top += 5 + 18 * label.len() as i32;
        }
        if self.selected.is_none() {
            p.text(left + 10, top + 18, w - 90, 13, WHITE, "All models");
            p.right(left + w - 10, top + 18, 74, 13, WHITE, &formatted(self.metric, total));
        }
        plot
    }
}
