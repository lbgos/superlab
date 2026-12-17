mod resume;
pub(crate) use resume::Saved;
mod page;
mod quotas;
mod running;
mod usage;

use crate::paint::{BG, BODY, Canvas, DIM, EDGE, MINT, ROW, SERIES, SUB, WARN, WHITE, baseline, mix};
use crate::shell::header::{self, Stat};
use crate::ui::{Area, Effect, Input, Screen};
use page::{Page, date, relative, stamp};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const STATUS: &str = "/api/status";
const TRAFFIC: &str = "/api/cliproxy";
const QUOTAS: &str = "/api/quotas";
const REFRESH: &str = "/api/quotas/refresh";
const TRIAGE: &str = "/api/triage";
const RED: u32 = 0xff827b;

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, Deserialize)]
pub(crate) enum Tab {
    #[default]
    Usage,
    Quotas,
    Running,
}

impl Tab {
    pub(crate) fn route(self) -> &'static str {
        match self {
            Self::Usage => "#/agents",
            Self::Quotas => "#/agents?tab=quotas",
            Self::Running => "#/agents?tab=running",
        }
    }
}

#[derive(Clone)]
enum Action {
    Tab(Tab),
    Period(usize),
    Metric(usize),
    Model(String),
    Board(usize),
    Fold(Section),
    Provider(String),
    MoveAccount(String),
    Sort,
    Search,
    Clear,
    Refresh(Option<String>),
    Triage,
}

#[derive(Clone, Copy)]
enum Section {
    Totals,
    Breakdown,
    Sessions,
    Processes,
    Gpus,
}

#[derive(serde::Serialize, Deserialize)]
struct Feed<T> {
    data: Option<T>,
    #[serde(skip)]
    failure: Option<String>,
}

impl<T> Default for Feed<T> {
    fn default() -> Self {
        Self { data: None, failure: None }
    }
}

fn failure(status: u16) -> String {
    match status {
        0 => "Server unreachable".into(),
        404 => "Source unavailable".into(),
        429 => "Rate limited. Try again later.".into(),
        _ => format!("Request failed (HTTP {status})"),
    }
}

impl<T: DeserializeOwned> Feed<T> {
    fn update(&mut self, status: u16, body: Value) {
        self.failure = if !(200..300).contains(&status) {
            Some(failure(status))
        } else if let Ok(data) = serde_json::from_value(body) {
            self.data = Some(data);
            None
        } else {
            Some("Invalid response".into())
        };
    }

    fn show(&self, page: &mut Page, name: &str) -> Option<&T> {
        if let Some(error) = &self.failure {
            let cached = if self.data.is_some() { ". Showing cached data." } else { "" };
            page.note(&format!("{name} · {error}{cached}"), WARN);
        } else if self.data.is_none() {
            page.note(&format!("Loading {name}…"), DIM);
        }
        self.data.as_ref()
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Source<T> {
    data: Option<T>,
    #[serde(default)]
    stale: bool,
    ok_at: Option<u64>,
    error: Option<String>,
}

impl<T> Source<T> {
    fn show(&self, page: &mut Page, name: &str) -> Option<&T> {
        if self.stale || self.error.is_some() || self.data.is_none() {
            let state = match (&self.data, self.ok_at) {
                (None, _) => "Unavailable".into(),
                (_, Some(t)) => format!("Stale · updated {}", relative(t, page.now)),
                _ => "Stale".into(),
            };
            let error = self.error.as_ref().map_or(String::new(), |s| format!(" · {s}"));
            page.note(&format!("{name} · {state}{error}"), WARN);
        }
        self.data.as_ref()
    }
}

#[derive(Default)]
pub struct Ai {
    generated_at: u64,
    pub(crate) tab: Tab,
    usage: usage::Usage,
    running: running::Running,
    quotas: quotas::Quotas,
    folded: [bool; 5],
    scroll: i32,
    max_scroll: i32,
    hits: Vec<(Area, Action)>,
    viewport: Option<Area>,
    /// Height of the strip in the last frame; nothing under it answers the pointer.
    strip: i32,
    hints: Vec<(Area, String)>,
    hint: Option<usize>,
}

fn param(query: &str, key: &str) -> Option<String> {
    let value = query
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, v)| *k == key && !v.is_empty())?
        .1;
    let mut bytes = value.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                hex(bytes.next()?)? * 16 + hex(bytes.next()?)?
            }
            _ => b,
        });
    }
    String::from_utf8(out).ok()
}

impl Ai {
    pub(crate) fn reorder(&mut self) -> &mut crate::ui::reorder::Reorder {
        &mut self.quotas.drag
    }

    pub(crate) fn load_quota_order(&mut self, saved: &[String]) {
        self.quotas.load_order(saved);
    }

    pub(crate) fn drop_account(&mut self, (x, y): (i32, i32)) -> Option<Vec<String>> {
        let a = self.viewport?;
        let body = Area { y: a.y + self.strip, h: a.h - self.strip, ..a };
        self.quotas.finish_drag(x, y, body)
    }

    pub fn interrupt(&mut self) {
        self.running.asking = false;
        self.quotas.interrupt();
    }

    pub fn quota_deadline(&self) -> Option<Instant> {
        if self.tab == Tab::Quotas { self.quotas.deadline() } else { None }
    }

    pub fn poll_quotas(&mut self) -> Option<Effect> {
        self.quotas.read()
    }
}

impl Screen for Ai {
    fn enter(&mut self, query: &str) -> Vec<Effect> {
        self.quotas.drag.cancel();
        self.running.target = param(query, "proc")
            .map(|v| format!("proc:{v}"))
            .or_else(|| param(query, "session").map(|v| format!("session:{v}")));
        self.running.jump = self.running.target.is_some();
        if let Some(target) = &self.running.target {
            let section = if target.starts_with("proc:") { Section::Processes } else { Section::Sessions };
            self.folded[section as usize] = false;
        }
        self.tab = match param(query, "tab").as_deref() {
            _ if self.running.jump => Tab::Running,
            Some("running") => Tab::Running,
            Some("quotas") => Tab::Quotas,
            _ => Tab::Usage,
        };
        self.scroll = 0;
        self.hits.clear();
        self.hints.clear();
        self.hint = None;
        self.usage.probe = None;
        self.quotas.focus = false;
        if self.tab == Tab::Quotas {
            self.quotas.enter(Instant::now());
        }
        let mut effects = self.refresh();
        if self.tab == Tab::Running && !self.running.asking {
            effects.push(Effect::Get(TRIAGE.into()));
        }
        effects
    }

    fn refresh(&mut self) -> Vec<Effect> {
        let mut effects = vec![Effect::Get(STATUS.into())];
        match self.tab {
            Tab::Usage => effects.push(Effect::Get(TRAFFIC.into())),
            Tab::Quotas => effects.extend(self.quotas.read()),
            _ => {}
        }
        effects
    }

    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        match path {
            STATUS => {
                let generated_at = body["generated_at"].as_u64();
                self.running.feed.update(status, body);
                if self.running.feed.failure.is_none() {
                    self.generated_at = generated_at.unwrap_or_else(header::now);
                    self.running.cached = false;
                }
            }
            TRAFFIC => self.usage.update(status, body),
            QUOTAS => self.quotas.update(status, body, Instant::now()),
            REFRESH => self.quotas.refreshed(status, body, Instant::now()),
            TRIAGE => self.running.triage(status, body),
            _ => return vec![],
        }
        vec![Effect::Redraw]
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hits.iter().any(|(area, _)| area.contains(x, y))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if !self.viewport.is_some_and(|a| a.contains(x, y)) {
            return vec![];
        }
        let body = self.viewport.is_some_and(|a| y >= a.y + self.strip);
        self.hint = self.hints.iter().position(|(a, _)| body && a.contains(x, y));
        let action = self.hits.iter().rev().find(|(a, _)| a.contains(x, y)).map(|(_, a)| a.clone());
        let mut effects = vec![Effect::Redraw];
        if action.is_some() {
            self.hint = None;
            self.usage.probe = None;
        }
        let focus = matches!(action, Some(Action::Search | Action::Clear));
        if self.quotas.focus != focus {
            self.quotas.focus = focus;
            effects.push(Effect::Focus(focus));
        }
        match action {
            Some(Action::Tab(tab)) => effects.push(Effect::Navigate(tab.route().into())),
            Some(Action::Triage) if !self.running.cached && self.running.enabled && !self.running.asking => {
                self.running.asking = true;
                self.running.advice = None;
                effects.push(Effect::Post(TRIAGE.into(), json!({})));
            }
            Some(Action::Refresh(id)) => effects.extend(self.quotas.request(id)),
            Some(Action::Sort) => self.quotas.next_sort(),
            Some(Action::Clear) => self.quotas.search.clear(),
            Some(Action::Provider(p)) => self.quotas.provider = p,
            Some(Action::MoveAccount(id)) => self.quotas.drag.begin(id, y),
            Some(Action::Period(i)) => self.usage.change_period(i),
            Some(Action::Metric(i)) => self.usage.metric = i,
            Some(Action::Model(model)) => self.usage.select(model),
            Some(Action::Board(i)) => self.usage.board = i,
            Some(Action::Fold(section)) => self.folded[section as usize] ^= true,
            None if self.tab == Tab::Usage && body => self.usage.hover(x, y),
            _ => {}
        }
        effects
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        match event {
            Input::Hover(x, y) if self.quotas.drag.active() => {
                self.quotas.drag.hover(x, y);
                return vec![Effect::Redraw];
            }
            Input::Blur | Input::Escape if self.quotas.drag.active() => {
                self.quotas.drag.cancel();
                return vec![Effect::Redraw];
            }
            Input::Hover(x, y) => {
                let before = (self.hint, self.usage.probe);
                let body = self.viewport.is_some_and(|a| y >= a.y + self.strip);
                self.hint = self.hints.iter().position(|(a, _)| body && a.contains(x, y));
                if body && self.tab == Tab::Usage {
                    self.usage.hover(x, y);
                } else {
                    self.usage.probe = None;
                }
                return if before != (self.hint, self.usage.probe) { vec![Effect::Redraw] } else { vec![] };
            }
            Input::Blur | Input::Escape if self.hint.take().is_some() && !self.quotas.focus => {
                return vec![Effect::Redraw];
            }
            _ => {}
        }
        if self.quotas.focus && !matches!(event, Input::Scroll(_)) {
            match event {
                Input::Text(s) => self.quotas.search.extend(
                    s.chars()
                        .filter(|c| !c.is_control())
                        .take(128usize.saturating_sub(self.quotas.search.chars().count())),
                ),
                Input::Backspace => {
                    self.quotas.search.pop();
                }
                Input::Delete => self.quotas.search.clear(),
                Input::Blur | Input::Enter | Input::Escape | Input::Tab => {
                    self.quotas.focus = false;
                    return vec![Effect::Focus(false), Effect::Redraw];
                }
                _ => return vec![],
            }
            self.scroll = 0;
        } else {
            match event {
                Input::Scroll(delta) => {
                    let next = self.scroll.saturating_add(delta).clamp(0, self.max_scroll);
                    if next == self.scroll && self.usage.probe.is_none() && self.hint.is_none() {
                        return vec![];
                    }
                    self.scroll = next;
                    self.hint = None;
                    self.usage.probe = None;
                }
                Input::Tab if self.tab == Tab::Quotas => {
                    self.quotas.focus = true;
                    self.scroll = 0;
                    return vec![Effect::Focus(true), Effect::Redraw];
                }
                Input::Up => return self.input(Input::Scroll(-48)),
                Input::Down => return self.input(Input::Scroll(48)),
                _ if self.tab == Tab::Usage => return self.usage.input(event),
                _ => return vec![],
            }
        }
        vec![Effect::Redraw]
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        self.viewport = Some(area);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let column = header::inset(area);
        let (x, w) = (column.x, column.w.max(1));
        let bar = crate::shell::chrome::head(c.height());
        self.strip = bar;
        let top = area.y + bar;
        let body = Area { y: top, h: area.h - bar, ..area };
        self.quotas.drag.scroll(body, &mut self.scroll, self.max_scroll);
        let mark = c.mark();
        loop {
            self.hits.clear();
            self.hints.clear();
            c.rect(area.x, area.y, area.w, area.h, BG);
            let mut p = Page {
                c,
                folded: &self.folded,
                hints: &mut self.hints,
                hits: &mut self.hits,
                now,
                x,
                w,
                top,
                y: top - self.scroll,
            };
            let goal = match self.tab {
                Tab::Running => self.running.draw(&mut p),
                Tab::Usage => {
                    self.usage.draw(&mut p);
                    None
                }
                Tab::Quotas => {
                    self.quotas.draw(&mut p);
                    self.quotas.drag.marker(p.c, body);
                    None
                }
            };
            self.max_scroll = (p.y + self.scroll + 24 - (area.y + area.h)).max(0);
            let scroll =
                goal.map_or(self.scroll, |y| self.scroll + y - top - (area.h - bar) / 2).clamp(0, self.max_scroll);
            if scroll != self.scroll {
                self.scroll = scroll;
                c.rewind(mark);
                continue;
            }
            header::strip(p.c, area);
            p.top = area.y;
            let compact = w < 620;
            let running = self.running.label();
            let on = |tab| self.tab == tab;
            let labels =
                [("Usage", on(Tab::Usage), 0), ("Quotas", on(Tab::Quotas), 0), (running.as_str(), on(Tab::Running), 0)];
            let (tabs, _) = header::tabs(p.c, area, header::lead(area), &labels);
            for (hit, tab) in tabs.into_iter().zip([Tab::Usage, Tab::Quotas, Tab::Running]) {
                p.control(hit, 6, Action::Tab(tab));
            }
            p.y = area.y + (bar - 28) / 2;
            match self.tab {
                Tab::Usage if !compact => self.usage.controls(&mut p),
                Tab::Quotas => self.quotas.refresh_button(&mut p),
                Tab::Running if self.running.enabled => {
                    p.button(
                        x + w - 94,
                        p.y,
                        94,
                        if self.running.asking { "Asking…" } else { "Triage advice" },
                        (!self.running.cached && !self.running.asking).then_some(Action::Triage),
                    );
                }
                _ => {}
            }
            break;
        }
        if let Some((r, text)) = self.hint.and_then(|i| self.hints.get(i)) {
            let width = (text.lines().map(|line| c.measure(BODY, line)).max().unwrap_or(0) + 26).min(w);
            let left = r.x.min(x + w - width).max(x);
            let lines = page::lines(c, width - 24, text);
            let h = 16 + 19 * lines.len() as i32;
            let below = r.y + r.h + 6;
            let y = if below + h <= area.y + area.h { below } else { (r.y - h - 6).max(top) };
            c.rounded(left, y, width, h, 7, EDGE);
            c.rounded(left + 1, y + 1, width - 2, h - 2, 6, crate::paint::PANEL);
            for (i, line) in lines.iter().enumerate() {
                c.text(left + 12, y + 22 + 19 * i as i32, BODY, WHITE, line, width - 22);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_ai_only_advances_on_accepted_reports() {
        let mut ai = Ai::default();
        let good = json!({"generated_at":23,"agents":{"data":[]},"gpus":{"data":[]},"heartbeats":[],"alerts":[]});
        ai.update(STATUS, 200, good.clone());
        ai.running.cached = true;
        ai.update(STATUS, 200, json!({"generated_at":42,"agents":"bad"}));
        assert!(ai.running.cached && ai.running.feed.data.is_some());
        assert_eq!(ai.generated_at, 23);
        ai.update(STATUS, 200, good);
        assert!(!ai.running.cached);
    }

    #[test]
    fn cached_traffic_requires_a_decoded_replacement() {
        let mut ai = Ai::default();
        let good = json!({"data":{"periods":[]}});
        ai.update(TRAFFIC, 200, good.clone());
        ai.usage.cached = true;
        ai.update(TRAFFIC, 200, json!({"data":{"periods":"bad"}}));
        assert!(ai.usage.cached);
        ai.update(TRAFFIC, 200, good);
        assert!(!ai.usage.cached);
    }

    #[test]
    fn sticky_tabs_keep_the_menu_clear_and_disabled_refresh_has_no_target() {
        let mut ai = Ai::default();
        let mut c = Canvas::new();
        let a = Area { x: 0, y: 0, w: 340, h: 280 };
        ai.enter("tab=quotas");
        let accounts = (0..8)
            .map(|i| {
                json!({
                    "id":i.to_string(), "label":"Team", "provider":"codex", "status":"ok",
                    "windows":[{"label":"Weekly","remaining_pct":25}], "can_refresh":false, "can_reset":false
                })
            })
            .collect::<Vec<_>>();
        ai.update(QUOTAS, 200, json!({"accounts":accounts, "updated_at":100, "stale":false, "can_refresh_all":false}));
        c.start(340, 280, 1.);
        ai.draw(&mut c, a);
        assert!(!ai.clickable(18, 18));
        assert!(!ai.clickable(280, 18));
        assert!(ai.clickable(62, 18));
        assert!(ai.input(Input::Scroll(-48)).is_empty());
        assert!(!ai.input(Input::Scroll(128)).is_empty());
        c.start(340, 280, 1.);
        ai.draw(&mut c, a);
        assert!(ai.hits.iter().all(|(r, action)| matches!(action, Action::Tab(_)) || r.y >= ai.strip));
        assert!(!ai.hits.iter().any(|(_, action)| matches!(action, Action::Refresh(_))));
        assert!(ai.click(62, 18).iter().any(|e| matches!(e, Effect::Navigate(s) if s == "#/agents")));
    }

    #[test]
    fn folded_usage_sections_remove_controls_and_clamp_scroll() {
        let mut ai = Ai::default();
        let mut c = Canvas::new();
        let a = Area { x: 200, y: 0, w: 698, h: 514 };
        ai.enter("");
        ai.update(
            TRAFFIC,
            200,
            json!({"data":{"periods":[{
                "key":"7d","from":0,"step_secs":21600,"buckets":28,"models":0,"providers":0,
                "ok":0,"requests":0,"failures":0,"no_response":0,"latency":{},"statuses":[],
                "tokens":{"input":0,"output":0,"cache_read":0,"cache_write":0,"reasoning":0},
                "series":[],"top_models":[],"top_providers":[]
            }]}}),
        );
        let mut draw = |ai: &mut Ai| {
            c.start(1230, 704, 1.37);
            ai.draw(&mut c, a);
        };
        draw(&mut ai);
        ai.input(Input::Scroll(1000));
        draw(&mut ai);
        let board = |ai: &Ai| ai.hits.iter().any(|(_, a)| matches!(a, Action::Board(_)));
        let toggle = |ai: &mut Ai| {
            let &(r, _) = ai.hits.iter().find(|(_, a)| matches!(a, Action::Fold(Section::Breakdown))).unwrap();
            ai.click(r.x + 5, r.y + 6);
        };
        assert!(board(&ai));
        let before = ai.scroll;
        toggle(&mut ai);
        draw(&mut ai);
        assert!(!board(&ai));
        assert!(ai.scroll < before);
        toggle(&mut ai);
        draw(&mut ai);
        assert!(board(&ai));
    }

    #[test]
    fn running_links_reveal_the_target_section() {
        let mut ai = Ai::default();
        ai.folded[Section::Processes as usize] = true;
        ai.folded[Section::Sessions as usize] = true;
        ai.enter("proc=worker");
        assert!(!ai.folded[Section::Processes as usize]);
        assert!(ai.folded[Section::Sessions as usize]);
        ai.enter("session=agent%2Fworker");
        assert!(!ai.folded[Section::Sessions as usize]);
    }
}
