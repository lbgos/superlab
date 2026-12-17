use crate::{
    paint::*,
    shell::{
        chrome, header,
        route::{self, Page},
    },
    ui::{Area, Effect, Input, Screen},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

mod dashboard;
pub(crate) mod server;
const STATUS: &str = "/api/status";
pub(crate) const API: &str = "/api/local-models";
const RED: u32 = 0xff827b;

#[derive(Deserialize)]
struct Model {
    name: String,
    endpoint: String,
    state: String,
    ttl: Option<u64>,
}
impl Model {
    fn shareable(&self) -> bool {
        let Ok(url) = url::Url::parse(&self.endpoint) else { return false };
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        match url.host() {
            Some(url::Host::Domain(host)) => {
                let host = host.trim_end_matches('.');
                host != "localhost" && !host.ends_with(".localhost")
            }
            Some(url::Host::Ipv4(ip)) => !ip.is_loopback() && !ip.is_unspecified(),
            Some(url::Host::Ipv6(ip)) => {
                !ip.is_loopback()
                    && !ip.is_unspecified()
                    && ip.to_ipv4().is_none_or(|v| !v.is_loopback() && !v.is_unspecified())
            }
            None => false,
        }
    }
}
#[derive(Deserialize, Default)]
struct MemoryCard {
    #[serde(default)]
    name: String,
    used: u64,
    free: u64,
    util: Option<u32>,
    temp: Option<u32>,
    power: Option<f64>,
    #[serde(default)]
    models: BTreeMap<String, u64>,
    #[serde(default)]
    services: BTreeMap<String, u64>,
}
impl MemoryCard {
    fn holders(&self) -> Vec<(String, u64)> {
        let mut known: Vec<_> = self
            .models
            .iter()
            .map(|(name, used)| (name.clone(), *used))
            .chain(self.services.iter().map(|(name, used)| (name.clone(), *used)))
            .filter(|(_, used)| *used > 0)
            .collect();
        known.sort_by_key(|(_, used)| std::cmp::Reverse(*used));
        // Reconcile against the card total even for older exporters without process data.
        let remainder =
            known.iter().try_fold(self.used, |left, (_, amount)| left.checked_sub(*amount)).unwrap_or_else(|| {
                known.clear();
                self.used
            });
        if remainder > 0 {
            known.push(("Other".into(), remainder));
        }
        known
    }
}
#[derive(Deserialize)]
struct Slot {
    model: String,
    busy: bool,
    context: Option<u64>,
    used: Option<u64>,
    generated: Option<u64>,
    speed: Option<f64>,
}
#[derive(Deserialize)]
struct Telemetry {
    ram: Option<MemoryCard>,
    gpus: Vec<MemoryCard>,
    slots: Vec<Slot>,
    sizes: BTreeMap<String, u64>,
    queue: Option<u32>,
}
#[derive(Deserialize)]
struct Tokens {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_tokens: Option<u64>,
    prompt_per_second: Option<f64>,
    tokens_per_second: Option<f64>,
    draft_tokens: Option<u64>,
    draft_acc_tokens: Option<u64>,
}
#[derive(Deserialize)]
struct Request {
    model: String,
    at: u64,
    status: u16,
    duration_ms: u64,
    tokens: Option<Tokens>,
}
#[derive(Deserialize)]
struct Change {
    model: String,
    action: String,
    at: u64,
    duration_ms: u64,
    error: Option<String>,
}
#[derive(Deserialize)]
struct Pending {
    model: String,
    action: String,
    seconds: u64,
    limit: Option<u64>,
}
#[derive(Deserialize)]
struct Snapshot {
    now: u64,
    models: Vec<Model>,
    requests: Vec<Request>,
    loads: Vec<Change>,
    inflight: Option<u32>,
    telemetry: Option<Telemetry>,
    pending: Option<Pending>,
    #[serde(default)]
    history_unavailable: bool,
    #[serde(default)]
    telemetry_unavailable: bool,
}
impl Snapshot {
    fn active(&self) -> bool {
        self.pending.is_some()
            || self.inflight.is_some_and(|n| n > 0)
            || self.models.iter().any(|m| matches!(m.state.as_str(), "stopping" | "loading"))
            || self.telemetry.as_ref().is_some_and(|t| t.slots.iter().any(|s| s.busy))
    }
}
#[derive(Clone)]
enum Action {
    ChooseServer,
    Start(crate::hub::power::Target),
    Refresh,
    Jump(i32),
    Filter(Option<String>),
    Forge(i64),
    Errors(bool),
    Slots,
    Period(bool),
    Copy(String, String),
    Control(String, &'static str),
}
#[derive(Default)]
pub struct Models {
    pub(crate) server: Option<server::Server>,
    pub(crate) selected: Option<server::GuestRef>,
    ram: Option<MemoryCard>,
    jobs: Vec<crate::forge::Job>,
    checked: Option<Instant>,
    forge_error: bool,
    worker: Option<String>,
    filter: Option<String>,
    errors: bool,
    slots: bool,
    snapshot: Option<Snapshot>,
    hits: Vec<(Area, Action)>,
    pub next: Option<Instant>,
    scroll: i32,
    max: i32,
    right_scroll: i32,
    right_max: i32,
    anchor: i32,
    divider: Option<i32>,
    pointer: i32,
    day: bool,
    waiting: bool,
    submitting: Option<String>,
    refusal: Option<(String, u16)>,
    copied: Option<String>,
    error: Option<u16>,
}

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct Position {
    filter: Option<String>,
    errors: bool,
    slots: bool,
    day: bool,
    scroll: i32,
    right_scroll: i32,
}

impl Models {
    pub(crate) fn position(&self) -> Position {
        Position {
            filter: self.filter.clone(),
            errors: self.errors,
            slots: self.slots,
            day: self.day,
            scroll: self.scroll,
            right_scroll: self.right_scroll,
        }
    }

    pub(crate) fn restore_position(&mut self, position: Position) {
        self.filter = position.filter;
        self.errors = position.errors;
        self.slots = position.slots;
        self.day = position.day;
        if crate::shell::restore::offset(position.scroll) && crate::shell::restore::offset(position.right_scroll) {
            self.scroll = position.scroll;
            self.right_scroll = position.right_scroll;
        }
    }

    pub(crate) fn offline(&self) -> bool {
        self.error == Some(502)
    }
}
fn failure(status: u16) -> &'static str {
    match status {
        401 | 403 => "Access denied",
        409 => "Model change in progress",
        400 | 422 => "Invalid request",
        200 => "Invalid response",
        502 => "Model switcher unavailable",
        _ => "Hub unavailable",
    }
}
impl Screen for Models {
    fn enter(&mut self, raw: &str) -> Vec<Effect> {
        let model = route::param(raw, "model");
        *self =
            Self { selected: self.selected.take(), filter: (!model.is_empty()).then_some(model), ..Self::default() };
        self.refresh()
    }
    fn refresh(&mut self) -> Vec<Effect> {
        self.next = None;
        if self.waiting {
            return vec![];
        }
        self.waiting = true;
        vec![Effect::Get(API.into())]
    }
    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        if path == STATUS {
            self.ram = self.selected.as_ref().and_then(|guest| {
                let fleet = serde_json::from_value(body).ok()?;
                (status == 200).then(|| guest.ram(&fleet)).flatten()
            });
            return vec![Effect::Redraw];
        }
        if path == crate::forge::OPTIONS {
            self.worker =
                body["worker"].as_str().filter(|w| status == 200 && !w.is_empty() && *w != "auto").map(String::from);
            return vec![Effect::Redraw];
        }
        if path == crate::forge::LIST {
            let jobs =
                serde_json::from_value::<Vec<crate::forge::Job>>(body).ok().filter(|_| matches!(status, 200 | 206));
            self.forge_error = status == 206 || (status != 404 && jobs.is_none());
            self.jobs =
                jobs.unwrap_or_default().into_iter().filter(|j| j.id > 0 && !j.model_usage.is_empty()).collect();
            if self.worker.is_none() && self.jobs.iter().any(|j| j.worker.is_none()) {
                return vec![Effect::Redraw, Effect::Get(crate::forge::OPTIONS.into())];
            }
            return vec![Effect::Redraw];
        }
        if path != API {
            return vec![];
        }
        self.waiting = false;
        if let Some(model) = self.submitting.take() {
            self.refusal = (status != 202).then_some((model, status));
            let delay = match status {
                202 => 0,
                409 => 1,
                _ if self.snapshot.as_ref().is_some_and(Snapshot::active) => 1,
                _ => 4,
            };
            self.next = Some(Instant::now() + Duration::from_secs(delay));
            return vec![Effect::Redraw];
        }
        self.server = None;
        self.error = None;
        self.next = Some(Instant::now() + Duration::from_secs(4));
        self.snapshot = if status == 200 { serde_json::from_value(body).ok() } else { None };
        let mut effects = vec![Effect::Redraw];
        if let Some(data) = &mut self.snapshot {
            // The slower auxiliary feeds must not join the one-second slot poll.
            if data.telemetry_unavailable {
                data.telemetry = None;
            }
            if data.telemetry.as_ref().is_some_and(|t| t.ram.is_some()) {
                self.ram = None;
            }
            if self.checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
                self.checked = Some(Instant::now());
                if self.selected.is_some() && data.telemetry.as_ref().is_none_or(|t| t.ram.is_none()) {
                    effects.push(Effect::Get(STATUS.into()));
                }
                if Page::Forge.enabled() {
                    effects.push(Effect::Get(crate::forge::LIST.into()));
                }
            }
            if data.pending.is_none() || !matches!(self.refusal, Some((_, 409))) {
                self.refusal = None;
            }
            if data.history_unavailable {
                data.requests.clear();
            }
            if data.active() {
                self.next = Some(Instant::now() + Duration::from_secs(1));
            }
        } else {
            self.error = Some(status);
            self.ram = None;
            self.checked = None;
            self.jobs.clear();
        }
        effects
    }
    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hits.iter().any(|(a, _)| a.contains(x, y))
    }
    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        let Some((_, action)) = self.hits.iter().rev().find(|(a, _)| a.contains(x, y)).cloned() else { return vec![] };
        self.copied = None;
        match action {
            Action::ChooseServer => vec![Effect::Navigate("#/settings?row=model-server".into())],
            Action::Start(t) if self.offline() => vec![Effect::StartModelServer(t)],
            Action::Refresh => {
                self.checked = None;
                self.refresh()
            }
            Action::Forge(id) => vec![Effect::Navigate(format!("#/jobs?job={id}"))],
            Action::Slots => {
                self.slots = !self.slots;
                vec![Effect::Redraw]
            }
            Action::Filter(model) => {
                self.filter = model;
                self.scroll = 0;
                self.right_scroll = 0;
                vec![Effect::Redraw]
            }
            Action::Errors(only) => {
                self.errors = only;
                self.right_scroll = 0;
                if self.divider.is_none() {
                    self.scroll = self.scroll.min(self.anchor);
                }
                vec![Effect::Redraw]
            }
            Action::Jump(to) => {
                self.scroll = to;
                vec![Effect::Redraw]
            }
            Action::Period(day) => {
                self.day = day;
                self.right_scroll = 0;
                self.scroll = 0;
                vec![Effect::Redraw]
            }
            Action::Copy(name, endpoint) => {
                self.copied = Some(name.clone());
                vec![Effect::Copy(json!({"base_url":endpoint,"model":name}).to_string()), Effect::Redraw]
            }
            Action::Control(model, action) if !self.waiting => {
                self.waiting = true;
                self.refusal = None;
                self.submitting = Some(model.clone());
                self.next = None;
                vec![Effect::Post(API.into(), json!({"model":model,"action":action})), Effect::Redraw]
            }
            _ => vec![],
        }
    }
    fn input(&mut self, event: Input) -> Vec<Effect> {
        if matches!(event, Input::Escape) && (self.slots || self.filter.is_some()) {
            if self.slots {
                self.slots = false;
            } else {
                self.filter = None;
                self.scroll = 0;
                self.right_scroll = 0;
            }
            return vec![Effect::Redraw];
        }
        if let Input::Hover(x, _) = event {
            self.pointer = x;
            return vec![];
        }
        let right = self.divider.is_some_and(|split| self.pointer >= split);
        let (offset, max) = if right { (&mut self.right_scroll, self.right_max) } else { (&mut self.scroll, self.max) };
        let next = match event {
            Input::Scroll(d) => offset.saturating_add(d),
            Input::Up => *offset - 36,
            Input::Down => *offset + 36,
            Input::Home => 0,
            Input::End => max,
            _ => return vec![],
        }
        .clamp(0, max);
        if next == *offset {
            return vec![];
        }
        *offset = next;
        vec![Effect::Redraw]
    }
    fn draw(&mut self, c: &mut Canvas, area: Area) {
        if self.snapshot.is_some() {
            self.dashboard(c, area);
            return;
        }
        let top = area.y + chrome::head(c.height());
        let col = header::full_width(area);
        self.hits.clear();
        c.rect(area.x, area.y, area.w, area.h, BG);
        header::strip(c, area);
        let refresh = header::fresh_in(c, col, col.x, DIM, "");
        c.control(refresh, 4);
        self.hits.push((refresh, Action::Refresh));
        header::hero(c, Area { y: top, ..col }, "Local models", &[], 0);
        let y = top + header::hero_height(col) + 36;
        if let Some(server) = &self.server {
            c.text(col.x, y, 16, WARN, &server.label, col.w);
            if server.choose {
                let text = "Choose the guest in Settings";
                let button = Area { x: col.x, y: y + 10, w: c.measure(14, text).min(col.w), h: 32 };
                c.control(button, 4);
                c.text(button.x, button.y + 21, 14, MINT, text, button.w);
                self.hits.push((button, Action::ChooseServer));
            } else if let Some(t) = &server.start {
                let button = Area { x: col.x, y: y + 14, w: 84, h: 30 };
                c.rounded(button.x, button.y, button.w, button.h, 5, PANEL);
                c.control(button, 5);
                c.text(button.x + (button.w - c.measure(14, "Start")) / 2, button.y + 20, 14, MINT, "Start", button.w);
                self.hits.push((button, Action::Start(t.clone())));
            }
            return;
        }
        c.text(
            col.x,
            y,
            16,
            if self.error.is_some() { RED } else { DIM },
            self.error.map(failure).unwrap_or("Connecting…"),
            col.w,
        );
    }
}

fn clock(at: u64) -> String {
    let t = at as libc::time_t;
    // SAFETY: the time and result buffers are valid for the call.
    unsafe {
        let mut tm = std::mem::zeroed::<libc::tm>();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return String::new();
        }
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}
fn seconds(ms: u64) -> String {
    format!("{:.2} s", ms as f64 / 1000.)
}
pub(crate) fn number(value: u64) -> String {
    let mut n = value.to_string();
    for at in (1..n.len()).rev().skip(2).step_by(3) {
        n.insert(at, ',');
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gpu_totals_include_services_models_and_one_residual() {
        let mut gpu: MemoryCard =
            serde_json::from_value(json!({"name":"Atlas","used":17324,"free":1424,"models":{}})).unwrap();
        assert_eq!(gpu.holders(), vec![("Other".into(), 17324)]);
        gpu.services.insert("Speech".into(), 16314);
        gpu.models.insert("maple-7b".into(), 1000);
        assert_eq!(gpu.holders(), vec![("Speech".into(), 16314), ("maple-7b".into(), 1000), ("Other".into(), 10)]);
        assert_eq!(number(17324), "17,324");
        assert_eq!(number(10), "10");
        assert_eq!(number(1_048_576), "1,048,576");
        gpu.used = 17314;
        assert_eq!(gpu.holders().len(), 2);
        gpu.used = 400;
        assert_eq!(gpu.holders(), vec![("Other".into(), 400)]);
        gpu.used = 0;
        assert!(gpu.holders().is_empty());
    }
    #[test]
    fn metrics_match_input_and_active_views_refresh_faster() {
        let mut view = Models::default();
        let mut body = json!({"now":200,"models":[],"loads":[],"inflight":1,"requests":[
            {"model":"cedar","at":180,"status":200,"duration_ms":1802,"tokens":{"input_tokens":1025,"output_tokens":221,"tokens_per_second":124.5,"prompt_per_second":2056.1}}
        ]});
        view.update(API, 200, body.clone());
        assert!(view.next.is_some());
        let r = &view.snapshot.as_ref().unwrap().requests[0];
        assert_eq!(seconds(r.duration_ms), "1.80 s");
        let t = r.tokens.as_ref().unwrap();
        assert_eq!(
            (t.input_tokens, t.output_tokens, t.tokens_per_second, t.prompt_per_second),
            (Some(1025), Some(221), Some(124.5), Some(2056.1))
        );
        body["inflight"] = json!(0);
        view.update(API, 200, body);
        assert!(view.next.is_some_and(|at| at > Instant::now() + Duration::from_secs(3)));
        view.update(API, 502, Value::Null);
        assert!(view.snapshot.is_none());
    }
    fn sample_view(endpoint: &str, n: usize) -> Value {
        let models: Vec<_> =
            (0..n).map(|i| json!({"name":format!("oak-v2-{i}"),"state":"available","endpoint":endpoint})).collect();
        json!({"models":models,"now":100,"inflight":0,"loads":[],"requests":[{"model":"oak-v2-0","duration_ms":200,"status":200,"at":80}]})
    }

    fn draw_page(view: &mut Models, body: Value, width: i32) -> Canvas {
        let mut canvas = Canvas::new();
        let h = 800;
        canvas.start(width as u32, h, 1.);
        view.update(API, 200, body);
        view.draw(&mut canvas, Area { x: 220, y: 0, w: width - 220, h: h as i32 });
        canvas
    }

    #[test]
    fn explicit_job_usage_links_only_the_reported_model() {
        let mut view = Models::default();
        let data = sample_view("https://inference.example/v1", 2);
        let jobs = json!([{"id":19,"state":"running","recipe":"check","repo":"app","worker":"a"},
            {"id":20,"state":"running","recipe":"review","repo":"app","worker":"b","model_usage":[{"model":"oak-v2-1","input_tokens":140,"output_tokens":20}]}]);
        for (filter, expected) in [("model=oak-v2-0", false), ("model=oak-v2-1", true), ("", true)] {
            view.enter(filter);
            view.update(crate::forge::LIST, 200, jobs.clone());
            draw_page(&mut view, data.clone(), 1600);
            let links: Vec<_> = view.hits.iter().filter(|(_, a)| matches!(a, Action::Forge(_))).collect();
            assert_eq!(links.len(), usize::from(expected));
            if expected {
                let a = links[0].0;
                assert!(matches!(&view.click(a.x+4,a.y+4)[..],[Effect::Navigate(url)] if url=="#/jobs?job=20"));
            }
        }
    }

    #[test]
    fn filters_and_slot_toggle_do_not_issue_model_controls() {
        let mut view = Models::default();
        let data = sample_view("https://inference.example/v1", 2);
        let clicks: [fn(&Action) -> bool; 3] = [
            |a| matches!(a, Action::Errors(true)),
            |a| matches!(a, Action::Period(true)),
            |a| matches!(a, Action::Slots),
        ];
        for matches in clicks {
            draw_page(&mut view, data.clone(), 1600);
            let a = view.hits.iter().find(|(_, a)| matches(a)).unwrap().0;
            assert!(matches!(&view.click(a.x + 4, a.y + 4)[..], [Effect::Redraw]));
        }
        assert!(view.day && view.errors && view.slots);
    }
    #[test]
    fn unavailable_history_cannot_change_counts_or_averages() {
        let mut data = sample_view("https://example.org", 1);
        data["history_unavailable"] = json!(true);
        let mut view = Models::default();
        let first = draw_page(&mut view, data.clone(), 1600);
        data["requests"] = json!([]);
        let second = draw_page(&mut view, data, 1600);
        assert!(first.frame.data() == second.frame.data());
    }
    #[test]
    fn idle_view_has_a_bounded_refresh_deadline() {
        let mut view = Models::default();
        view.update(API, 200, sample_view("https://example.org", 1));
        assert!(view.next.is_some_and(
            |due| due > Instant::now() + Duration::from_secs(1) && due <= Instant::now() + Duration::from_secs(5)
        ));
    }

    #[test]
    fn copy_remote_client_configuration_and_disable_local_addresses() {
        let mut view = Models::default();
        for base in ["http://localhost:9090", "http://127.0.0.3", "http://[::1]:9000", "http://0.0.0.0:8080"] {
            draw_page(&mut view, sample_view(base, 1), 1300);
            assert!(!view.hits.iter().any(|(_, a)| matches!(a, Action::Copy(..))), "{base}");
        }
        let base = "https://inference.example/v1";
        draw_page(&mut view, sample_view(base, 1), 1300);
        let target = view.hits.iter().find(|(_, a)| matches!(a, Action::Copy(..))).unwrap().0;
        let result = view.click(target.x + 3, target.y + 3);
        let Effect::Copy(text) = &result[0] else { panic!() };
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), json!({"base_url":base,"model":"oak-v2-0"}));
    }

    #[test]
    fn large_catalog_does_not_push_requests_offscreen() {
        let mut view = Models::default();
        let mut data = sample_view("https://example.org/v1", 80);
        let canvas = draw_page(&mut view, data.clone(), 2580);
        data["requests"][0]["duration_ms"] = json!(11833);
        let other = draw_page(&mut view, data.clone(), 2580);
        let (first, _) = canvas.frame.data().as_chunks::<{ 2580 * 4 }>();
        let (second, _) = other.frame.data().as_chunks::<{ 2580 * 4 }>();
        assert!(first.iter().zip(second).skip(150).any(|(a, b)| a[1700 * 4..] != b[1700 * 4..]));
        let compact = draw_page(&mut view, data, 900);
        assert!(view.hits.iter().filter(|(a, _)| a.y < 48).count() > 3);
        assert_eq!(compact.width(), 900);
    }
    #[test]
    fn exact_ids_visible_and_timeouts_only_on_loaded_rows() {
        let mut v = Models::default();
        let mut data = sample_view("https://example.org", 1);
        let frame = draw_page(&mut v, data.clone(), 1600);
        data["models"][0]["name"] = json!("Oak-V2-0");
        let exact = draw_page(&mut v, data.clone(), 1600);
        assert!(frame.frame.data() != exact.frame.data());
        data["models"][0]["ttl"] = json!(3600);
        let off = draw_page(&mut v, data.clone(), 1600);
        assert!(exact.frame.data() == off.frame.data());
        data["models"][0]["state"] = json!("ready");
        let on = draw_page(&mut v, data.clone(), 1600);
        data["models"][0]["ttl"] = Value::Null;
        let other = draw_page(&mut v, data, 1600);
        assert!(on.frame.data() != other.frame.data());
    }
    #[test]
    fn all_equal_idle_slots_take_one_line() {
        let mut v = Models::default();
        let mut data = sample_view("https://example.org", 2);
        data["models"][0]["state"] = json!("ready");
        let slot = json!({"model":"oak-v2-0","busy":false,"context":279040});
        data["telemetry"] = json!({"gpus":[],"slots":[slot],"sizes":{}});
        let second = |view: &Models| {
            view.hits.iter().find(|(_, a)| matches!(a,Action::Control(id,_) if id=="oak-v2-1")).unwrap().0.y
        };
        let first = draw_page(&mut v, data.clone(), 1600);
        let y = second(&v);
        data["telemetry"]["slots"] = json!([slot, slot]);
        let both = draw_page(&mut v, data, 1600);
        assert_eq!(y, second(&v));
        assert!(first.frame.data() != both.frame.data());
    }
    #[test]
    fn errors_are_visible_even_with_all_five_stats_at_900() {
        let mut v = Models::default();
        let mut data = sample_view("https://example.org", 2);
        data["telemetry"] = json!({"gpus":[],"slots":[],"sizes":{},"queue":2});
        let first = draw_page(&mut v, data.clone(), 900);
        data["requests"][0]["status"] = json!(503);
        let error = draw_page(&mut v, data, 900);
        let end = 900 * 4 * 125;
        assert!(first.frame.data()[..end] != error.frame.data()[..end]);
    }
    #[test]
    fn zero_temperature_and_power_look_like_missing_readings() {
        let mut v = Models::default();
        let mut data = sample_view("https://example.org", 1);
        data["telemetry"] = json!({"gpus":[{"name":"Atlas","used":8,"free":3,"models":{}}],"slots":[],"sizes":{}});
        let missing = draw_page(&mut v, data.clone(), 900);
        data["telemetry"]["gpus"][0]["temp"] = json!(0);
        data["telemetry"]["gpus"][0]["power"] = json!(0.0);
        assert!(missing.frame.data() == draw_page(&mut v, data, 900).frame.data());
    }
    #[test]
    fn busy_slot_without_context_keeps_fast_refresh() {
        let mut v = Models::default();
        let mut data = sample_view("https://example.org", 1);
        data["telemetry"] =
            json!({"gpus":[],"sizes":{},"slots":[{"model":"oak-v2-0","busy":true,"context":null,"generated":14}]});
        draw_page(&mut v, data, 900);
        assert!(v.snapshot.unwrap().active());
        assert!(v.next.unwrap() < Instant::now() + Duration::from_secs(2));
    }
    #[test]
    fn refused_controls_keep_the_page_and_clear_after_recovery() {
        for status in [0, 400, 401, 403, 409, 500, 502] {
            let mut v = Models::default();
            let data = sample_view("https://example.org", 2);
            let initial = draw_page(&mut v, data.clone(), 1600);
            let target = v.hits.iter().find(|(_, a)| matches!(a,Action::Control(id,_) if id=="oak-v2-1")).unwrap().0;
            assert!(matches!(v.click(target.x + 3, target.y + 3)[0], Effect::Post(..)));
            v.update(API, status, Value::Null);
            assert_eq!(v.snapshot.as_ref().unwrap().models.len(), 2);
            let mut frame = Canvas::new();
            frame.start(1600, 800, 1.);
            v.draw(&mut frame, Area { x: 220, y: 0, w: 1380, h: 800 });
            let row = 1600 * 4 * target.y as usize;
            let end = row + 1600 * 4 * 28;
            assert!(frame.frame.data()[..row] == initial.frame.data()[..row]);
            assert!(frame.frame.data()[row..end] != initial.frame.data()[row..end]);
            assert!(draw_page(&mut v, data, 1600).frame.data() == initial.frame.data());
        }
    }
    #[test]
    fn action_result_is_visible_on_the_pressed_row() {
        let mut v = Models::default();
        let mut data = sample_view("https://example.org", 80);
        data["models"][0]["state"] = json!("ready");
        let ok = draw_page(&mut v, data.clone(), 1600);
        data["loads"] = json!([{"action":"unload","model":"oak-v2-0","at":90,"duration_ms":11,"error":"Still loaded"}]);
        let bad = draw_page(&mut v, data, 1600);
        let area = 1600 * 4 * 205..1600 * 4 * 280;
        assert!(ok.frame.data()[area.clone()] != bad.frame.data()[area]);
    }
}
