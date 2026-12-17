use super::*;

impl Usage {
    /// The hero: the chosen measure, its counterpart and the failure rate of the period or model.
    pub(super) fn figures(&self, p: &mut Page, period: Option<&Period>) {
        let Some(v) = period else {
            p.hero(&[], 0);
            return;
        };
        let c = v.model(self.selected.as_deref()).map_or(v.counts, |g| g.counts);
        let label = ["Tokens", "Requests", "Failed requests"][self.metric];
        let mut stats = vec![Stat::figure(label, formatted(self.metric, c.value(self.metric)), "", WHITE)];
        if c.requests > 0 {
            stats.push(if self.metric == 1 {
                Stat::figure("Tokens", compact(c.value(0)), "", WHITE)
            } else {
                Stat::figure("Requests", full(c.requests), "", WHITE)
            });
            let rate = pct(c.failures, c.requests);
            let ink = if c.failures as f64 / c.requests as f64 >= 0.01 { WARN } else { WHITE };
            stats.push(match rate.strip_suffix('%') {
                Some(n) => Stat::figure("Failed", n, "%", ink),
                None => Stat::figure("Failed", rate, "", ink),
            });
        }
        let areas = p.hero(&stats, 0).stats;
        if let Some(a) = areas.get(2) {
            p.hints.push((*a, format!("{} failed · {} without response", full(c.failures), full(c.no_response))));
        }
        if c.requests == 0 {
            p.note(&format!("No requests in the last {}", PERIODS[self.period()]), DIM);
        }
    }

    pub(super) fn ranking(&self, p: &mut Page, v: &Period, w: i32) {
        let mut rows = Vec::new();
        for (i, s) in v.series.iter().enumerate() {
            let mut counts = Counts::default();
            for j in 0..v.buckets {
                counts.combine(s.bucket(j), u64::saturating_add);
            }
            if s.model.is_some() || counts.requests > 0 {
                rows.push((i, s, counts));
            }
        }
        rows.sort_by_key(|(_, s, c)| (s.model.is_none(), std::cmp::Reverse(c.value(self.metric))));
        let more = v.models.saturating_sub(rows.iter().filter(|r| r.1.model.is_some()).count());
        let other = match more {
            0 => "Other models".into(),
            1 => "1 more model".into(),
            _ => format!("{more} more models"),
        };
        let height = if p.w < 800 { 33 } else { 39 };
        for (i, s, c) in rows {
            let (x, y) = (p.x, p.y);
            let color = s.color(i);
            let value = c.value(self.metric);
            let share = pct(value, v.counts.value(self.metric));
            let rate = pct(c.failures, c.requests);
            let detail = match self.metric {
                0 => format!(
                    "{} {} · {} {}",
                    full(value),
                    crate::ui::units(value, "token"),
                    full(c.requests),
                    crate::ui::units(c.requests, "request")
                ),
                1 => format!("{share} of requests · {rate} failed"),
                _ => format!("{share} of failures · {rate} of its requests"),
            };
            let provider = v.provider(s);
            let label = s.model.as_deref().unwrap_or(&other);
            let amount = formatted(self.metric, value);
            let number_width = p.c.measure(BODY, &amount).max(56);
            let name_width = w - number_width - 84;
            let lines = page::lines(p.c, name_width, label);
            let h = height + 18 * (lines.len() as i32 - 1).max(0);
            let area = Area { x: x - 6, y, w: w + 12, h };
            if let Some(name) = &s.model {
                if self.selected.as_ref() == Some(name) {
                    p.c.rounded(area.x, y, area.w, h, 5, mix(BG, color, 0.12));
                }
                p.control(area, 5, Action::Model(name.clone()));
            }
            let hint = if provider.is_empty() { detail } else { format!("{detail} · {provider}") };
            p.hints.push((area, hint));
            p.icon(provider, x, y + h / 2 - 8, color);
            let base = baseline(y, h, BODY);
            for (j, line) in lines.iter().enumerate() {
                p.text(x + 24, baseline(y, height, BODY) + 18 * j as i32, name_width, BODY, WHITE, line);
            }
            p.right(x + w - number_width - 9, base, 48, 12, DIM, &share);
            p.right(x + w, base, number_width, BODY, WHITE, &amount);
            p.y += h;
        }
    }

    pub(super) fn totals(&self, p: &mut Page, v: &Period, g: Option<&Group>) {
        let open = p.section(Section::Totals, "Totals");
        if let Some(group) = g {
            p.y = p.wrap(p.x + 98, p.y + 6, p.w - 98, SUB, &group.name) + 7;
        } else {
            p.y += 30;
        }
        if !open {
            return;
        }
        p.y += 14;
        let c = g.map_or(v.counts, |g| g.counts);
        let t = c.tokens;
        let latency = &v.latency;
        let first = g.map_or(latency.ttfb_p50_ms, |g| g.ttfb_p50_ms);
        let median = |n: Option<f64>| match n {
            Some(ms) if g.is_none() => format!("median, p95 {}", seconds(Some(ms))),
            _ => "median of successful requests".into(),
        };
        let mut stats = vec![];
        if self.metric == 0 {
            let input = t.input.saturating_add(t.cache_read).saturating_add(t.cache_write);
            stats.push((
                "Cached input",
                compact(t.cache_read),
                format!("{} of input read from cache", pct(t.cache_read, input)),
            ));
            stats.push((
                "Cache write",
                compact(t.cache_write),
                format!("{} of input written to cache", pct(t.cache_write, input)),
            ));
            stats.push(("Uncached input", compact(t.input), format!("{} of input", pct(t.input, input))));
            stats.push((
                "Output",
                compact(t.output),
                if t.reasoning > 0 {
                    format!("{} reasoning", compact(t.reasoning))
                } else {
                    "No reasoning reported".into()
                },
            ));
            stats.push(("First token", seconds(first), median(latency.ttfb_p95_ms)));
        } else {
            let via = g.map_or_else(
                || format!("{}, {}", crate::ui::count(v.models, "model"), crate::ui::count(v.providers, "provider")),
                |g| format!("via {}", g.peer()),
            );
            let remainder =
                c.requests.saturating_sub(c.no_response.saturating_add(c.failures).saturating_add(if g.is_some() {
                    0
                } else {
                    v.ok
                }));
            let via = if remainder > 0 {
                let status = if g.is_some() { "Answered" } else { "Other status" };
                format!("{via}\n{status} · {}", full(remainder))
            } else {
                via
            };
            stats.push(("Requests", full(c.requests), via));
            if g.is_none() {
                stats.push(("Succeeded", full(v.ok), format!("{} answered 2xx", pct(v.ok, c.requests))));
            }
            let mut failed = format!("{} of requests", pct(c.failures, c.requests));
            if g.is_none() {
                let mut other = c.failures;
                for status in &v.statuses {
                    other = other.saturating_sub(status.count);
                    failed.push_str(&format!("\n{} · {}", code(status.status), full(status.count)));
                }
                if other > 0 && other < c.failures {
                    failed.push_str(&format!("\nOther failures · {}", full(other)));
                }
            }
            stats.push(("Failed", full(c.failures), failed));
            stats.push((
                "No response",
                full(c.no_response),
                format!("{} without status", pct(c.no_response, c.requests)),
            ));
            if g.is_none() {
                stats.push(("Duration", seconds(latency.duration_p50_ms), median(latency.duration_p95_ms)));
            } else {
                stats.push(("First token", seconds(first), median(None)));
            }
        }
        let columns = if p.w < 550 { 2 } else { stats.len() };
        let span = p.w / columns as i32;
        for row in stats.chunks(columns) {
            for (i, (label, value, note)) in row.iter().enumerate() {
                let x = p.x + span * i as i32;
                p.text(x, p.y + 14, span - 4, BODY, SUB, label);
                let size = if p.c.measure(20, value) > span - 4 { 17 } else { 20 };
                p.text(x, p.y + 43, span - 4, size, WHITE, value);
                p.hints.push((Area { x, y: p.y, w: span, h: 52 }, note.clone()));
            }
            p.y += 60;
        }
    }
}

fn code(n: u16) -> String {
    let label = match n {
        400 => "Bad request",
        401 => "Unauthorized",
        402 => "Payment required",
        403 => "Forbidden",
        404 => "Not found",
        408 => "Timeout",
        409 => "Conflict",
        413 => "Too large",
        422 => "Unprocessable",
        429 => "Rate limited",
        499 => "Client closed",
        500 => "Server error",
        502 => "Bad gateway",
        503 => "Unavailable",
        504 => "Gateway timeout",
        529 => "Overloaded",
        _ => return n.to_string(),
    };
    format!("{n} {label}")
}
