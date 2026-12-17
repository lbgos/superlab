mod resume;
pub(crate) use resume::Saved;
mod detail;
mod model;
pub(crate) mod shared;
mod table;

use crate::{
    paint::*,
    shell::{header, identity},
    ui::{Area, Effect, Input, Screen},
};
use model::*;
use serde_json::Value;
use shared::*;
use std::collections::HashSet;

#[derive(Clone)]
enum Action {
    Refresh,
    Fleet(String),
    Inspect(String),
    Toggle(Group),
    ToggleAll(Vec<Group>),
    List(bool),
    Scope,
    Focus(Option<Group>),
    Attention(bool),
    Sort(Sort),
    Menu,
    Close,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
enum Group {
    Host(String),
    Shared,
    Network,
}

impl Group {
    fn name(&self) -> String {
        match self {
            Self::Host(id) => display(id),
            Self::Network => "Linux mounts".into(),
            Self::Shared => "Shared pools".into(),
        }
    }

    fn of(pool: &Pool) -> Self {
        if pool.shared {
            Self::Shared
        } else if pool.network {
            Self::Network
        } else {
            Self::Host(pool.host.clone())
        }
    }
}

#[derive(Default)]
pub struct Storage {
    page: Page,
    model: Model,
    report: Option<Report>,
    pub(crate) list: bool,
    focus: Option<Group>,
    scope: Option<Page>,
    opened: HashSet<Group>,
    /// What was expanded before one host took the page, put back when it leaves.
    before: Option<HashSet<Group>>,
    attention: bool,
    sort: Sort,
    menu: bool,
    drawer: Option<String>,
    detail: Page,
    hits: Vec<(Area, Action)>,
}

impl Screen for Storage {
    fn popup_open(&self) -> bool {
        self.drawer.is_some() || self.menu || self.scope.is_some()
    }

    fn enter(&mut self, query: &str) -> Vec<Effect> {
        self.menu = false;
        self.drawer = None;
        self.scope = None;
        self.hits.clear();
        let effects = self.page.enter(query, &["pool", "host"]);
        if !self.page.target.is_empty() {
            self.opened.clear();
            self.before = None;
            self.focus = None;
            self.attention = false;
            self.list = false;
        }
        if self.page.target.is_empty() {
            match crate::shell::route::param(query, "view").as_str() {
                "hosts" => self.select_list(false),
                "pools" => self.select_list(true),
                _ => {}
            }
        }
        if let Some(host) = self.page.target.strip_prefix("host:") {
            self.opened.insert(Group::Host(host.into()));
        }
        effects
    }
    fn refresh(&mut self) -> Vec<Effect> {
        vec![Effect::Get(STATUS.into())]
    }
    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        if path != STATUS {
            return vec![];
        }
        if let Some(report) = self.page.read::<Report>(status, body) {
            self.model = report.clone().into();
            self.report = Some(report);
            if self
                .focus
                .as_ref()
                .is_some_and(|focus| !self.model.groups(false, Sort::Name).iter().any(|band| band.key == *focus))
            {
                self.focus(None);
            }
            self.drawer = self.drawer.take().filter(|key| self.model.units.iter().any(|u| u.key == *key));
        }
        vec![Effect::Redraw]
    }
    fn input(&mut self, event: Input) -> Vec<Effect> {
        match event {
            Input::Escape => {
                if self.drawer.is_none() && !self.menu && self.scope.is_none() && self.focus.is_some() {
                    self.focus(None);
                    self.page.scroll = 0;
                }
                self.drawer = None;
                self.scope = None;
                self.menu = false;
            }
            Input::Text(s) if s.eq_ignore_ascii_case("r") => return self.refresh(),
            _ if let Some(scope) = self.scope.as_mut() => return scope.input(event),
            Input::Enter if self.drawer.is_none() && !self.menu => {
                if let Some(u) = self.model.units.iter().find(|u| u.matches(&self.page.target)) {
                    self.drawer = Some(u.key.clone());
                    self.detail = Page::default();
                }
            }
            _ if self.menu => return vec![],
            _ if self.drawer.is_some() => return self.detail.input(event),
            _ => return self.page.input(event),
        }
        vec![Effect::Redraw]
    }
    fn clickable(&self, x: i32, y: i32) -> bool {
        self.page.bounds.is_some_and(|area| area.contains(x, y)) && self.hits.iter().any(|(a, _)| a.contains(x, y))
    }
    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if !self.page.bounds.is_some_and(|area| area.contains(x, y)) {
            return vec![];
        }
        let Some((_, action)) = self.hits.iter().rev().find(|(a, _)| a.contains(x, y)) else {
            return vec![];
        };
        let action = action.clone();
        self.hits.clear();
        match action {
            Action::Refresh => return self.refresh(),
            Action::Fleet(host) => return vec![Effect::Navigate(fleet(&host))],
            Action::Inspect(key) => {
                self.drawer = Some(key);
                self.detail = Page::default();
            }
            Action::Toggle(group) => {
                if !self.opened.remove(&group) {
                    self.opened.insert(group);
                }
            }
            Action::ToggleAll(groups) => {
                self.page.scroll = 0;
                if groups.iter().all(|g| self.opened.contains(g)) {
                    for g in groups {
                        self.opened.remove(&g);
                    }
                } else {
                    self.opened.extend(groups);
                }
            }
            Action::List(list) => self.select_list(list),
            Action::Scope => self.scope = Some(Page::default()),
            Action::Focus(group) => {
                self.scope = None;
                self.list = false;
                self.page.target.clear();
                self.attention = false;
                self.focus(group);
                self.page.scroll = 0;
            }
            Action::Attention(filter) => {
                self.attention = filter;
                self.page.scroll = 0;
            }
            Action::Sort(sort) => {
                self.sort = sort;
                self.menu = false;
            }
            Action::Menu => self.menu = !self.menu,
            Action::Close => {
                self.scope = None;
                self.menu = false;
                self.drawer = None;
            }
        }
        vec![Effect::Redraw]
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        self.page.bounds =
            Some(if self.popup_open() { Area { x: 0, y: 0, w: c.width(), h: c.height() } } else { area });
        self.hits.clear();
        self.render(c, area);
    }
}

impl Storage {
    pub(crate) fn select_list(&mut self, list: bool) {
        self.list = list;
        self.focus(None);
        self.page.target.clear();
        self.page.scroll = 0;
    }

    /// One host takes the page with its pools open. Leaving it puts the groups back as they were.
    fn focus(&mut self, group: Option<Group>) {
        if let Some(group) = &group {
            self.before.get_or_insert_with(|| self.opened.clone());
            self.opened.insert(group.clone());
        } else if let Some(before) = self.before.take() {
            self.opened = before;
        }
        self.focus = group;
    }
}

struct Band<'a> {
    key: Group,
    host: Option<&'a Host>,
    pools: Vec<&'a Unit>,
}

impl Model {
    fn groups(&self, attention: bool, sort: Sort) -> Vec<Band<'_>> {
        let mut groups = vec![];
        for host in &self.hosts {
            let local = |u: &&Unit| !u.pool().shared && !u.pool().network && u.pool().host == host.id;
            let mut pools: Vec<_> =
                self.units.iter().filter(local).filter(|u| !attention || u.risk != Risk::Ok).collect();
            if pools.is_empty() && (attention || host.up()) {
                continue;
            }
            pools.sort_by(|a, b| sort.compare(a, b));
            groups.push(Band { key: Group::Host(host.id.clone()), host: Some(host), pools });
        }
        for key in [Group::Network, Group::Shared] {
            let mut pools: Vec<_> = self
                .units
                .iter()
                .filter(|u| match key {
                    Group::Network => u.pool().network,
                    _ => u.pool().shared,
                })
                .filter(|u| !attention || u.risk != Risk::Ok)
                .collect();
            if !pools.is_empty() {
                pools.sort_by(|a, b| sort.compare(a, b));
                groups.push(Band { key, host: None, pools });
            }
        }
        if sort == Sort::Risk {
            groups.sort_by_key(|band| band.pools.first().map_or(Risk::Ok, |u| u.risk));
        }
        groups
    }
}

enum Row<'a> {
    Group(Band<'a>, bool),
    Pool(&'a Unit),
}

impl Storage {
    fn render(&mut self, c: &mut Canvas, area: Area) {
        let page = area;
        let units = &self.model.units;
        let top = strip(c, page);
        let a = inset(Area { y: page.y + top, h: page.h - top, ..page });
        let lead = header::lead(page);
        if self.page.gate(c, a, "Storage") {
            let refresh = self.page.fresh(c, page, lead);
            c.control(refresh, 6);
            self.hits.push((refresh, Action::Refresh));
            return;
        }
        // The first label names the scope and carries its own mark: a menu, or a way back to all hosts.
        let mut scope = self.focus.as_ref().map_or_else(|| "All hosts".to_string(), Group::name);
        let room = (a.w - 202).clamp(65, 220);
        while c.measure(14, &scope) > room && scope.pop().is_some() {}
        let (tabs, end) = header::tabs(c, page, lead, &[(&scope, !self.list, 22), ("All pools", self.list, 0)]);
        let mark = lead + c.measure(14, &scope) + 13;
        let mid = page.y + top / 2;
        if self.focus.is_some() {
            c.icon(Icon::Close, mark, mid, 16, MINT);
        } else {
            disclosure(c, mark, mid, true);
        }
        for (hit, list) in tabs.into_iter().zip([false, true]) {
            c.control(hit, 6);
            let action = if list || self.list {
                Action::List(list)
            } else if self.focus.is_some() {
                Action::Focus(None)
            } else {
                Action::Scope
            };
            self.hits.push((hit, action));
        }
        let refresh = self.page.fresh(c, page, end);
        c.control(refresh, 6);
        self.hits.push((refresh, Action::Refresh));
        let compact = a.w < 620;
        let hero_h = hero_height(a);
        let mut top = hero_h + 36;
        let mut center = None;
        let mut rows = vec![];
        let mut keys = vec![];
        let mut push = |row, h, marked| {
            if marked {
                center = Some(top + h / 2);
            }
            rows.push((row, top, h, marked));
            top += h;
        };
        let child_h = if compact { 64 } else { 56 };
        if self.list {
            let mut visible: Vec<_> = units.iter().filter(|u| !self.attention || u.risk != Risk::Ok).collect();
            visible.sort_by(|a, b| self.sort.compare(a, b));
            for u in visible {
                push(Row::Pool(u), child_h.max(56), u.matches(&self.page.target));
            }
        } else {
            if self.page.fresh
                && let Some(u) = units.iter().find(|u| u.matches(&self.page.target))
            {
                self.opened.insert(Group::of(u.pool()));
            }
            for band in self.model.groups(self.attention, self.sort) {
                if self.focus.as_ref().is_some_and(|focus| focus != &band.key) {
                    continue;
                }
                let open = self.opened.contains(&band.key);
                let marked = band.host.is_some_and(|h| self.page.target.strip_prefix("host:") == Some(&h.id));
                if !band.pools.is_empty() {
                    keys.push(band.key.clone());
                }
                let children = if open { band.pools.clone() } else { vec![] };
                push(Row::Group(band, open), if a.h < 580 { 76 } else { 86 }, marked);
                for u in children {
                    push(Row::Pool(u), child_h, u.matches(&self.page.target));
                }
            }
        }
        let y = self.page.position(a, top, center);
        let scoped = units.iter().filter(|u| self.focus.as_ref().is_none_or(|group| *group == Group::of(u.pool())));
        let attention = scoped.clone().filter(|u| u.risk != Risk::Ok).count();
        let available = scoped.clone().filter(|u| u.state == State::Available && !u.pool().stale).count();
        let header = Area { y: (y + hero_h).max(a.y), h: 36, ..a };
        let first = header.y + header.h;
        c.motion.rows(
            Area { y: first, h: a.y + a.h - first, ..a },
            rows.iter().map(|(row, ..)| match row {
                Row::Group(band, open) => (Some(&band.key), *open, None),
                Row::Pool(unit) => (None, false, Some(&unit.key)),
            }),
        );
        let mark = self.hits.len();
        c.set_clip(Some(a));
        if y + hero_h > a.y {
            let mut stats = [
                Stat::count(
                    if self.attention { "Clear filter ×" } else { "Attention" },
                    attention,
                    if attention > 0 { WARN } else { WHITE },
                ),
                Stat::ratio("Available", available, scoped.count()),
            ];
            if a.w >= 420 {
                stats.swap(0, 1);
            }
            let areas = hero(c, Area { y, ..a }, "Storage", &stats, 0).stats;
            if let Some(hit) = areas.get(usize::from(a.w >= 420)) {
                self.hits.push((*hit, Action::Attention(!self.attention)));
            }
        }
        let all = keys.iter().all(|g| self.opened.contains(g));
        columns(c, header, self.sort, &mut self.hits, keys, all);
        visible_controls(c, &mut self.hits[mark..], a);
        let row_top = header.y + header.h;
        let viewport = Area { y: row_top, h: a.y + a.h - row_top, ..a };
        let mark = self.hits.len();
        c.set_clip(Some(viewport));
        if rows.is_empty() {
            c.text(
                a.x,
                row_top + 32,
                14,
                DIM,
                if self.attention { "No pools need attention" } else { "No storage reported" },
                a.w,
            );
        }
        for (row, offset, h, marked) in rows {
            let row_area = Area { y: y + offset, h, ..a };
            if row_area.y + h <= row_top || row_area.y >= area.y + area.h {
                continue;
            }
            self.page.highlight(
                c,
                row_area,
                marked || matches!(&row, Row::Pool(u) if self.drawer.as_ref() == Some(&u.key)),
            );
            let action = match row {
                Row::Pool(u) => {
                    table::pool_row(c, row_area, u, self.list);
                    Action::Inspect(u.key.clone())
                }
                Row::Group(band, open) => {
                    band.draw(c, row_area, open);
                    if band.pools.is_empty() {
                        let Some(host) = band.host else { continue };
                        Action::Fleet(host.id.clone())
                    } else {
                        Action::Toggle(band.key)
                    }
                }
            };
            self.hits.push((row_area, action));
        }
        c.set_clip(None);
        visible_controls(c, &mut self.hits[mark..], viewport);
        if let Some(page) = &mut self.scope {
            let groups = self.model.groups(false, Sort::Name);
            let height = (groups.len() as i32 + 1) * 42;
            let menu = Area { x: lead - 6, y: a.y, w: 244.min(a.w - 30), h: height.min(a.h - 8) };
            self.hits.clear();
            self.hits.push((self.page.bounds.unwrap_or(area), Action::Close));
            let top = page.position(menu, height - 24, None);
            c.reveal("storage-scope", menu, |c| {
                crate::popup::menu(c, menu);
                c.set_clip(Some(menu));
                for (i, group) in std::iter::once(None).chain(groups.iter().map(Some)).enumerate() {
                    let item = Area { y: top + i as i32 * 42, h: 42, ..menu };
                    if item.y >= menu.y + menu.h || item.y + 42 <= menu.y {
                        continue;
                    }
                    let mid = item.y + 21;
                    if let Some(band) = group {
                        band.face(c, item.x + 10, mid, 34);
                        ellipsis(c, item.x + 54, mid + 5, WHITE, &band.key.name(), item.w - 64);
                    } else {
                        c.icon(Icon::Check, item.x + 26, mid, 16, MINT);
                        c.text(item.x + 54, mid + 5, 14, MINT, "All hosts", item.w - 64);
                    }
                    self.hits.push((item, Action::Focus(group.map(|b| b.key.clone()))));
                }
                if height > menu.h {
                    let thumb = (menu.h * menu.h / height).max(12);
                    c.rect(
                        menu.x + menu.w - 6,
                        menu.y + page.scroll * (menu.h - thumb) / (height - menu.h),
                        3,
                        thumb,
                        DIM,
                    );
                }
                visible_controls(c, &mut self.hits[1..], menu);
                c.set_clip(None);
            });
        }
        if self.menu && !compact {
            self.menu = false;
        }
        if self.menu {
            self.hits.clear();
            self.hits.push((self.page.bounds.unwrap_or(area), Action::Close));
            let menu = Area { y: (header.y + header.h).min(a.y + a.h - 5 * ROW), h: 5 * ROW, ..a };
            c.reveal("storage-sort", menu, |c| {
                crate::popup::menu(c, menu);
                for (i, sort) in Sort::ALL.into_iter().enumerate() {
                    let item = Area { y: menu.y + i as i32 * ROW, h: ROW, ..a };
                    c.control(item, 4);
                    c.text(
                        a.x + 12,
                        item.y + 19,
                        BODY,
                        if self.sort == sort { MINT } else { WHITE },
                        sort.label(),
                        a.w - 20,
                    );
                    self.hits.push((item, Action::Sort(sort)));
                }
            });
        }
        if let Some(key) = &self.drawer
            && let Some(u) = units.iter().find(|u| u.key == *key)
        {
            self.hits.clear();
            detail::draw(c, u, &self.model.hosts, &mut self.detail, &mut self.hits);
        }
    }
}

fn col_positions(a: Area) -> [i32; 5] {
    let size = a.x + a.w - 32;
    let step = if a.w < 820 { 94 } else { (a.w / 7).clamp(86, 150) };
    let used = size - if a.w < 820 { step } else { 2 * step };
    [a.x + 32, used - step - 144, used, size - step, size]
}

fn columns(c: &mut Canvas, a: Area, sort: Sort, hits: &mut Vec<(Area, Action)>, keys: Vec<Group>, all: bool) {
    c.rect(a.x, a.y, a.w, a.h, BG);
    c.rect(a.x, a.y + a.h - 1, a.w, 1, EDGE);
    if !all && a.w >= 960 {
        c.text(a.x + 300, a.y + 23, 13, DIM, "Fullest pool", 115);
    }
    if !keys.is_empty() {
        disclosure(c, a.x + 10, a.y + 18, all);
        hits.push((Area { w: 30, ..a }, Action::ToggleAll(keys)));
    }
    if a.w < 620 {
        let x = a.x + a.w - 148;
        c.text(a.x + 32, a.y + 23, 13, DIM, if all { "Pool" } else { "Fullest pool" }, 105);
        c.text(x, a.y + 23, 13, SUB, &format!("Sort · {}", sort.label()), 130);
        disclosure(c, x + 134, a.y + 18, true);
        hits.push((Area { x, w: 148, ..a }, Action::Menu));
        return;
    }
    for (i, (x, key)) in
        col_positions(a).into_iter().zip([Sort::Name, Sort::Util, Sort::Risk, Sort::Free, Sort::Size]).enumerate()
    {
        if a.w < 820 && i == 2 {
            continue;
        }
        let label = match i {
            0 if !all && a.w < 960 => "Fullest pool",
            0 if !all => "Host",
            2 => "Used",
            _ => key.label(),
        };
        let active = sort == key && i != 2;
        let text = if active {
            let arrow = if matches!(key, Sort::Name | Sort::Free) { "↑" } else { "↓" };
            format!("{label} {arrow}")
        } else {
            label.into()
        };
        let left = if i < 2 { x } else { x - c.measure(13, &text) };
        c.text(left, a.y + 23, 13, if active { WHITE } else { DIM }, &text, 95);
        if i != 2 {
            let hit = Area { x: if i < 2 { x } else { x - 76 }, w: if i < 2 { 90 } else { 76 }, ..a };
            hits.push((hit, Action::Sort(if active { Sort::Risk } else { key })));
        }
    }
}

impl Unit {
    fn ink(&self) -> u32 {
        identity::hue(&self.key)
    }

    /// Amber or red once the pool fills or the hub raises it; a stale reading raises nothing.
    fn alarm(&self) -> Option<u32> {
        let p = self.pool();
        if p.stale {
            None
        } else if matches!(self.risk, Risk::Critical | Risk::Unavailable) {
            Some(critical())
        } else {
            p.fraction().and_then(|f| alarm(100. * f)).or(self.level.map(|_| WARN))
        }
    }
}

fn icon(c: &mut Canvas, x: i32, y: i32, ink: u32, pool: &Pool) {
    c.rounded(x - 16, y - 16, 32, 32, 7, mix(BG, ink, 0.11));
    let icon = if pool.network || pool.shared {
        Icon::Share
    } else if pool.kind == "dir" {
        Icon::Folder
    } else {
        Icon::Database
    };
    c.icon(icon, x, y, 24, ink);
}

fn meter(c: &mut Canvas, a: Area, u: &Unit) {
    let p = u.pool();
    let fraction = p.fraction();
    let used = fraction.map_or(0, |v| disk_ticks(v, p.free, 40));
    let color = if p.stale { 0x676e76 } else { u.alarm().unwrap_or(u.ink()) };
    for i in 0..40 {
        let x = a.x + i * a.w / 40;
        let w = a.x + (i + 1) * a.w / 40 - x - if a.w < 180 { 1 } else { 2 };
        let h = if fraction.is_some() { a.h } else { 1 };
        c.rect(x, a.y + a.h - h, w, h, if i < used { color } else { mix(BG, WHITE, 0.17) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_stay_visible_separately_and_only_zero_free_bytes_read_as_full() {
        let report:Report=serde_json::from_value(serde_json::json!({
            "hosts":[{"id":"laptop","kind":"linux","report":{}}],
            "storage":[
                {"host":"laptop","name":"/","kind":"ext4","status":"available","used_bytes":839,"available_bytes":161},
                {"host":"laptop","name":"/remote","kind":"cifs","status":"available","used_bytes":9999,"available_bytes":1},
                {"host":"laptop","name":"/other","kind":"fuse.sshfs","status":"available","used_bytes":100,"available_bytes":0}
            ]
        })).unwrap();
        let model = Model::from(report);
        let groups = model.groups(false, Sort::Name);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].key, Group::Host("laptop".into()));
        assert_eq!(groups[0].pools.len(), 1);
        assert_eq!(groups[1].key, Group::Network);
        assert_eq!(groups[1].pools.len(), 2);
        for (name, text, lit) in [("/", "84%", 34), ("/remote", "<100%", 39), ("/other", "100%", 40)] {
            let pool = model.units.iter().find(|u| u.pool().name == name).unwrap().pool();
            assert_eq!(pool.percent(), text);
            assert_eq!(disk_ticks(pool.fraction().unwrap(), pool.free, 40), lit);
        }
    }

    #[test]
    fn disclosure_tracks_group_identity_across_sort_refresh_and_deep_links() {
        let mut page = Storage::default();
        let mut c = Canvas::new();
        let a = Area { x: 0, y: 0, w: 900, h: 750 };
        let draw = |s: &mut Storage, c: &mut Canvas| {
            c.start(900, 750, 1.);
            s.draw(c, a);
        };
        let hit = |s: &mut Storage, matches: fn(&Action) -> bool| {
            let area = s.hits.iter().find(|(a, action)| a.h > 0 && matches(action)).unwrap().0;
            let (x, y) = (area.x + area.w / 2, area.y + area.h / 2);
            assert!(s.clickable(x, y));
            s.click(x, y);
        };
        let children = |s: &Storage| {
            s.hits
                .iter()
                .filter_map(|(_, act)| match act {
                    Action::Inspect(key) => Some(key.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut report = serde_json::json!({
            "hosts":[{"id":"hvx1","kind":"proxmox","report":{}},{"id":"hvx2","kind":"proxmox","report":{}},{"id":"laptop","kind":"linux","report":{}}],
            "storage":[
                {"host":"hvx2","name":"local","status":"available","used_bytes":8,"available_bytes":2},
                {"host":"laptop","name":"/","status":"available","used_bytes":1,"available_bytes":2},
                {"host":"laptop","name":"/remote","kind":"cifs","status":"available"},
                {"host":"hvx2","name":"vault","shared":true,"kind":"nfs","status":"available"},
                {"host":"hvx1","name":"vault","shared":true,"kind":"nfs","status":"available"}
            ]
        });
        page.enter("");
        page.update(STATUS, 200, report.clone());
        draw(&mut page, &mut c);
        assert!(children(&page).is_empty());
        hit(&mut page, |a| matches!(a,Action::Toggle(Group::Host(h)) if h=="hvx2"));
        draw(&mut page, &mut c);
        assert_eq!(children(&page), ["hvx2/local"]);
        report["storage"][1]["status"] = "unavailable".into();
        page.update(STATUS, 200, report);
        draw(&mut page, &mut c);
        assert_eq!(children(&page), ["hvx2/local"]);
        hit(&mut page, |a| matches!(a, Action::Sort(Sort::Name)));
        draw(&mut page, &mut c);
        assert_eq!(children(&page), ["hvx2/local"]);
        hit(&mut page, |a| matches!(a, Action::Toggle(Group::Network)));
        draw(&mut page, &mut c);
        assert_eq!(children(&page), ["hvx2/local", "laptop//remote"]);
        hit(&mut page, |a| matches!(a, Action::ToggleAll(_)));
        draw(&mut page, &mut c);
        assert_eq!(children(&page).len(), 4);
        hit(&mut page, |a| matches!(a, Action::ToggleAll(_)));
        draw(&mut page, &mut c);
        assert!(children(&page).is_empty());
        hit(&mut page, |a| matches!(a, Action::Scope));
        draw(&mut page, &mut c);
        assert!(!page.hits.iter().any(|(_, a)| matches!(a, Action::Toggle(_))));
        hit(&mut page, |a| matches!(a, Action::Focus(Some(Group::Host(h))) if h=="hvx2"));
        draw(&mut page, &mut c);
        assert_eq!(children(&page), ["hvx2/local"]);
        assert_eq!(page.hits.iter().filter(|(_, a)| matches!(a, Action::Toggle(_))).count(), 1);
        hit(&mut page, |a| matches!(a, Action::Focus(None)));
        draw(&mut page, &mut c);
        assert_eq!(page.hits.iter().filter(|(_, a)| matches!(a, Action::Toggle(_))).count(), 4);
        // Leaving the host puts the groups back as they were: all collapsed.
        assert!(children(&page).is_empty());
        hit(&mut page, |a| matches!(a, Action::Toggle(Group::Network)));
        draw(&mut page, &mut c);
        hit(&mut page, |a| matches!(a, Action::Scope));
        draw(&mut page, &mut c);
        hit(&mut page, |a| matches!(a, Action::Focus(Some(Group::Host(h))) if h=="hvx2"));
        page.input(Input::Escape);
        draw(&mut page, &mut c);
        assert_eq!(children(&page), ["laptop//remote"]);
        hit(&mut page, |a| matches!(a, Action::Toggle(Group::Network)));
        draw(&mut page, &mut c);
        page.enter("pool=hvx1%2Fvault");
        draw(&mut page, &mut c);
        assert_eq!(children(&page), ["shared/nfs/vault"]);
        hit(&mut page, |a| matches!(a, Action::Inspect(_)));
        assert_eq!(page.drawer.as_deref(), Some("shared/nfs/vault"));
        page.input(Input::Escape);
        assert!(page.drawer.is_none());
    }

    #[test]
    fn narrow_scope_scrolls_independently_and_escape_unwinds_one_layer() {
        let mut page = Storage::default();
        page.enter("");
        let hosts: Vec<_> = (10..40).map(|n| serde_json::json!({"id":format!("node{n}"),"report":{}})).collect();
        let pools: Vec<_> =
            hosts.iter().map(|h| serde_json::json!({"host":h["id"],"name":"local","status":"available"})).collect();
        page.update(STATUS, 200, serde_json::json!({"hosts":hosts,"storage":pools}));
        let area = Area { x: 0, y: 0, w: 390, h: 430 };
        let mut c = Canvas::new();
        let mut draw = |page: &mut Storage| {
            c.start(390, 430, 1.);
            page.draw(&mut c, area);
        };
        draw(&mut page);
        page.click(60, 24);
        draw(&mut page);
        page.input(Input::End);
        draw(&mut page);
        assert_eq!(page.page.scroll, 0);
        let last =
            page.hits.iter().find(|(_, a)| matches!(a,Action::Focus(Some(Group::Host(id))) if id=="node39")).unwrap().0;
        assert!(last.y + last.h <= area.h);
        page.click(last.x + 10, last.y + 10);
        draw(&mut page);
        let pool = page.hits.iter().find(|(_, a)| matches!(a, Action::Inspect(_))).unwrap().0;
        page.click(pool.x + 10, pool.y + 10);
        assert_eq!(page.drawer.as_deref(), Some("node39/local"));
        page.input(Input::Escape);
        assert!(page.drawer.is_none());
        assert_eq!(page.focus, Some(Group::Host("node39".into())));
        page.input(Input::Escape);
        assert!(page.focus.is_none());
    }

    #[test]
    fn fractional_laptop_columns_leave_room_for_both_byte_values() {
        let [_, util, _, free, size] = col_positions(Area { x: 224, y: 0, w: 649, h: 36 });
        assert!(free - 82 > util + 144);
        assert!(size - free >= 82);
    }
}
