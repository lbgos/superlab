mod resume;
use crate::{
    hub::{Alert, Failure, Fleet, Status, power::Target},
    paint::*,
    shell::{
        chrome::head,
        header::{self, Stat},
        identity::{self, Tenant, display},
        route::{Page, param},
    },
    storage::shared::{alarm, critical, disk_percent, disk_ticks, wrap},
    ui::{
        Area, Input,
        reorder::{Reorder, grip},
    },
};
pub(crate) use resume::Saved;

mod detail;
pub mod guest_power;
use guest_power::{Row, Verb};
pub(crate) mod services;
#[cfg(test)]
mod shutdown;
mod workloads;
use detail::Detail;
use workloads::Filter;

const GROUP_IDS: [&str; workloads::GROUPS.len()] =
    ["media", "home", "net", "stor", "obs", "data", "agents", "build", "comp", "mail", "docs", "other"];

pub fn workload(name: &str) -> (&'static str, &'static str) {
    let index = workloads::classify_name(name);
    (GROUP_IDS[index], workloads::GROUPS[index].0)
}

#[derive(Clone)]
pub enum Action {
    Open(Detail),
    Personalize(String),
    Shutdown(Target),
    Guest(Target, Verb),
    Close,
    Filter(Filter),
    Range(u32),
    Mode(bool),
    Refresh,
    Navigate(Page),
}

impl Action {
    fn power(&self) -> Option<(&Target, Verb)> {
        match self {
            Self::Shutdown(t) => Some((t, Verb::Shutdown)),
            Self::Guest(t, verb) => Some((t, *verb)),
            _ => None,
        }
    }
}

struct Hover {
    at: (i32, i32),
    power: Option<(Target, Verb)>,
}

pub enum Request {
    Navigate(Page),
    Refresh,
    Shutdown((Target, Verb)),
}

struct Button {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    action: Action,
}

impl Button {
    fn new(x: i32, y: i32, w: i32, h: i32, action: Action) -> Self {
        Self { x, y, w, h, action }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum MapChange {
    Rates,
    Curves(i32),
    Scene,
}

pub struct View {
    pub power_row: Row,
    pub(crate) reorder: Reorder,
    host_order: Vec<String>,
    host_body: Option<Area>,
    hover: Option<Hover>,
    pub page: Page,
    pub detail: Option<Detail>,
    pub personalize: Option<String>,
    pub detail_scroll: i32,
    detail_height: i32,
    pub filter: Filter,
    pub data: Option<Result<Fleet, Failure>>,
    pub minutes: u32,
    pub busy: bool,
    pub cached: bool,
    pub memory: bool,
    pub scroll: i32,
    /// Top of the activity chart in percent, shared by every row.
    ceiling: f64,
    buttons: Vec<Button>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            power_row: Row::default(),
            reorder: Reorder::default(),
            host_order: Vec::new(),
            host_body: None,
            hover: None,
            page: Page::Hosts,
            detail: None,
            personalize: None,
            detail_scroll: 0,
            detail_height: 0,
            filter: Filter::All,
            data: None,
            minutes: 360,
            busy: false,
            cached: false,
            memory: false,
            scroll: 0,
            ceiling: 100.,
            buttons: Vec::new(),
        }
    }
}

fn clock(t: u64) -> String {
    format!("{:02}:{:02}", t / 3600 % 24, t / 60 % 60)
}

fn age(t: u64) -> String {
    if t < 60 {
        format!("{t}s")
    } else if t < 3600 {
        format!("{}m", t / 60)
    } else {
        format!("{}h {}m", t / 3600, t % 3600 / 60)
    }
}

/// Geometry shared by the Hosts table and the Workloads map.
struct Layout {
    /// Page edges: the rail on the left and the window on the right.
    x0: i32,
    x1: i32,
    /// Content edges inside the gutters.
    left: i32,
    right: i32,
    /// Height of the sticky strip.
    top: i32,
    plot: i32,
    plot_width: i32,
    metrics: [i32; 3],
    phone: bool,
    compact: bool,
    bottom: i32,
}

impl Layout {
    fn new(c: &Canvas, x1: i32, bottom: i32, rail: i32, page: Page) -> Self {
        let area = Area { x: rail, y: 0, w: x1 - rail, h: bottom };
        let column = if page == Page::Workloads { header::full_width(area) } else { header::inset(area) };
        let (left, width) = (column.x, column.w);
        let right = left + width;
        let phone = width < 592;
        let identity = (width * 23 / 100).clamp(200, 258);
        let plot = if phone { left } else { left + identity };
        let plot_width = if phone { width } else { width - identity - (width * 347 / 1000).clamp(240, 388) };
        let m = plot + plot_width + (width / 35).min(32);
        let metrics = if phone {
            [left, left + width / 3, left + width * 2 / 3]
        } else {
            [m, m + (right - m) * 32 / 100, m + (right - m) * 68 / 100]
        };
        Self {
            x0: rail,
            x1,
            left,
            right,
            top: head(c.height()),
            plot,
            plot_width,
            metrics,
            phone,
            compact: phone || bottom < 640,
            bottom,
        }
    }

    /// Clips a hit target to the scrolling region under the strip.
    fn visible(&self, a: Area, top: i32) -> Option<Area> {
        let y = a.y.max(top);
        let h = (a.y + a.h).min(self.bottom) - y;
        (h > 0).then_some(Area { y, h, ..a })
    }

    fn row(&self, c: &mut Canvas, top: i32, height: i32, fleet: &Fleet, host: &crate::hub::Host, view: &View) {
        let Self { left, right, plot, plot_width, metrics, phone, .. } = *self;
        let s = &fleet.status;
        let report = host.fresh();
        let face = identity::face(&host.id);
        let color = if report.is_some() { face.hue } else { DIM };
        c.rect(left, top, right - left, 1, EDGE);
        let dragging = view.reorder.source(&host.id);
        if dragging || view.detail.as_ref().is_some_and(|d| d.host() == Some(&host.id)) {
            c.rect(left, top + 1, right - left, height - 1, mix(BG, MINT, 0.06));
            c.rect(left, top + 1, 2, height - 1, MINT);
        }
        let center = if phone { top + 36 } else { top + height / 2 };
        if s.hosts.len() > 1 {
            grip(c, left - 9, center, dragging);
        }
        let art_width =
            if phone { 48 } else { (height * 78 / 100).clamp(56, 100).min(if plot - left < 220 { 60 } else { 100 }) };
        face.draw(c, left + if phone { 2 } else { 4 }, center, art_width);
        let x = left + art_width + if phone || plot - left < 220 { 14 } else { 18 };
        let room = if phone { right - x - 28 } else { plot - x - 12 };
        let name = if phone || height < 96 { 18 } else { 21 };
        let (running, total) = s.guests(host);
        // One line under the name at most: guests on a hypervisor, or why a host has no readings.
        let meta = if report.is_none() {
            Some(host.label().to_owned())
        } else {
            (host.kind == "proxmox").then(|| format!("{running} / {}", crate::ui::count(total, "guest")))
        };
        let ink = if report.is_some() { WHITE } else { SUB };
        if let Some(meta) = meta {
            c.text(x, center - 2, name, ink, &display(&host.id), room);
            c.text(x, center + 19, 14, if report.is_some() { SUB } else { WARN }, &meta, room);
        } else {
            c.text(x, center + name / 3, name, ink, &display(&host.id), room);
        }
        c.chevron(right - 14, center);

        let pad = if phone { 0 } else { (height * 16 / 100).clamp(10, 24) };
        let rows = if phone { 8 } else { (height - 2 * pad) * 3 / 14 };
        let graph_y = if phone { top + 72 } else { top + (height - rows * 14 / 3) / 2 };
        let middle = graph_y + rows * 7 / 3 + 5;
        if let Some(history) = &fleet.history {
            let values = history.columns(&host.id, view.memory, (plot_width / 4).max(1) as usize);
            for (i, v) in values.iter().enumerate() {
                let level = v.map_or(0, |v| level(v, rows, view.ceiling));
                for r in 0..rows {
                    let fill = if r >= level {
                        0x15181c
                    } else if r + 1 == level {
                        color
                    } else {
                        mix(BG, color, 0.30 + 0.6 * (r + 1) as f32 / level as f32)
                    };
                    c.rect(plot + i as i32 * 4, graph_y + (rows - 1 - r) * 14 / 3, 3, 3, fill);
                }
            }
            // An offline host says how long ago over the gap its samples left.
            let quiet = values.iter().rev().take_while(|v| v.is_none()).count() as i32 * 4;
            let note = if report.is_some() {
                (quiet >= plot_width).then(|| "No samples".to_owned())
            } else {
                host.ok_at.map(|t| age(s.generated_at.saturating_sub(t)))
            };
            if let Some(note) = note {
                let width = c.measure(13, &note) + if report.is_none() { 22 } else { 0 };
                if quiet >= width + 16 && width + 16 <= plot_width {
                    let x = plot + plot_width - width - 8;
                    c.rect(x - 8, middle - 14, width + 16, 20, BG);
                    if report.is_none() {
                        c.disconnected(x, middle - 11, DIM);
                    }
                    c.text(x + width - c.measure(13, &note), middle, 13, SUB, &note, width);
                }
            }
        } else if !view.busy {
            c.text(plot, middle, 13, DIM, "No history", plot_width);
        }

        let cpu = report.and_then(|r| r.cpu.as_ref()).map(|v| v.busy_pct);
        let values = [cpu, report.and_then(|r| r.memory_pct()), s.disk_pct(host)];
        let free = s.fullest(host).and_then(|(_, p)| p.available_bytes);
        let y = if phone { top + 140 } else { center - 2 };
        let size = if phone {
            15
        } else if right - metrics[2] < 90 {
            17
        } else {
            21
        };
        for i in 0..3 {
            let mut x = metrics[i];
            if phone {
                x = c.text(x, y, 12, DIM, ["CPU", "Mem", "Disk"][i], 40) + 6;
            }
            let Some(v) = values[i] else {
                c.text(x, y, size, DIM, "—", 24);
                continue;
            };
            // CPU wears the host's hue. Memory and disk stay neutral until they turn amber, then red.
            let (ink, text) = match i {
                0 => (color, format!("{v:.1}%")),
                1 => (alarm(v).unwrap_or(WHITE), format!("{v:.0}%")),
                _ => (alarm(v).unwrap_or(WHITE), disk_percent(v, free)),
            };
            reading(c, x, y, size, ink, &text);
            if !phone {
                let ticks = ((metrics.get(i + 1).copied().unwrap_or(right - 24) - x - 12) / 4).clamp(8, 20);
                let used = disk_ticks(v / 100., if i == 2 { free } else { None }, ticks);
                for j in 0..ticks {
                    let fill = if j >= used {
                        mix(BG, WHITE, 0.17)
                    } else if ink == WHITE {
                        DIM
                    } else {
                        ink
                    };
                    c.rect(x + j * 4, y + 12, 2, 8, fill);
                }
            }
        }
    }
}

/// Lit dots for a sample: linear up to the chart's ceiling, and never fewer than one, so a quiet
/// host reads as quiet but still shows that it reported.
fn level(value: f64, rows: i32, ceiling: f64) -> i32 {
    (((value / ceiling).clamp(0., 1.) * rows as f64).round() as i32).clamp(1, rows)
}

/// The top of the chart: 25%, 50% or 100%, whichever first holds the highest sample on show.
/// Every host shares it, so rows compare with each other.
fn ceiling(peak: f64) -> f64 {
    [25., 50.].into_iter().find(|top| peak <= *top).unwrap_or(100.)
}

/// A percentage with a smaller sign, as large readings are set in the reference.
fn reading(c: &mut Canvas, x: i32, y: i32, size: i32, tone: u32, value: &str) -> i32 {
    let digits = value.strip_suffix('%').unwrap_or(value);
    let end = c.text(x, y, size, tone, digits, 96);
    if digits.len() == value.len() { end } else { c.text(end + 1, y, (size * 2 / 3).max(12), tone, "%", size) }
}

fn control(c: &mut Canvas, buttons: &mut Vec<Button>, a: Area, action: Action) {
    c.control(a, 6);
    buttons.push(Button::new(a.x, a.y, a.w, a.h, action));
}

/// One framed switch. The chosen option sits on a raised tile.
fn switch<S: AsRef<str>>(
    c: &mut Canvas,
    l: &Layout,
    buttons: &mut Vec<Button>,
    a: Area,
    options: &[(S, bool, Action)],
) {
    frame(c, a);
    let count = options.len() as i32;
    for (i, (label, on, action)) in options.iter().enumerate() {
        let cell = Area { x: a.x + i as i32 * a.w / count, w: a.w / count, ..a };
        if *on {
            c.rounded(cell.x + 2, cell.y + 2, cell.w - 4, cell.h - 4, 5, EDGE);
        }
        l.hit(c, buttons, cell, action.clone());
        let label = label.as_ref();
        let x = cell.x + (cell.w - c.measure(14, label)) / 2;
        c.text(x, baseline(cell.y, cell.h, 14), 14, if *on { WHITE } else { SUB }, label, cell.w);
    }
}

fn frame(c: &mut Canvas, a: Area) {
    c.rounded(a.x, a.y, a.w, a.h, 7, EDGE);
    c.rounded(a.x + 1, a.y + 1, a.w - 2, a.h - 2, 6, 0x17191c);
}

impl View {
    pub fn enter(&mut self, page: Page, query: &str) {
        self.buttons.clear();
        self.power_row = Row::default();
        self.page = page;
        self.scroll = 0;
        self.detail_scroll = 0;
        self.detail_height = 0;
        self.busy = false;
        self.filter = match param(query, "state").as_str() {
            "running" => Filter::Running,
            "stopped" => Filter::Stopped,
            "other" => Filter::Other,
            _ => Filter::All,
        };
        let host = param(query, "host");
        let guest = param(query, "guest");
        let pool = param(query, "pool");
        let group = param(query, "group").to_ascii_lowercase();
        self.detail = if !pool.is_empty() {
            pool.split_once('/')
                .map(|(h, name)| Detail::Pool(h.into(), name.into()))
                .or_else(|| (!host.is_empty()).then_some(Detail::Pool(host, pool)))
        } else if let Some((owner, key)) = guest.split_once('/')
            && !owner.is_empty()
            && (host.is_empty() || host == owner)
            && let Ok(vmid) = key.rsplit('/').next().unwrap_or_default().parse::<u32>()
        {
            Some(Detail::Guest { host: owner.into(), vmid, seek: true })
        } else if !host.is_empty() {
            Some(Detail::Host(host))
        } else if self.page == Page::Workloads {
            GROUP_IDS
                .iter()
                .enumerate()
                .find(|(i, key)| **key == group || workloads::GROUPS[*i].0.eq_ignore_ascii_case(&group))
                .map(|(i, _)| Detail::Group(i, self.filter))
        } else {
            None
        };
    }

    pub fn input(&mut self, event: Input) -> bool {
        if self.reorder.active() {
            match event {
                Input::Escape => {
                    self.reorder.cancel();
                    return true;
                }
                Input::Hover(x, y) => {
                    self.reorder.hover(x, y);
                    return true;
                }
                _ => {}
            }
        }
        if let Input::Hover(x, y) = event {
            let power = self.button_at(x, y).and_then(|b| b.action.power()).map(|(t, v)| (t.clone(), v));
            self.hover = Some(Hover { at: (x, y), power });
            return false;
        }
        let scroll = if self.detail.is_some() { &mut self.detail_scroll } else { &mut self.scroll };
        *scroll = match event {
            Input::Home => 0,
            Input::End => i32::MAX,
            Input::Down => scroll.saturating_add(60),
            Input::Up => scroll.saturating_sub(60),
            Input::Scroll(dy) => scroll.saturating_add(dy),
            Input::Escape => return self.detail.take().is_some(),
            _ => return false,
        };
        true
    }

    pub fn load_host_order(&mut self, preferred: &[String]) {
        if preferred != self.host_order {
            self.host_order = preferred.to_vec();
        }
    }

    pub fn press(&mut self, at: (i32, i32)) -> Option<Request> {
        let action = self.hit(at)?;
        // Only host rows defer their click until release. Drawer controls keep
        // the original pointer-down and target checks, including power actions.
        if self.host_body.is_some_and(|a| a.contains(at.0, at.1))
            && self.detail.is_none()
            && let Action::Open(Detail::Host(id)) = &action
        {
            self.reorder.begin(id.clone(), at.1);
            return None;
        }
        self.act(action)
    }

    pub fn release_host(&mut self, (x, y): (i32, i32)) -> Option<Vec<String>> {
        self.reorder.hover(x, y);
        if !self.reorder.moved()
            && let Some(Action::Open(Detail::Host(id))) = self.hit((x, y))
            && self.reorder.source(&id)
        {
            self.reorder.cancel();
            self.act(Action::Open(Detail::Host(id)));
            return None;
        }
        self.reorder.finish_list(x, y, self.host_body?)
    }

    pub fn act(&mut self, action: Action) -> Option<Request> {
        self.buttons.clear();
        let verb = match &action {
            Action::Guest(_, verb) => *verb,
            _ => Verb::Shutdown,
        };
        if verb != Verb::ForceStop {
            self.power_row.armed = None;
        }
        match action {
            Action::Personalize(key) => {
                self.personalize = Some(key);
                return Some(Request::Navigate(Page::Settings));
            }
            Action::Shutdown(target) | Action::Guest(target, _) => {
                let fleet = self.data.as_ref()?.as_ref().ok()?;
                if !self.cached
                    && !self.busy
                    && self.detail.is_some()
                    && fleet.power.current(&target, &fleet.status, verb.initial())
                    && (if target.vmid.is_none() {
                        self.power_row.pending.is_empty()
                    } else {
                        self.power_row.press(&target, verb, std::time::Instant::now())
                    })
                {
                    return Some(Request::Shutdown((target, verb)));
                }
            }
            Action::Open(detail) => {
                // A guest picked in its own host's drawer is already under the pointer.
                if !matches!(detail, Detail::Guest { seek: false, .. }) {
                    self.detail_scroll = 0;
                    self.detail_height = 0;
                }
                self.detail = Some(detail);
            }
            Action::Close => self.detail = None,
            Action::Filter(filter) => {
                self.filter = filter;
                self.scroll = 0;
            }
            Action::Mode(memory) => self.memory = memory,
            Action::Refresh => return Some(Request::Refresh),
            Action::Navigate(page) => return (page != self.page).then_some(Request::Navigate(page)),
            Action::Range(minutes) if self.minutes != minutes => {
                self.minutes = minutes;
                if let Some(Ok(fleet)) = &mut self.data {
                    fleet.history = None;
                }
                return Some(Request::Refresh);
            }
            Action::Range(_) => {}
        }
        None
    }

    pub fn hit(&self, (x, y): (i32, i32)) -> Option<Action> {
        let action = &self.button_at(x, y)?.action;
        // The shell handles a click on pointer-down. Never substitute the button which
        // moved under a stationary pointer after a row disappeared or changed height.
        if let Some((target, verb)) = action.power()
            && let Some(hover) = &self.hover
            && hover.at == (x, y)
            && !hover.power.as_ref().is_some_and(|(t, v)| t == target && *v == verb)
        {
            return None;
        }
        Some(action.clone())
    }

    pub fn clickable(&self, x: i32, y: i32) -> bool {
        self.button_at(x, y).is_some()
    }

    fn button_at(&self, x: i32, y: i32) -> Option<&Button> {
        self.buttons.iter().find(|b| (b.x..b.x + b.w).contains(&x) && (b.y..b.y + b.h).contains(&y))
    }

    // Reuse the layout only if the same guests still occupy the same
    // ports and every visible static property is unchanged.
    pub fn map_change(&self, next: &Status) -> MapChange {
        let Some(Ok(old)) = &self.data else { return MapChange::Scene };
        let old = &old.status;
        // A Proxmox listing can arrive in arbitrary order. Compare the
        // same identities that determine port order, including tied VMIDs.
        fn guests(s: &Status) -> Vec<&crate::hub::Guest> {
            let mut items = s.guests.iter().collect::<Vec<_>>();
            items.sort_by_key(|g| (&g.host, g.vmid, &g.name));
            items
        }
        let (before, after) = (guests(old), guests(next));
        let same = old.alerts.len() == next.alerts.len()
            && old.home == next.home
            && old.local_models == next.local_models
            && old.hosts.len() == next.hosts.len()
            && old.guests.len() == next.guests.len()
            && old
                .hosts
                .iter()
                .zip(&next.hosts)
                .all(|(a, b)| a.id == b.id && a.kind == b.kind && a.label() == b.label())
            && before.iter().zip(&after).all(|(a, b)| {
                a.host == b.host
                    && a.name == b.name
                    && a.vmid == b.vmid
                    && a.kind == b.kind
                    && a.stale == b.stale
                    && a.template == b.template
                    && a.locked == b.locked
                    && a.status == b.status
            })
            && serde_json::to_value(old.services.as_ref().and_then(|s| s.speed.as_ref())).ok()
                == serde_json::to_value(next.services.as_ref().and_then(|s| s.speed.as_ref())).ok();
        if !same {
            MapChange::Scene
        } else if before.iter().zip(&after).any(|(a, b)| a.cpu_pct != b.cpu_pct) {
            MapChange::Curves(0)
        } else {
            MapChange::Rates
        }
    }

    pub fn refresh_rates(&mut self, c: &mut Canvas, rail: i32, pending: &mut Option<MapChange>) -> bool {
        let offset = match pending.take() {
            Some(MapChange::Rates) => None,
            Some(MapChange::Curves(x)) => Some(x),
            _ => return false,
        };
        let Some(Ok(data)) = &self.data else { return false };
        let l = Layout::new(c, c.width(), c.height(), rail, self.page);
        // The tabs stay fixed during a metrics refresh. Include the old
        // timestamp as well as the new one and the refresh icon's overhang.
        let stamp = (l.right - 256).max(l.x0);
        if !c.restore_ports(Area { x: stamp, y: 0, w: l.x1 - stamp, h: l.top }) {
            return false;
        }
        *pending = workloads::refresh_rates(c, &l, &data.status, self.filter, offset).map(MapChange::Curves);
        let n = self.buttons.len();
        let mark = c.mark();
        self.strip(c, &l);
        c.rewind(mark);
        self.buttons.truncate(n);
        true
    }

    pub fn render(&mut self, c: &mut Canvas, rail: i32, bottom: i32) {
        self.render_to(c, rail, c.width(), bottom);
    }

    pub fn render_to(&mut self, c: &mut Canvas, rail: i32, right: i32, bottom: i32) {
        self.buttons.clear();
        self.host_body = None;
        self.reorder.clear_rows();
        let l = Layout::new(c, right, bottom, rail, self.page);
        if let Some(Ok(fleet)) = &self.data {
            if self.page == Page::Workloads {
                workloads::render(
                    c,
                    &l,
                    &fleet.status,
                    self.filter,
                    self.detail.as_ref(),
                    &mut self.scroll,
                    &mut self.buttons,
                );
            } else {
                self.fleet(c, &l);
            }
        } else {
            let message = match &self.data {
                None => "Connecting",
                Some(Err(Failure::Unreachable)) => "Hub unreachable",
                _ => "Hub unavailable",
            };
            let a = l.column();
            header::hero(c, a, self.page.label(), &[], 0);
            c.text(l.left, a.y + header::hero_height(a) + 32, 14, SUB, message, l.right - l.left);
        }
        if self.host_body.is_none() {
            self.reorder.cancel();
        }
        self.strip(c, &l);
    }

    /// The sticky strip: the two Fleet views on the left, freshness and refresh on the right.
    fn strip(&mut self, c: &mut Canvas, l: &Layout) {
        let page = Area { x: l.x0, y: 0, w: l.x1 - l.x0, h: l.bottom };
        header::strip(c, page);
        let on = |page| page == self.page;
        let labels = [("Hosts", on(Page::Hosts), 0), ("Workloads", on(Page::Workloads), 0)];
        let labels = &labels[..if Page::Workloads.enabled() { 2 } else { 1 }];
        let (tabs, end) = header::tabs(c, page, header::lead(page), labels);
        for (a, page) in tabs.into_iter().zip([Page::Hosts, Page::Workloads]) {
            control(c, &mut self.buttons, a, Action::Navigate(page));
        }
        let mut end = end;
        crate::shell::mods::package::with(|p| {
            if !p.shortcut || self.page != Page::Hosts {
                return;
            }
            let x = end + 28;
            let w = c.measure(14, &p.manifest.action);
            if x + w < page.x + page.w - 92 {
                end = x + w;
                let mid = head(c.height()) / 2;
                c.text(x, mid + 5, 14, MINT, &p.manifest.action, w + 2);
                control(c, &mut self.buttons, Area { x: x - 6, y: mid - 14, w: w + 12, h: 28 }, Action::Mode(true));
            }
        });
        let status = self.data.as_ref().and_then(|v| v.as_ref().ok()).map(|f| &f.status);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        let (tone, stamp) = match status {
            Some(s) if self.cached && s.generated_at > now => (WARN, "Stale".into()),
            Some(s) => {
                let seconds = now.saturating_sub(s.generated_at);
                (if self.cached || seconds > 120 { WARN } else { MINT }, format!("{} ago", age(seconds)))
            }
            None => (if self.busy { DIM } else { WARN }, String::new()),
        };
        let refresh = header::fresh_in(c, Area { y: 0, ..l.column() }, end, tone, &stamp);
        control(c, &mut self.buttons, refresh, Action::Refresh);
    }

    /// Faces come from the whole fleet, so every page and drawer agrees on them.
    pub fn learn(&self) {
        let Some(Ok(fleet)) = &self.data else { return };
        let s = &fleet.status;
        let hosts: Vec<_> = s.hosts.iter().map(|h| (h.id.as_str(), h.kind.as_str())).collect();
        let guests: Vec<_> = s.guests.iter().filter(|g| !g.template).map(tenant).collect();
        identity::learn(&hosts, &guests);
    }

    pub fn drawer(&mut self, c: &mut Canvas) {
        if let (Some(detail), Some(Ok(fleet))) = (&mut self.detail, &self.data) {
            self.buttons.clear();
            detail.render(
                c,
                fleet,
                self.page.label(),
                (&mut self.detail_scroll, &mut self.detail_height),
                &mut self.buttons,
                (self.busy || self.cached, &self.power_row),
            );
        }
    }

    /// Hero, section tools and one row per host. Rows share the height the window leaves, between a
    /// floor and the reference size. A short window scrolls the whole page under the strip and the
    /// column header.
    fn fleet(&mut self, c: &mut Canvas, l: &Layout) {
        let Some(Ok(fleet)) = &self.data else { return };
        let s = &fleet.status;
        let Layout { x0, x1, left, right, top, phone, compact, bottom, .. } = *l;
        let count = s.hosts.len() as i32;
        let lines = if phone { s.alerts.len().min(2) as i32 } else { 0 };
        let hero = header::hero_height(l.column()) + if lines > 0 { lines * 26 + 8 } else { 0 };
        let tools = if compact { 56 } else { 72 };
        let header = if phone {
            0
        } else if compact {
            32
        } else {
            40
        };
        let natural = top + hero + tools + header;
        let height = if phone {
            164
        } else {
            ((bottom - natural - 16) / count.max(1)).clamp(if compact { 84 } else { 96 }, 138)
        };
        let max = (natural + count * height + 16 - bottom).max(0);
        self.scroll = self.scroll.clamp(0, max);
        // The upper drop edge stays put when scrolling brings the hero back
        // into view, so releasing there still moves the host to the top.
        let drop_area = Area { x: left - 16, y: top + header, w: right - left + 16, h: bottom - top - header };
        self.reorder.scroll(drop_area, &mut self.scroll, max);
        let stick = (top + hero + tools - self.scroll).max(top);
        let clip = stick + header;
        let body = Area { y: clip, h: bottom - clip, ..drop_area };
        self.host_body = (count > 1).then_some(if self.reorder.active() { drop_area } else { body });
        // Memory fills toward its total. CPU is drawn against a ceiling the whole fleet shares.
        let columns = (l.plot_width / 4).max(1) as usize;
        let scale = match &fleet.history {
            Some(history) if !self.memory => {
                let samples = s.hosts.iter().flat_map(|h| history.columns(&h.id, false, columns));
                ceiling(samples.flatten().fold(0., f64::max))
            }
            _ => 100.,
        };
        self.ceiling = scale;
        let mut hosts: Vec<_> = s.hosts.iter().collect();
        if !self.host_order.is_empty() {
            hosts.sort_by_cached_key(|h| self.host_order.iter().position(|id| *id == h.id).unwrap_or(usize::MAX));
        }
        c.motion.rows(body, hosts.iter().map(|h| &h.id));
        for (i, host) in hosts.into_iter().enumerate() {
            let y = natural - self.scroll + i as i32 * height;
            let row = Area { y, h: height, ..body };
            self.reorder.row(&host.id, row);
            if let Some(a) = l.visible(row, clip) {
                c.control(a, 0);
                self.buttons.push(Button::new(a.x, a.y, a.w, a.h, Action::Open(Detail::Host(host.id.clone()))));
                l.row(c, y, height, fleet, host, self);
            }
        }
        c.rect(left, natural - self.scroll + count * height, right - left, 1, EDGE);
        self.reorder.marker(c, drop_area);
        if s.hosts.is_empty() {
            c.text(left, natural + 36, 14, SUB, "No monitored hosts", right - left);
        }
        c.rect(x0, 0, x1 - x0, clip, BG);
        let y = top - self.scroll;
        if y + hero > top {
            self::hero(c, l, s, y, &mut self.buttons);
        }
        if y + hero + tools > top {
            // Two switches in one style: what the plot graphs, and over how long.
            let mid = y + hero + tools / 2 + if compact { 0 } else { 5 };
            let tall = if compact { 28 } else { 34 };
            let (metric, range) = if compact { (132, 132) } else { (148, 162) };
            let row = |x: i32, w: i32| Area { x, y: mid - tall / 2, w, h: tall };
            let metrics = [("CPU", !self.memory, Action::Mode(false)), ("Memory", self.memory, Action::Mode(true))];
            switch(c, l, &mut self.buttons, row(left, metric), &metrics);
            let ranges = [60, 360, 1440].map(|m| (format!("{}h", m / 60), m == self.minutes, Action::Range(m)));
            switch(c, l, &mut self.buttons, row(right - range, range), &ranges);
        }
        if !phone {
            let y = baseline(stick, header, 13) + 2;
            for (i, label) in ["CPU", "Memory", "Disk"].into_iter().enumerate() {
                c.text(l.metrics[i], y, 13, if i == usize::from(self.memory) { WHITE } else { DIM }, label, 90);
            }
            if scale < 100. && l.plot - left > 96 {
                // A chart that zooms says so: the ceiling sits where the plot begins.
                let label = format!("0–{scale:.0}%");
                c.text(l.plot - c.measure(12, &label) - 12, y, 12, DIM, &label, 60);
            }
            if let Some(history) = &fleet.history {
                let ticks = if l.plot_width > 380 {
                    6
                } else if l.plot_width >= 165 {
                    3
                } else {
                    2
                };
                for j in 0..=ticks {
                    let t = history.from + history.to.saturating_sub(history.from) * j as u64 / ticks as u64;
                    let label = if j == ticks { "Now".into() } else { clock(t) };
                    c.text(l.plot + (l.plot_width - 32) * j / ticks, y, 12, DIM, &label, 42);
                }
            }
        }
        c.rect(left, clip - 1, right - left, 1, EDGE);
        scrollbar_to(c, x1 - 6, clip, self.scroll, max, bottom);
    }
}

impl Layout {
    /// The page column under the strip, as the shared hero expects it.
    fn column(&self) -> Area {
        Area { x: self.left, y: self.top, w: self.right - self.left, h: self.bottom - self.top }
    }

    /// Registers a control that scrolls with the page, clipped under the strip.
    fn hit(&self, c: &mut Canvas, buttons: &mut Vec<Button>, a: Area, action: Action) {
        if let Some(a) = self.visible(a, self.top) {
            control(c, buttons, a, action);
        }
    }
}

/// Title, the two fleet counts and the alerts that need a decision.
fn hero(c: &mut Canvas, l: &Layout, s: &Status, y: i32, buttons: &mut Vec<Button>) {
    let Layout { left, right, phone, compact, .. } = *l;
    let online = s.hosts.iter().filter(|h| h.fresh().is_some()).count();
    let (running, guests) = s.hosts.iter().map(|h| s.guests(h)).fold((0, 0), |(a, b), (r, t)| (a + r, b + t));
    let a = Area { y, ..l.column() };
    let h = header::hero_height(a);
    let stats = [Stat::ratio("Hosts online", online, s.hosts.len()), Stat::ratio("Guests running", running, guests)];
    let reserve = if phone || s.alerts.is_empty() { 0 } else { ((right - left) * 28 / 100).clamp(200, 380) };
    let aside = header::hero(c, a, "Fleet", &stats, reserve).aside;
    if s.alerts.is_empty() {
        return;
    }
    if phone {
        alerts(c, l, s, Area { x: left, y: y + h + 18, w: right - left, h: 26 }, 2, buttons);
        return;
    }
    let (first, pitch) = if compact { (y + 26, 22) } else { (y + 41, 27) };
    c.rect(aside.x, first - 16, 1, pitch * 3 - 6, EDGE);
    alerts(c, l, s, Area { x: aside.x + 24, y: first, w: aside.w - 24, h: pitch }, 3, buttons);
}

/// Stacks alerts one per line from the baseline `a.y`. A long one wraps onto a line nothing else
/// needs. Past `slots` lines the last line counts the rest and opens the full list.
fn alerts(c: &mut Canvas, l: &Layout, s: &Status, a: Area, slots: usize, buttons: &mut Vec<Button>) {
    let count = s.alerts.len();
    let width = a.w - 24;
    if width < 170 && slots > 2 {
        // Too narrow to say anything useful per alert: one line with the count opens the list.
        let y = a.y + a.h;
        l.hit(c, buttons, Area { x: a.x - 8, y: y - a.h * 2 / 3, w: a.w + 8, h: a.h }, Action::Open(Detail::Alerts));
        warning(c, a.x, y, WARN);
        c.text(a.x + 24, y, 14, WARN, &format!("{count} alert{}", if count == 1 { "" } else { "s" }), width);
        return;
    }
    let shown = if count > slots { slots - 1 } else { count };
    let mut spare = slots - shown - usize::from(count > shown);
    let mut line = 0;
    for alert in s.alerts.iter().take(shown) {
        let (label, ink, detail) = alert_item(c, s, alert, width);
        let mut lines = vec![label];
        if spare > 0 && c.measure(14, &lines[0]) > width {
            lines = wrap(c, &lines[0], 14, width);
            lines.truncate(2);
            spare -= lines.len() - 1;
        }
        let y = a.y + line * a.h;
        let area = Area { x: a.x - 8, y: y - a.h * 2 / 3, w: a.w + 8, h: a.h * lines.len() as i32 };
        l.hit(c, buttons, area, Action::Open(detail.unwrap_or(Detail::Alerts)));
        if alert.kind == "host" {
            c.disconnected(a.x, y - 11, ink);
        } else {
            warning(c, a.x, y, ink);
        }
        for text in &lines {
            fit(c, a.x + 24, a.y + line * a.h, 14, ink, text, width);
            line += 1;
        }
    }
    if count > shown {
        let y = a.y + line * a.h;
        let area = Area { x: a.x - 8, y: y - a.h * 2 / 3, w: a.w + 8, h: a.h };
        l.hit(c, buttons, area, Action::Open(Detail::Alerts));
        c.text(a.x + 24, y, 14, SUB, &format!("{} more", count - shown), width);
    }
}

/// A warning triangle sitting on the baseline `y`.
fn warning(c: &mut Canvas, x: i32, y: i32, ink: u32) {
    c.icon(Icon::Warning, x + 6, y - 6, 16, ink);
}

/// One line of text, ending in an ellipsis when it would overflow.
fn fit(c: &mut Canvas, x: i32, y: i32, size: i32, tone: u32, text: &str, width: i32) -> i32 {
    if c.measure(size, text) <= width {
        return c.text(x, y, size, tone, text, width);
    }
    let end = c.text(x, y, size, tone, text, width - c.measure(size, "…"));
    c.text(end, y, size, tone, "…", x + width - end)
}

fn pressure(a: &Alert, host: &str) -> Option<String> {
    if a.kind != "pressure" {
        return None;
    }
    let resource = a.subject.strip_prefix(host)?.strip_prefix(':')?;
    let label = match resource {
        "cpu" => "CPU",
        "memory" => "Memory",
        "io" => "I/O",
        _ => resource,
    };
    let reading = a.message.strip_prefix(resource).and_then(|s| s.strip_prefix(' ')).unwrap_or(&a.message);
    Some(format!("{label} {reading}"))
}

fn pressure_label(c: &Canvas, host: &str, reading: &str, width: i32) -> String {
    let label = format!("{host} {reading}");
    if c.measure(14, &label) <= width {
        return label;
    }
    // Abbreviate pressure stall information before shortening the host name.
    let short = reading.replace(" pressure ", " PSI ");
    let label = format!("{host} {short}");
    if c.measure(14, &label) <= width {
        return label;
    }
    let room = width - c.measure(14, &format!("… {short}")) - 1;
    let mut prefix = "";
    for (i, _) in host.char_indices() {
        if c.measure(14, &host[..i]) > room {
            break;
        }
        prefix = &host[..i];
    }
    if prefix.is_empty() { short } else { format!("{prefix}… {short}") }
}

fn alert_item(c: &Canvas, s: &Status, a: &Alert, width: i32) -> (String, u32, Option<Detail>) {
    let (id, subject) = a.subject.split_once(':').unwrap_or((&a.subject, ""));
    let host = s.hosts.iter().find(|h| h.id == id);

    let name = display(id);
    let label = match a.kind.as_str() {
        "disk" => format!(
            "{name} {} {}",
            if matches!(subject, "" | "/") { "disk" } else { subject },
            a.message.trim_end_matches(" used")
        ),
        "backup" => format!(
            "{name} {}",
            crate::backups::uncovered(&a.message).unwrap_or_else(|| a.message.replace("native Proxmox ", ""))
        ),
        "host" => format!("{name} unreachable"),
        "stale" => format!("{name} stale"),
        "pressure" => pressure_label(c, &name, &pressure(a, id).unwrap_or_else(|| a.message.clone()), width),
        _ if subject.is_empty() => format!("{name} {}", a.message),
        _ => format!("{name} {subject} {}", a.message),
    };
    let pool = s.storage.iter().find(|p| a.kind == "disk" && p.host == id && p.name == subject);
    let color = if a.kind == "host" {
        SUB
    } else if pool.and_then(|p| p.pct(host?)).is_some_and(|v| v >= 90.) {
        critical()
    } else {
        WARN
    };
    let detail = host.map(|h| {
        if matches!(a.kind.as_str(), "disk" | "storage") && s.storage.iter().any(|p| p.host == id && p.name == subject)
        {
            Detail::Pool(id.into(), subject.into())
        } else {
            Detail::Host(h.id.clone())
        }
    });
    (label, color, detail)
}

pub fn tenant(g: &crate::hub::Guest) -> Tenant<'_> {
    Tenant { host: &g.host, vmid: g.vmid, name: g.name.as_deref(), kind: g.kind.as_deref().unwrap_or_default() }
}

fn scrollbar_to(c: &mut Canvas, x: i32, top: i32, scroll: i32, max: i32, bottom: i32) {
    if max > 0 {
        let track = bottom - top;
        let thumb = (track * track / (track + max)).max(15);
        c.rect(x, top + (track - thumb) * scroll / max, 3, thumb, 0x48505b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_drag_only_changes_display_order_and_a_click_opens_the_displayed_host() {
        let mut c = Canvas::new();
        let snapshot = |ids: &[&str]| {
            let status = serde_json::from_value(serde_json::json!({
                "generated_at":1, "guests":[], "storage":[], "alerts":[],
                "hosts":ids.iter().map(|id|serde_json::json!({"id":id,"kind":"linux","stale":false,"report":{}})).collect::<Vec<_>>()
            })).unwrap();
            Some(Ok(Fleet { status, history: None, power: Default::default() }))
        };
        let row = |view: &View, index: usize| {
            let b =
                view.buttons.iter().filter(|b| matches!(&b.action, Action::Open(Detail::Host(_)))).nth(index).unwrap();
            (b.x + 7, b.y + b.h / 2)
        };
        let mut v = View { data: snapshot(&["a", "b", "c"]), ..View::default() };
        c.start(1440, 900, 1.);
        v.render(&mut c, 220, 900);
        let first = row(&v, 0);
        let last = row(&v, 2);
        v.press(first);
        assert!(v.detail.is_none());
        let order = v.release_host(last).unwrap();
        assert_eq!(order, ["b", "c", "a"]);
        assert!(matches!(&v.data, Some(Ok(data)) if data.status.hosts[0].id == "a"));
        v.load_host_order(&order);
        v.data = snapshot(&["new", "a", "c", "b"]);
        c.start(1440, 900, 1.);
        v.render(&mut c, 220, 900);
        assert!(matches!(v.hit(row(&v, 3)), Some(Action::Open(Detail::Host(id))) if id == "new"));
        let first = row(&v, 0);
        v.press(first);
        assert!(v.release_host(first).is_none());
        assert!(matches!(v.detail, Some(Detail::Host(id)) if id == "b"));
    }

    #[test]
    fn every_host_and_control_stays_reachable_from_desktop_to_minimum_width() {
        let mut c = Canvas::new();
        let mut view = View::default();
        let status=serde_json::from_value(serde_json::json!({
            "generated_at":1,"guests":[],"storage":[],
            "alerts":(0..5).map(|_|serde_json::json!({"kind":"backup","subject":"atlas","message":"19 guests outside native Proxmox backup jobs"})).collect::<Vec<_>>(),
            "hosts":(0..6).map(|id|serde_json::json!({"id":id.to_string(),"kind":"linux","stale":false,"report":{}})).collect::<Vec<_>>()
        })).unwrap();
        view.data = Some(Ok(Fleet { status, history: None, power: Default::default() }));
        for (width, height, scale, rail, fits) in [
            (1440, 900, 1., 220, true),
            (2000, 1260, 1., 220, true),
            (1230, 704, 1.37, 220, false),
            (1440, 900, 1.75, 44, false),
            (390, 844, 1., 0, false),
            (340, 280, 1., 0, false),
        ] {
            c.start(width, height, scale);
            let h = c.height();
            let mut seen = std::collections::BTreeSet::new();
            view.scroll = 0;
            loop {
                view.render(&mut c, rail, h);
                for b in &view.buttons {
                    assert!(b.x >= rail && b.x + b.w <= c.width() && b.y >= 0 && b.y + b.h <= h && b.w > 0 && b.h > 0);
                    if rail == 0 && b.y < head(h) {
                        assert!(b.x >= 36);
                    }
                    if let Action::Open(Detail::Host(id)) = &b.action {
                        assert!(view.clickable(b.x + b.w / 2, b.y + b.h / 2));
                        seen.insert(id.clone());
                    }
                }
                if fits {
                    assert_eq!((view.scroll, seen.len()), (0, 6));
                }
                let before = view.scroll;
                view.input(Input::Scroll(60));
                view.render(&mut c, rail, h);
                if view.scroll == before {
                    break;
                }
            }
            assert_eq!(seen.len(), 6, "{width}x{height}");
            // The strip stays put while the page scrolls under it.
            let tab = view.buttons.iter().find(|b| matches!(b.action, Action::Navigate(Page::Workloads))).unwrap();
            assert!(tab.y + tab.h <= head(h));
            let action = view.hit((tab.x + tab.w / 2, tab.y + tab.h / 2)).unwrap();
            assert!(matches!(view.act(action), Some(Request::Navigate(Page::Workloads))));
        }
    }

    #[test]
    fn details_retire_page_buttons_and_dismiss_on_all_four_sides_at_every_width() {
        let mut c = Canvas::new();
        let mut view = View::default();
        let status = serde_json::from_value(serde_json::json!({
            "generated_at":1,"guests":[],"storage":[],"alerts":[],
            "hosts":(0..3).map(|id|serde_json::json!({"id":id.to_string(),"kind":"linux","stale":false,"report":{}})).collect::<Vec<_>>()
        }))
        .unwrap();
        view.data = Some(Ok(Fleet { status, history: None, power: Default::default() }));
        view.detail = Some(Detail::Host("0".into()));
        for width in [390, 1000, 1440, 1920, 3440] {
            c.start(width, 900, 1.);
            let h = c.height();
            let w = c.width();
            view.render(&mut c, 220, h);
            view.drawer(&mut c);
            assert!(!view.buttons.iter().any(|b| matches!(&b.action,Action::Open(Detail::Host(id)) if id != "0")));
            for point in [(1, h / 2), (w - 1, h / 2), (w / 2, 1), (w / 2, h - 1)] {
                assert!(matches!(view.hit(point), Some(Action::Close)), "{width} {point:?}");
            }
            assert!(!matches!(view.hit((w / 2, h / 2)), Some(Action::Close)));
        }
        assert!(view.input(Input::Escape));
        assert!(view.detail.is_none());
    }

    #[test]
    fn a_guest_picked_in_its_host_drawer_keeps_the_scroll_and_any_other_open_starts_at_the_top() {
        let mut view = View::default();
        let guest = |seek| Action::Open(Detail::Guest { host: "atlas".into(), vmid: 7, seek });
        view.detail_scroll = 240;
        view.act(guest(false));
        assert_eq!(view.detail_scroll, 240);
        view.act(guest(true));
        assert_eq!(view.detail_scroll, 0);
        view.detail_scroll = 240;
        view.act(Action::Open(Detail::Host("atlas".into())));
        assert_eq!(view.detail_scroll, 0);
    }

    #[test]
    fn hero_alerts_stack_within_three_lines_and_long_ones_wrap_only_into_free_lines() {
        let mut c = Canvas::new();
        c.start(1440, 900, 1.);
        let alert = serde_json::json!({"kind":"backup","subject":"atlas","message":"vzdump state unknown: no finished tasks seen"});
        for (count, lines, more) in [(1, 2, false), (2, 3, false), (3, 3, false), (7, 3, true)] {
            let status = serde_json::from_value(serde_json::json!({
                "generated_at":1,"guests":[],"storage":[],
                "hosts":[{"id":"atlas","kind":"proxmox","stale":false,"report":{}}],
                "alerts":vec![alert.clone(); count]
            }))
            .unwrap();
            let data = Some(Ok(Fleet { status, history: None, power: Default::default() }));
            let mut view = View { data, ..Default::default() };
            view.render(&mut c, 220, 900);
            let targets: Vec<_> = view.buttons.iter().filter(|b| b.x > 900 && b.y > head(900) && b.y < 196).collect();
            assert_eq!(targets.iter().map(|b| b.h).sum::<i32>(), lines * 27, "{count}");
            assert_eq!(targets.iter().any(|b| matches!(b.action, Action::Open(Detail::Alerts))), more);
        }
    }

    #[test]
    fn pressure_labels_keep_the_resource_and_percentage_at_narrow_widths() {
        let c = Canvas::new();
        for (resource, message, reading) in [
            ("cpu", "cpu full pressure 31.2%", "CPU full pressure 31.2%"),
            ("memory", "memory full pressure 100.0%", "Memory full pressure 100.0%"),
            ("io", "io pressure 8.9%", "I/O pressure 8.9%"),
        ] {
            let alert =
                Alert { subject: format!("atlas:{resource}"), kind: "pressure".into(), message: message.into() };
            assert_eq!(pressure(&alert, "atlas").as_deref(), Some(reading));
            assert_eq!(pressure(&alert, "at"), None);
            assert_eq!(pressure_label(&c, "atlas", reading, 300), format!("atlas {reading}"));
            let narrow = pressure_label(&c, "a-very-long-hypervisor-name", reading, 214);
            assert!(narrow.ends_with(&reading.replace(" pressure ", " PSI ")));
            assert!(c.measure(14, &narrow) <= 214);
        }
    }

    #[test]
    fn guest_seek_counts_only_selected_host_pressure_rows_and_respects_manual_scroll() {
        let mut c = Canvas::new();
        c.start(390, 420, 1.);
        let status: Status = serde_json::from_value(serde_json::json!({
            "generated_at": 0, "storage": [],
            "hosts": [{"id":"atlas","kind":"proxmox","stale":false}],
            "alerts": [
                {"kind":"pressure","subject":"atlas:cpu","message":"cpu full pressure 31.2%"},
                {"kind":"pressure","subject":"atlas:io","message":"io pressure 8.9%"},
                {"kind":"pressure","subject":"atlas2:cpu","message":"cpu pressure 6.8%"}
            ],
            "guests": (110..118).map(|id|serde_json::json!({"host":"atlas","vmid":id,"name":"vector1","status":"running","stale":false,"template":false})).collect::<Vec<_>>()
        }))
        .unwrap();
        let mut view = View::default();
        view.enter(Page::Hosts, "guest=atlas/110");
        view.data = Some(Ok(Fleet { status, history: None, power: Default::default() }));
        view.drawer(&mut c);
        let with_pressure = view.detail_scroll;
        view.input(Input::Home);
        view.drawer(&mut c);
        assert_eq!(view.detail_scroll, 0);
        let Some(Ok(fleet)) = &mut view.data else { unreachable!() };
        fleet.status.alerts.clear();
        view.enter(Page::Hosts, "guest=atlas/110");
        view.drawer(&mut c);
        assert_eq!(with_pressure - view.detail_scroll, 2 * ROW);
    }
}
