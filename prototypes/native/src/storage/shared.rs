// Status, links and summary layout common to Storage and Backups.
pub use crate::shell::header::{Stat, hero, hero_height, inset, strip};
use crate::{
    paint::*,
    shell::header,
    ui::{Area, Effect, Input},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use url::form_urlencoded;

pub const CRIT: u32 = 0xff8e99;
pub const STATUS: &str = "/api/status";

pub fn critical() -> u32 {
    if light() { 0xa32f40 } else { CRIT }
}

/// The one rule for a filling resource: amber from 80%, red from 90%. Below that a figure keeps its own color.
pub fn alarm(pct: f64) -> Option<u32> {
    if pct >= 90. {
        Some(critical())
    } else if pct >= 80. {
        Some(WARN)
    } else {
        None
    }
}

#[derive(Deserialize, Default, Clone, serde::Serialize)]
#[serde(default)]
pub struct Alert {
    pub kind: String,
    pub severity: String,
    pub subject: String,
    pub message: String,
}

#[derive(Deserialize, Default, Clone, serde::Serialize)]
#[serde(default)]
pub struct Guest {
    pub host: String,
    pub vmid: Option<u32>,
    pub name: Option<String>,
    pub kind: String,
    pub template: bool,
}

pub use crate::shell::identity::display;

pub fn title_case(id: &str) -> String {
    if id == "macbook" {
        return "MacBook".into();
    }
    let prefix = id.bytes().take_while(u8::is_ascii_lowercase).count();
    if (2..=4).contains(&prefix) && prefix < id.len() && id[prefix..].bytes().all(|b| b.is_ascii_digit()) {
        return id.to_ascii_uppercase();
    }
    let mut chars = id.chars();
    chars.next().map_or_else(String::new, |first| format!("{}{}", first.to_uppercase(), chars.as_str()))
}

pub fn ago(at: u64, short: bool) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let at = if at >= 1_000_000_000_000 { at / 1000 } else { at };
    let s = now.abs_diff(at);
    if now >= at && s < 45 {
        return "now".into();
    }
    let (d, h, m) = (s / 86400, s / 3600 % 24, s / 60 % 60);
    let duration = match (d, h, m) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{m}m"),
        (0, _, _) if m > 0 && !short => format!("{h}h {m}m"),
        (0, _, _) => format!("{h}h"),
        _ if h > 0 && !short => format!("{d}d {h}h"),
        _ => format!("{d}d"),
    };
    if at > now { format!("in {duration}") } else { format!("{duration} ago") }
}

pub fn route(view: &str, key: &str, id: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new()).append_pair(key, id).finish();
    format!("#/{view}?{query}")
}

pub fn fleet(host: &str) -> String {
    route("fleet", "host", host)
}

#[derive(Default)]
pub struct Page {
    updated: Option<Instant>,
    pub generated_at: u64,
    pub cached: bool,
    error: Option<u16>,
    pub target: String,
    pub(super) fresh: bool,
    pub scroll: i32,
    limit: i32,
    pub bounds: Option<Area>,
}

impl Page {
    pub fn enter(&mut self, query: &str, names: &[&str]) -> Vec<Effect> {
        let params = form_urlencoded::parse(query.trim_start_matches('?').as_bytes()).collect::<Vec<_>>();
        let key = names.iter().find_map(|name| params.iter().find(|(k, v)| k == name && !v.is_empty()));
        self.target = key.map_or_else(String::new, |(k, v)| format!("{k}:{v}"));
        self.fresh = !self.target.is_empty();
        self.scroll = 0;
        vec![Effect::Get(STATUS.into())]
    }

    pub fn restore(&mut self, at: u64, scroll: i32) {
        self.updated = Some(Instant::now());
        self.cached = true;
        self.generated_at = at;
        self.scroll = scroll;
    }

    pub fn read<T: DeserializeOwned>(&mut self, status: u16, body: Value) -> Option<T> {
        let generated_at = body["generated_at"].as_u64().unwrap_or_else(header::now);
        if (200..300).contains(&status)
            && let Ok(report) = serde_json::from_value(body)
        {
            self.updated = Some(Instant::now());
            self.cached = false;
            self.generated_at = generated_at;
            self.error = None;
            return Some(report);
        }
        self.error = Some(status);
        None
    }

    pub fn input(&mut self, event: Input) -> Vec<Effect> {
        match event {
            Input::Scroll(d) => self.scroll = self.scroll.saturating_add(d).clamp(0, self.limit),
            Input::Home => self.scroll = 0,
            Input::End => self.scroll = self.limit,
            Input::Up => self.scroll = (self.scroll - ROW).max(0),
            Input::Down => self.scroll = (self.scroll + ROW).min(self.limit),
            Input::Shortcut('r') => return vec![Effect::Get(STATUS.into())],
            _ => return vec![],
        }
        vec![Effect::Redraw]
    }

    pub fn position(&mut self, area: Area, height: i32, center: Option<i32>) -> i32 {
        self.limit = (height + 24 - area.h).max(0);
        if self.fresh
            && let Some(center) = center
        {
            self.scroll = center - area.h / 2;
            self.fresh = false;
        }
        self.scroll = self.scroll.clamp(0, self.limit);
        area.y - self.scroll
    }

    pub fn highlight(&self, c: &mut Canvas, row: Area, selected: bool) {
        let Area { x, y, w, h } = row;
        if selected {
            c.rect(x, y, w, h, mix(BG, MINT, 0.10));
            c.rect(x - 4, y, 2, h, MINT);
        }
    }

    /// Freshness and refresh at the right of the strip. `left` is where the page's own labels end.
    pub fn fresh(&self, c: &mut Canvas, page: Area, left: i32) -> Area {
        if self.cached {
            return header::fresh(c, page, left, WARN, &header::age(self.generated_at));
        }
        let elapsed = self.updated.map(|at| at.elapsed().as_secs());
        let (color, status) = match (self.error, elapsed) {
            (Some(0), _) => (WARN, "Offline".into()),
            (Some(_), _) => (WARN, "Error".into()),
            (None, None) => (DIM, String::new()),
            (None, Some(t)) if t >= 60 => (WARN, format!("{}m ago", t / 60)),
            (None, Some(t)) => (MINT, format!("{t}s ago")),
        };
        header::fresh(c, page, left, color, &status)
    }

    /// Until the first report arrives the page is its title and why there is nothing under it.
    pub fn gate(&self, c: &mut Canvas, a: Area, title: &str) -> bool {
        if self.updated.is_some() {
            return false;
        }
        let msg = match self.error {
            Some(0) => "Server unreachable.".into(),
            Some(code) if (200..300).contains(&code) => "Invalid status response.".into(),
            Some(code) => format!("Status failed (HTTP {code})."),
            None => "Loading…".into(),
        };
        let h = hero_height(a);
        hero(c, a, title, &[], 0);
        c.text(a.x, a.y + h + 32, 14, if self.error.is_some() { WARN } else { SUB }, &msg, a.w);
        true
    }
}

pub fn warning(c: &mut Canvas, x: i32, y: i32, ink: u32) {
    c.icon(Icon::Warning, x, y, 16, ink);
}

pub fn disclosure(c: &mut Canvas, x: i32, mid: i32, open: bool) {
    if open {
        c.icon(Icon::Down, x, mid, 16, SUB);
    } else {
        c.chevron(x - 2, mid);
    }
}

pub fn ellipsis(c: &mut Canvas, x: i32, y: i32, tone: u32, text: &str, width: i32) -> i32 {
    if c.measure(BODY, text) <= width {
        return c.text(x, y, BODY, tone, text, width);
    }
    let end = c.text(x, y, BODY, tone, text, width - c.measure(BODY, "…"));
    c.text(end, y, BODY, tone, "…", x + width - end)
}

// Only label or draw a completely full pool when no bytes remain available.
pub fn disk_percent(pct: f64, available: Option<u64>) -> String {
    if pct >= 99.5 && available.is_some_and(|v| v > 0) { "<100%".into() } else { format!("{pct:.0}%") }
}

pub fn disk_ticks(fraction: f64, available: Option<u64>, ticks: i32) -> i32 {
    let used = (fraction * ticks as f64).round() as i32;
    used.max(i32::from(fraction > 0.)).min(ticks - i32::from(available.is_some_and(|v| v > 0)))
}

pub fn right(c: &mut Canvas, x: i32, y: i32, size: i32, tone: u32, text: &str, max: i32) {
    let width = c.text(0, -100, size, tone, text, max);
    c.text(x - width, y, size, tone, text, max);
}

// Use Canvas' glyph advances so long names and messages also fit at fractional scales.
pub fn wrap(c: &mut Canvas, text: &str, size: i32, width: i32) -> Vec<String> {
    let mut lines = vec![];
    let mut line = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let len = c.measure(size, word);
        if !line.is_empty() && used + len + 5 > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        if !line.is_empty() {
            line.push(' ');
            used += 5;
        }
        if len > width {
            for ch in word.chars() {
                let n = c.measure(size, &ch.to_string());
                if !line.is_empty() && used + n > width {
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                line.push(ch);
                used += n;
            }
        } else {
            line.push_str(word);
            used += len;
        }
    }
    lines.push(line);
    lines
}

pub fn visible_controls<T>(c: &mut Canvas, hits: &mut [(Area, T)], viewport: Area) {
    for (a, _) in hits {
        let end = (a.y + a.h).min(viewport.y + viewport.h);
        a.y = a.y.max(viewport.y);
        a.h = (end - a.y).max(0);
        if a.h > 0 {
            c.control(*a, 4);
        }
    }
}
