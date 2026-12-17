use super::*;

mod inventory;
mod requests;

const HEAD: i32 = 34;
const GAP: i32 = 24;
const CARD: i32 = 157;
const SMALL: i32 = 12;

fn strong(c: &mut Canvas, x: i32, y: i32, size: i32, ink: u32, label: &str, w: i32) -> i32 {
    c.styled_text(x, y, (size, TextStyle::Strong), ink, label, w)
}
fn right(c: &mut Canvas, a: Area, size: i32, ink: u32, label: &str, bold: bool) {
    let style = if bold { TextStyle::Strong } else { TextStyle::Normal };
    let (_, w) = c.fit_text((size, style), label, i32::MAX);
    let x = a.x + (a.w - w).max(0);
    c.styled_text(x, baseline(a.y, a.h, size), (size, style), ink, label, a.w);
}
fn card(c: &mut Canvas, a: Area) {
    c.rounded(a.x, a.y, a.w, a.h, 10, EDGE);
    c.rounded(a.x + 1, a.y + 1, a.w - 2, a.h - 2, 9, PANEL);
}
fn missing(value: Option<String>) -> String {
    value.unwrap_or_else(|| "—".into())
}
fn bad(r: &Request) -> bool {
    !(200..400).contains(&r.status)
}

struct Board<'a> {
    c: &'a mut Canvas,
    view: &'a Models,
    s: &'a Snapshot,
    hits: Vec<(Area, Action)>,
    rows: Vec<&'a Request>,
    cut: u64,
    top: i32,
    bottom: i32,
    wide: bool,
}
impl Models {
    pub(super) fn dashboard(&mut self, c: &mut Canvas, area: Area) {
        let s = self.snapshot.as_ref().unwrap();
        let wide = area.w >= 1980;
        let pad = if wide {
            24
        } else if area.w >= 800 {
            18
        } else {
            12
        };
        let x = area.x + pad;
        let w = area.w - 2 * pad;
        let left = if wide { (w - GAP) * 1000 / 2065 } else { w };
        self.divider = wide.then_some(x + left + GAP / 2);
        let h = chrome::head(c.height());
        let top = area.y + h + if w < 900 { 30 } else { 0 };
        let bottom = area.y + area.h - if wide { 20 } else { 12 };
        let cut = s.now.saturating_sub(if self.day { 86400 } else { 3600 });
        let mark = c.mark();
        loop {
            c.rect(area.x, area.y, area.w, area.h, BG);
            let rows = s.requests.iter().filter(|r| r.at >= cut && self.matches(&r.model)).collect();
            let mut p = Board { c, s, view: self, hits: Vec::new(), rows, cut, top, bottom, wide };
            let start = top + if wide { 20 } else { 16 };
            let viewport = Area { x, y: top, w, h: bottom - top };
            p.c.set_bounds(Some(viewport));
            let end = p.inventory(Area { x, y: start - self.scroll, w: left, h: bottom - start });
            let anchor = end + self.scroll + 18 - start;
            let (max, right_max) = if wide {
                let col = Area { x: x + left + GAP, y: start, w: w - left - GAP, h: bottom - start };
                let extent = p.requests(col, self.right_scroll);
                ((end + self.scroll - bottom).max(0), extent.max(0))
            } else {
                let extent = p.requests(Area { x, y: end + 18, w, h: bottom - end - 18 }, 0);
                ((extent + self.scroll).max(0), 0)
            };
            p.c.set_bounds(None);
            if self.scroll > max || self.right_scroll > right_max {
                self.scroll = self.scroll.min(max);
                self.right_scroll = self.right_scroll.min(right_max);
                c.rewind(mark);
                continue;
            }
            p.bar(Area { x, y: area.y, w, h }, anchor.min(max));
            self.hits = p.hits;
            self.anchor = anchor;
            self.max = max;
            self.right_max = right_max;
            break;
        }
    }
    fn matches(&self, name: &str) -> bool {
        self.filter.as_deref().is_none_or(|m| m == name)
    }
}

fn model_color(models: &[Model], name: &str) -> u32 {
    const COLORS: [u32; 6] = [MINT, SERIES[1], SERIES[4], SERIES[5], SERIES[3], SERIES[2]];
    if let Some(i) = models.iter().position(|m| m.name == name && m.state == "ready") {
        return COLORS[i % COLORS.len()];
    }
    if models.iter().any(|m| m.name == name) {
        return mix(BG, WHITE, 0.25);
    }
    // GPU holders outside the configured model list keep a stable series colour,
    // avoiding SERIES[2], which is reserved for fixed services.
    let palette = &COLORS[..COLORS.len() - 1];
    let hash = name.bytes().fold(0usize, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte as usize));
    palette[hash % palette.len()]
}

impl Board<'_> {
    fn dot(&self, name: &str) -> u32 {
        model_color(&self.s.models, name)
    }
    fn hit(&mut self, a: Area, action: Action) {
        if a.y >= self.top && a.y + a.h <= self.bottom {
            self.control(a, action);
        }
    }
    fn control(&mut self, a: Area, action: Action) {
        self.c.control(a, 5);
        self.hits.push((a, action));
    }
    fn segment(&mut self, a: Area, items: [(&str, Action); 2], second: bool) -> i32 {
        let widths = items.each_ref().map(|(label, _)| self.c.measure(SMALL, label) + 24);
        let mut x = a.x + a.w - widths.iter().sum::<i32>() - 4;
        let left = x;
        let y = a.y + (a.h - 29) / 2;
        self.c.rounded(x, y, a.x + a.w - x, 29, 7, mix(PANEL, WHITE, 0.045));
        x += 2;
        for (i, ((label, action), w)) in items.into_iter().zip(widths).enumerate() {
            let on = second == (i == 1);
            let b = Area { x, y: y + 2, w, h: 25 };
            if on {
                self.c.rounded(x, b.y, w, b.h, 5, mix(PANEL, WHITE, 0.16));
            }
            if matches!(action, Action::Period(_)) {
                self.control(b, action)
            } else {
                self.hit(b, action)
            }
            self.c.text(x + 12, baseline(y, 29, SMALL), SMALL, if on { WHITE } else { SUB }, label, w - 12);
            x += w;
        }
        left
    }
    fn bar(&mut self, a: Area, jump: i32) {
        let mid = a.y + a.h / 2;
        let end = a.x + a.w;
        let small = a.w < 900;
        let start = if a.x < 50 { 50 } else { a.x };
        self.c.rect(a.x - 10, self.top - 1, a.w + 20, 1, EDGE);
        let title = strong(self.c, start, mid + 7, if a.w < 470 { 15 } else { 19 }, WHITE, "Local models", 155);
        let refresh = Area { x: end - 23, y: mid - 14, w: 26, h: 28 };
        self.c.icon(Icon::Reload, end - 10, mid, 16, SUB);
        self.control(refresh, Action::Refresh);
        let mut edge = end - 32;
        if a.w >= 690 {
            let label = clock(self.s.now);
            self.c.text(end - 86, mid + 4, 12, DIM, &label, 65);
            edge = end - 133;
            self.c.dot(edge, mid, MINT);
            self.c.text(edge + 9, mid + 4, 12, MINT, "Live", 40);
            edge -= 18;
        }
        let periods = if small { ["1h", "24h"] } else { ["Last hour", "24 hours"] };
        let limit = self.segment(
            Area { w: edge - a.x, ..a },
            [(periods[0], Action::Period(false)), (periods[1], Action::Period(true))],
            self.view.day,
        );
        if !self.wide && small && limit - title > 105 {
            let back = self.view.scroll > 0 && self.view.scroll >= jump;
            let hit = Area { x: limit - 97, y: mid - 14, w: 90, h: 28 };
            self.control(hit, Action::Jump(if back { 0 } else { jump }));
            self.c.text(hit.x + 8, mid + 4, 12, SUB, if back { "Models ↑" } else { "Requests ↓" }, 86);
        }
        let mut x = if small { a.x } else { title + 18 };
        let mid = if small { self.top - 15 } else { mid };
        let loaded = self.s.models.iter().filter(|m| m.state == "ready").count();
        let errors = self.rows.iter().filter(|r| bad(r)).count();
        let count = |n: usize| if self.s.history_unavailable { "—".into() } else { n.to_string() };
        let compact = a.w < 540;
        let stats = [
            (loaded.to_string(), format!("/ {} loaded", self.s.models.len()), MINT),
            (missing(self.s.inflight.map(|n| n.to_string())), "in flight".into(), WHITE),
            (missing(self.s.telemetry.as_ref().and_then(|t| t.queue).map(|n| n.to_string())), "queued".into(), WHITE),
            (count(self.rows.len()), if compact { "req".into() } else { "requests".into() }, WHITE),
            (count(errors), crate::ui::units(errors, "error"), if errors > 0 { RED } else { WHITE }),
        ];
        let gap = if compact {
            5
        } else if self.wide {
            18
        } else {
            12
        };
        for (i, (n, label, tone)) in stats.iter().enumerate() {
            if i != 0 || !small {
                self.c.rect(x, mid - 9, 1, 18, EDGE);
                x += gap;
            }
            let sz = if compact { 10 } else { 13 };
            x = strong(self.c, x, mid + 4, sz, *tone, n, 55);
            x = self.c.text(x + 4, mid + 4, sz, if *tone == RED { RED } else { SUB }, label, 85) + gap;
        }
    }
    fn heading(&mut self, a: Area, text: &str, n: usize) {
        let y = baseline(a.y + 4, a.h - 4, 16);
        let x = strong(self.c, a.x, y, 16, WHITE, text, a.w);
        self.c.text(x + 10, y - 1, 12, DIM, &n.to_string(), 64);
    }
    fn table_head(&mut self, a: Area) {
        let bg = mix(PANEL, WHITE, 0.025);
        self.c.rounded(a.x, a.y, a.w, HEAD, 10, EDGE);
        self.c.rounded(a.x + 1, a.y + 1, a.w - 2, HEAD, 9, bg);
        self.c.rect(a.x, a.y + HEAD - 10, a.w, 10, EDGE);
        self.c.rect(a.x + 1, a.y + HEAD - 10, a.w - 2, 10, bg);
    }
    fn row(&mut self, a: Area, bg: u32, last: bool) {
        let r = if last { 10 } else { 0 };
        self.c.rounded(a.x, a.y, a.w, a.h, r, EDGE);
        self.c.rounded(a.x + 1, a.y + 1, a.w - 2, a.h - 1 - last as i32, (r - 1).max(0), bg);
        if last {
            self.c.rect(a.x, a.y, a.w, 11, EDGE);
            self.c.rect(a.x + 1, a.y + 1, a.w - 2, 10, bg);
        }
    }
    fn model_name(&mut self, a: Area, name: &str) {
        let cy = a.y + a.h / 2;
        self.c.dot(a.x + 3, cy, self.dot(name));
        let active = self.view.filter.is_some();
        self.hit(a, Action::Filter((!active).then(|| name.into())));
        let max = a.w - 18;
        let (len, _) = self.c.fit_text((13, TextStyle::Normal), name, max);
        if len < name.len() {
            let (prefix, _) = self.c.fit_text((13, TextStyle::Normal), name, max - 15);
            self.c.text(a.x + 14, cy + 5, 13, if active { MINT } else { WHITE }, &format!("{}…", &name[..prefix]), max);
        } else {
            self.c.text(a.x + 14, cy + 5, 13, if active { MINT } else { WHITE }, name, max);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlisted_model_names_get_a_stable_series_color() {
        let model = |name: &str, state: &str| Model {
            name: name.into(),
            endpoint: "https://example.org/v1".into(),
            state: state.into(),
            ttl: None,
        };
        let models = [model("ready-one", "ready"), model("idle-one", "available")];
        assert_eq!(model_color(&models, "ready-one"), MINT);
        assert_eq!(model_color(&models, "idle-one"), mix(BG, WHITE, 0.25));
        let unlisted = model_color(&models, "maple-1.5");
        assert_ne!(unlisted, mix(BG, WHITE, 0.25));
        assert_ne!(unlisted, SERIES[2]);
        assert_eq!(model_color(&models, "maple-1.5"), unlisted);
        assert_ne!(model_color(&models, "mystery-gpu-model"), unlisted);
    }
}
