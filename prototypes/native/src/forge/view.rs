use super::*;
use crate::{
    paint::*,
    shell::{
        chrome::head,
        header::{self, Stat, hero, hero_height, inset},
        identity,
    },
    storage::shared::{critical, display},
};

impl State {
    pub(super) fn ink(self) -> u32 {
        match self {
            Self::Running => MINT,
            Self::Queued => SERIES[1],
            Self::Succeeded => SUB,
            Self::Cancelled => DIM,
            Self::Failed | Self::Partial => critical(),
            Self::Unknown => WARN,
        }
    }
}

pub(super) fn recipe_mark(c: &mut Canvas, x: i32, y: i32, name: &str) {
    let key = identity_seed(name);
    let ink = identity::hue(name);
    c.circle(x, y, 13., mix(BG, ink, 0.13));
    let edges = 4 + (key % 4) as i32;
    for (r, offset, tone) in [(11., 0., ink), (7., 0.5, mix(BG, ink, 0.68))] {
        let angle = std::f32::consts::TAU / edges as f32;
        let mut points = [(0, 0); 8];
        for i in 0..=edges {
            let (s, c) = ((i as f32 + offset) * angle).sin_cos();
            points[i as usize] = ((s * r).round() as i32, (-c * r).round() as i32);
        }
        c.line(x, y, &points[..=edges as usize], tone);
    }
    c.circle(x, y, 2.5, ink);
}

pub(super) fn card(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, edge: u32) {
    c.rounded(x, y, w, h, 7, edge);
    c.rounded(x + 1, y + 1, w - 2, h - 2, 6, PANEL);
}

pub(super) fn heading(c: &mut Canvas, x: i32, y: i32, w: i32, size: i32, label: &str, n: usize) {
    let end = c.text(x, y, size, WHITE, label, w - 20);
    c.text(end + 10, y, 13, SUB, &n.to_string(), w + x - end - 10);
}

fn stamp(ms: Option<u64>) -> String {
    let Some(t) = ms else { return "—".into() };
    let Some(tm) = local_time(t / 1000) else { return "—".into() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn lines(s: &str, w: i32) -> Vec<String> {
    let mut result = Vec::new();
    let mut line = String::new();
    let max = (w / 8).max(1) as usize;
    for word in s.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > max {
            result.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        for ch in word.chars() {
            if line.chars().count() >= max {
                result.push(std::mem::take(&mut line));
            }
            line.push(ch);
        }
    }
    if !line.is_empty() {
        result.push(line);
    }
    result
}

fn paragraph(c: &mut Canvas, x: i32, mut y: i32, w: i32, ink: u32, s: &str) -> i32 {
    for line in lines(s, w) {
        c.text(x, y, 13, ink, &line, w);
        y += 21;
    }
    y
}

fn state_icon(c: &mut Canvas, x: i32, y: i32, s: State) {
    let icon = match s {
        State::Running => Icon::Play,
        State::Failed | State::Partial | State::Unknown => Icon::Warning,
        State::Cancelled => Icon::Minus,
        State::Queued => Icon::Clock,
        State::Succeeded => Icon::Success,
    };
    c.icon(icon, x, y, 16, if s == State::Succeeded { MINT } else { s.ink() });
}

pub(super) struct Page<'a> {
    pub c: &'a mut Canvas,
    pub hits: Vec<(Area, Action)>,
    top: i32,
}

impl Forge {
    pub(super) fn render(&mut self, c: &mut Canvas, a: Area) {
        let strip = head(c.height());
        let body = inset(a);
        let (x, w) = (body.x, a.w - 2 * (body.x - a.x));
        let mark = c.mark();
        let mut p = Page { c, hits: vec![], top: a.y + strip };
        let y = p.top - self.scroll;
        let hero_area = Area { x, y, w, h: a.h - strip };
        let count = |s| self.jobs.iter().filter(|j| j.status() == s).count();
        let mut stats = vec![];
        if self.cached.is_some() || self.received.is_some() {
            stats.push(Stat::count("Running", count(State::Running), MINT));
            stats.push(Stat::count("Queued", count(State::Queued), SERIES[1]));
            let failed = count(State::Failed);
            stats.push(Stat::count("Failed", failed, if failed > 0 { critical() } else { SUB }));
        }
        if let Some(pool) = &self.opts.workers {
            stats.push(Stat::ratio("Workers", pool.iter().filter(|a| a.online).count(), pool.len()));
        }
        if self.disabled() {
            stats.clear();
        }
        if y + hero_height(hero_area) > p.top {
            hero(p.c, hero_area, "Forge", &stats, 0);
        }
        self.form_top = hero_height(hero_area);
        let top = y + self.form_top;
        let end = if self.disabled() {
            p.c.text(x, top + 32, 17, SUB, "Not enabled", w);
            top + 54
        } else if self.cached.is_none() && self.received.is_none() && self.options_at.is_none() {
            if self.list_error.is_some() || self.options_error.is_some() {
                p.control(Area { x, y: top + 12, w: 68, h: 36 }, 4, Action::Refresh);
                p.c.text(x + 8, top + 35, 14, MINT, "Retry", w);
            }
            top + 58
        } else if self.workers {
            p.workers(self, x, top, w)
        } else {
            let form = p.form(self, x, top, w);
            if self.jobs.is_empty()
                && self.filter.is_empty()
                && !self.opts.repos.is_empty()
                && self.received.is_some()
                && w >= 700
            {
                p.graph(self, x, form + 12, w)
            } else {
                p.recent(self, x, form, w)
            }
        };
        self.max_scroll = (end - y + strip + 20 - a.h).max(0);
        if self.scroll > self.max_scroll {
            self.scroll = self.max_scroll;
            p.c.rewind(mark);
            p.c.rect(a.x, a.y, a.w, a.h, BG);
            return self.render(p.c, a);
        }
        p.top = a.y;
        p.header(self, a);
        if let Some(d) = self.dialog {
            p.hits.clear();
            let (max, offset) = p.modal(self, d);
            self.dialog_max = max;
            self.dialog_scroll = offset;
        }
        self.targets = p.hits;
    }
}

impl Page<'_> {
    pub(super) fn control(&mut self, mut a: Area, radius: i32, action: Action) {
        let bottom = (a.y + a.h).min(self.c.height());
        a.y = a.y.max(self.top);
        a.h = bottom - a.y;
        if a.h > 0 && a.w > 0 {
            self.hits.push((a, action));
            self.c.control(a, radius);
        }
    }

    fn header(&mut self, f: &Forge, a: Area) {
        header::strip(self.c, a);
        let (word, ink) = if let Some(at) = f.cached {
            (header::age(at), WARN)
        } else if f.refreshing {
            ("Refreshing…".into(), SUB)
        } else if f.disabled() {
            ("".into(), DIM)
        } else if f.options_error == Some(0) || f.list_error == Some(0) {
            ("Offline".into(), RED)
        } else if f.options_error.is_some() || f.list_error.is_some() {
            ("Refresh failed".into(), RED)
        } else {
            match (f.received, f.options_at) {
                (None, _) | (_, None) => ("Loading…".into(), DIM),
                _ if f.partial => ("Partial history".into(), WARN),
                _ if f.stale() => ("Stale".into(), WARN),
                (Some(_), Some(_)) => (format!("Updated {}", clock(f.snapshot_at)), MINT),
            }
        };
        let status = match word.as_str() {
            "Refreshing…" if a.w < 426 => "Syncing",
            "Partial history" if a.w < 426 => "Partial",
            "Refresh failed" if a.w < 426 => "Error",
            _ => &word,
        };
        let body = inset(a);
        let right = Area { x: a.x + a.w - 2 * (body.x - a.x) - body.w, ..a };
        if f.disabled() {
            let refresh = header::fresh(self.c, right, header::lead(a), DIM, "");
            self.control(refresh, 6, Action::Refresh);
            return;
        }
        let (tabs, end) =
            header::tabs(self.c, a, header::lead(a), &[("Jobs", !f.workers, 0), ("Workers", f.workers, 0)]);
        for (hit, workers) in tabs.into_iter().zip([false, true]) {
            self.control(hit, 6, Action::Workers(workers));
        }
        let refresh = header::fresh(self.c, right, end, ink, status);
        self.control(refresh, 6, Action::Refresh);
    }

    fn field(&mut self, x: i32, y: i32, w: i32, label: &str, value: &str, open: Option<Dialog>) {
        self.c.text(x, y + 14, 13, DIM, label, w);
        card(self.c, x, y + 24, w, 44, EDGE);
        if let Some(d) = open {
            self.control(Area { x, y: y + 24, w, h: 44 }, 5, Action::Open(d));
        }
        let dx = match open {
            Some(Dialog::Recipes)
                if w >= 175 && !value.is_empty() && !value.contains(" + ") && !value.ends_with('…') =>
            {
                recipe_mark(self.c, x + 23, y + 46, value);
                46
            }
            Some(Dialog::Workers) if w >= 175 && value != "Automatic" => {
                identity::face(value).draw(self.c, x + 10, y + 46, 32);
                52
            }
            _ => 12,
        };
        self.c.text(x + dx, y + 51, 14, if open.is_some() { WHITE } else { DIM }, value, w - dx - 26);
        self.c.icon(Icon::Down, x + w - 18, y + 46, 16, SUB);
    }

    fn form(&mut self, f: &Forge, x: i32, y: i32, w: i32) -> i32 {
        let run = &f.run;
        let enabled = f.submitting.is_none() && !run.repo.is_empty();
        let pool = f.opts.workers.is_some();
        let many = f.opts.repos.len() > 1;
        let columns = if w < 580 { 2 } else { 2 + i32::from(many) + i32::from(pool) };
        let span = (w + 12) / columns;
        let width = span - 12;
        let top = y + if many { 20 } else { 60 };
        if !many && !run.repo.is_empty() {
            self.c.text(x, y + 38, 20, WHITE, "Build", w);
            let ink = identity::hue(&run.repo);
            self.c.ring(x + 74, y + 31, ink);
            self.c.text(x + 98, y + 37, 17, WHITE, &run.repo, w - 98);
        }
        let field = |i: i32| (x + i % columns * span, top + i / columns * 84);
        if many {
            self.field(x, top, width, "Repository", &run.repo, enabled.then_some(Dialog::Repos));
        }
        let choices = f.opts.choices(&run.repo);
        let label = if f.multiple {
            if choices.len() == 2 { choices.join(" + ") } else { "Multiple recipes…".into() }
        } else {
            run.recipes.join("")
        };
        let (rx, ry) = field(i32::from(many));
        self.field(rx, ry, width, "Recipe", &label, enabled.then_some(Dialog::Recipes));
        if pool {
            let (wx, wy) = field(i32::from(many) + 1);
            self.field(
                wx,
                wy,
                width,
                "Worker",
                if run.worker.is_empty() { "Automatic" } else { &run.worker },
                enabled.then_some(Dialog::Workers),
            );
        }
        let issue = f.cached.is_none().then(|| f.issue()).flatten();
        let queue = f.cached.is_none() && enabled && issue.is_none() && !run.recipes.is_empty();
        let label = if f.multiple { format!("Queue {} jobs", run.recipes.len()) } else { "Queue build".into() };
        let (left, row) = field(i32::from(many) + 1 + i32::from(pool));
        let mut pos = row + if left == x { 0 } else { 24 };
        let width = if left == x { w } else { width };
        let bx = left + (width - self.c.measure(14, &label) - 18) / 2;
        self.c.rounded(left, pos, width, 44, 6, if queue { MINT } else { EDGE });
        if queue {
            self.control(Area { x: left, y: pos, w: width, h: 44 }, 6, Action::Queue);
        }
        let ink = if queue { BG } else { DIM };
        self.c.icon(Icon::Play, bx + 4, pos + 22, 16, ink);
        self.c.text(bx + 17, pos + 27, 14, ink, &label, width - 18);
        pos += 56;
        if f.multiple && choices.len() > 2 {
            let mut left = x;
            for name in choices {
                let on = run.recipes.contains(&name);
                let available = enabled && (on || run.recipes.len() < 8);
                let width = (self.c.measure(BODY, &name) + 38).min(w);
                if left + width > x + w {
                    left = x;
                    pos += ROW;
                }
                if available {
                    self.control(Area { x: left, y: pos, w: width, h: ROW }, 4, Action::Toggle(name.clone()));
                }
                self.c.rounded(left + 4, pos + 7, 14, 14, 3, if on { MINT } else { EDGE });
                if on {
                    self.c.icon(Icon::Check, left + 11, pos + 14, 16, BG);
                }
                self.c.text(left + 24, pos + 19, BODY, if available { WHITE } else { DIM }, &name, width - 26);
                left += width;
            }
            pos += ROW;
        }
        if let Some((msg, ink)) = &f.feedback {
            pos = paragraph(self.c, x, pos + 13, w, *ink, msg) - 8;
        }
        if let Some(msg) = issue {
            return paragraph(self.c, x, pos + 13, w, WARN, &msg) - 8;
        }
        pos
    }
}

mod queue;

struct Row {
    text: String,
    ink: u32,
    action: Option<Action>,
}

impl Row {
    fn label(text: impl Into<String>, ink: u32) -> Self {
        Self { text: text.into(), ink, action: None }
    }

    fn button(text: impl Into<String>, ink: u32, action: Action) -> Self {
        Self { text: text.into(), ink, action: Some(action) }
    }
}

impl Forge {
    fn modal_rows(&self, d: Dialog) -> (String, Vec<Row>, Option<usize>) {
        let mut split = None;
        let mut rows = vec![];
        let run = &self.run;
        let selected = |on| if on { MINT } else { WHITE };
        let title = match d {
            Dialog::Repos => {
                for r in &self.opts.repos {
                    rows.push(Row::button(&r.name, selected(r.name == run.repo), Action::SelectRepo(r.name.clone())));
                }
                "Repository".into()
            }
            Dialog::Recipes => {
                let choices = self.opts.choices(&run.repo);
                if choices.len() >= 2 {
                    let label = if choices.len() == 2 { choices.join(" + ") } else { "Multiple recipes…".into() };
                    rows.push(Row::button(label, selected(self.multiple), Action::Multiple));
                }
                for n in self.opts.recipes(&run.repo) {
                    rows.push(Row::button(
                        n,
                        selected(!self.multiple && run.recipes.contains(n)),
                        Action::Pick(run.repo.clone(), n.clone()),
                    ));
                }
                "Recipe".into()
            }
            Dialog::Workers => {
                rows.push(Row::button("Automatic", selected(run.worker.is_empty()), Action::Pin(String::new())));
                for a in self.opts.workers.iter().flatten() {
                    if let Some(issue) = a.placement(run) {
                        rows.push(Row::label(format!("{} · {issue}", a.id), DIM));
                    } else {
                        rows.push(Row::button(&a.id, selected(run.worker == a.id), Action::Pin(a.id.clone())));
                    }
                }
                "Worker".into()
            }
            Dialog::Machine => {
                if let Some(a) = self.opts.workers.iter().flatten().find(|a| a.id == self.inspected) {
                    if let Some(url) = locate(&self.fleet, &a.id).href {
                        rows.push(Row::button("Open in Fleet", BLUE, Action::Navigate(url)));
                    }
                    if a.online {
                        rows.push(Row::label("Online", MINT));
                        let active = a.active.map_or("—".into(), |n| n.to_string());
                        let cpu = a.cpu_free.map_or("—".into(), |n| format!("{n:.2}"));
                        let ram =
                            a.ram_free_bytes.map_or("—".into(), |n| format!("{:.1} GiB", n as f64 / 1073741824.));
                        rows.push(Row::label(format!("{active} active · {cpu} CPU free · {ram} free"), SUB));
                        for r in &a.recipes {
                            let reason =
                                if r.eligible { "Eligible" } else { r.reason.as_deref().unwrap_or("Unsupported") };
                            rows.push(Row::label(
                                format!("{} · {} · {reason}", r.repo, r.recipe),
                                if r.eligible { SUB } else { WARN },
                            ));
                        }
                        if a.placement(run).is_none() && self.submitting.is_none() && !run.repo.is_empty() {
                            rows.push(Row::button("Use this worker", MINT, Action::Pin(a.id.clone())));
                        }
                    } else {
                        rows.push(Row::label("Offline", WARN));
                    }
                } else {
                    rows.push(Row::label("Worker unavailable", WARN));
                }
                self.inspected.clone()
            }
            Dialog::Job(id) => {
                if let Some(j) = self.job(id) {
                    rows.push(Row::label(format!("{} · {}", j.repo, j.recipe), WHITE));
                    rows.push(Row::label(j.label(), j.status().ink()));
                    if crate::shell::mods::Page::LocalModels.enabled() && self.fleet["local_models"] == true {
                        for usage in &j.model_usage {
                            rows.push(Row::button(
                                format!("Local model   {} · {}", usage.model, usage.tokens()),
                                BLUE,
                                Action::Navigate(format!("#/local-models?model={}", encode(&usage.model))),
                            ));
                        }
                    }
                    let in_log =
                        |s: &str| j.log.as_deref().is_some_and(|log| log.lines().any(|line| line.trim() == s.trim()));
                    let reason = self.reason(j);
                    if let Some(s) = reason.as_deref().filter(|s| !in_log(s)) {
                        rows.push(Row::label(s, j.status().ink()));
                    }
                    if let Some(log) = j.log.as_deref().filter(|s| !s.is_empty()) {
                        rows.push(Row::label("Build log", WHITE));
                        for line in log.lines() {
                            let ink = if reason.as_deref() == Some(line) { j.status().ink() } else { SUB };
                            rows.push(Row::label(line, ink));
                        }
                    } else if !j.active() {
                        rows.push(Row::label("No shared log", DIM));
                    }
                    split = Some(rows.len());
                    if self.retryable(j) {
                        rows.push(Row::button("Retry snapshot", MINT, Action::Retry(id)));
                    }
                    if let Some(w) = &j.worker {
                        let mut row = Row::label(format!("Worker   {w}"), SUB);
                        if let Some(url) = locate(&self.fleet, w).href {
                            row.ink = BLUE;
                            row.action = Some(Action::Navigate(url));
                        }
                        rows.push(row);
                    }
                    rows.push(Row::label(
                        format!(
                            "Source   {} · Attempts   {}",
                            j.requester(),
                            j.attempts.map_or("—".into(), |a| a.to_string())
                        ),
                        SUB,
                    ));
                    if let Some(code) = j.exit_code {
                        rows.push(Row::label(format!("Exit code   {code}"), SUB));
                    }
                    if let Some(hash) = &j.snapshot {
                        rows.push(Row::label(format!("Snapshot   {}", hash.chars().take(12).collect::<String>()), SUB));
                    }
                    rows.push(Row::label(format!("Created   {}", stamp(j.created_ms)), SUB));
                    rows.push(Row::label(format!("Updated   {}", stamp(j.updated_ms)), SUB));
                    if j.error != reason
                        && let Some(e) = &j.error
                        && !in_log(e)
                    {
                        rows.push(Row::label(e, RED));
                    }
                    if let Some(b) = j.batch_id {
                        rows.push(Row::button("View batch", BLUE, Action::Open(Dialog::Batch(b))));
                    }
                    if self.submitting.is_none() && self.opts.recipes(&j.repo).contains(&j.recipe) {
                        rows.push(Row::button("Use this recipe", MINT, Action::Pick(j.repo.clone(), j.recipe.clone())));
                    }
                    if self.filter != j.repo {
                        rows.push(Row::button(
                            format!("{} jobs", j.repo),
                            BLUE,
                            Action::Navigate(filter_link(&j.repo)),
                        ));
                    }
                    if self.cached.is_none() && j.cancellable() && self.cancelling.is_none() {
                        rows.push(Row::button("Stop", critical(), Action::Stop(id)));
                    }
                }
                format!("Build #{id}")
            }
            Dialog::Batch(_) => {
                if let Some(b) = &self.batch {
                    rows.push(Row::label(format!("{} · {}", b.repo, b.status().label()), b.status().ink()));
                    if let Some(s) = &b.snapshot {
                        rows.push(Row::label(format!("Snapshot   {}", s.chars().take(12).collect::<String>()), SUB));
                    }
                    for j in &b.parts {
                        let worker = j.worker.as_deref().unwrap_or("Unassigned");
                        rows.push(Row::button(
                            format!("{} · {worker} · {}", j.recipe, j.label()),
                            j.status().ink(),
                            Action::Open(Dialog::Job(j.id)),
                        ));
                        if let Some(e) = j.dispatch_error.as_ref().or(j.error.as_ref()) {
                            rows.push(Row::label(e, WARN));
                        }
                    }
                    if b.status() == State::Unknown {
                        rows.push(Row::label("Check individual jobs before queueing again.", WARN));
                    }
                }
                "Batch".into()
            }
        };
        if self.detail_error {
            split = split.map(|i| i + 1);
            rows.insert(0, Row::button("Status unavailable. Retry", WARN, Action::Refresh));
        }
        if rows.is_empty() {
            rows.push(Row::label("Loading…", SUB));
        }
        (title, rows, split)
    }
}

impl Page<'_> {
    fn modal(&mut self, f: &Forge, d: Dialog) -> (i32, i32) {
        let c = &mut *self.c;
        let (title, rows, split) = f.modal_rows(d);
        let cols =
            crate::popup::Columns::new(c, if matches!(d, Dialog::Job(_) | Dialog::Batch(_)) { 800 } else { 560 });
        let mut layout = Vec::with_capacity(rows.len());
        for row in rows {
            let lines = lines(&row.text, cols.width - 30);
            let h =
                lines.len() as i32 * 18 + if cols.step > 0 { if row.action.is_some() { 24 } else { 14 } } else { 10 };
            layout.push((row, lines, h));
        }
        let (height, slots) = cols.layout(layout.iter().map(|r| r.2), split);
        let popup = crate::popup::Popup::new(c, cols.frame, height + 16);
        let Area { x, y, w, h } = popup.body;
        let max = (height + 16 - h).max(0);
        let offset = f.dialog_scroll.min(max);
        popup.draw(c, "Forge", &title, 0, 0);
        self.hits.extend(popup.dismiss().map(|a| (a, Action::Close)));
        c.set_bounds(Some(popup.body));
        let bottom = y + h;
        for ((row, lines, rh), slot) in layout.into_iter().zip(slots) {
            let x = popup.frame.x + slot.x;
            let pos = y + 8 + slot.y - offset;
            if pos >= bottom || pos + rh <= y {
                continue;
            }
            let top = pos.max(y);
            let end = (pos + rh).min(bottom);
            let base = pos + (rh - lines.len() as i32 * 18) / 2 + 14;
            if let Some(action) = row.action {
                let area = Area { x: x - 8, y: top, w: slot.w + 16, h: end - top };
                self.hits.push((area, action));
                c.control(area, 5);
                if slot.y > 0 {
                    c.rect(x, pos, slot.w, 1, EDGE);
                }
                c.chevron(x + slot.w - 8, base - 5);
            }
            for (i, line) in lines.iter().enumerate() {
                c.text(x, base + i as i32 * 18, BODY, row.ink, line, slot.w - 24);
            }
        }
        if max > 0 {
            let track = h;
            let thumb = (track * track / (height + 1)).max(12);
            c.rect(x + w - 8, y + offset * (track - thumb) / max, 3, thumb, DIM);
        }
        c.set_clip(None);
        (max, offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_is_the_only_copy_of_an_already_visible_failure() {
        let mut f = Forge::default();
        f.update(
            LIST,
            200,
            json!([{"id":7,"repo":"app","recipe":"test","state":"failed",
            "diagnostic":"error: missing file","error":"error: missing file","log":"compiling\nerror: missing file"}]),
        );
        let (_, rows, _) = f.modal_rows(Dialog::Job(7));
        assert_eq!(rows.iter().filter(|row| row.text == "error: missing file").count(), 1);
    }

    #[test]
    fn local_clock_and_timestamp_agree() {
        let full = stamp(Some(0));
        assert!(!full.contains("UTC"));
        assert!(full.ends_with(&clock(0)));
        if std::env::var("TZ").as_deref() == Ok("Asia/Tokyo") {
            assert_eq!(full, "1970-01-01 09:00:00");
        }
    }
}
