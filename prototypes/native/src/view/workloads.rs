use super::{Action, Button, Layout, detail::Detail, display, fit};
use crate::{
    hub::{Guest, Host, Status},
    paint::*,
    shell::{
        header::{self, Stat},
        identity,
    },
    ui::Area,
};

// Same first-match order and token rules as the web Workloads view.
pub(super) const GROUPS: [(&str, u32, &str); 12] = [
    (
        "Media",
        SERIES[0],
        "plex jellyfin emby sonarr radarr lidarr readarr prowlarr bazarr jackett overseerr jellyseerr tautulli qbit transmission deluge sabnzbd nzbget torrent immich photoprism navidrome audiobookshelf tdarr media music video photo kavita komga calibre arr",
    ),
    (
        "Home",
        0xb29df2,
        "homeassistant hass ha homebridge zigbee z2m mqtt mosquitto frigate nvr camera cam esphome nodered scrypted iot home wyoming voice",
    ),
    (
        "Network",
        0x86bcff,
        "dns pihole adguard unbound bind proxy nginx traefik caddy haproxy vpn wireguard wg tailscale headscale netbird gateway gw router opnsense pfsense firewall fw cloudflared tunnel dhcp ingress lb",
    ),
    (
        "Storage",
        0xf489aa,
        "nas truenas omv samba smb nfs backup pbs restic borg minio syncthing nextcloud seafile storage files ceph zfs",
    ),
    (
        "Observability",
        0x74e4ab,
        "grafana prometheus loki influx telegraf uptime kuma netdata zabbix monitor alert graylog elastic kibana log logs metrics victoria gotify ntfy status",
    ),
    (
        "Data",
        SERIES[1],
        "postgres pg mysql mariadb redis valkey mongo db sql clickhouse rabbitmq kafka nats etcd qdrant database",
    ),
    ("Agents", 0x9bd798, "agent agents claude codex bot bots orchestr notes mcp"),
    (
        "Build",
        0xe598ee,
        "ci runner build builder gitea gitlab forgejo git jenkins drone woodpecker registry cache dev devbox forge artifact",
    ),
    (
        "Compute",
        0x5bd7ea,
        "gpu cuda ollama vllm llama llm model inference comfy stable sd train worker compute ml ai jupyter whisper",
    ),
    ("Mail", 0xdba7ff, "mail mailer smtp imap postfix dovecot mailcow"),
    ("Docs", 0xabb8ff, "docs wiki mkdocs bookstack dokuwiki"),
    ("Unclassified", 0x919dac, ""),
];

pub(super) fn classify(g: &Guest) -> usize {
    classify_name(g.name.as_deref().unwrap_or_default())
}

pub(super) fn classify_name(name: &str) -> usize {
    let name = name.to_ascii_lowercase();
    let tokens: Vec<_> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    let compact = tokens.concat();
    GROUPS
        .iter()
        .enumerate()
        .position(|(i, (_, _, keys))| {
            // Keep the more general Mail and Docs tokens exact, even for long keys.
            let exact = matches!(super::GROUP_IDS[i], "mail" | "docs");
            keys.split_whitespace().any(|key| {
                if exact || key.len() <= 3 {
                    tokens.iter().any(|t| *t == key || t.trim_end_matches(|c: char| c.is_ascii_digit()) == key)
                } else {
                    compact.starts_with(key) || tokens.iter().any(|t| t.starts_with(key))
                }
            })
        })
        .unwrap_or(GROUPS.len() - 1)
}

#[derive(Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum Filter {
    #[default]
    All,
    Running,
    Stopped,
    Other,
}

impl Filter {
    pub(super) fn matches(self, state: &str) -> bool {
        match self {
            Self::All => true,
            Self::Running => state == "running",
            Self::Stopped => state == "stopped",
            Self::Other => !matches!(state, "running" | "stopped"),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Counts {
    running: usize,
    stopped: usize,
    other: usize,
}

impl Counts {
    fn add(&mut self, state: &str) {
        match state {
            "running" => self.running += 1,
            "stopped" => self.stopped += 1,
            _ => self.other += 1,
        }
    }

    fn total(self) -> usize {
        self.running + self.stopped + self.other
    }
}

struct Group<'a> {
    id: usize,
    // Indexed by the original physical host, independent of either column's display order.
    links: Vec<Vec<&'a Guest>>,
    counts: Counts,
}

struct Machine<'a> {
    host: &'a Host,
    index: usize,
    counts: Counts,
}

struct Map<'a> {
    hosts: Vec<Machine<'a>>,
    groups: Vec<Group<'a>>,
    counts: Counts,
    containers: usize,
    vms: usize,
    occupied: usize,
    crossings: usize,
}

impl<'a> Map<'a> {
    fn new(s: &'a Status, filter: Filter) -> Self {
        let mut hosts: Vec<_> = s
            .hosts
            .iter()
            .filter(|h| !s.nested(h))
            .enumerate()
            .map(|(index, host)| Machine { host, index, counts: Counts::default() })
            .collect();
        let mut groups: Vec<_> = (0..GROUPS.len())
            .map(|id| Group { id, links: vec![vec![]; hosts.len()], counts: Counts::default() })
            .collect();
        let mut counts = Counts::default();
        let (mut containers, mut vms, mut occupied) = (0, 0, 0);
        for m in &mut hosts {
            let guests = s.guests_on(m.host);
            occupied += usize::from(guests.clone().next().is_some());
            for g in guests {
                let state = g.state(m.host);
                counts.add(state);
                match g.kind.as_deref() {
                    Some("container" | "ct") => containers += 1,
                    Some("vm") => vms += 1,
                    _ => {}
                }
                if filter.matches(state) {
                    m.counts.add(state);
                    let group = &mut groups[classify(g)];
                    group.counts.add(state);
                    group.links[m.index].push(g);
                }
            }
        }
        groups.retain(|g| g.counts.total() > 0);
        for g in &mut groups {
            for (link, m) in g.links.iter_mut().zip(&hosts) {
                link.sort_by_key(|guest| (guest.state(m.host) != "running", guest.vmid, &guest.name));
            }
        }
        let crossings = order(&mut groups, &mut hosts);
        Self { hosts, groups, counts, containers, vms, occupied, crossings }
    }
}

// Moving a hub to the top can untangle a whole fan of connections. Try a
// bounded set of starting hosts, keeping the least crossed sweep. Sort only
// indices while searching so the guest slices never move between hosts.
fn order(groups: &mut [Group], hosts: &mut [Machine]) -> usize {
    if groups.is_empty() {
        return 0;
    }
    let mut best = usize::MAX;
    let mut order = (vec![], vec![]);
    for first in 0..hosts.len().min(12) {
        let mut left: Vec<_> = (0..groups.len()).collect();
        let mut right: Vec<_> = (0..hosts.len()).collect();
        right[..=first].rotate_right(1);
        let mut previous = usize::MAX;
        for _ in 0..4 {
            left.sort_by_cached_key(|&g| centre(right.iter().map(|&h| groups[g].links[h].len())));
            right.sort_by_cached_key(|&h| centre(left.iter().map(|&g| groups[g].links[h].len())));
            // Count inversions. A guest crosses earlier groups ending farther down.
            let mut seen = vec![0; hosts.len()];
            let mut cost = 0;
            for &g in &left {
                let mut below = 0;
                for &h in right.iter().rev() {
                    let n = groups[g].links[h].len();
                    cost += n * below;
                    below += seen[h];
                    seen[h] += n;
                }
            }
            if cost >= previous {
                break;
            }
            previous = cost;
            if cost >= best {
                continue;
            }
            best = cost;
            order = (left.clone(), right.clone());
        }
        if best == 0 {
            break;
        }
    }
    let mut rank = [0; GROUPS.len()];
    for (i, g) in order.0.into_iter().enumerate() {
        rank[groups[g].id] = i;
    }
    groups.sort_by_key(|g| rank[g.id]);
    let mut positions = vec![0; hosts.len()];
    for (i, h) in order.1.into_iter().enumerate() {
        positions[h] = i;
    }
    hosts.sort_by_key(|h| positions[h.index]);
    best
}

fn centre(weights: impl Iterator<Item = usize>) -> usize {
    let (sum, n) = weights.enumerate().fold((0, 0), |(sum, n), (i, w)| (sum + i * w, n + w));
    (sum * 1024).checked_div(n).unwrap_or(usize::MAX)
}

fn hero(c: &mut Canvas, l: &Layout, map: &Map, y: i32) {
    let stats = [
        Stat::ratio("Hosts in use", map.occupied, map.hosts.len()),
        Stat::count("Containers", map.containers, WHITE),
        Stat::count("VMs", map.vms, WHITE),
    ];
    header::hero(c, Area { y, ..l.column() }, "Workloads", &stats, 0);
}

// The legend lives in the filter itself.
fn tools(c: &mut Canvas, l: &Layout, map: &Map, filter: Filter, mid: i32, buttons: &mut Vec<Button>) -> i32 {
    let count = map.counts;
    let choices: Vec<_> = [
        (Filter::All, "All", count.total()),
        (Filter::Running, "Running", count.running),
        (Filter::Stopped, "Stopped", count.stopped),
        (Filter::Other, "Other", count.other),
    ]
    .into_iter()
    .filter(|(f, _, n)| *f != Filter::Other || *n > 0 || filter == *f)
    .map(|(f, label, n)| (f, format!("{label} {n}")))
    .collect();
    let tall = if l.compact { 30 } else { 34 };
    let size = if l.phone { 13 } else { 14 };
    let room = l.right - l.left;
    let total = choices.iter().map(|(_, text)| c.measure(size, text)).sum::<i32>();
    let n = choices.len() as i32;
    let sample = if room - total >= n * 12 + 48 { 24 } else { 0 };
    let pad = ((room - total - 2 * sample) / n / 2).clamp(2, 13);
    let mut x = l.left;
    let y = mid - tall / 2;
    super::frame(c, Area { x, y, w: total + 2 * sample + 2 * n * pad, h: tall });
    for (f, text) in choices {
        let mark = if matches!(f, Filter::Running | Filter::Stopped) { sample } else { 0 };
        let w = c.measure(size, &text) + 2 * pad + mark;
        let on = filter == f;
        if on {
            c.rounded(x + 2, y + 2, w - 4, tall - 4, 5, EDGE);
        }
        l.hit(c, buttons, Area { x, y, w, h: tall }, Action::Filter(f));
        let ink = if on { WHITE } else { SUB };
        if mark > 0 {
            if f == Filter::Running {
                c.rect(x + pad, mid - 1, 16, 2, ink);
            } else {
                for i in 0..4 {
                    c.circle(x + pad + 1 + i * 5, mid, 1.25, ink);
                }
            }
        }
        c.text(x + pad + mark, baseline(y, tall, size), size, ink, &text, w);
        x += w;
    }
    x
}

fn icon(c: &mut Canvas, id: usize, x: i32, mid: i32, ink: u32) {
    let icon = match super::GROUP_IDS[id] {
        "media" => Icon::Play,
        "home" => Icon::Home,
        "net" => Icon::Network,
        "stor" => Icon::Drive,
        "obs" => Icon::Activity,
        "data" => Icon::Database,
        "agents" => Icon::Agent,
        "build" => Icon::Code,
        "comp" => Icon::Compute,
        "mail" => Icon::Mail,
        "docs" => Icon::Document,
        _ => Icon::Grid,
    };
    c.icon(icon, x + 10, mid, 20, ink);
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Group(usize),
    Host(usize),
    Guest(usize, u32),
}

struct Strand<'a> {
    group: usize,
    host: usize,
    guest: &'a Guest,
    from: i32,
    to: i32,
}

impl Strand<'_> {
    fn lit(&self, focus: Option<Focus>) -> bool {
        match focus {
            None => true,
            Some(Focus::Group(g)) => self.group == g,
            Some(Focus::Host(h)) => self.host == h,
            Some(Focus::Guest(h, id)) => self.host == h && self.guest.vmid == Some(id),
        }
    }
}

struct Rows<'a> {
    groups: Vec<Area>,
    hosts: Vec<(usize, Area)>,
    strands: Vec<Strand<'a>>,
    start: i32,
    end: i32,
    height: i32,
}

// Reserve a readable label and one port per guest. Extra height fans out
// the occupied machines in proportion to their guest counts.
fn heights(counts: &[i32], minimum: i32, room: i32, weighted: bool) -> Vec<i32> {
    let mut heights: Vec<_> = counts.iter().map(|&n| minimum.max(n * 6 + 10)).collect();
    let spare = (room - heights.iter().sum::<i32>()).max(0);
    let total = counts.iter().sum::<i32>();
    let mut cursor = 0;
    for (h, &n) in heights.iter_mut().zip(counts) {
        let (step, denom) = if weighted && total > 0 { (n, total) } else { (1, counts.len() as i32) };
        *h += (cursor + step) * spare / denom - cursor * spare / denom;
        cursor += step;
    }
    heights
}

fn port(a: Area, n: i32, i: i32, limit: i32) -> i32 {
    let pitch = ((a.h - 10) / n).min(limit);
    a.y + a.h / 2 + (2 * i + 1 - n) * pitch / 2
}

impl<'a> Rows<'a> {
    fn new(l: &Layout, map: &Map<'a>, top: i32) -> Self {
        let w = l.right - l.left;
        let group_w = if l.phone { (w * 46 / 100).min(210) } else { (w * 26 / 100).clamp(180, 310) };
        let host_w = if l.phone { (w * 32 / 100).min(148) } else { (w * 25 / 100).clamp(154, 300) };
        let x = l.right - host_w;
        let gap = if l.phone { 4 } else { 12 };
        let mut rows = Self {
            groups: vec![],
            hosts: vec![],
            strands: vec![],
            start: l.left + group_w + gap,
            end: x - gap,
            height: 0,
        };
        let mut y = top;
        let group_counts: Vec<_> = map.groups.iter().map(|g| g.counts.total() as i32).collect();
        let host_counts: Vec<_> = map.hosts.iter().map(|m| m.counts.total() as i32).collect();
        // Sparse filters should stay near the first matching machine.
        let room = l.bottom - top - if l.compact { 6 } else { 20 };
        let occupied = host_counts.iter().filter(|&&n| n > 0).count() as i32;
        let group_room = room.min((group_counts.len() as i32 * 82).max(occupied * 106));
        let host_min = if l.compact { 38 } else { 60 };
        let host_room = room.min(group_room.max(host_counts.len() as i32 * host_min + occupied * 46));
        let gh = heights(&group_counts, if l.compact { 28 } else { 40 }, group_room, false);
        let hh = heights(&host_counts, host_min, host_room, true);
        if !l.phone {
            for (i, h) in hh.into_iter().enumerate() {
                rows.hosts.push((i, Area { x, y, w: host_w, h }));
                y += h;
            }
            rows.height = y - top;
            y = top;
        }
        let mut slots = vec![0; map.hosts.len()];
        let mut bundle = vec![0; map.hosts.len()];
        let destinations: Vec<_> = map
            .hosts
            .iter()
            .map(|m| map.groups.iter().filter(|g| !g.links[m.index].is_empty()).count() as i32)
            .collect();
        for (i, g) in map.groups.iter().enumerate() {
            let mut a = Area { x: l.left, y, w: group_w, h: gh[i] };
            if l.phone {
                a.h = g
                    .links
                    .iter()
                    .filter(|v| !v.is_empty())
                    .map(|v| (v.len() as i32 * 6 + 10).max(42))
                    .sum::<i32>()
                    .max(52);
            }
            rows.groups.push(a);
            let mut slot = 0;
            let mut phone_y = y;
            for (j, m) in map.hosts.iter().enumerate() {
                let guests = &g.links[m.index];
                if guests.is_empty() {
                    continue;
                }
                let b = if l.phone {
                    let h = if a.h == 52 { 52 } else { (guests.len() as i32 * 6 + 10).max(42) };
                    let b = Area { x, y: phone_y, w: host_w, h };
                    rows.hosts.push((j, b));
                    phone_y += h;
                    slots[j] = 0;
                    b
                } else {
                    rows.hosts[j].1
                };
                for guest in guests {
                    let from = port(a, group_counts[i], slot, if l.phone { 16 } else { 7 });
                    let to = if l.phone {
                        port(b, guests.len() as i32, slots[j], 16)
                    } else {
                        let n = host_counts[j];
                        let gaps = destinations[j] - 1;
                        let space = (b.h - 10 - n * 6).max(0);
                        let gap = (space / gaps.max(1)).min(10);
                        let pitch = ((b.h - 10 - gap * gaps) / n).min(10);
                        b.y + b.h / 2 + ((2 * slots[j] + 1 - n) * pitch + (2 * bundle[j] - gaps) * gap) / 2
                    };
                    rows.strands.push(Strand { group: i, host: j, guest, from, to });
                    slot += 1;
                    slots[j] += 1;
                }
                bundle[j] += 1;
            }
            y += a.h;
        }
        if l.phone {
            if rows.groups.is_empty() {
                y += 48;
            }
            for (i, _) in map.hosts.iter().enumerate().filter(|(_, m)| m.counts.total() == 0) {
                rows.hosts.push((i, Area { x: l.left, y, w, h: 60 }));
                y += 60;
            }
        }
        rows.height = rows.height.max(y - top);
        rows
    }

    fn shift(&mut self, dy: i32) {
        for a in &mut self.groups {
            a.y -= dy;
        }
        for (_, a) in &mut self.hosts {
            a.y -= dy;
        }
        for s in &mut self.strands {
            s.from -= dy;
            s.to -= dy;
        }
    }
}

fn hue(id: usize) -> u32 {
    let ink = GROUPS[id].1;
    if light() && matches!(ink, 0xdba7ff | 0x74e4ab | 0xe598ee) { interpolate(ink, 0, 0.52) } else { ink }
}

#[derive(Default, Clone, Copy)]
struct Total {
    known: Option<f64>,
    missing: bool,
}

impl Total {
    fn add(&mut self, value: Option<f64>) {
        match value {
            Some(v) => *self.known.get_or_insert(0.) += v,
            None => self.missing = true,
        }
    }
}

fn rate(value: Option<f64>, partial: bool) -> String {
    match value {
        None => "—".into(),
        Some(v) if v > 0. && v < 1. => if partial { ">0 B/s" } else { "<1 B/s" }.into(),
        Some(v) => {
            let prefix = if partial { "≥" } else { "" };
            format!("{prefix}{}/s", super::detail::bytes(v.round() as u64))
        }
    }
}

fn label(c: &mut Canvas, a: Area, g: &Group, filter: Filter, lit: bool, total: Option<[Total; 2]>) {
    let name = GROUPS[g.id].0;
    let ink = hue(g.id);
    let mid = a.y + a.h / 2 - if total.is_some() { 10 } else { 0 };
    let tight = a.w < 220;
    let size = if tight { 14 } else { 17 };
    let muted = if lit { DIM } else { mix(BG, DIM, 0.65) };
    let text = if lit { WHITE } else { muted };
    let x = a.x + if tight { 29 } else { 40 };
    icon(c, g.id, a.x + 3, mid, if lit { ink } else { muted });
    let mut end = a.x + a.w - if tight { 4 } else { 10 };
    if filter == Filter::All {
        let suffix = format!("/{}", g.counts.total());
        end -= c.measure(size, &suffix);
        c.text(end, mid + size / 3, size, muted, &suffix, 80);
    }
    let value = if filter == Filter::All { g.counts.running } else { g.counts.total() }.to_string();
    end -= c.measure(size, &value) + 2;
    c.text(end, mid + size / 3, size, text, &value, 80);
    fit(c, x, mid + size / 3, size, text, name, end - x - 5);
    if let Some([rx, tx]) = total {
        let each = (a.x + a.w - x) / 2;
        for (x, arrow, sum) in [(x, "←", rx), (x + each, "→", tx)] {
            let value = rate(sum.known, sum.missing);
            fit(
                c,
                x,
                mid + 24,
                if tight { 11 } else { 13 },
                if lit { ink } else { muted },
                &format!("{arrow} {value}"),
                each - 3,
            );
        }
    }
    c.rect(a.x, a.y + a.h - 1, a.w, 1, EDGE);
}

fn machine(c: &mut Canvas, a: Area, m: &Machine, filter: Filter, lit: bool) {
    let face = identity::face(&m.host.id);
    let mid = a.y + a.h / 2;
    let small = a.w < 150;
    let compact = a.w < 210 || a.h < 60;
    let (slot, gap, size) = if small {
        (36, 6, 14)
    } else if compact {
        (52, 9, 16)
    } else {
        (82, 16, 21)
    };
    let start = a.x + if small { 2 } else { 6 };
    let art = (a.h * 90 / 100).min(slot);
    face.draw(c, start + (slot - art) / 2, mid, art);
    let x = start + slot + gap;
    let room = a.x + a.w - x;
    let ink = if lit { face.hue } else { DIM };
    let title = if lit { WHITE } else { DIM };
    if !small && m.counts.total() > 0 {
        // A single boundary for all the ports belonging to this machine.
        c.rect(a.x - 5, a.y + 5, 2, a.h - 10, mix(BG, ink, if lit { 0.52 } else { 0.18 }));
    }
    let name = display(&m.host.id);
    if small {
        fit(c, x, mid + 5, size, ink, &name, room);
    } else {
        let total = m.counts.total();
        let noun = if total == 1 { "guest" } else { "guests" };
        let (caption, tone) = if m.host.fresh().is_none() {
            (m.host.label().to_string(), WARN)
        } else if total == 0 {
            (m.host.platform().to_string(), DIM)
        } else if filter == Filter::All {
            (format!("{} / {total} {noun}", m.counts.running), ink)
        } else {
            (format!("{total} {noun}"), ink)
        };
        fit(c, x, mid - 2, size, title, &name, room - 4);
        fit(c, x, mid + if compact { 14 } else { 20 }, if compact { 12 } else { 14 }, tone, &caption, room - 2);
    }
    c.rect(a.x, a.y + a.h - 1, a.w, 1, EDGE);
}

// A cubic with horizontal tangents and linear x. Hit strips use the same
// smoothstep as the curve, including at both ends of a steep connection.
fn strand_hit(c: &mut Canvas, l: &Layout, buttons: &mut Vec<Button>, s: &Strand, start: i32, end: i32) -> bool {
    let Some(vmid) = s.guest.vmid else { return false };
    let dx = end - start;
    let dy = s.to - s.from;
    let step = (dx * 2 / (dy.abs() + 1)).clamp(1, dx.max(1));
    let mut hot = false;
    let mut x = start - 3;
    while x < end + 4 {
        let w = step.min(end + 4 - x);
        let t = ((x + w / 2 - start) as f32 / dx as f32).clamp(0., 1.);
        let y = s.from + (dy as f32 * t * t * (3. - 2. * t)).round() as i32;
        if let Some(a) = l.visible(Area { x, y: y - 3, w, h: 6 }, l.top) {
            hot |= c.target(a) != Feedback::Idle;
            buttons.push(Button::new(
                a.x,
                a.y,
                a.w,
                a.h,
                Action::Open(Detail::Guest { host: s.guest.host.clone(), vmid, seek: true }),
            ));
        }
        x += w;
    }
    hot
}

fn curve(c: &mut Canvas, s: &Strand, host: &Host, start: i32, end: i32, ink: u32, focused: bool) {
    use tiny_skia::{LineCap, Paint, PathBuilder, Stroke, StrokeDash, Transform};
    let state = s.guest.state(host);
    if state == "running" {
        let width = if focused {
            2.7
        } else {
            s.guest.cpu_pct.map_or(1.7, |cpu| 1.15 + 1.4 * (cpu as f32 / 100.).clamp(0., 1.))
        };
        c.running_strand((start, s.from), (end, s.to), width, ink);
        c.link_dot(start, s.from, 2.25, ink);
        c.link_dot(end, s.to, 2.25, ink);
        return;
    }
    let x = start as f32;
    let d = (end - start) as f32 / 3.;
    let (y, z) = (s.from as f32, s.to as f32);
    let mut p = PathBuilder::new();
    p.move_to(x, y);
    p.cubic_to(x + d, y, x + 2. * d, z, end as f32, z);
    let path = p.finish().unwrap();
    let dash = match state {
        "stopped" => StrokeDash::new(vec![0.4, 5.2], 0.),
        _ => StrokeDash::new(vec![6., 5.], 0.),
    };
    let transform = Transform::from_scale(c.scale, c.scale);
    let mut paint = Paint::default();
    let mut draw = |tone: u32, stroke: Stroke| {
        paint.set_color_rgba8((tone >> 16) as u8, (tone >> 8) as u8, tone as u8, 255);
        c.frame.stroke_path(&path, &paint, &stroke, transform, c.clip.as_ref());
    };
    draw(mix(BG, BG, 0.), Stroke { width: 4.5, ..Default::default() });
    let width = if focused { 2.7 } else { 1.7 };
    draw(mix(ink, ink, 0.), Stroke { width, line_cap: LineCap::Round, dash, ..Default::default() });
    for (x, y) in [(start, s.from), (end, s.to)] {
        c.link_dot(x, y, 2.25, ink);
        c.link_dot(x, y, 1.1, BG);
    }
}

fn link(c: &mut Canvas, map: &Map, rows: &Rows, strand: &Strand, active: bool, focused: bool) {
    let dense = map.crossings > rows.strands.len() * 2;
    let ink = hue(map.groups[strand.group].id);
    let opacity = if !active {
        0.14
    } else if focused {
        1.
    } else if dense {
        (0.83 - (strand.to - strand.from).unsigned_abs() as f32 / 430.).max(0.33)
    } else {
        0.85
    };
    let tone = mix(BG, ink, opacity);
    let host = map.hosts[strand.host].host;
    curve(c, strand, host, rows.start, rows.end, tone, active && focused);
}

fn rates(c: &mut Canvas, l: &Layout, map: &Map, rows: &Rows, focus: Option<Focus>) {
    for strand in rows.strands.iter().filter(|s| s.lit(focus)) {
        let host = map.hosts[strand.host].host;
        let ink = hue(map.groups[strand.group].id);
        if strand.guest.state(host) == "running" {
            let g = strand.guest;
            let seed = identity_seed(&g.host).wrapping_mul(16777619)
                ^ g.vmid.map_or_else(|| identity_seed(g.name.as_deref().unwrap_or("")), |id| id as usize);
            let rates = g.traffic.as_ref();
            for (inbound, rate) in [(true, rates.and_then(|t| t.rx_bytes_s)), (false, rates.and_then(|t| t.tx_bytes_s))]
            {
                let (x, y) = if inbound { (rows.start, strand.from) } else { (rows.end, strand.to) };
                let Some(bytes) = rate else {
                    if !c.motion.grouped {
                        // An open diamond breaks the line at an unmeasured end.
                        let x = x + if inbound { 8 } else { -8 };
                        c.rect(x - 6, y - 3, 13, 6, BG);
                        c.line(x, y, &[(-5, 0), (0, -3), (5, 0), (0, 3), (-5, 0)], SUB);
                    }
                    continue;
                };
                if bytes <= 0. {
                    continue;
                }
                let flow = if inbound { Flow::Inbound(bytes) } else { Flow::Outbound(bytes) };
                c.stream((rows.start, strand.from), (rows.end, strand.to), l.top, flow, seed, ink);
            }
        }
    }
}

pub(super) fn refresh_rates(
    c: &mut Canvas,
    l: &Layout,
    s: &Status,
    filter: Filter,
    offset: Option<i32>,
) -> Option<i32> {
    let map = Map::new(s, filter);
    let top = l.top
        + header::hero_height(l.column())
        + if l.compact { 44 } else { 74 }
        + s.services.as_ref().and_then(|s| s.speed.as_ref()).map_or(0, |s| s.height(l));
    let rows = Rows::new(l, &map, top);
    let mut next = None;
    if let Some(offset) = offset {
        // Leave space in the 4 MiB presentation buffer for the ports,
        // header and pulse footprints. Only CPU changes repaint the links.
        let h = l.bottom - top;
        let width = rows.end - rows.start + 10;
        let budget = (400_000. / (h as f32 * c.scale * c.scale)) as i32;
        let remaining = width - offset;
        let w = if remaining <= budget + 10 { remaining } else { budget.max(10) };
        let band = Area { x: rows.start - 5 + offset, y: top, w, h };
        next = (offset + w < width).then_some(offset + w);
        c.clear_links(band);
        c.set_clip(Some(band));
        for strand in &rows.strands {
            link(c, &map, &rows, strand, true, false);
        }
        c.set_clip(None);
        c.remember_ports(rows.start, rows.end, top);
    }
    rates(c, l, &map, &rows, None);
    next
}

pub(super) fn render(
    c: &mut Canvas,
    l: &Layout,
    s: &Status,
    filter: Filter,
    detail: Option<&Detail>,
    scroll: &mut i32,
    buttons: &mut Vec<Button>,
) {
    let map = Map::new(s, filter);
    let hero_h = header::hero_height(l.column());
    let tools_h = if l.compact { 44 } else { 74 };
    let speed = s.services.as_ref().and_then(|s| s.speed.as_ref());
    let top = l.top + hero_h + tools_h + speed.map_or(0, |s| s.height(l));
    let mut rows = Rows::new(l, &map, top);
    let max = (top + rows.height + if l.compact { 6 } else { 20 } - l.bottom).max(0);
    *scroll = (*scroll).clamp(0, max);
    rows.shift(*scroll);
    let list_top = (top - *scroll).max(l.top);
    c.motion.rows(
        Area { x: l.left, y: list_top, w: l.right - l.left, h: l.bottom - list_top },
        rows.strands.iter().map(|s| (&s.guest.host, s.guest.vmid, &s.guest.name)),
    );
    let mut focus = detail.and_then(|d| match d {
        Detail::Group(id, _) => map.groups.iter().position(|g| g.id == *id).map(Focus::Group),
        _ => map.hosts.iter().position(|m| Some(&m.host.id) == d.host()).map(|j| match d {
            Detail::Guest { vmid, .. } => Focus::Guest(j, *vmid),
            _ => Focus::Host(j),
        }),
    });
    let mut row = |a: Area, f: Focus, d: Detail| {
        if let Some(v) = l.visible(a, l.top) {
            if c.control(v, 0) != Feedback::Idle && detail.is_none() {
                focus = Some(f);
            }
            buttons.push(Button::new(v.x, v.y, v.w, v.h, Action::Open(d)));
        }
    };
    for (i, &a) in rows.groups.iter().enumerate() {
        row(a, Focus::Group(i), Detail::Group(map.groups[i].id, filter));
    }
    for &(j, a) in &rows.hosts {
        row(a, Focus::Host(j), Detail::Host(map.hosts[j].host.id.clone()));
    }
    let y = l.top - *scroll;
    let mid = y + hero_h + tools_h / 2;
    let mut guest = None;
    let first = buttons.len();
    for strand in &rows.strands {
        if strand.from.max(strand.to) < l.top - 4 || strand.from.min(strand.to) > l.bottom + 4 {
            continue;
        }
        if strand_hit(c, l, buttons, strand, rows.start, rows.end)
            && detail.is_none()
            && let Some(id) = strand.guest.vmid
        {
            focus = Some(Focus::Guest(strand.host, id));
            guest = Some((strand.guest, map.hosts[strand.host].host));
        }
    }
    // Pointer feedback takes the last target, while button_at takes the first.
    buttons[first..].reverse();
    let mut groups = vec![focus.is_none(); map.groups.len()];
    let mut hosts = vec![focus.is_none(); map.hosts.len()];
    // Below a ten-pixel row budget the gauges crowd each other. Preserve
    // individual links, but put RX/TX totals under the group names.
    c.motion.grouped = !l.phone
        && !matches!(focus, Some(Focus::Guest(..)))
        && rows.strands.len() as i32 * 10 > l.bottom - top
        && rows.strands.len() > 12;
    let mut totals = vec![[Total::default(); 2]; map.groups.len()];
    if c.motion.grouped {
        for strand in &rows.strands {
            let pair = match strand.guest.state(map.hosts[strand.host].host) {
                "stopped" => [Some(0.); 2],
                "running" => {
                    let rates = strand.guest.traffic.as_ref();
                    [rates.and_then(|t| t.rx_bytes_s), rates.and_then(|t| t.tx_bytes_s)]
                }
                _ => [None; 2],
            };
            for (sum, value) in totals[strand.group].iter_mut().zip(pair) {
                sum.add(value);
            }
        }
    }
    for active in [false, true] {
        for strand in rows.strands.iter().filter(|s| s.lit(focus) == active) {
            groups[strand.group] |= active;
            hosts[strand.host] |= active;
            if strand.from.max(strand.to) < l.top - 4 || strand.from.min(strand.to) > l.bottom + 4 {
                continue;
            }
            link(c, &map, &rows, strand, active, focus.is_some());
        }
    }
    if focus.is_none()
        && !c.motion.grouped
        && *scroll == 0
        && rows.end - rows.start > 100
        && !l.phone
        && !c.motion.disabled()
    {
        c.remember_ports(rows.start, rows.end, top);
    }
    rates(c, l, &map, &rows, focus);
    for (i, &a) in rows.groups.iter().enumerate() {
        if focus == Some(Focus::Group(i)) {
            c.rect(a.x, a.y, a.w, a.h - 1, mix(BG, hue(map.groups[i].id), 0.10));
        }
        label(c, a, &map.groups[i], filter, groups[i], c.motion.grouped.then_some(totals[i]));
    }
    for &(j, a) in &rows.hosts {
        let m = &map.hosts[j];
        let on = focus == Some(Focus::Host(j));
        if on {
            c.rect(a.x, a.y, a.w, a.h - 1, mix(BG, identity::face(&m.host.id).hue, 0.10));
        }
        machine(c, a, m, filter, on || hosts[j]);
    }
    if map.hosts.is_empty() {
        c.text(l.left, top - *scroll + 30, 14, SUB, "No monitored hosts", l.right - l.left);
    } else if map.groups.is_empty() {
        c.text(l.left, top - *scroll + 30, 14, SUB, "No matching guests", l.right - l.left);
    }
    hero(c, l, &map, y);
    if let Some(speed) = speed {
        speed.draw(c, l, y + hero_h + tools_h - 6);
    }
    let end = tools(c, l, &map, filter, mid, buttons);
    if let Some((g, host)) = guest {
        let mut name = identity::guest_label(&g.label());
        if g.state(host) == "running" {
            if let Some(t) = &g.traffic {
                name.push_str(&format!("   ← {}   → {}", rate(t.rx_bytes_s, false), rate(t.tx_bytes_s, false)));
            }
            if let Some(pct) = g.cpu_pct {
                name.push_str(&format!("   {pct:.1}% CPU"));
            }
            if let Some(mem) = g.mem_used_bytes {
                name.push_str(&format!("   {}", super::detail::bytes(mem)));
            }
        }
        let name = &name;
        let x = (l.right - c.measure(14, name)).max(end + 12);
        fit(c, x, mid + 5, 14, WHITE, name, l.right - x);
    }
    super::scrollbar_to(c, l.x1 - 6, l.top, *scroll, max, l.bottom);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::route::Page;

    #[test]
    fn dense_totals_keep_known_traffic_and_mark_partial_directions() {
        let mut c = Canvas::new();
        let mut picture = |first: Option<u64>, rest: Option<u64>, stopped: bool| {
            let guests = (0..60)
                .map(|i| {
                    serde_json::json!({
                        "host":"a","vmid":100+i,"name":"runner","template":false,"stale":false,
                        "status":if stopped && i == 0 { "stopped" } else { "running" },
                        "traffic":{"rx_bytes_s":if i == 0 { first } else { rest }, "tx_bytes_s":0}
                    })
                })
                .collect::<Vec<_>>();
            let s: Status = serde_json::from_value(serde_json::json!({
                "generated_at":1,"alerts":[],"storage":[],"guests":guests,
                "hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{}}]
            }))
            .unwrap();
            c.start(1440, 720, 1.);
            let l = Layout::new(&c, 1440, 720, 220, Page::Workloads);
            render(&mut c, &l, &s, Filter::All, None, &mut 0, &mut vec![]);
            assert!(c.motion.grouped);
            let top = l.top + header::hero_height(l.column()) + 74;
            let group = Rows::new(&l, &Map::new(&s, Filter::All), top).groups[0];
            let y = group.y + group.h / 2;
            c.frame
                .data()
                .as_chunks::<{ 1440 * 4 }>()
                .0
                .iter()
                .skip(y as usize)
                .take(23)
                .flat_map(|row| &row[group.x as usize * 4..(group.x + group.w) as usize * 4])
                .copied()
                .collect::<Vec<_>>()
        };
        let partial = picture(Some(1024), None, false);
        assert!(partial != picture(None, None, false));
        assert!(partial != picture(Some(2048), None, false));
        assert!(partial != picture(Some(1024), Some(0), false));
        assert!(picture(Some(1024), None, true) == picture(Some(0), None, false));
        assert!(picture(None, Some(0), false) == picture(Some(0), None, false));
    }

    #[test]
    fn wide_map_keeps_the_host_column_at_the_right_gutter() {
        use crate::{hub::Fleet, view::View};
        let status: Status = serde_json::from_value(serde_json::json!({
            "generated_at":1,"alerts":[],"storage":[],"guests":[],
            "hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{}}]
        }))
        .unwrap();
        let data = Some(Ok(Fleet { status, history: None, power: Default::default() }));
        let mut view = View { page: Page::Workloads, data, ..View::default() };
        let mut c = Canvas::new();
        for (width, scale) in [(1920, 1.), (3440, 1.3333), (3440, 1.)] {
            c.start(width, 1440, scale);
            let h = c.height();
            view.render(&mut c, 220, h);
            let host = view.buttons.iter().find(|b| matches!(b.action, Action::Open(Detail::Host(_)))).unwrap();
            assert_eq!(host.w, 300);
            assert_eq!(host.x + host.w, c.width() - 40);
        }
    }

    #[test]
    fn hub_order_does_not_move_guests_or_invalidate_the_map() {
        use crate::{
            hub::Fleet,
            view::{MapChange, View},
        };
        let snapshot = |ids: [u32; 3]| {
            let guests = ids.map(|id| serde_json::json!({
                "host":"a","name":"runner","vmid":id,"status":"running","template":false,"stale":false,"cpu_pct":id-100
            }));
            serde_json::from_value(serde_json::json!({
                "generated_at":1,"alerts":[],"storage":[],"hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{}}],
                "guests":guests
            })).unwrap()
        };
        let positions = |status: &Status| {
            let map = Map::new(status, Filter::All);
            map.groups[0].links[0].iter().map(|g| g.vmid).collect::<Vec<_>>()
        };
        let status = snapshot([101, 102, 103]);
        let mut next = snapshot([103, 101, 102]);
        assert_eq!(positions(&status), positions(&next));
        let data = Some(Ok(Fleet { status, history: None, power: Default::default() }));
        let view = View { page: Page::Workloads, data, ..View::default() };
        assert!(view.map_change(&next) == MapChange::Rates);
        next.guests[0].cpu_pct = Some(70.);
        assert!(matches!(view.map_change(&next), MapChange::Curves(_)));
        next.guests[1].name = Some("dns".into());
        assert!(view.map_change(&next) == MapChange::Scene);
    }

    #[test]
    fn metrics_patch_matches_full_scene_including_zero_missing_and_reversals() {
        for (width, height) in [(1920, 1080), (3440, 1440)] {
            compare_metrics(width, height);
        }
    }

    fn compare_metrics(width: u32, height: u32) {
        use crate::hub::Fleet;
        use crate::view::{MapChange, View};
        use std::time::Instant;
        let snapshot = |cpu, rx: Option<u64>, tx: Option<u64>| {
            let status:Status=serde_json::from_value(serde_json::json!({
                "generated_at":1,"alerts":[],"storage":[],"hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{}}],
                "guests":[{"host":"a","vmid":101,"name":"runner","status":"running","template":false,"stale":false,"cpu_pct":cpu,
                    "traffic":{"rx_bytes_s":rx,"tx_bytes_s":tx}}]
            })).unwrap();
            Fleet { status, history: None, power: Default::default() }
        };
        let mut view =
            View { page: Page::Workloads, data: Some(Ok(snapshot(5, Some(1 << 31), Some(0)))), ..View::default() };
        let (mut c, mut reference) = (Canvas::new(), Canvas::new());
        c.start(width, height, 1.3333);
        let h = c.height();
        view.render(&mut c, 220, h);
        let mut buf = vec![0; (width * height) as usize];
        let now = Instant::now();
        c.compose(&mut buf, 0, false, now);
        for (cpu, rx, tx) in
            [(5, None, None), (5, Some(0), Some(1 << 30)), (98, Some(0), Some(0)), (98, Some(1 << 20), Some(50))]
        {
            let next = snapshot(cpu, rx, tx);
            let change = view.map_change(&next.status);
            assert!(change != MapChange::Scene);
            view.data = Some(Ok(next));
            let mut pending = Some(change);
            while pending.is_some() {
                assert!(view.refresh_rates(&mut c, 220, &mut pending));
                c.motion.prepared();
                let damage = c.compose(&mut buf, 1, true, now).unwrap();
                assert!(damage.iter().filter(|r| r.y == 0).all(|r| r.width.get() <= 400), "unchanged tabs repainted");
                let changed: u64 = damage.iter().map(|r| u64::from(r.width.get()) * u64::from(r.height.get())).sum();
                assert!(changed <= 1 << 20, "refresh exceeds the patch buffer: {changed} pixels");
            }
            reference.start(width, height, 1.3333);
            view.render(&mut reference, 220, h);
            assert!(c.frame.data() == reference.frame.data(), "static scene mismatch at {cpu} {rx:?} {tx:?}");
            let mut fresh = vec![0; buf.len()];
            c.compose(&mut fresh, 0, true, now);
            assert!(buf == fresh, "missed patch on screen at {cpu} {rx:?} {tx:?}");
        }
    }

    #[test]
    fn still_map_distinguishes_unknown_idle_direction_and_volume() {
        let mut style = appearance();
        style.reduce_motion = true;
        apply(style);
        let mut c = Canvas::new();
        let mut pictures = std::collections::HashSet::new();
        for (rx, tx) in [
            (None, None),
            (Some(0), Some(0)),
            (Some(1048576), Some(0)),
            (Some(0), Some(1048576)),
            (Some(104857600), Some(0)),
        ] {
            let status: Status = serde_json::from_value(serde_json::json!({
                "generated_at":1,"alerts":[],"storage":[],"hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{}}],
                "guests":[{"host":"a","vmid":101,"name":"runner","status":"running","template":false,"stale":false,"cpu_pct":100,
                    "traffic":{"rx_bytes_s":rx,"tx_bytes_s":tx}}]
            })).unwrap();
            c.start(1440, 900, 1.);
            let l = Layout::new(&c, 1440, 900, 220, Page::Workloads);
            render(&mut c, &l, &status, Filter::All, None, &mut 0, &mut vec![]);
            assert!(pictures.insert(c.frame.data().to_vec()), "same still at {rx:?} {tx:?}");
            assert!(c.motion.deadline().is_none());
        }
    }

    #[test]
    fn guest_counters_drive_visible_direction_and_idle_is_still_even_at_full_cpu() {
        use std::time::{Duration, Instant};
        let samples: Vec<serde_json::Value> = serde_json::from_str(include_str!("../../test/traffic.json")).unwrap();
        let mut c = Canvas::new();
        let now = Instant::now();
        let mut travel = |traffic: Option<&serde_json::Value>| {
            let mut g = serde_json::json!({"host":"a","name":"runner","vmid":101,"status":"running","template":false,"stale":false,"cpu_pct":100});
            if let Some(t) = traffic {
                g["traffic"] = t.clone();
            }
            let status: Status = serde_json::from_value(serde_json::json!({
                "generated_at":1,"alerts":[],"storage":[],"guests":[g],
                "hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{}}]
            }))
            .unwrap();
            c.start(1440, 900, 1.);
            let l = Layout::new(&c, 1440, 900, 220, Page::Workloads);
            let rows = Rows::new(&l, &Map::new(&status, Filter::All), l.top);
            render(&mut c, &l, &status, Filter::All, None, &mut 0, &mut vec![]);
            let mut original = vec![0; 1440 * 900];
            c.copy_to(&mut original);
            let mut buf = original.clone();
            let mut head = |time| {
                c.compose(&mut buf, 0, false, time);
                let max = buf
                    .iter()
                    .zip(&original)
                    .enumerate()
                    .filter(|(_, (a, b))| a != b)
                    .max_by_key(|(_, (a, _))| (*a >> 8) & 255);
                max.map(|(i, _)| (i % 1440) as i32)
            };
            let a = head(now);
            let b = head(now + Duration::from_millis(140));
            assert_eq!(a.is_some(), c.motion.deadline().is_some());
            let width = rows.end - rows.start;
            a.zip(b).map_or(0, |(x, y)| (y - x + width / 2).rem_euclid(width) - width / 2)
        };
        let dx: Vec<_> = samples.iter().map(|sample| travel(Some(&sample["traffic"]))).collect();
        assert_eq!((dx[0], dx[1], dx[5], dx[6]), (0, 0, 0, 0));
        assert!(dx[3] < dx[2] && dx[2] < 0 && dx[4] > 0, "{dx:?}");
        assert_eq!(travel(None), 0, "CPU is never traffic");
    }

    #[test]
    fn mail_and_docs_match_whole_numbered_tokens_after_existing_roles() {
        for (name, id) in [
            ("edge-MAILER02", "mail"),
            ("smtp", "mail"),
            ("docs1", "docs"),
            ("lab_wiki", "docs"),
            ("docs-builder", "build"),
            ("mail-pg2", "data"),
            ("mailroom", "other"),
            ("docstore", "other"),
            ("relay1", "other"),
            ("graph", "other"),
            ("vector2", "other"),
        ] {
            assert_eq!(crate::view::workload(name).0, id, "{name}");
        }
    }

    #[test]
    fn unclassified_guests_keep_the_other_link() {
        let status: Status = serde_json::from_value(serde_json::json!({
            "generated_at":1, "storage":[], "alerts":[],
            "hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{}}],
            "guests":[
                {"host":"a","name":"alpha","kind":"container","stale":false,"template":false,"status":"running"},
                {"host":"a","name":"beta","kind":"vm","stale":false,"template":false,"status":"stopped"},
                {"host":"a","name":"gamma","kind":"container","stale":false,"template":false,"status":"running"},
                {"host":"a","name":"mail","kind":"container","stale":false,"template":false,"status":"running"}
            ]
        }))
        .unwrap();
        let map = Map::new(&status, Filter::All);
        let other = map.groups.iter().find(|g| GROUPS[g.id].0 == "Unclassified").unwrap();
        assert_eq!((other.counts.running, other.counts.total()), (2, 3));
        let mut view = crate::view::View::default();
        view.enter(crate::shell::route::Page::Workloads, "group=other&state=stopped");
        assert!(matches!(view.detail, Some(Detail::Group(id, Filter::Stopped)) if id == other.id));
    }

    #[test]
    fn totals_exclude_nested_hosts_and_filters_keep_unknown_guests_separate() {
        let status:Status=serde_json::from_str(r#"{
            "generated_at":90,"alerts":[],
            "hosts":[
                {"id":"a","kind":"proxmox","stale":false,"report":{"load":{"one":1.25}}},
                {"id":"b","kind":"proxmox","stale":false,"report":{"cpu":{"cores":6,"busy_pct":20},"memory":{"used_bytes":60,"total_bytes":300}}},
                {"id":"c","kind":"proxmox","stale":true,"error":"failed","report":{"cpu":{"cores":3,"busy_pct":99}}},
                {"id":"CT-101","kind":"linux","stale":false,"report":{"cpu":{"cores":1,"busy_pct":99}}}
            ],
            "guests":[
                {"host":"a","vmid":101,"kind":"container","name":"pg02","stale":false,"template":false,"status":"running"},
                {"host":"a","name":"home-assistant","stale":false,"template":false,"status":"stopped"},
                {"host":"a","stale":false,"template":true,"status":"stopped"},
                {"host":"b","stale":false,"template":false,"status":"paused"},
                {"host":"c","name":"pg03","stale":false,"template":false,"status":"running"}
            ],
            "storage":[
                {"host":"c","name":"cold","stale":false,"status":"available","used_bytes":99,"available_bytes":1},
                {"host":"b","name":"warm","stale":false,"status":"available","used_bytes":70,"available_bytes":30}
            ]
        }"#).unwrap();
        let all = Map::new(&status, Filter::All);
        assert_eq!(all.hosts.len(), 3);
        assert_eq!(all.counts.total(), 4);
        assert_eq!((all.occupied, all.containers, all.vms), (3, 1, 0));
        assert!(status.hosts[0].fresh().is_some());
        assert_eq!(all.counts.other, 2);
        assert_eq!(all.hosts.iter().find(|m| m.host.id == "c").unwrap().host.label(), "Unreachable");
        let running = Map::new(&status, Filter::Running);
        assert_eq!(running.groups.len(), 1);
        assert_eq!(GROUPS[running.groups[0].id].0, "Data");
        assert_eq!(running.groups[0].counts.total(), 1);
        let stopped = Map::new(&status, Filter::Stopped);
        assert_eq!(stopped.groups.len(), 1);
        assert_eq!(GROUPS[stopped.groups[0].id].0, "Home");
    }

    #[test]
    fn busy_host_ports_are_distinct_and_filtered_strands_open_their_own_guest() {
        let hosts = ["a", "b", "c", "d", "idle", "spare"]
            .map(|id| serde_json::json!({"id": id, "kind": "proxmox", "stale": false, "report": {}}));
        let mut guests = vec![];
        for (host, names) in [
            ("a", "plex plex plex plex plex home home home dns dns backup grafana grafana redis redis"),
            ("b", "agent agent agent agent git git grafana smtp"),
            ("c", "git gpu gpu gpu backup"),
            ("d", "wiki wiki dns"),
        ] {
            for name in names.split_whitespace() {
                let i = guests.len();
                let state = if i.is_multiple_of(3) { "stopped" } else { "running" };
                guests.push(serde_json::json!({
                    "host": host, "vmid": 100+i, "name": name, "kind": "vm",
                    "stale": false, "template": false, "status": state
                }));
            }
        }
        let status: Status = serde_json::from_value(serde_json::json!({
            "generated_at":1, "storage":[], "alerts":[], "hosts":hosts, "guests":guests
        }))
        .unwrap();
        let mut c = Canvas::new();
        c.start(1440, 900, 1.);
        let l = Layout::new(&c, 1440, 900, 220, Page::Workloads);
        for filter in [Filter::All, Filter::Stopped] {
            let map = Map::new(&status, filter);
            if filter == Filter::All {
                assert_eq!(map.groups.len(), 11);
                assert!(map.crossings <= 8);
            }
            let top = l.top + header::hero_height(l.column()) + 74;
            let rows = Rows::new(&l, &map, top);
            let ports: Vec<_> = rows.strands.iter().filter(|s| s.guest.host == "a").map(|s| s.to).collect();
            assert_eq!(ports.len(), if filter == Filter::All { 15 } else { 5 });
            assert!(ports.windows(2).all(|p| p[1] - p[0] >= 6));
            let mut view = crate::view::View::default();
            render(&mut c, &l, &status, filter, None, &mut view.scroll, &mut view.buttons);
            for s in rows.strands {
                for point in [(rows.start, s.from), (rows.end, s.to)] {
                    let Some(Action::Open(Detail::Guest { host, vmid, seek: true })) = view.hit(point) else {
                        panic!("no guest at {point:?}");
                    };
                    assert_eq!(host, s.guest.host);
                    assert_eq!(Some(vmid), s.guest.vmid);
                }
            }
        }
    }
}
