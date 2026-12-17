use super::*;

mod breakdown;
mod chart;
mod cost;
mod summary;

const KEYS: [&str; 4] = ["24h", "7d", "30d", "90d"];
const PERIODS: [&str; 4] = ["24h", "7 days", "30 days", "90 days"];
const METRICS: [&str; 3] = ["Tokens", "Requests", "Errors"];
const BOARDS: [&str; 3] = ["Model", "Provider", "Day"];

#[derive(Default, Deserialize, Clone, Copy, serde::Serialize)]
struct Tokens {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: u64,
}

#[derive(Default, Deserialize, Clone, Copy, serde::Serialize)]
struct Counts {
    requests: u64,
    failures: u64,
    no_response: u64,
    tokens: Tokens,
}

impl Counts {
    fn value(&self, metric: usize) -> u64 {
        let t = self.tokens;
        match metric {
            0 => t.input.saturating_add(t.output).saturating_add(t.cache_read).saturating_add(t.cache_write),
            1 => self.requests,
            _ => self.failures,
        }
    }
    fn combine(&mut self, rhs: Self, op: fn(u64, u64) -> u64) {
        self.requests = op(self.requests, rhs.requests);
        self.failures = op(self.failures, rhs.failures);
        self.no_response = op(self.no_response, rhs.no_response);
        let (l, r) = (&mut self.tokens, rhs.tokens);
        l.input = op(l.input, r.input);
        l.output = op(l.output, r.output);
        l.cache_read = op(l.cache_read, r.cache_read);
        l.cache_write = op(l.cache_write, r.cache_write);
        l.reasoning = op(l.reasoning, r.reasoning);
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Series {
    model: Option<String>,
    requests: Vec<u64>,
    failures: Vec<u64>,
    input: Vec<u64>,
    output: Vec<u64>,
    cache_read: Vec<u64>,
    cache_write: Vec<u64>,
    reasoning: Vec<u64>,
}

impl Series {
    fn bucket(&self, j: usize) -> Counts {
        let at = |v: &[u64]| v.get(j).copied().unwrap_or_default();
        Counts {
            requests: at(&self.requests),
            failures: at(&self.failures),
            no_response: 0,
            tokens: Tokens {
                input: at(&self.input),
                output: at(&self.output),
                cache_read: at(&self.cache_read),
                cache_write: at(&self.cache_write),
                reasoning: at(&self.reasoning),
            },
        }
    }
    fn color(&self, i: usize) -> u32 {
        if self.model.is_none() { DIM } else { SERIES[i % SERIES.len()] }
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Latency {
    ttfb_p50_ms: Option<f64>,
    ttfb_p95_ms: Option<f64>,
    duration_p50_ms: Option<f64>,
    duration_p95_ms: Option<f64>,
}

#[derive(Deserialize, serde::Serialize)]
struct StatusCount {
    status: u16,
    count: u64,
}

#[derive(Deserialize, Default, serde::Serialize)]
struct Group {
    name: String,
    peer: String,
    peers: usize,
    ttfb_p50_ms: Option<f64>,
    cost: Option<cost::Cost>,
    #[serde(flatten)]
    counts: Counts,
}

impl Group {
    fn peer(&self) -> String {
        match self.peers {
            _ if self.peer.is_empty() => "—".into(),
            0 | 1 => self.peer.clone(),
            n => format!("{} +{}", self.peer, n - 1),
        }
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Period {
    key: String,
    from: u64,
    oldest_at: Option<u64>,
    step_secs: u64,
    buckets: usize,
    ok: u64,
    models: usize,
    providers: usize,
    latency: Latency,
    statuses: Vec<StatusCount>,
    top_models: Vec<Group>,
    top_providers: Vec<Group>,
    series: Vec<Series>,
    cost: Option<cost::Cost>,
    #[serde(flatten)]
    counts: Counts,
}

impl Period {
    fn valid(&self) -> bool {
        (1..=400).contains(&self.buckets)
            && self.step_secs > 0
            && self
                .step_secs
                .checked_mul(self.buckets as u64)
                .and_then(|span| self.from.checked_add(span))
                .and_then(|end| end.checked_add(86400))
                .is_some()
    }
    fn model(&self, name: Option<&str>) -> Option<&Group> {
        let name = name?;
        self.top_models.iter().find(|g| g.name == name)
    }
    fn provider(&self, s: &Series) -> &str {
        self.model(s.model.as_deref()).map_or("", |g| &g.peer)
    }
    fn at(&self, j: usize) -> u64 {
        self.from + self.step_secs * j as u64
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Traffic {
    newest_at: Option<u64>,
    periods: Vec<Period>,
}

#[derive(Default, serde::Serialize, Deserialize)]
pub(super) struct Usage {
    feed: Feed<Source<Traffic>>,
    period: Option<usize>,
    #[serde(skip)]
    pub cached: bool,
    pub metric: usize,
    pub board: usize,
    selected: Option<String>,
    #[serde(skip)]
    pub probe: Option<usize>,
    #[serde(skip)]
    plot: Option<(Area, usize)>,
}

impl Usage {
    pub(super) fn valid(&self) -> bool {
        self.period() < KEYS.len()
            && self.metric < METRICS.len()
            && self.board < BOARDS.len()
            && self.feed.data.as_ref().and_then(|s| s.data.as_ref()).is_none_or(|t| t.periods.iter().all(Period::valid))
    }
    pub fn update(&mut self, status: u16, body: Value) {
        if status == 404 {
            self.feed.data = None;
            self.feed.failure = Some("Configure usage or usage_ssh in the status settings.".into());
        } else {
            self.feed.update(status, body);
            if self.feed.failure.is_none() {
                self.cached = false;
            }
        }
        self.validate_selection();
    }

    fn period(&self) -> usize {
        self.period.unwrap_or(1)
    }

    fn validate_selection(&mut self) {
        if let Some(t) = self.feed.data.as_ref().and_then(|s| s.data.as_ref()) {
            let period = t.periods.iter().find(|v| v.key == KEYS[self.period()]);
            if !period.is_some_and(|p| p.series.iter().any(|s| s.model == self.selected)) {
                self.selected = None;
            }
        }
    }

    pub fn change_period(&mut self, i: usize) {
        self.period = Some(i);
        self.probe = None;
        self.validate_selection();
    }

    pub fn select(&mut self, model: String) {
        self.selected = if self.selected.as_ref() == Some(&model) { None } else { Some(model) };
    }

    pub fn controls(&self, p: &mut Page) {
        let span = p.w.min(394);
        let x = p.x + p.w - span;
        let periods = span * 45 / 100;
        p.switch(x, periods, &KEYS, self.period(), Action::Period);
        p.switch(x + periods + 10, span - periods - 10, &METRICS, self.metric, Action::Metric);
    }

    fn period_of<'a>(&self, t: &'a Traffic) -> Option<&'a Period> {
        t.periods.iter().find(|v| v.key == KEYS[self.period()] && v.valid())
    }

    pub fn draw(&mut self, p: &mut Page) {
        let (x, w) = (p.x, p.w);
        let phone = w < 620;
        self.plot = None;
        let period = self.feed.data.as_ref().and_then(|s| s.data.as_ref()).and_then(|t| self.period_of(t));
        self.figures(p, period);
        if phone {
            self.controls(p);
            p.y += 46;
        }
        let Some(source) = self.feed.show(p, "CLIProxy traffic") else { return };
        let Some(t) = source.show(p, "CLIProxy traffic") else { return };
        let Some(v) = self.period_of(t) else {
            p.note("Collecting CLIProxy traffic…", DIM);
            return;
        };
        let selected = v.model(self.selected.as_deref());
        let left = if phone { w } else { (w * 31 / 100).clamp(268, 356) };
        let gap = (w / 22).clamp(22, 60);
        let top = p.y;
        v.draw_cost(p, left, selected);
        p.y += if p.w < 800 { 8 } else { 12 };
        if !phone {
            self.ranking(p, v, left);
        }
        let chart = if phone {
            Area { x, y: p.y + 22, w, h: (w * 2 / 3).clamp(244, 290) }
        } else {
            Area { x: x + left + gap, y: top, w: w - left - gap, h: (p.y - top).clamp(262, 394) }
        };
        self.plot = Some((self.draw_chart(p, chart, v, t.newest_at), v.buckets));
        p.y = p.y.max(chart.y + chart.h);
        if phone {
            p.y += 14;
            self.ranking(p, v, left);
        }
        p.y += if p.c.height() < 560 { 16 } else { gap.min(32) };
        p.line();
        p.y += 22;
        self.totals(p, v, selected);
        p.y += 22;
        p.line();
        p.y += 22;
        self.breakdown(p, v);
    }
}

fn full(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn compact(n: u64) -> String {
    let f = n as f64;
    match n {
        1_000_000_000_000.. => format!("{:.2}T", f / 1e12),
        1_000_000_000.. => format!("{:.2}B", f / 1e9),
        1_000_000.. => format!("{:.1}M", f / 1e6),
        10_000.. => format!("{}k", (f / 1e3).round()),
        _ => full(n),
    }
}

fn formatted(metric: usize, n: u64) -> String {
    if metric == 0 { compact(n) } else { full(n) }
}

fn pct(n: u64, total: u64) -> String {
    if total == 0 {
        return "—".into();
    }
    let f = 100. * n as f64 / total as f64;
    match f {
        0. | 100. => format!("{f}%"),
        _ if f < 0.1 => "<0.1%".into(),
        _ if f > 99.9 && f < 100. => ">99.9%".into(),
        _ => format!("{f:.1}%"),
    }
}

fn seconds(ms: Option<f64>) -> String {
    let Some(s) = ms.map(|v| v / 1000.) else { return "—".into() };
    if s < 10. {
        format!("{s:.2} s")
    } else if s < 100. {
        format!("{s:.1} s")
    } else {
        format!("{s:.0} s")
    }
}
