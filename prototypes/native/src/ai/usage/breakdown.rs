use super::*;
use std::collections::BTreeMap;

fn days(v: &Period, model: Option<&str>, now: u64) -> Vec<Group> {
    let hourly = v.key == "24h";
    let mut rows = BTreeMap::<u64, Counts>::new();
    for j in 0..v.buckets {
        let t = v.at(j);
        let key = if hourly { t } else { t / 86400 * 86400 };
        let c = rows.entry(key).or_default();
        for s in &v.series {
            if model.is_none() || model == s.model.as_deref() {
                c.combine(s.bucket(j), u64::saturating_add);
            }
        }
    }
    rows.into_iter()
        .skip_while(|(_, c)| c.requests == 0)
        .map(|(t, counts)| {
            let mut name = if hourly { format!("{:02}:00", t / 3600 % 24) } else { date(t) };
            if t < v.from {
                name.push_str(&format!(" · from {:02}:00", v.from / 3600 % 24));
            } else if t + if hourly { v.step_secs } else { 86400 } > now {
                name.push_str(" · so far");
            }
            Group { name, counts, ..Default::default() }
        })
        .collect()
}

impl Usage {
    pub(super) fn breakdown(&self, p: &mut Page, v: &Period) {
        let (x, w) = (p.x, p.w);
        let open = p.section(Section::Breakdown, "Breakdown");
        if !open {
            p.y += 30;
            return;
        }
        if w < 364 {
            p.y += 40;
        }
        let width = w.min(212);
        let mut boards = BOARDS;
        if v.key == "24h" {
            boards[2] = "Hour";
        }
        p.switch(x + w - width, width, &boards, self.board, Action::Board);
        p.y += 42;
        let day = self.board == 2;
        let provider = self.board == 1;
        if day && let Some(model) = &self.selected {
            p.note(model, SUB);
        }
        let by_day;
        let (groups, count) = match self.board {
            0 => (&v.top_models, v.models),
            1 => (&v.top_providers, v.providers),
            _ => {
                by_day = days(v, self.selected.as_deref(), p.now);
                (&by_day, 0)
            }
        };
        if groups.is_empty() {
            p.note("No requests in this period", DIM);
            return;
        }
        let total = if day {
            groups.iter().map(|g| g.counts.value(self.metric)).fold(0u64, u64::saturating_add)
        } else {
            v.counts.value(self.metric)
        };
        let phone = w < 600;
        let columns = if day {
            [0, 43, 60, 0, 80, 100, 0]
        } else if w < 800 {
            [0, 42, 54, 0, 68, 80, 100]
        } else {
            [0, 37, 48, 60, 73, 85, 100]
        };
        let labels = [
            if day { if v.key == "24h" { "Hour (UTC)" } else { "Day (UTC)" } } else { BOARDS[self.board] },
            "Requests",
            "Failed",
            "First token",
            "Tokens",
            "Share",
            "Est. cost",
        ];
        if !phone {
            p.text(x, p.y + 20, w / 4, BODY, SUB, labels[0]);
            for (&col, label) in columns[1..].iter().zip(&labels[1..]) {
                if col > 0 {
                    p.right(x + w * col / 100, p.y + 20, 96, BODY, SUB, label);
                }
            }
            p.y += 34;
        }
        p.line();
        let mut remainder = v.counts;
        for i in 0..groups.len() {
            let g = &groups[if day { groups.len() - i - 1 } else { i }];
            let series =
                if day || provider { None } else { v.series.iter().position(|s| s.model.as_deref() == Some(&g.name)) };
            if !day {
                remainder.combine(g.counts, u64::saturating_sub);
            }
            self.row(p, g, total, &columns, series);
        }
        if count > groups.len() && remainder.requests > 0 {
            let n = count - groups.len();
            let name = format!("{n} more {}{}", BOARDS[self.board].to_lowercase(), if n == 1 { "" } else { "s" });
            self.row(p, &Group { name, counts: remainder, ..Default::default() }, total, &columns, None);
        }
    }

    fn row(&self, p: &mut Page, g: &Group, total: u64, cols: &[i32; 7], series: Option<usize>) {
        let c = g.counts;
        let (x, y, w) = (p.x, p.y, p.w);
        let day = self.board == 2;
        let phone = w < 600;
        let at = |i: usize| x + w * cols[i] / 100;
        let dx = if day { 0 } else { 26 };
        let color = series.map_or(DIM, |i| SERIES[i % SERIES.len()]);
        let share = pct(c.value(self.metric), total);
        let failed = pct(c.failures, c.requests);
        let ink = if c.failures as f64 > c.requests as f64 * 0.02 { WARN } else { SUB };
        let peer = if day || g.peer.is_empty() {
            String::new()
        } else if self.board == 1 {
            format!("{} model{}", g.peers, if g.peers == 1 { "" } else { "s" })
        } else {
            g.peer()
        };
        let name_w = if phone { w - 76 } else { at(1) - x - 94 } - dx;
        let name = page::lines(p.c, name_w, &g.name);
        let sub = page::lines(p.c, name_w, &peer);
        let line_count = (name.len() + sub.len()) as i32;
        let text_h = line_count * 18;
        let h = (text_h + 22).max(48) + if phone { 52 } else { 0 };
        p.y += h;
        if y + h < p.top || y > p.c.height() {
            return;
        }
        if series.is_some() {
            if self.selected.as_ref() == Some(&g.name) {
                p.c.rect(x - 6, y + 1, w + 12, h - 1, mix(BG, color, 0.10));
            }
            p.control(Area { x, y, w: name_w + dx, h: text_h + 22 }, 4, Action::Model(g.name.clone()));
        }
        let top = if phone { y + 12 } else { y + (h - text_h) / 2 };
        if !day {
            p.icon(if self.board == 0 { &g.peer } else { &g.name }, x, top + 1, color);
            let cost = if phone {
                Area { x: x + w - w / 3, y: y + h - 54, w: w / 3, h: 50 }
            } else {
                Area { x: at(5) + 6, y, w: x + w - at(5) - 6, h }
            };
            g.draw_cost(p, cost);
        }
        for (i, line) in name.iter().chain(&sub).enumerate() {
            p.text(x + dx, top + 14 + 18 * i as i32, name_w, BODY, if i < name.len() { WHITE } else { DIM }, line);
        }
        let mut detail = format!("{} failed", full(c.failures));
        if !day {
            detail.push_str(&format!(
                " · {} without response\nFirst token  {}",
                full(c.no_response),
                seconds(g.ttfb_p50_ms)
            ));
        }
        let t = c.tokens;
        detail.push_str(&format!(
            "\n{} tokens · Input {} · Output {}\nCache read {} · Write {}",
            full(c.value(0)),
            compact(t.input),
            compact(t.output),
            compact(t.cache_read),
            compact(t.cache_write)
        ));
        let detail_area = if phone {
            Area { x, y: y + h - 54, w, h: 54 }
        } else {
            Area { x: at(1) - 84, y, w: at(5) - at(1) + 84, h }
        };
        p.hints.push((detail_area, detail));
        if phone {
            p.right(x + w, top + 14, 70, BODY, WHITE, &share);
            let span = w / 3;
            let yy = y + h - 47;
            for (i, (label, value, tint)) in
                [("Requests", full(c.requests), WHITE), ("Failed", failed, ink), ("Tokens", compact(c.value(0)), WHITE)]
                    .into_iter()
                    .enumerate()
            {
                if i == 2 && !day {
                    break;
                }
                let left = x + i as i32 * span;
                p.text(left, yy + 10, span, 12, DIM, label);
                p.text(left, yy + 31, span, BODY, tint, &value);
            }
        } else {
            let base = baseline(y, h, BODY);
            p.right(at(1), base, 82, BODY, WHITE, &full(c.requests));
            p.right(at(2), base, 64, BODY, ink, &failed);
            if cols[3] > 0 {
                p.right(at(3), base, 86, BODY, SUB, &seconds(g.ttfb_p50_ms));
            }
            p.right(at(4), base, 80, BODY, WHITE, &compact(c.value(0)));
            p.right(at(5), base, 64, BODY, WHITE, &share);
            let span = (at(5) - at(4) - 76).min(72);
            if total > 0 && span >= 32 {
                p.ticks(at(5) - span - 58, y + h / 2 - 5, span, c.value(self.metric) as f64 / total as f64, color);
            }
        }
        p.line();
    }
}
