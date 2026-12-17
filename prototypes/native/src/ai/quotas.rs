use super::*;
use crate::paint::{EDGE, Icon, PANEL};
use crate::ui::reorder::{Reorder, grip};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

mod refresh;
use refresh::Check;

#[derive(Deserialize, serde::Serialize)]
pub(super) struct Snapshot {
    accounts: Vec<Account>,
    updated_at: Option<u64>,
    error: Option<String>,
    stale: bool,
    can_refresh_all: bool,
}

impl Snapshot {
    pub(super) fn valid(&self) -> bool {
        self.updated_at.is_some()
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Account {
    id: String,
    provider: String,
    label: String,
    plan: Option<String>,
    status: String,
    error: Option<String>,
    updated_at: Option<u64>,
    renewal_at: Option<u64>,
    credits: Option<f64>,
    resets_remaining: Option<u64>,
    #[serde(default)]
    manual_resets: Vec<Reset>,
    extra_usage: Option<Extra>,
    model_count: Option<u64>,
    windows: Vec<Window>,
    can_refresh: bool,
    #[serde(rename = "can_reset")]
    _can_reset: bool,
}

#[derive(Deserialize, serde::Serialize)]
struct Reset {
    label: String,
    expires_at: u64,
}

#[derive(Deserialize, serde::Serialize)]
struct Extra {
    enabled: bool,
    spent: Option<f64>,
    limit: Option<f64>,
    unit: Option<String>,
}

#[derive(Deserialize, serde::Serialize)]
struct Window {
    label: String,
    remaining_pct: Option<f64>,
    resets_at: Option<u64>,
    remaining: Option<f64>,
    limit: Option<f64>,
    unit: Option<String>,
}

impl Window {
    fn pct(&self) -> Option<f64> {
        self.remaining_pct
            .or_else(|| Some(100. * self.remaining? / self.limit.filter(|n| *n > 0.)?))
            .map(|n| n.clamp(0., 100.))
    }

    fn amounts(&self) -> String {
        let unit = unit(&self.unit);
        match (self.remaining, self.limit) {
            (Some(n), Some(cap)) => format!("{} of {}{unit}", amount(n), amount(cap)),
            (Some(n), None) => format!("{}{unit} left", amount(n)),
            (None, Some(cap)) => format!("{}{unit} limit", amount(cap)),
            _ => String::new(),
        }
    }

    fn draw(&self, p: &mut Page, stale: bool) {
        let (x, y, w) = (p.x, p.y, p.w);
        let pct = self.pct();
        let label = if self.label.is_empty() { "Limit" } else { &self.label };
        let left = pct.map_or_else(|| "—".into(), left_text);
        let fade = |ink| if stale { mix(BG, ink, 0.72) } else { ink };
        let ink = fade(level(pct));
        let (detail, width) = if w >= 398 {
            let label_w = (w / 6).min(152);
            let detail = x + w - (w / 3).clamp(130, 210);
            let start = x + label_w + 6;
            let end = detail - 96;
            let bottom = p.wrap(x, y, label_w, fade(SUB), label);
            p.ticks(start, y + 4, end - start, pct.unwrap_or_default() / 100., ink);
            p.text(end + 7, y + 14, 80, 13, ink, &left);
            p.y = bottom;
            (detail, x + w - detail)
        } else {
            let bottom = p.wrap(x, y, w - 94, fade(SUB), label);
            p.right(x + w, y + 14, 86, 13, ink, &left);
            p.ticks(x, bottom + 1, w, pct.unwrap_or_default() / 100., ink);
            p.y = bottom + 14;
            (x, w)
        };
        let mut dy = if detail == x { p.y } else { y };
        dy = p.wrap(detail, dy, width, fade(SUB), &self.amounts());
        if let Some(t) = self.resets_at {
            let action = if t > p.now { "Resets" } else { "Reset was due" };
            p.hints.push((Area { x: detail, y: dy, w: width, h: 20 }, format!("{action} {}", when(t, p.now))));
            dy = p.wrap(detail, dy, width, fade(DIM), &format!("{action} {}", relative(t, p.now)));
        }
        p.y = p.y.max(dy) + 13;
    }
}

const LOW: f64 = 10.;
const WARNING: f64 = 25.;

fn critical() -> u32 {
    if crate::paint::light() { 0xb32630 } else { RED }
}

fn level(pct: Option<f64>) -> u32 {
    match pct {
        Some(n) if n <= LOW => critical(),
        Some(n) if n <= WARNING => WARN,
        Some(_) => MINT,
        None => DIM,
    }
}

fn left_text(n: f64) -> String {
    match n {
        0. => "0% left".into(),
        n if n < 0.1 => "<0.1% left".into(),
        n if n < 10. => format!("{}% left", (n * 10.).round() / 10.),
        100. => "100% left".into(),
        _ => format!("{}% left", n.round().min(99.)),
    }
}

fn unit(s: &Option<String>) -> String {
    s.as_deref().filter(|s| !s.is_empty()).map_or_else(String::new, |s| format!(" {s}"))
}

fn amount(n: f64) -> String {
    if n != 0. && n.abs() < 0.001 {
        return n.to_string();
    }
    format!("{n:.3}").trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn when(t: u64, now: u64) -> String {
    let dt = now.abs_diff(t);
    let distance = if dt < 45 {
        "now".into()
    } else if dt >= 2 * 86400 {
        let days = dt.saturating_add(43200) / 86400;
        if t > now { format!("in {days}d") } else { format!("{days}d ago") }
    } else {
        relative(t, now)
    };
    format!("{} · {distance}", stamp(t))
}

fn provider(id: &str) -> &str {
    match id {
        "claude" => "Claude",
        "codex" => "Codex",
        "mistral" => "Mistral",
        "opencode-go" => "OpenCode Go",
        _ => id,
    }
}

impl Account {
    fn lowest(&self) -> f64 {
        self.windows.iter().filter_map(Window::pct).fold(f64::INFINITY, f64::min)
    }

    fn reset(&self) -> u64 {
        self.windows.iter().filter_map(|w| w.resets_at).min().unwrap_or(u64::MAX)
    }

    fn rank(&self) -> u8 {
        match self.status.as_str() {
            "error" => 0,
            "stale" => 1,
            _ => 2,
        }
    }

    fn matches(&self, query: &str) -> bool {
        query.split_whitespace().all(|word| {
            [self.label.as_str(), &self.provider, provider(&self.provider), &self.status]
                .into_iter()
                .chain(self.plan.as_deref())
                .chain(self.windows.iter().map(|w| w.label.as_str()))
                .any(|s| s.to_lowercase().contains(word))
        })
    }

    fn identity(&self, p: &mut Page, ink: u32) {
        let (x, w) = (p.x, p.w);
        p.icon(&self.provider, x, p.y + 2, mix(BG, WHITE, 0.75));
        let end = if p.c.measure(BODY, &self.label) <= w - 40 {
            let end = p.text(x + 24, p.y + 15, w - 40, BODY, WHITE, &self.label);
            p.y += 20;
            end
        } else {
            p.y = p.wrap(x + 24, p.y, w - 40, WHITE, &self.label);
            x + w - 16
        };
        p.c.dot(end + 10, p.y - 10, ink);
        if self.status == "stale" {
            p.c.circle(end + 10, p.y - 10, 2., BG);
        }
        let name = provider(&self.provider);
        let mut meta = Vec::new();
        if !self.label.starts_with(name) {
            meta.push(name.to_owned());
        }
        if let Some(n) = self.model_count {
            meta.push(crate::ui::count(n, "model"));
        }
        let meta = meta.join(" · ");
        let plan = self.plan.as_deref().unwrap_or("");
        p.y += 10;
        let plan_w = p.c.measure(13, plan);
        if !meta.is_empty() && !plan.is_empty() && plan_w + 10 + p.c.measure(13, &meta) <= w {
            p.text(x, p.y + 14, plan_w, 13, MINT, plan);
            p.y = p.wrap(x + plan_w + 10, p.y, w - plan_w - 10, DIM, &meta);
        } else {
            p.y = p.wrap(x, p.y, w, MINT, plan);
            p.y = p.wrap(x, p.y, w, DIM, &meta);
        }
        let now = p.now;
        let mut fact = |text: String| p.y = p.wrap(x, p.y + 2, w, SUB, &text);
        if let Some(t) = self.renewal_at {
            let action = if t > now { "Renews" } else { "Renewal was due" };
            fact(format!("{action} {}", when(t, now)));
        }
        let mut balance = vec![];
        if let Some(n) = self.credits {
            balance.push(format!("Credits {}", amount(n)));
        }
        if let Some(n) = self.resets_remaining {
            balance.push(format!("{n} reset{} remaining", if n == 1 { "" } else { "s" }));
        }
        if !balance.is_empty() {
            fact(balance.join(" · "));
        }
        for reset in &self.manual_resets {
            let action = if reset.expires_at > now { "expires" } else { "expired" };
            fact(format!("{} {action} {}", reset.label, when(reset.expires_at, now)));
        }
        if let Some(extra) = &self.extra_usage {
            let state = if extra.enabled { "on" } else { "off" };
            let unit = unit(&extra.unit);
            let usage = match (extra.spent, extra.limit) {
                (Some(n), Some(cap)) => format!(" · {} of {}{unit} spent", amount(n), amount(cap)),
                (Some(n), None) => format!(" · {}{unit} spent", amount(n)),
                (None, Some(cap)) => format!(" · {}{unit} limit", amount(cap)),
                _ => String::new(),
            };
            fact(format!("Extra usage {state}{usage}"));
        }
    }

    fn draw(&self, p: &mut Page, quotas: &Quotas, draggable: bool) {
        let (x, w) = (p.x, p.w);
        p.line();
        p.y += 18;
        let top = p.y;
        let wide = w >= 620;
        let updated = self.updated_at.map_or_else(|| "never updated".into(), |t| format!("updated {}", when(t, p.now)));
        let enabled = self.can_refresh && quotas.ready(&self.id);
        let area = Area { x: x + w - 26, y: top - 3, w: 26, h: 26 };
        let label =
            if !self.can_refresh && !quotas.pending(&self.id) { "Refresh unavailable" } else { quotas.label(&self.id) };
        p.hints.push((area, format!("{label} · {updated}")));
        if enabled {
            p.control(area, 5, Action::Refresh(Some(self.id.clone())));
        }
        let ink = if enabled {
            SUB
        } else if quotas.pending(&self.id) {
            MINT
        } else {
            mix(BG, WHITE, 0.34)
        };
        p.c.icon(Icon::Reload, area.x + 13, area.y + 13, 16, ink);

        let pending = quotas.pending(&self.id);
        let ink = match self.status.as_str() {
            _ if pending => DIM,
            "error" => critical(),
            "stale" => WARN,
            "ok" => MINT,
            _ => DIM,
        };
        p.w = if wide { (w / 4).min(290) } else { w - 40 };
        if draggable {
            let handle = Area { x: x - 16, y: top - 4, w: p.w + 16, h: 28 };
            p.control(handle, 5, Action::MoveAccount(self.id.clone()));
            grip(p.c, x - 9, top + 10, quotas.drag.source(&self.id));
        }
        self.identity(p, ink);
        let bottom = p.y;
        if wide {
            p.x = x + p.w + 14;
            p.w = x + w - p.x - 34;
            p.y = top + 1;
        } else {
            p.w = w;
            p.y += 7;
        }

        if quotas.checks.contains_key(&self.id) && quotas.latest() != Some(&self.id) {
            quotas.feedback(p, &self.id);
        }
        let error = self.error.as_deref().unwrap_or("");
        match self.status.as_str() {
            "error" => {
                let reason = if error.is_empty() { "Quota unavailable" } else { error };
                p.note(&format!("{reason} · Last reading {updated}"), critical());
            }
            "stale" => {
                let reason = if error.is_empty() { String::new() } else { format!(" · {error}") };
                p.note(&format!("Stale · {updated}{reason}"), WARN);
            }
            "loading" => p.note("Loading…", DIM),
            "ok" if self.windows.is_empty() => p.note("No limits reported.", DIM),
            "ok" => (),
            other => p.note(&format!("{other} {error}"), WARN),
        }
        for window in &self.windows {
            window.draw(p, self.status != "ok" || pending);
        }
        p.y = (p.y - 13).max(bottom) + 18;
        p.x = x;
        p.w = w;
    }
}

#[derive(Clone, Copy, Default)]
enum Sort {
    #[default]
    Attention,
    Left,
    Reset,
    Provider,
    Name,
    Custom,
}

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Self::Attention => "Needs attention",
            Self::Left => "Least left",
            Self::Reset => "Next reset",
            Self::Provider => "Provider",
            Self::Name => "Name",
            Self::Custom => "Custom",
        }
    }

    fn apply(self, accounts: &mut [&Account]) {
        accounts.sort_by(|a, b| {
            let left = || a.lowest().total_cmp(&b.lowest());
            match self {
                Self::Attention | Self::Custom => a.rank().cmp(&b.rank()).then_with(left),
                Self::Left => left(),
                Self::Reset => a.reset().cmp(&b.reset()),
                Self::Provider => provider(&a.provider).cmp(provider(&b.provider)),
                Self::Name => std::cmp::Ordering::Equal,
            }
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.id.cmp(&b.id))
        });
    }
}

#[derive(Default)]
pub(super) struct Quotas {
    pub(super) feed: Feed<Snapshot>,
    pub(super) cached: bool,
    pub search: String,
    pub focus: bool,
    pub provider: String,
    reading: bool,
    posting: Option<String>,
    checks: BTreeMap<String, Check>,
    initial: Option<(Instant, Instant)>,
    sort: Sort,
    pub(super) drag: Reorder,
    custom: Vec<String>,
    order: Vec<String>,
}

impl Quotas {
    pub(super) fn load_order(&mut self, saved: &[String]) {
        if saved != self.custom {
            self.custom = saved.to_vec();
            self.sort = if saved.is_empty() { Sort::Attention } else { Sort::Custom };
            self.order.clear();
        }
    }

    pub(super) fn finish_drag(&mut self, x: i32, y: i32, body: Area) -> Option<Vec<String>> {
        let order = self.drag.finish(x, y, body, &self.order)?;
        // Persist only opaque publisher ids, never display names or account details.
        if !order
            .iter()
            .all(|id| id.len() == 24 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            return None;
        }
        self.custom.clone_from(&order);
        self.sort = Sort::Custom;
        self.order.clear();
        Some(order)
    }

    pub fn next_sort(&mut self) {
        self.sort = match self.sort {
            Sort::Attention => Sort::Left,
            Sort::Left => Sort::Reset,
            Sort::Reset => Sort::Provider,
            Sort::Provider => Sort::Name,
            Sort::Name if !self.custom.is_empty() => Sort::Custom,
            Sort::Name | Sort::Custom => Sort::Attention,
        };
        self.order.clear();
    }

    pub fn refresh_button(&self, p: &mut Page) {
        if let Some(snapshot) = &self.feed.data {
            p.button(
                p.x + p.w - 94,
                p.y,
                94,
                self.label("all"),
                (snapshot.can_refresh_all && self.ready("all")).then_some(Action::Refresh(None)),
            );
        }
    }

    /// The hero: how many accounts, and how many of them want a look.
    fn figures(&self, p: &mut Page, snapshot: &Snapshot) {
        let accounts = &snapshot.accounts;
        let count = accounts.len();
        let loaded = accounts.iter().filter(|a| a.status == "ok").count();
        let attention = accounts.iter().filter(|a| a.rank() < 2).count();
        let low = accounts.iter().filter(|a| a.lowest() <= LOW).count();
        let stats: Vec<_> = [
            Some(Stat::count("Accounts", count, WHITE)),
            (loaded != count).then(|| Stat { marks: None, ..Stat::ratio("Loaded", loaded, count) }),
            (attention > 0).then(|| Stat::count("Need attention", attention, WARN)),
            (low > 0).then(|| Stat::count("Low", low, critical())),
        ]
        .into_iter()
        .flatten()
        .collect();
        let stale = self.feed.failure.is_some()
            || snapshot.error.is_some()
            || (snapshot.stale && !accounts.iter().any(|a| a.status == "stale"));
        let updated = snapshot.updated_at.map(|t| {
            if self.cached && t > p.now {
                return (t, "Stale".into());
            }
            let age = if self.cached { header::age(t) } else { relative(t, p.now) };
            (t, format!("{} {}", if stale { "Stale · updated" } else { "Updated" }, age))
        });
        let width = updated.as_ref().map_or(0, |(_, text)| p.c.measure(BODY, text));
        let beside = p.w >= 620;
        let (top, bottom) = (p.y, p.hero(&stats, if beside { width + 16 } else { 0 }).aside.h);
        if let Some((t, text)) = updated {
            // Beside the figures when there is room, else on a line of its own under them.
            let (x, y) = if beside { (p.x + p.w - width, top + bottom - 32) } else { (p.x, p.y - 8) };
            p.text(x, y + 13, width + 2, BODY, if stale || self.cached { WARN } else { DIM }, &text);
            p.hints.push((Area { x, y: y - 4, w: width, h: 26 }, stamp(t)));
            if !beside {
                p.y += 26;
            }
        }
    }

    fn tools(&self, p: &mut Page, accounts: &[Account]) {
        let (x, w) = (p.x, p.w);
        let mut providers = BTreeMap::new();
        for a in accounts {
            *providers.entry((provider(&a.provider), a.provider.as_str())).or_insert(0) += 1;
        }
        let compact = w < 740;
        let font = 12;
        let pad = if compact { 4 } else { 8 };
        let mut dx = 0;
        for ((label, name), n) in std::iter::once((("All", ""), accounts.len())).chain(providers) {
            let label = if compact { format!("{label} {n}") } else { format!("{label}  {n}") };
            let icon = !compact && !name.is_empty();
            let inset = if icon { 28 } else { pad };
            let size = (p.c.measure(font, &label) + inset + pad).min(w);
            if dx + size > w {
                dx = 0;
                p.y += ROW;
            }
            let active = self.provider == name;
            let ink = if active { WHITE } else { SUB };
            if active {
                p.c.rounded(x + dx, p.y + 1, size, 22, 4, mix(BG, WHITE, 0.11));
            }
            let target = if active { "" } else { name };
            p.control(Area { x: x + dx, y: p.y, w: size, h: 24 }, 4, Action::Provider(target.to_owned()));
            if icon {
                p.icon(name, x + dx + 6, p.y + 4, mix(BG, ink, 0.9));
            }
            p.text(x + dx + inset, p.y + 16, size - inset, font, ink, &label);
            dx += size + 2;
        }
        let sort = if w < 740 { self.sort.label().to_owned() } else { format!("Sort · {}", self.sort.label()) };
        let sort_w = if w < 740 { 120 } else { 160 };
        if w - dx < sort_w + 144 {
            p.y += ROW;
            dx = 0;
        }
        let field = (w - dx - sort_w - 10).min(250);
        let x = x + w - field - sort_w - 10;
        p.c.rounded(x, p.y, field, 24, 5, if self.focus { MINT } else { EDGE });
        p.c.rounded(x + 1, p.y + 1, field - 2, 22, 4, PANEL);
        p.control(
            Area { x, y: p.y, w: if self.search.is_empty() { field } else { field - 24 }, h: 24 },
            5,
            Action::Search,
        );
        let mut query = self.search.as_str();
        while !query.is_empty() && p.c.measure(BODY, query) > field - 44 {
            query = &query[query.chars().next().unwrap().len_utf8()..];
        }
        let end = p.text(
            x + 10,
            p.y + 17,
            field - if self.search.is_empty() { 12 } else { 36 },
            BODY,
            if self.search.is_empty() { DIM } else { WHITE },
            if self.search.is_empty() && !self.focus { "Search accounts" } else { query },
        );
        if self.focus {
            p.c.rect(end + 1, p.y + 5, 1, 14, MINT);
        }
        if !self.search.is_empty() {
            p.control(Area { x: x + field - 24, y: p.y, w: 24, h: 24 }, 4, Action::Clear);
            p.text(x + field - 17, p.y + 17, 16, BODY, SUB, "×");
        }
        p.button(x + field + 10, p.y - 2, sort_w, &sort, Some(Action::Sort));
        p.y += 42;
    }

    pub fn draw(&mut self, p: &mut Page) {
        self.drag.clear_rows();
        match &self.feed.data {
            Some(snapshot) => self.figures(p, snapshot),
            None => drop(p.hero(&[], 0)),
        }
        if self.feed.data.is_none() && self.feed.failure.is_none() && !self.reading {
            p.note("No quota reading yet. Waiting for the first collection.", DIM);
            return;
        }
        let Some(snapshot) = self.feed.show(p, "Quotas") else { return };
        let accounts = &snapshot.accounts;
        if let Some(error) = &snapshot.error {
            p.note(error, WARN);
        }
        if let Some(id) = self.latest() {
            self.feedback(p, id);
        }
        if accounts.is_empty() {
            p.note("No quota accounts reported.", DIM);
            return;
        }
        self.tools(p, accounts);

        // Order the full set before filtering so a drag preserves hidden accounts' slots.
        let mut visible: Vec<_> = accounts.iter().collect();
        self.sort.apply(&mut visible);
        let preferred: &[String] = if (self.refreshing() || self.drag.active()) && !self.order.is_empty() {
            &self.order
        } else if matches!(self.sort, Sort::Custom) {
            &self.custom
        } else {
            &[]
        };
        if !preferred.is_empty() {
            visible.sort_by_cached_key(|a| preferred.iter().position(|id| id == &a.id).unwrap_or(usize::MAX));
        }
        if self.order.iter().ne(visible.iter().map(|a| &a.id)) {
            self.order = visible.iter().map(|a| a.id.clone()).collect();
        }
        let query = self.search.to_lowercase();
        visible.retain(|a| (self.provider.is_empty() || a.provider == self.provider) && a.matches(&query));
        if visible.is_empty() {
            p.note("No matching accounts", DIM);
        }
        let draggable = visible.len() > 1;
        for account in visible {
            let y = p.y;
            account.draw(p, self, draggable);
            self.drag.row(&account.id, Area { x: p.x, y, w: p.w, h: p.y - y });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_in_filtered_quotas_survives_reload_and_switching_sorts() {
        let mut ai = Ai::default();
        let area = Area { x: 220, y: 0, w: 1220, h: 900 };
        let mut c = Canvas::new();
        let mut draw = |ai: &mut Ai| {
            c.start(1440, 900, 1.);
            ai.draw(&mut c, area);
        };
        let ids = [1, 2, 3, 4].map(|i| format!("{i:024x}"));
        let accounts: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                json!({
                    "id":id, "label":format!("Account {i}"), "status":"ok",
                    "provider":if i == 1 { "claude" } else { "codex" },
                    "windows":[], "can_reset":false, "can_refresh":false
                })
            })
            .collect();
        let snapshot = json!({"accounts":accounts,"updated_at":100,"stale":false,"can_refresh_all":false});
        ai.enter("tab=quotas");
        ai.update(QUOTAS, 200, snapshot.clone());
        ai.quotas.provider = "codex".into();
        draw(&mut ai);
        let handles: Vec<_> =
            ai.hits.iter().filter_map(|(r, a)| matches!(a, Action::MoveAccount(_)).then_some(*r)).collect();
        assert_eq!(handles.len(), 3);
        let x = handles[0].x + 7;
        let y = handles[2].y + 14;
        ai.click(x, handles[0].y + 14);
        ai.input(Input::Hover(x, y));
        draw(&mut ai);
        let saved = ai.drop_account((x, y)).unwrap();
        assert_eq!(saved, [ids[2].clone(), ids[1].clone(), ids[3].clone(), ids[0].clone()]);

        let mut restored = Ai::default();
        restored.load_quota_order(&saved);
        restored.enter("tab=quotas");
        restored.update(QUOTAS, 200, snapshot);
        draw(&mut restored);
        assert_eq!(restored.quotas.order, saved);
        restored.quotas.next_sort();
        draw(&mut restored);
        assert_eq!(restored.quotas.order, ids);
        for _ in 0..5 {
            restored.quotas.next_sort();
        }
        draw(&mut restored);
        assert_eq!(restored.quotas.order, saved);
    }

    #[test]
    fn thresholds_use_the_unrounded_share_and_unknown_is_not_low() {
        assert_eq!(level(Some(10.)), critical());
        assert_eq!(level(Some(10.01)), WARN);
        assert_eq!(level(Some(25.)), WARN);
        assert_eq!(level(Some(25.01)), MINT);
        assert_eq!(level(None), DIM);
        assert_eq!(left_text(0.01), "<0.1% left");
        assert_eq!(left_text(99.9), "99% left");
        let mut window: Window = serde_json::from_value(json!({"label":"API", "remaining":1, "limit":10})).unwrap();
        assert_eq!(window.pct(), Some(LOW));
        window.remaining = None;
        assert_eq!(window.pct(), None);
        window.remaining_pct = Some(70.);
        assert_eq!(window.amounts(), "10 limit");
    }

    #[test]
    fn attention_sorts_failed_then_stale_then_least_remaining_with_unknown_last() {
        let accounts: Vec<Account> = [
            ("a", "ok", None),
            ("b", "ok", Some(0)),
            ("c", "ok", Some(25)),
            ("d", "stale", Some(75)),
            ("e", "error", None),
            ("f", "loading", Some(10)),
        ]
        .into_iter()
        .map(|(id, status, pct)| {
            serde_json::from_value(json!({
                "id":id, "label":id, "status":status, "provider":"opencode-go", "plan":"Pro",
                "windows":[{"label":"Weekly", "remaining_pct":pct}], "can_reset":false, "can_refresh":false
            }))
            .unwrap()
        })
        .collect();
        let mut rows: Vec<_> = accounts.iter().collect();
        Sort::default().apply(&mut rows);
        assert_eq!(rows.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["e", "d", "b", "f", "c", "a"]);
        assert!(rows[0].matches("go   weekly pro error"));
        assert!(!rows[0].matches("go weekly team"));
    }
}
