mod resume;
pub(crate) use resume::Saved;
mod model;

use crate::{
    paint::*,
    shell::{header, identity},
    storage::shared::*,
    ui::{Area, Effect, Input, Screen},
};
pub(crate) use model::uncovered;
use model::*;
use serde_json::Value;

enum Action {
    Refresh,
    Link(String),
    Toggle(String),
    Close,
}

#[derive(Default)]
pub struct Backups {
    model: Model,
    report: Option<Report>,
    page: Page,
    expanded: Option<String>,
    detail: Page,
    hits: Vec<(Area, Action)>,
}

impl Screen for Backups {
    fn popup_open(&self) -> bool {
        self.selection().is_some()
    }

    fn enter(&mut self, query: &str) -> Vec<Effect> {
        self.hits.clear();
        self.expanded = None;
        self.detail = Page::default();
        let effects = self.page.enter(query, &["host", "reporter"]);
        if !self.page.target.is_empty() {
            self.expanded = Some(self.page.target.clone());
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
        if let Some(mut report) = self.page.read::<Report>(status, body) {
            report.retain_numbers();
            self.model = report.clone().into();
            self.report = Some(report);
        }
        vec![Effect::Redraw]
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        match event {
            Input::Escape => {
                self.expanded = None;
                vec![Effect::Redraw]
            }
            Input::Text(s) if s.eq_ignore_ascii_case("r") => self.refresh(),
            Input::Enter
                if let Some(host) = self.expanded.as_deref().unwrap_or(&self.page.target).strip_prefix("host:")
                    && self.model.hosts.iter().any(|h| h.host == host) =>
            {
                vec![Effect::Navigate(fleet(host))]
            }
            _ if self.popup_open() => self.detail.input(event),
            _ => self.page.input(event),
        }
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.page.bounds.is_some_and(|area| area.contains(x, y)) && self.hits.iter().any(|(a, _)| a.contains(x, y))
    }
    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if !self.page.bounds.is_some_and(|area| area.contains(x, y)) {
            return vec![];
        }
        match self.hits.iter().rev().find(|(a, _)| a.contains(x, y)).map(|(_, act)| act) {
            Some(Action::Refresh) => self.refresh(),
            Some(Action::Link(to)) => vec![Effect::Navigate(to.clone())],
            Some(Action::Close) => self.input(Input::Escape),
            Some(Action::Toggle(host)) => {
                self.detail = Page::default();
                self.expanded = (self.expanded.as_ref() != Some(host)).then(|| host.clone());
                vec![Effect::Redraw]
            }
            None => vec![],
        }
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        self.page.bounds = Some(area);
        self.hits.clear();
        self.render(c, area);
        if let Some(item) = self.selection() {
            let title = match &item {
                Item::Host(h) => display(&h.host),
                Item::Reporter(r) => r.id.clone(),
            };
            let cols = crate::popup::Columns::new(c, 660);
            let facts = item.details(c, cols.width);
            let (height, slots) = cols.layout(facts.iter().map(|lines| lines.len() as i32 * 20 + 12), None);
            let popup = crate::popup::Popup::new(c, cols.frame, height + 24);
            popup.draw(c, "Backups", &title, 0, 0);
            self.page.bounds = Some(Area { x: 0, y: 0, w: c.width(), h: c.height() });
            self.hits.clear();
            self.hits.extend(popup.dismiss().map(|a| (a, Action::Close)));
            c.set_bounds(Some(popup.body));
            let y = self.detail.position(popup.body, height, None) + 12;
            for (lines, slot) in facts.into_iter().zip(slots) {
                for (i, line) in lines.into_iter().enumerate() {
                    c.text(popup.frame.x + slot.x, y + slot.y + 18 + i as i32 * 20, BODY, WHITE, &line, slot.w);
                }
            }
            c.set_clip(None);
        }
    }
}

enum Item<'a> {
    Host(&'a Host),
    Reporter(&'a Reporter),
}

impl Item<'_> {
    fn key(&self) -> String {
        match self {
            Self::Host(h) => format!("host:{}", h.host),
            Self::Reporter(r) => format!("reporter:{}", r.id),
        }
    }

    fn details(&self, c: &mut Canvas, width: i32) -> Vec<Vec<String>> {
        let mut lines = vec![];
        let mut add = |s: String| lines.push(wrap(c, &s, BODY, width));
        match self {
            Self::Host(h) => {
                if h.tasks_seen.is_some_and(|n| n > 0) {
                    add(format!("Recent tasks   {}", h.tasks()));
                }
                if let Some(f) = &h.last_failure {
                    let when = f.at.map_or_else(|| "Time unknown".into(), |t| ago(t, false));
                    add(format!("Last failure   {when}   {}", f.detail()));
                }
                if !h.failing() {
                    for alert in &h.alerts {
                        add(alert.message.clone());
                    }
                }
                add(h.coverage_detail());
            }
            Self::Reporter(r) => {
                if r.alerts.is_empty() && r.metrics.is_empty() {
                    add("No metrics".into());
                }
                if !r.alerts.is_empty() {
                    add(r.reason());
                }
                for (key, value) in &r.metrics {
                    add(format!("{key}   {value}"));
                }
            }
        }
        lines
    }
}

impl Backups {
    fn selection(&self) -> Option<Item<'_>> {
        let key = self.expanded.as_deref()?;
        if let Some(id) = key.strip_prefix("host:") {
            self.model.hosts.iter().find(|h| h.host == id).map(Item::Host)
        } else {
            let id = key.strip_prefix("reporter:")?;
            self.model.reporters.iter().find(|r| r.id == id).map(Item::Reporter)
        }
    }

    fn render(&mut self, c: &mut Canvas, page: Area) {
        let top = strip(c, page);
        let refresh = self.page.fresh(c, page, header::lead(page));
        c.control(refresh, 6);
        self.hits.push((refresh, Action::Refresh));
        let a = inset(Area { y: page.y + top, h: page.h - top, ..page });
        if self.page.gate(c, a, "Backups") {
            return;
        }
        let compact = a.w < 600;
        let short = a.h < 580 && !compact;
        let dense = a.h < 580 || a.w < 880;
        let art = if compact || short {
            62
        } else if dense {
            68
        } else {
            98
        };
        let host_height = if compact {
            96
        } else if short {
            70
        } else if dense {
            82
        } else {
            122
        };
        let mut top = hero_height(a);
        let mut center = None;
        let mut rows = vec![];
        let mut headings = vec![];
        let hosts = self.model.hosts.iter().map(Item::Host);
        let reporters = self.model.reporters.iter().map(Item::Reporter);
        for (is_reporter, items) in [(false, hosts.collect::<Vec<_>>()), (true, reporters.collect())] {
            if is_reporter {
                top += if short { 8 } else { 26 };
            }
            headings.push((top, is_reporter, items.is_empty()));
            top += if items.is_empty() { 92 } else { 44 };
            let height = if !is_reporter {
                host_height
            } else if short {
                64
            } else if dense {
                72
            } else {
                90
            };
            for item in items {
                let key = item.key();
                if self.page.target == key {
                    center = Some(top + height / 2);
                }
                rows.push((top, height, key, item));
                top += height;
            }
        }
        let y = self.page.position(a, top, center);
        let first = (y + hero_height(a)).max(a.y);
        c.motion.rows(Area { y: first, h: a.y + a.h - first, ..a }, rows.iter().map(|row| &row.2));
        let success = a.x + (a.w / 4).max(186);
        let tasks = success + (a.w / 6).max(100);
        let jobs = a.x + a.w - (a.w / 5).max(140);
        c.set_clip(Some(a));
        let hosts = &self.model.hosts;
        let reporters = &self.model.reporters;
        let mut summary =
            vec![Stat::ratio("Hosts current", hosts.iter().filter(|h| h.status().is_none()).count(), hosts.len())];
        if !reporters.is_empty() {
            summary.push(Stat::ratio(
                "Reporters current",
                reporters.iter().filter(|r| r.current()).count(),
                reporters.len(),
            ));
        }
        hero(c, Area { y, ..a }, "Backups", &summary, 0);
        for (offset, reporters, empty) in headings {
            let base = y + offset + 27;
            c.text(a.x, base, 20, WHITE, if reporters { "Reporters" } else { "Proxmox" }, a.w);
            if empty {
                c.text(a.x, base + 36, 14, DIM, if reporters { "No reports" } else { "No hosts" }, a.w);
            } else if !compact {
                if reporters {
                    c.text(jobs, base, BODY, SUB, "Reported", 108);
                } else {
                    for (x, label) in [(success, "Last success"), (tasks, "Recent tasks"), (jobs, "No backup job")] {
                        c.text(x, base, BODY, SUB, label, 108);
                    }
                }
            }
            c.rect(a.x, base + 16, a.w, 1, EDGE);
        }
        for (offset, h, key, item) in rows {
            let row = Area { y: y + offset, h, ..a };
            let bottom = row.y + h;
            if bottom <= a.y || row.y >= a.y + a.h {
                continue;
            }
            self.page.highlight(c, row, self.page.target == key || self.expanded.as_ref() == Some(&key));
            let Area { x, y, w, .. } = row;
            let mid = y + h / 2;
            let end = x + w - 28;
            let mut hit = row;
            match item {
                Item::Host(host) => {
                    // The host's hue marks its one figure, the last success. The rest is neutral or a real warning.
                    let face = identity::face(&host.host);
                    let ink = if host.stale { DIM } else { face.hue };
                    face.draw(c, x, mid, art);
                    let tx = x + art + 14;
                    let status = host.status();
                    let time = host.last_success_at.map(|t| ago(t, true));
                    let label = if compact { end - 98 } else { success - 12 };
                    let base = mid
                        + if compact {
                            -16
                        } else if status.is_some() {
                            -3
                        } else {
                            7
                        };
                    let edge =
                        c.text(tx, base, if dense { 18 } else { 22 }, WHITE, &display(&host.host), label - tx - 16);
                    if let Some((text, tone)) = status {
                        let tone = if tone == CRIT { critical() } else { tone };
                        warning(c, tx + 7, base + 16, tone);
                        c.text(
                            tx + 20,
                            base + 21,
                            BODY,
                            tone,
                            text,
                            if compact { end - tx - 20 } else { label - tx - 14 },
                        );
                    } else {
                        c.dot(edge + 11, base - 6, MINT);
                    }
                    let width = art + 8;
                    self.hits.push((Area { w: width, ..row }, Action::Link(fleet(&host.host))));
                    hit.x += width;
                    hit.w -= width;
                    let color = if host.outside.as_ref().is_some_and(Vec::is_empty) { SUB } else { WARN };
                    if compact {
                        let coverage = match &host.outside {
                            None => "Coverage unknown".into(),
                            Some(ids) if ids.is_empty() => "All in jobs".into(),
                            Some(_) => format!("{} outside jobs", host.coverage()),
                        };
                        right(
                            c,
                            end,
                            base,
                            17,
                            if time.is_some() { ink } else { DIM },
                            time.as_deref().unwrap_or("—"),
                            94,
                        );
                        c.text(tx, base + if status.is_some() { 42 } else { 22 }, BODY, color, &coverage, end - tx);
                        if status.is_none() {
                            task_bars(c, tx, mid + 22, end - tx, host, ink, 3);
                        }
                    } else {
                        c.text(
                            success,
                            mid + 7,
                            if dense { 18 } else { 22 },
                            if time.is_some() { ink } else { DIM },
                            time.as_deref().unwrap_or("—"),
                            tasks - success - 8,
                        );
                        task_bars(c, tasks, mid, jobs - tasks - 26, host, ink, if dense { 5 } else { 7 });
                        let coverage = host.coverage();
                        if let Some((n, unit)) = coverage.split_once(' ') {
                            let dx = c.text(jobs, mid + 7, 22, color, n, end - jobs);
                            c.text(dx + 5, mid + 7, 14, color, unit, end - dx - 5);
                        } else {
                            c.text(jobs, mid + 5, 15, color, &coverage, end - jobs);
                        }
                    }
                }
                Item::Reporter(r) => {
                    let reported = r.at.map_or_else(|| "—".into(), |t| ago(t, true));
                    let tone = if r.current() {
                        MINT
                    } else if r.critical() || r.state != "ok" {
                        critical()
                    } else {
                        WARN
                    };
                    let state = match r.state.as_str() {
                        "ok" if r.current() => String::new(),
                        "ok" => "Overdue".into(),
                        _ => title_case(&r.state),
                    };
                    let tx = x + art + 14;
                    let ink = identity::hue(&r.id);
                    let cx = x + art / 2;
                    c.circle(cx, mid, 25., mix(BG, ink, 0.11));
                    c.circle(cx, mid, 21., mix(BG, ink, 0.15));
                    c.icon(Icon::Activity, cx, mid, 32, ink);
                    let base = if compact || !state.is_empty() { mid - 3 } else { mid + 6 };
                    let name = c.text(
                        tx,
                        base,
                        if dense { 17 } else { 19 },
                        WHITE,
                        &r.id,
                        if compact { end - 98 } else { jobs } - tx - 25,
                    );
                    c.dot(name + 12, base - 6, tone);
                    let ink = if r.current() { WHITE } else { tone };
                    if compact {
                        // The same place as a Proxmox row's last success: right edge, on the name's line.
                        c.text(tx, mid + 18, BODY, tone, &state, end - tx);
                        right(c, end, base, 17, ink, &reported, 94);
                    } else {
                        c.text(tx, mid + 18, BODY, tone, &state, jobs - tx - 8);
                        c.text(jobs, mid + 7, 18, ink, &reported, end - jobs);
                    }
                }
            }
            c.chevron(end + 16, mid);
            self.hits.push((hit, Action::Toggle(key)));
            c.rect(x, bottom - 1, w, 1, EDGE);
        }
        c.set_clip(None);
        visible_controls(c, &mut self.hits[1..], a);
    }
}
/// Columns of a strip `width` wide for each outcome: failed, warnings, running, ok.
/// The hub reports counts by outcome, not the order of tasks, so the strip is a share of the whole:
/// always full width, trouble first, and any outcome that happened keeps at least one column.
fn task_shares(h: &Host, columns: i32) -> [i32; 4] {
    let [ok, warnings, failed, running] = h.counts().map(|v| v.unwrap_or(0) as i32);
    let counts = [failed, warnings, running, ok];
    let total: i32 = counts.iter().sum();
    if total == 0 || columns < 4 {
        return [0; 4];
    }
    let mut shares = counts.map(|n| if n == 0 { 0 } else { (n * columns / total).max(1) });
    // Rounding goes to the largest outcome, so the strip always spans its width.
    let largest = (0..4).max_by_key(|i| counts[*i]).unwrap_or(3);
    shares[largest] += columns - shares.iter().sum::<i32>();
    shares
}

fn task_bars(c: &mut Canvas, x: i32, mid: i32, width: i32, h: &Host, ink: u32, rows: i32) {
    let pitch = (width / 50).clamp(2, 8);
    let dot = (pitch - 1).clamp(1, 4);
    let step = if rows == 3 { 4 } else { dot.max(2) + 1 };
    let top = mid - (step * (rows - 1) + dot) / 2;
    let shares = task_shares(h, (width / pitch).min(50));
    let mut index = 0;
    for (count, tone) in shares.into_iter().zip([critical(), WARN, DIM, ink]) {
        for _ in 0..count {
            let left = x + index * pitch;
            for row in 0..rows {
                let strength = 1. - 0.55 * row as f32 / (rows - 1) as f32;
                c.rect(left, top + row * step, dot, dot, mix(BG, tone, strength));
            }
            index += 1;
        }
    }
    if index == 0 && rows > 3 {
        c.text(x, mid + 6, 18, DIM, "—", width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_uses_only_the_matching_hosts_guest_names() {
        let report: Report = serde_json::from_value(serde_json::json!({
            "hosts":[{"id":"a"},{"id":"b"}],
            "guests":[
                {"host":"a","kind":"vm","vmid":1,"name":"mirror"},
                {"host":"a","kind":"container","vmid":2},
                {"host":"b","kind":"vm","vmid":1,"name":"unrelated"}
            ],
            "backups":{"hosts":[{"host":"a","not_in_native_job_vmids":[1,2,3]}]}
        }))
        .unwrap();
        let model = Model::from(report);
        assert_eq!(model.hosts[0].coverage_detail(), "No Proxmox backup job · mirror, CT 2, Guest 3");
    }

    #[test]
    fn the_coverage_alert_agrees_in_number_and_leaves_other_messages() {
        assert_eq!(uncovered("1 guests outside native Proxmox backup jobs").as_deref(), Some("1 guest outside jobs"));
        assert_eq!(
            uncovered("19 guests outside native Proxmox backup jobs").as_deref(),
            Some("19 guests outside jobs")
        );
        assert_eq!(uncovered("vzdump failed"), None);
    }

    #[test]
    fn unknown_tasks_and_old_failures_stay_distinct_from_latest_failure() {
        let mut b = Backups::default();
        b.enter("host=hvx2");
        b.update(STATUS,200,serde_json::json!({
            "backups":{"hosts":[
                {"host":"hvx1","last_success_at":20,"last_failure":{"at":10}},
                {"host":"hvx2","last_success_at":20,"last_failure":{"at":30,"vmid":101,"status":"task error"}},
                {"host":"hvx3","tasks_seen":0,"not_in_native_job_vmids":[1]}
            ],"heartbeats":[{"id":"hvx1","state":"ok","metrics":{"notes":101}}]},
            "alerts":[{"kind":"backup","subject":"hvx1","severity":"critical","message":"last backup report 35h ago"}]
        }));
        assert_eq!(b.model.hosts[0].status(), None);
        assert_eq!(b.model.hosts[1].status(), Some(("Failed", CRIT)));
        assert_eq!(b.model.hosts[2].status(), Some(("Unknown", WARN)));
        assert!(!b.model.reporters[0].current());
        let mut c = Canvas::new();
        c.start(1440, 900, 1.);
        b.draw(&mut c, Area { x: 200, y: 0, w: 1240, h: 900 });
        assert_eq!(b.expanded.as_deref(), Some("host:hvx2"));
        assert!(b.hits.iter().all(|(_, a)| matches!(a, Action::Close)));
        b.click(4, 400);
        assert!(b.expanded.is_none());
        b.draw(&mut c, Area { x: 200, y: 0, w: 1240, h: 900 });
        let row = b.hits.iter().find(|(_, a)| matches!(a,Action::Toggle(key) if key=="reporter:hvx1")).unwrap().0;
        b.click(row.x + 30, row.y + 12);
        assert_eq!(b.expanded.as_deref(), Some("reporter:hvx1"));
        b.input(Input::Escape);
        assert!(b.expanded.is_none());
    }
}
