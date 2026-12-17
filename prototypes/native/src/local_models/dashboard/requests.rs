use super::*;

fn buckets(rows: &[&Request], now: u64, day: bool) -> Vec<[i32; 2]> {
    let (n, period) = if day { (24, 3600) } else { (60, 60) };
    let mut bins = vec![[0, 0]; n];
    for r in rows {
        let age = now.saturating_sub(r.at);
        if age <= period * n as u64 {
            let i = ((age / period) as usize).min(n - 1);
            bins[n - 1 - i][usize::from(bad(r))] += 1;
        }
    }
    bins
}

impl Board<'_> {
    fn graph(&mut self, a: Area) {
        card(self.c, a);
        let day = self.view.day;
        let title = if day { "Requests per hour" } else { "Requests per minute" };
        let inline = !self.wide && a.w >= 600;
        let x = a.x + 17;
        let y = a.y + 30;
        let end = a.x + a.w - 18;
        strong(self.c, x, y, 14, WHITE, title, 180);
        if self.s.history_unavailable {
            self.c.text(x, y + 26, 13, WARN, "History unavailable", a.w - 32);
            return;
        }
        let legend = if inline { x } else { end - 128 };
        let ly = if inline { y + 21 } else { y };
        self.c.dot(legend + 3, ly - 4, MINT);
        self.c.text(legend + 12, ly, 12, SUB, "Successful", 78);
        let ex = if inline { x } else { end - 43 };
        let ey = if inline { ly + 21 } else { ly };
        self.c.dot(ex + 3, ey - 4, RED);
        self.c.text(ex + 12, ey, 12, SUB, "Error", 38);
        let bins = buckets(&self.rows, self.s.now, day);
        let peak = bins.iter().map(|b| b[0] + b[1]).max().unwrap_or(0).max(2);
        let peak = peak + peak % 2;
        let start = x + if inline { 160 } else { 0 };
        let left = start + 32;
        let w = end - left;
        let top = if inline { a.y + 14 } else { a.y + 50 };
        let h = a.y + a.h - if self.wide { 37 } else { 30 } - top;
        for i in 0..=2 {
            let y = top + i * h / 2;
            self.c.rect(left, y, w, 1, EDGE);
            self.c.text(start, y + 4, 11, DIM, &(peak * (2 - i) / 2).to_string(), 31);
        }
        let n = bins.len() as i32;
        let gap = (w / n / 4).clamp(1, 4);
        for (i, [ok, err]) in (0..).zip(bins) {
            let x = left + i * (w + gap) / n;
            let width = left + (i + 1) * (w + gap) / n - gap - x;
            let height = (((ok + err) * h + peak - 1) / peak).min(h);
            let fail = (err * h / peak).max(i32::from(err > 0));
            self.c.rect(x, top + h - height, width, height, mix(PANEL, MINT, 0.76));
            self.c.rect(x, top + h - height, width, fail, RED);
        }
        let ticks = if w >= 480 { 6 } else { 2 };
        for i in 0..=ticks {
            let at = self.s.now.saturating_sub((if day { 86400 } else { 3600 }) * ((ticks - i) as u64) / ticks as u64);
            let label = clock(at);
            self.c.text(left + i * (w - 32) / ticks, top + h + 20, 11, DIM, label.get(..5).unwrap_or("—"), 38);
        }
    }

    pub(super) fn requests(&mut self, a: Area, scroll: i32) -> i32 {
        let graph = if self.wide {
            CARD
        } else if a.w >= 600 {
            88
        } else {
            120
        };
        self.graph(Area { h: graph, ..a });
        let h = if self.wide { 58 } else { 48 };
        let sec = Area { y: a.y + graph, h, ..a };
        let errors = self.rows.iter().filter(|r| bad(r)).count();
        let n = if self.view.errors { errors } else { self.rows.len() };
        self.heading(sec, if a.w < 420 { "Requests" } else { "Recent requests" }, n);
        if !self.s.history_unavailable {
            self.segment(
                sec,
                [("All", Action::Errors(false)), (&format!("Errors · {errors}"), Action::Errors(true))],
                self.view.errors,
            );
        }
        let y = sec.y + h;
        if n == 0 {
            let label = if self.s.history_unavailable {
                "History unavailable"
            } else if self.view.errors {
                "No errors"
            } else {
                "No requests"
            };
            self.c.text(a.x, y + 24, 13, DIM, label, a.w);
            return y + 40 - self.bottom;
        }
        let narrow = a.w < 900;
        let h = if a.w < 540 {
            86
        } else if narrow {
            63
        } else {
            37
        };
        let header = if narrow { 0 } else { HEAD };
        let base = y + header - scroll;
        let visible = y.max(self.top) + header;
        if visible < self.bottom {
            let room = self.bottom - visible;
            let clip = Area {
                x: a.x,
                y: visible,
                w: a.w,
                h: if self.wide && scroll == 0 && room >= h { room / h * h } else { room },
            };
            let old_top = self.top;
            self.top = visible;
            self.c.set_bounds(Some(clip));
            let first = ((visible - base) / h).max(0) as usize;
            let rows = self.rows.iter().copied().filter(|r| !self.view.errors || bad(r)).enumerate().skip(first);
            for (i, r) in rows.take(((self.bottom - visible) / h + 2) as usize).collect::<Vec<_>>() {
                let row = Area { y: base + i as i32 * h, h, ..a };
                if row.y >= clip.y + clip.h {
                    break;
                }
                self.row(
                    row,
                    if bad(r) { mix(PANEL, RED, 0.095) } else { PANEL },
                    i == n - 1 || row.y + h == clip.y + clip.h,
                );
                if narrow {
                    self.compact_request(row, r);
                } else {
                    self.request_cells(row, Some(r));
                }
            }
            self.top = old_top;
            self.c.set_bounds(Some(Area { y: self.top, h: self.bottom - self.top, ..a }));
        }
        if !narrow {
            let head = Area { y: y.max(self.top), h: HEAD, ..a };
            self.table_head(head);
            self.request_cells(head, None);
        }
        base + n as i32 * h - self.bottom
    }
    fn compact_request(&mut self, a: Area, r: &Request) {
        let x = a.x + 12;
        let end = a.x + a.w - 12;
        self.c.text(x, a.y + 21, 12, DIM, &clock(r.at), 65);
        self.model_name(Area { x: x + 64, w: a.w - 211, h: 30, ..a }, &r.model);
        self.c.text(end - 110, a.y + 21, 12, if bad(r) { RED } else { SUB }, &r.status.to_string(), 35);
        right(self.c, Area { x: end - 78, w: 78, h: 32, ..a }, 12, SUB, &seconds(r.duration_ms), false);
        if let Some(t) = &r.tokens {
            let rates = format!("Decode {}  ·  Prompt {} tok/s", rate(t.tokens_per_second), rate(t.prompt_per_second));
            self.c.text(x, a.y + 43, 11, SUB, &rates, a.w - 24);
            let tokens = format!(
                "{} in · {} out · {} cached · {} draft",
                missing(t.input_tokens.map(number)),
                missing(t.output_tokens.map(number)),
                missing(t.cache_tokens.map(number)),
                draft(t)
            );
            let (x, y) = if a.h == 86 { (x, a.y + 65) } else { (x + 235, a.y + 43) };
            self.c.text(x, y, 11, SUB, &tokens, end - x);
        }
    }
    fn request_cells(&mut self, a: Area, r: Option<&Request>) {
        let labels = [
            "Time ↓",
            "Model",
            "HTTP",
            "Duration",
            "Decode tok/s",
            "Prompt tok/s",
            "Input",
            "Output",
            "Cached",
            "Draft accepted",
        ];
        let widths = [86, 199, 60, 93, 112, 115, 74, 74, 74, 122];
        let t = r.and_then(|r| r.tokens.as_ref());
        let data = r.map(|r| {
            [
                clock(r.at),
                r.model.clone(),
                r.status.to_string(),
                seconds(r.duration_ms),
                rate(t.and_then(|t| t.tokens_per_second)),
                rate(t.and_then(|t| t.prompt_per_second)),
                missing(t.and_then(|t| t.input_tokens).map(number)),
                missing(t.and_then(|t| t.output_tokens).map(number)),
                missing(t.and_then(|t| t.cache_tokens).map(number)),
                missing(t.map(draft)),
            ]
        });
        let mut pos = 0;
        let total = widths.iter().sum::<i32>();
        for (i, width) in widths.into_iter().enumerate() {
            let start = pos * (a.w - 20) / total;
            pos += width;
            let b = Area { x: a.x + 14 + start, w: pos * (a.w - 20) / total - start - 8, ..a };
            let text = data.as_ref().map_or(labels[i], |d| d[i].as_str());
            let size = if r.is_none() || a.w < 1020 { 12 } else { 13 };
            let ink = match i {
                _ if r.is_none() => DIM,
                0 => DIM,
                2 if r.is_some_and(bad) => RED,
                4 => WHITE,
                _ => SUB,
            };
            if i == 1 && r.is_some() {
                if b.y >= self.top {
                    self.model_name(b, text);
                } else {
                    self.c.text(b.x + 14, baseline(b.y, b.h, size), size, WHITE, text, b.w - 14);
                }
            } else if i < 2 {
                self.c.text(b.x, baseline(b.y, b.h, size), size, ink, text, b.w);
            } else {
                right(self.c, b, size, ink, text, r.is_some() && (i == 4 || ink == RED));
            }
        }
    }
}
fn rate(n: Option<f64>) -> String {
    missing(n.map(|n| {
        let tenths = (n * 10.).round() as u64;
        format!("{}.{}", number(tenths / 10), tenths % 10)
    }))
}
fn draft(t: &Tokens) -> String {
    missing(t.draft_acc_tokens.zip(t.draft_tokens).map(|(a, b)| format!("{} / {}", number(a), number(b))))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn consistent_cutoff_and_status_between_chart_and_table() {
        let request = |at, status| Request { model: "oak".into(), at, status, duration_ms: 0, tokens: None };
        let rows = [request(0, 200), request(1, 302), request(3600, 503), request(3601, 200)];
        let bins = buckets(&rows.iter().collect::<Vec<_>>(), 3601, false);
        assert_eq!(bins[0], [1, 0]);
        assert_eq!(bins[59], [1, 1]);
        assert_eq!(buckets(&[], 3601, true).len(), 24);
    }
}
