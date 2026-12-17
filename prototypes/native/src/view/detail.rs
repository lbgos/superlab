use super::{
    Action, Button, age, display, fit, head,
    workloads::{self, Filter},
};
use crate::{
    hub::{
        Fleet, Guest, Host, Pool,
        power::{Power, Target},
    },
    paint::*,
    shell::{header, identity},
    storage::shared::{alarm, disk_percent, ellipsis, right, wrap},
    ui::Area,
};

const PRESSURE_HEIGHT: i32 = ROW;
const TITLE: i32 = 46;
/// The host's face and name, then its instrument figures.
const FACE: i32 = 92;
const INSTRUMENTS: i32 = 104;
const SECTION: i32 = 42;
const ITEM: i32 = 42;
const CAPACITY: i32 = 194;
/// Line pitch of a wrapped alert in the list.
const LINE: i32 = 20;

fn pool_height(c: &Canvas) -> i32 {
    if c.height() < 592 && (620..1180).contains(&c.width()) { 34 } else { 50 }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Detail {
    Alerts,
    Host(String),
    Guest { host: String, vmid: u32, seek: bool },
    Pool(String, String),
    Group(usize, Filter),
}

impl Detail {
    /// The host a selection belongs to, for marking its row.
    pub(super) fn host(&self) -> Option<&String> {
        match self {
            Detail::Host(id) | Detail::Pool(id, _) | Detail::Guest { host: id, .. } => Some(id),
            Detail::Alerts | Detail::Group(..) => None,
        }
    }
}

pub(super) fn bytes(n: u64) -> String {
    let mut amount = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if amount < 1024. {
            return if amount >= 100. || unit == "B" {
                format!("{amount:.0} {unit}")
            } else {
                format!("{amount:.1} {unit}")
            };
        }
        amount /= 1024.;
    }
    unreachable!()
}

struct Drawer<'a> {
    c: &'a mut Canvas,
    buttons: &'a mut Vec<Button>,
    busy: bool,
    power: &'a Power,
    row: &'a super::guest_power::Row,
    x: i32,
    w: i32,
    y: i32,
    /// Bottom of the drawer's title bar.
    top: i32,
    bottom: i32,
    /// A guest picked from another list has to be brought into view in its host's drawer.
    seek: bool,
}

impl Detail {
    pub(super) fn render(
        &mut self,
        c: &mut Canvas,
        fleet: &Fleet,
        page: &str,
        (scroll, height): (&mut i32, &mut i32),
        buttons: &mut Vec<Button>,
        (busy, row): (bool, &super::guest_power::Row),
    ) {
        let s = &fleet.status;
        let cols = crate::popup::Columns::new(c, 720);
        let width = cols.frame;
        let pad = cols.pad;
        // Alerts keep their whole text here, on as many lines as it needs.
        let notices: Vec<_> = if matches!(self, Detail::Alerts) {
            s.alerts
                .iter()
                .map(|a| {
                    let (text, tone, detail) = super::alert_item(c, s, a, cols.width - 24);
                    (wrap(c, &text, BODY, cols.width - 24), tone, detail, a.kind == "host")
                })
                .collect()
        } else {
            Vec::new()
        };
        let host = |id: &str| s.hosts.iter().find(|h| h.id == id);
        let mut crumb = String::new();
        // Resolve selections against each new snapshot, even if the hub changed host order.
        let mut guests = Vec::new();
        let mut pools = Vec::new();
        let mut pressures = Vec::new();
        let mut selected = None;
        let mut storage = None;
        match &*self {
            Detail::Alerts => crumb.push_str("Alerts"),
            Detail::Host(id) | Detail::Pool(id, _) | Detail::Guest { host: id, .. } => {
                selected = host(id);
                if let Some(host) = selected {
                    guests.extend(s.guests_on(host).map(|g| (host, g)));
                    pools.extend(s.storage.iter().filter(|p| p.host == *id));
                    if let Detail::Pool(_, name) = &*self {
                        storage = pools.iter().find(|p| p.name == *name).copied();
                    } else {
                        pressures.extend(s.alerts.iter().filter_map(|a| super::pressure(a, id)));
                    }
                }
                // The pool title replaces the host name below the strip.
                if matches!(self, Detail::Pool(..)) {
                    crumb = display(id);
                }
            }
            Detail::Group(group, filter) => {
                for host in &s.hosts {
                    guests.extend(
                        s.guests_on(host)
                            .filter(|g| workloads::classify(g) == *group && row.in_filter(fleet, host, g, *filter))
                            .map(|g| (host, g)),
                    );
                }
                crumb.push_str("Guest groups");
            }
        }
        let group = matches!(self, Detail::Group(..));
        // CPU, power state and incoming inventory order may change between hover and press.
        // Rows with power buttons keep stable host/VMID positions throughout those polls.
        let stable = guests.iter().any(|(host, g)| fleet.power.target(host, Some(g)).is_some());
        guests.sort_by(|(ha, a), (hb, b)| {
            if stable {
                return (&ha.id, a.vmid).cmp(&(&hb.id, b.vmid));
            }
            let rank = |h: &Host, g: &Guest| match g.state(h) {
                "running" => 0,
                "stopped" => 2,
                _ => 1,
            };
            rank(ha, a).cmp(&rank(hb, b)).then_with(|| {
                if a.state(ha) == "running" {
                    b.cpu_pct.partial_cmp(&a.cpu_pct).unwrap_or(std::cmp::Ordering::Equal)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
        });
        let row_height = |(h, g): &(&Host, &Guest)| {
            ITEM + s.services.as_ref().map_or(0, |v| v.height(g))
                + fleet.power.target(h, Some(g)).map_or(0, |t| ROW + if row.note(t).is_some() { 24 } else { 0 })
        };
        // Only a hypervisor has guests to list, or to report none of.
        let lists = group || selected.is_some_and(|h| h.kind == "proxmox" || !guests.is_empty());
        let split = cols.step > 0;
        let (alerts_h, slots) = cols.layout(notices.iter().map(|n| n.0.len() as i32 * LINE + 20), None);
        let section = if lists && !split { SECTION } else { 0 };
        let header = match self {
            Detail::Alerts => alerts_h,
            Detail::Group(..) => TITLE + section,
            Detail::Host(_) | Detail::Guest { .. } => {
                let storage = if pools.is_empty() { 0 } else { SECTION + pools.len() as i32 * pool_height(c) };
                (if split && !lists { 0 } else { FACE })
                    + INSTRUMENTS
                    + pressures.len() as i32 * PRESSURE_HEIGHT
                    + storage
                    + section
            }
            Detail::Pool(..) => CAPACITY + section,
        };
        let rows = guests.iter().map(row_height).sum::<i32>().max(ROW);
        let content = if !lists {
            header
        } else if split {
            header.max(rows + SECTION)
        } else {
            header + rows
        };
        // Keep power rows at their painted positions if a poll removes a guest.
        // A new selection starts with its own measured height.
        *height = if stable { content.max(*height) } else { content };
        let popup = crate::popup::Popup::new(c, width, (*height).max(48) + 8);
        let left = popup.frame.x;
        let bar = popup.body.y;
        let h = bar + popup.body.h;
        let target = if let Detail::Guest { vmid, seek, .. } = self {
            let index = guests.iter().position(|(_, g)| g.vmid == Some(*vmid));
            if let Some(i) = index {
                if std::mem::take(seek) {
                    let start = if split { SECTION } else { header };
                    *scroll = start + guests[..i].iter().map(row_height).sum::<i32>() - (h - bar - ITEM) / 2;
                }
            } else {
                crumb.push_str("Guest unavailable");
            }
            index
        } else {
            None
        };
        let max = (content + 8 - popup.body.h).max(0);
        *scroll = (*scroll).clamp(0, max);
        let edit = match &*self {
            Detail::Host(id) => Some(id.clone()),
            Detail::Guest { .. } => target.map(|i| guests[i].1.key()),
            _ => None,
        };
        if let Some(host) = selected
            && crumb.is_empty()
        {
            crumb = if let Some(i) = target { guests[i].1.label() } else { display(&host.id) };
        }
        popup.draw(c, page, &crumb, 0, if edit.is_some() { 48 } else { 0 });
        buttons.extend(popup.dismiss().map(|a| Button::new(a.x, a.y, a.w, a.h, Action::Close)));
        if let Some(key) = edit {
            let a = Area { x: popup.close.x - 48, w: 44, ..popup.close };
            super::control(c, buttons, a, Action::Personalize(key));
            c.text(a.x + 8, a.y + 21, 14, MINT, "Edit", 36);
        }
        c.set_bounds(Some(popup.body));
        let mut d = Drawer {
            c,
            buttons,
            busy,
            power: &fleet.power,
            row,
            x: left + pad,
            w: cols.width,
            y: bar - *scroll,
            top: bar,
            bottom: h,
            seek: !matches!(self, Detail::Host(_) | Detail::Guest { .. }),
        };
        match (&*self, selected, storage) {
            (Detail::Alerts, _, _) => {
                for ((lines, tone, detail, offline), slot) in notices.into_iter().zip(slots) {
                    let height = slot.h;
                    d.x = left + slot.x;
                    d.y = bar + slot.y - *scroll;
                    if d.y >= h {
                        continue;
                    }
                    if d.y + height > bar {
                        d.link(height, Action::Open(detail.unwrap_or(Detail::Alerts)));
                        if offline {
                            d.c.disconnected(d.x, d.y + 11, tone);
                        } else {
                            super::warning(d.c, d.x, d.y + 22, tone);
                        }
                        for (i, line) in lines.iter().enumerate() {
                            d.c.text(d.x + 24, d.y + 22 + i as i32 * LINE, BODY, tone, line, d.w - 24);
                        }
                    }
                    d.y += height;
                }
            }
            (Detail::Group(id, _), _, _) => d.title(workloads::GROUPS[*id].0),
            (Detail::Pool(..), Some(host), Some(pool)) => d.pool(host, pool),
            (Detail::Host(_) | Detail::Guest { .. }, Some(host), _) => d.host(
                host,
                &pools,
                &pressures,
                s.generated_at,
                matches!(self, Detail::Host(_)),
                if lists { 0 } else { cols.step },
            ),
            _ => d.title("No current data"),
        }
        if lists {
            if split {
                d.x += cols.step;
                d.y = bar - *scroll;
            }
            let running = guests.iter().filter(|(h, g)| g.state(h) == "running").count();
            let stopped = guests.iter().filter(|(h, g)| g.state(h) == "stopped").count();
            let count = guests.len();
            let section = d.y.max(bar);
            d.y += SECTION;
            d.top = section + SECTION;
            if guests.is_empty() {
                d.c.text(d.x, d.y + 23, BODY, DIM, "No guests reported", d.w);
            }
            for (i, &(host, g)) in guests.iter().enumerate() {
                let height = row_height(&(host, g));
                if d.y >= h {
                    break;
                }
                if d.y + height > d.top {
                    if target == Some(i) {
                        d.c.rect(d.x - 7, d.y, d.w + 14, height, mix(PANEL, MINT, 0.09));
                        d.c.rect(d.x - 8, d.y, 3, height, MINT);
                    }
                    d.guest(host, g, group);
                    if let Some(v) = &s.services {
                        v.draw(d.c, g, d.x, d.y + height - v.height(g), d.w);
                    }
                }
                d.y += height;
            }
            d.guest_header(section, running, count, stopped, storage.is_some());
        }
        super::scrollbar_to(c, left + width - 6, bar, *scroll, max, h);
        c.set_clip(None);
    }
}

impl Drawer<'_> {
    fn title(&mut self, label: &str) {
        fit(self.c, self.x, self.y + 30, 17, WHITE, label, self.w);
        self.y += TITLE;
    }

    fn link(&mut self, h: i32, action: Action) {
        let start = self.y.max(self.top);
        let end = (self.y + h).min(self.bottom);
        if start < end {
            let a = Area { x: self.x, y: start, w: self.w, h: end - start };
            self.c.control(a, 4);
            self.buttons.push(Button::new(self.x, start, self.w, end - start, action));
        }
    }

    fn shutdown(&mut self, target: &Target, y: i32, enabled: bool) {
        let x = self.x + self.w - 94;
        if self.power.hold(target).is_some() {
            self.c.text(x, y + 17, 13, WARN, "Interrupted", 94);
            return;
        }
        let enabled = enabled && !self.busy && !self.power.busy && self.row.pending.is_empty();
        let ink = if enabled { SUB } else { mix(PANEL, SUB, 0.6) };
        self.c.rounded(x, y, 94, 24, 6, mix(PANEL, ink, 0.09));
        let label = "Shut down…";
        self.c.text(x + (94 - self.c.measure(13, label)) / 2, y + 17, 13, ink, label, 94);
        if enabled && y >= self.top && y + 24 <= self.bottom {
            super::control(self.c, self.buttons, Area { x, y, w: 94, h: 24 }, Action::Shutdown(target.clone()));
        }
    }

    fn instrument(&mut self, x: i32, width: i32, label: &str, value: Option<(f64, String)>, ink: u32, note: &str) {
        let y = self.y;
        self.c.text(x, y + 22, BODY, SUB, label, width);
        let Some((pct, text)) = value else {
            self.c.text(x, y + 53, 26, DIM, "—", width);
            return;
        };
        let end = header::display(self.c, x, y + 53, 28, ink, &text);
        self.c.text(end + 1, y + 53, 18, ink, "%", 22);
        self.c.meter(Area { x, y: y + 63, w: width, h: 10 }, pct / 100., if ink == WHITE { DIM } else { ink });
        fit(self.c, x, y + 92, 12, DIM, note, width);
    }

    fn host(&mut self, host: &Host, pools: &[&Pool], pressures: &[String], now: u64, actions: bool, step: i32) {
        let face = identity::face(&host.id);
        let report = host.fresh();
        let (x, y) = (self.x, self.y);
        face.draw(self.c, x, y + 46, 72);
        let mut room = self.w - 84;
        if actions && let Some(target) = self.power.target(host, None) {
            self.shutdown(target, y + 20, report.is_some());
            room -= 104;
        }
        let name = display(&host.id);
        let tone = if report.is_some() { WHITE } else { SUB };
        if self.c.measure(26, &name) <= room {
            header::display(self.c, x + 84, y + 43, 26, tone, &name);
        } else {
            fit(self.c, x + 84, y + 42, 18, tone, &name, room);
        }
        let state = if let Some(r) = report {
            r.uptime_secs.map_or_else(|| host.label().into(), |t| format!("{}  ·  up {}", host.label(), span(t)))
        } else {
            host.ok_at.map_or_else(
                || host.label().into(),
                |t| format!("{}  ·  {} ago", host.label(), span(now.saturating_sub(t))),
            )
        };
        fit(self.c, x + 84, y + 65, BODY, if report.is_some() { SUB } else { WARN }, &state, self.w - 84);
        if step > 0 {
            self.x += step;
        } else {
            self.y += FACE;
            self.c.rect(x, self.y, self.w, 1, EDGE);
        }
        let x = self.x;
        let half = (self.w - 16) / 2;
        let cpu = report.and_then(|r| r.cpu.as_ref());
        let cores = cpu.and_then(|c| c.cores).map_or_else(String::new, |n| crate::ui::count(n, "core"));
        self.instrument(x, half, "CPU", cpu.map(|c| (c.busy_pct, format!("{:.1}", c.busy_pct))), face.hue, &cores);
        let memory = report.and_then(|r| r.memory.as_ref()).filter(|m| m.total_bytes > 0);
        let used = report.and_then(|r| r.memory_pct()).filter(|_| memory.is_some());
        let share = memory.map_or_else(String::new, |m| format!("{} / {}", bytes(m.used_bytes), bytes(m.total_bytes)));
        let ink = used.and_then(alarm).unwrap_or(WHITE);
        self.instrument(x + half + 16, half, "Memory", used.map(|v| (v, format!("{v:.0}"))), ink, &share);
        self.y += INSTRUMENTS;
        for reading in pressures {
            self.c.rect(x, self.y, self.w, 1, EDGE);
            super::warning(self.c, x, self.y + 19, WARN);
            self.c.text(x + 22, self.y + 19, BODY, WARN, reading, self.w - 22);
            self.y += PRESSURE_HEIGHT;
        }
        if pools.is_empty() {
            return;
        }
        self.c.rect(x, self.y, self.w, 1, EDGE);
        self.c.text(x, self.y + 27, 16, WHITE, "Storage", self.w);
        self.y += SECTION;
        let pitch = pool_height(self.c);
        for p in pools {
            if self.y >= self.bottom {
                break;
            }
            let y = self.y;
            self.c.rect(x, y, self.w, 1, EDGE);
            let end = x + self.w;
            let hue = identity::hue(&format!("{}/{}", host.id, p.name));
            let compact = pitch == 34;
            let label_width = if compact { self.w - 236 } else { self.w - 88 };
            ellipsis(self.c, x, y + if compact { 22 } else { 20 }, WHITE, &p.name, label_width);
            if let Some(v) = p.pct(host) {
                let ink = alarm(v).unwrap_or(hue);
                let text = disk_percent(v, p.available_bytes);
                let width = self.c.measure(17, text.trim_end_matches('%')) + self.c.measure(12, "%") + 1;
                let free = p.available_bytes.map_or_else(String::new, |n| format!("{} free", bytes(n)));
                let meter = if compact {
                    super::reading(self.c, end - 174 - width, y + 23, 17, ink, &text);
                    right(self.c, end, y + 22, 12, SUB, &free, 96);
                    Area { x: end - 162, y: y + 13, w: 64, h: 9 }
                } else {
                    super::reading(self.c, end - width, y + 21, 17, ink, &text);
                    right(self.c, end, y + 40, 12, SUB, &free, 96);
                    Area { x, y: y + 31, w: self.w - 102, h: 9 }
                };
                self.c.meter(meter, v / 100., ink);
            } else {
                right(self.c, end, y + if compact { 22 } else { 39 }, 12, WARN, &pool_usage(p, host), self.w - 106);
            }
            self.link(pitch, Action::Open(Detail::Pool(host.id.clone(), p.name.clone())));
            self.y += pitch;
        }
        self.c.rect(x, self.y, self.w, 1, EDGE);
    }

    fn pool(&mut self, host: &Host, p: &Pool) {
        let (x, y, w) = (self.x, self.y, self.w);
        let face = identity::face(&host.id);
        face.draw(self.c, x, y + 40, 60);
        fit(self.c, x + 74, y + 36, 21, WHITE, &p.name, w - 74);
        fit(self.c, x + 74, y + 56, BODY, SUB, &p.kind, w - 74);
        self.link(80, Action::Open(Detail::Host(host.id.clone())));
        self.c.rect(x, y + 80, w, 1, EDGE);
        if let Some(v) = p.pct(host) {
            let ink = alarm(v).unwrap_or_else(|| identity::hue(&format!("{}/{}", host.id, p.name)));
            let text = disk_percent(v, p.available_bytes);
            let end = header::display(self.c, x, y + 123, 36, ink, text.trim_end_matches('%'));
            self.c.text(end + 1, y + 123, 24, ink, "%", 32);
            self.c.meter(Area { x, y: y + 135, w, h: 14 }, v / 100., ink);
        }
        self.c.text(x, y + 175, BODY, SUB, &pool_usage(p, host), w);
        self.y += CAPACITY;
        self.c.rect(x, self.y, w, 1, EDGE);
    }

    fn guest_header(&mut self, y: i32, running: usize, count: usize, stopped: usize, pool: bool) {
        let (x, w) = (self.x, self.w);
        self.c.rect(x - 8, y, w + 16, SECTION, crate::popup::surface());
        if y > head(self.c.height()) {
            self.c.rect(x, y, w, 1, EDGE);
        }
        let label = if pool { "Host guests" } else { "Guests" };
        let mut end = self.c.text(x, y + 27, 16, WHITE, label, w);
        if count > 0 {
            end = self.c.text(end + 9, y + 27, 15, WHITE, &running.to_string(), 44);
            end = self.c.text(end + 4, y + 27, BODY, DIM, &format!("/ {count}"), 54);
            if stopped > 0 {
                right(self.c, x + w, y + 26, BODY, SUB, &format!("{stopped} stopped"), x + w - end - 6);
            }
        }
        self.c.rect(x, y + SECTION, w, 1, EDGE);
    }

    fn guest(&mut self, host: &Host, g: &Guest, group: bool) {
        let (x, y, w) = (self.x, self.y, self.w);
        let mid = y + ITEM / 2;
        let end = x + w;
        let state = g.state(host);
        let live = state == "running";
        let hue = identity::face(&host.id).hue;
        self.c.rect(x, y, w, 1, EDGE);
        if let Some(target) = self.power.target(host, Some(g)) {
            let a = Area { x, y: y + ITEM, w, h: 24 };
            if let Some(end) = self.power.hold(target) {
                let remaining = end.saturating_sub(crate::maintenance::layout::now());
                self.c.text(x, a.y + 17, 13, WARN, &format!("Interrupted · blocked for {remaining}s"), w);
            } else if !self.row.pending.contains_key(&target.id)
                && (self.row.pending.len() >= 4 || !self.power.guest_available(target))
            {
                self.c.text(x, a.y + 17, 13, WARN, "Power busy", w);
            } else {
                self.row.draw(
                    self.c,
                    self.buttons,
                    a,
                    target,
                    state,
                    !self.busy && self.power.guest_available(target) && a.y >= self.top && a.y + a.h <= self.bottom,
                );
            }
        }
        if let Some(vmid) = g.vmid {
            self.link(ITEM, Action::Open(Detail::Guest { host: host.id.clone(), vmid, seek: self.seek }));
        } else if group {
            self.link(ITEM, Action::Open(Detail::Host(host.id.clone())));
        }
        let ink = if live {
            hue
        } else if state == "stale" {
            WARN
        } else {
            DIM
        };
        let (label, face) = identity::lookup(&g.key(), &g.label());
        if live || face.custom() {
            face.draw(self.c, x - 3, mid, 32);
        } else {
            self.c.circle(x + 13, mid, 8., ink);
            self.c.circle(x + 13, mid, 6.6, PANEL);
            self.c.rect(x + 10, mid - 3, 6, 6, ink);
        }
        let room = w - if live { 160 } else { 112 };
        ellipsis(self.c, x + 34, mid + if group { -2 } else { 5 }, if live { WHITE } else { SUB }, &label, room);
        if group {
            fit(self.c, x + 34, mid + 15, 12, SUB, &display(&host.id), room);
        }
        if let Some(progress) = self.power.target(host, Some(g)).and_then(|t| self.row.progress(t)) {
            right(self.c, end, mid + 5, BODY, SUB, progress, 104);
            return;
        }
        if !live || (g.cpu_pct.is_none() && g.mem_used_bytes.is_none()) {
            right(self.c, end, mid + 5, BODY, ink, &crate::storage::shared::title_case(state), 84);
            return;
        }
        if let Some(v) = g.cpu_pct {
            let cpu = end - 120;
            right(self.c, cpu + 48, mid + 1, BODY, ink, &format!("{v:.1}%"), 56);
            self.c.meter(Area { x: cpu, y: mid + 7, w: 48, h: 6 }, v / 100., ink);
        }
        if let Some(n) = g.mem_used_bytes {
            right(self.c, end, mid + 5, BODY, SUB, &bytes(n), 66);
        }
    }
}

/// An uptime or an absence, in its largest unit.
fn span(t: u64) -> String {
    if t >= 172_800 { format!("{}d", t / 86_400) } else { age(t) }
}

fn pool_usage(p: &Pool, h: &Host) -> String {
    match (p.used_bytes, p.available_bytes, p.pct(h)) {
        (Some(used), Some(free), Some(_)) => {
            format!("{} used · {} free", bytes(used), bytes(free))
        }
        _ if p.stale || h.fresh().is_none() => "Stale".into(),
        _ if p.status == "unavailable" => "Unavailable".into(),
        _ => "Usage unavailable".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Status;
    use serde_json::json;

    #[test]
    fn swapping_two_visible_power_rows_never_transfers_hover_or_press() {
        use super::super::{Input, Request, Verb, View, shutdown::view};
        let mut c = Canvas::new();
        c.start(390, 844, 1.);
        let mut v = view("group=media");
        // Bypass the usual stable sort to force a redraw with both full rows exchanged.
        let mut paint = |v: &mut View, order: [usize; 2]| {
            let Some(Ok(f)) = &v.data else { unreachable!() };
            v.buttons.clear();
            c.rect(0, 0, 390, 844, PANEL);
            let mut drawer = Drawer {
                c: &mut c,
                buttons: &mut v.buttons,
                busy: false,
                power: &f.power,
                row: &v.power_row,
                x: 16,
                w: 358,
                y: 100,
                top: 80,
                bottom: 844,
                seek: true,
            };
            for i in order {
                drawer.guest(&f.status.hosts[i], &f.status.guests[i], true);
                drawer.y += ITEM + ROW;
            }
        };
        paint(&mut v, [0, 1]);
        let center = |id: &str| {
            let b = v.buttons.iter().find(|b| matches!(&b.action,Action::Guest(t,Verb::Restart) if t.id==id)).unwrap();
            (b.x + b.w / 2, b.y + b.h / 2)
        };
        let (a, b) = (center("a/101"), center("b/101"));
        v.input(Input::Hover(a.0, a.1));
        paint(&mut v, [1, 0]);
        assert!(matches!(&v.button_at(a.0,a.1).unwrap().action,Action::Guest(t,Verb::Restart) if t.id=="b/101"));
        assert!(matches!(&v.button_at(b.0,b.1).unwrap().action,Action::Guest(t,Verb::Restart) if t.id=="a/101"));
        assert!(v.hit(a).is_none());
        v.input(Input::Hover(b.0, b.1));
        let pressed = v.hit(b).unwrap();
        paint(&mut v, [0, 1]);
        assert!(v.hit(b).is_none());
        assert!(matches!(v.act(pressed),Some(Request::Shutdown((t,Verb::Restart))) if t.id=="a/101"));
        assert!(!v.power_row.pending.contains_key("b/101"));
    }

    #[test]
    fn guest_selection_follows_the_machine_through_sorting_and_scroll() {
        let guests: Vec<_> = (1..=20)
            .map(|i| {
                json!({
                    "host":"atlas","vmid":i,"name":format!("node-{i}"),"template":false,"stale":false,
                    "status":if i==19 {"stopped"} else {"running"},"cpu_pct":i
                })
            })
            .collect();
        let status: Status = serde_json::from_value(json!({
            "generated_at":1,"alerts":[],"storage":[],
            "hosts":[{"id":"atlas","kind":"proxmox","report":{},"stale":false}],
            "guests":guests
        }))
        .unwrap();
        let fleet = Fleet { status, power: Power::default(), history: None };
        let mut c = Canvas::new();
        c.start(390, 640, 1.);
        let mut buttons = vec![];
        let mut scroll = 0;
        let mut detail = Detail::Host("atlas".into());
        detail.render(&mut c, &fleet, "Fleet", (&mut scroll, &mut 0), &mut buttons, (false, &Default::default()));
        let ids = |buttons: &[Button]| {
            buttons
                .iter()
                .filter_map(|b| match &b.action {
                    Action::Open(Detail::Guest { vmid, .. }) => Some(*vmid),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&buttons).first(), Some(&20));
        // In its own host's drawer a guest is selected where it is; from a group it is brought into view.
        let seeks = |buttons: &[Button]| {
            buttons
                .iter()
                .filter_map(|b| match &b.action {
                    Action::Open(Detail::Guest { seek, .. }) => Some(*seek),
                    Action::Open(Detail::Host(_)) => panic!("a guest row opened its host"),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(seeks(&buttons).iter().all(|seek| !seek));
        let group = workloads::classify(&fleet.status.guests[0]);
        buttons.clear();
        Detail::Group(group, Filter::All).render(
            &mut c,
            &fleet,
            "Workloads",
            (&mut 0, &mut 0),
            &mut buttons,
            (false, &Default::default()),
        );
        assert!(!seeks(&buttons).is_empty() && seeks(&buttons).iter().all(|seek| *seek));
        buttons.clear();
        detail = Detail::Guest { host: "atlas".into(), vmid: 19, seek: true };
        buttons.clear();
        detail.render(&mut c, &fleet, "Fleet", (&mut scroll, &mut 0), &mut buttons, (false, &Default::default()));
        assert!(scroll > 0);
        assert_eq!(ids(&buttons).last(), Some(&19));
        assert!(
            buttons.iter().filter(|b| matches!(b.action, Action::Open(_))).all(|b| b.y >= head(c.height()) + SECTION)
        );
    }
}
