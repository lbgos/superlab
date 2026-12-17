mod ask;
mod draw;
mod index;
mod rank;
mod settings;
pub(crate) mod voice;

use crate::{
    notes::{Editor, query, search_path, title},
    paint::{Canvas, DIM},
    ui::{Area, Effect, Input, Screen},
};
use rank::{Kind, Query, Ranked, fold};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

const STATUS: &str = "/api/status";
const JOBS: &str = "/api/jobs?limit=100";
const OPTIONS: &str = "/api/jobs/options";
const BOTS: &str = "/api/bots";

struct Row {
    kind: Kind,
    label: String,
    detail: String,
    tag: String,
    sub: String,
    label_fold: String,
    detail_fold: String,
    sub_fold: String,
    words: String,
    terms: Vec<String>,
    setting: settings::Vocabulary,
    target: String,
    suggest: i32,
    boost: i32,
    base: f32,
    tone: u32,
    extra: bool,
    machine: Option<String>,
}

impl Row {
    fn new(kind: Kind, label: &str, detail: &str, target: String) -> Self {
        Self {
            kind,
            label: label.into(),
            detail: detail.into(),
            tag: String::new(),
            sub: String::new(),
            label_fold: fold(label),
            detail_fold: fold(detail),
            sub_fold: String::new(),
            words: String::new(),
            terms: vec![],
            setting: Default::default(),
            target,
            suggest: 0,
            boost: 0,
            base: 0.,
            tone: DIM,
            extra: false,
            machine: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Ask,
    Close,
    Query,
    Choose(usize),
    Filter(Option<Kind>),
}

#[derive(Default)]
pub struct Search {
    ask: ask::Ask,
    field: Editor,
    query: Query,
    chip: Option<Kind>,
    rows: Vec<Row>,
    ranked: Ranked,
    presented: Vec<Kind>,
    active: usize,
    active_key: Option<(Kind, String, String)>,
    scroll: i32,
    reveal: bool,
    bots: Option<Value>,
    notes: BTreeMap<String, Value>,
    pending: String,
    errors: BTreeMap<&'static str, &'static str>,
    hits: Vec<(Area, Action)>,
    dialog: Option<Area>,
}

/// The Settings navigation uses the same rows, filters and ranking as the palette.
pub(crate) fn setting_matches(text: &str) -> Vec<(String, String)> {
    let rows = index::views();
    rank::rank(&rows, &Query::parse(text), Some(Kind::Setting))
        .shown
        .into_iter()
        .map(|i| (rows[i].label.clone(), rows[i].target.trim_start_matches("#/settings?").to_owned()))
        .collect()
}

impl Search {
    /// Shell-owned commands as (kind, id, label, detail, hash route or URL).
    pub fn set_extras(&mut self, rows: Vec<(String, String, String, String, String)>) {
        self.rows.retain(|r| !r.extra);
        let mut seen = HashSet::new();
        for (kind, id, label, detail, target) in rows {
            let Some(kind) = Kind::parse(&kind) else { continue };
            if matches!(kind, Kind::Tab | Kind::Pin | Kind::Bookmark) && !seen.insert(target.clone()) {
                continue;
            }
            let mut r = Row::new(kind, &label, &detail, target);
            if matches!(kind, Kind::Pin | Kind::Bookmark)
                && let Ok(url) = url::Url::parse(&r.target)
                && let Some(host) = url.host_str()
            {
                r.detail = host.trim_start_matches("www.").to_owned();
                r.words = r.detail_fold;
                r.detail_fold = fold(&r.detail);
            }
            r.terms = vec![fold(&id), fold(&r.target)];
            r.suggest = i32::from(kind == Kind::View);
            r.extra = true;
            self.rows.push(r);
        }
        self.rank(false);
    }

    // This action is local to the live palette, never a navigable hash or spoken command.
    pub(crate) fn offer_restart(&mut self, available: bool) {
        self.rows.retain(|row| !(row.extra && row.kind == Kind::View && row.target == "restart"));
        if available {
            let mut row = Row::new(Kind::View, "Restart to update", "Superlab", "restart".into());
            row.extra = true;
            self.rows.push(row);
        }
        self.rank(false);
    }

    fn current(&self) -> Option<&Row> {
        self.row(self.active)
    }

    fn kind(&self) -> Option<Kind> {
        self.query.kind.or(self.chip)
    }

    // Keep the untyped palette to one line. Arrow keys can still browse suggestions.
    fn idle(&self) -> bool {
        self.ask.visible.is_none() && self.query.tokens.is_empty() && self.kind().is_none() && self.active_key.is_none()
    }

    fn select(&mut self, i: usize) {
        self.active = i;
        self.active_key = self.current().map(|r| (r.kind, r.target.clone(), r.label.clone()));
    }

    fn rank(&mut self, fresh: bool) {
        if fresh {
            self.active_key = None;
            self.presented.clear();
        }
        self.rows.retain(|r| !matches!(r.kind, Kind::Note | Kind::Bot));
        if self.query.text.chars().count() >= 2 {
            if let Some(bots) = &self.bots {
                self.rows.extend(index::bots(bots, &self.query.text))
            }
            if let Some(v) = self.notes.get(&self.query.text) {
                for (i, n) in index::list(v).iter().take(12).enumerate() {
                    let path = index::s(n, "path");
                    if path.is_empty() {
                        continue;
                    }
                    let mut r = Row::new(Kind::Note, &title(n), &path, query("#/notes", &[("path", &path)]));
                    r.sub = index::s(n, "snippet");
                    r.sub_fold = fold(&r.sub);
                    r.terms.push(fold(&path));
                    r.base = 48. - 2. * i as f32;
                    self.rows.push(r)
                }
            }
        }
        self.rows
            .retain(|row| !row.target.starts_with("#/") || crate::shell::route::Route::parse(&row.target).is_some());
        for row in &mut self.rows {
            if !row.tag.is_empty() && !row.terms.contains(&fold(&row.tag)) {
                row.terms.push(fold(&row.tag))
            }
        }
        self.ranked = rank::rank(&self.rows, &self.query, self.kind());
        // Once results are on screen, late groups go below the current ones.
        // A new keystroke or filter always gets the full relevance ordering.
        if !self.presented.is_empty() {
            self.ranked
                .shown
                .sort_by_key(|&i| self.presented.iter().position(|&k| k == self.rows[i].kind).unwrap_or(usize::MAX));
        }
        if self.ask.visible.is_some() {
            return;
        }
        self.active = self
            .active_key
            .as_ref()
            .and_then(|(k, target, label)| {
                self.ranked.shown.iter().position(|&i| {
                    let r = &self.rows[i];
                    r.kind == *k && r.target == *target && r.label == *label
                })
            })
            .unwrap_or(0);
        if fresh {
            self.scroll = 0;
        }
        self.hits.clear();
        self.reveal = true;
    }

    fn changed(&mut self) -> Vec<Effect> {
        self.ask.visible = None;
        self.query = Query::parse(&self.field.text);
        self.errors.remove("notes");
        self.pending.clear();
        let mut out = vec![Effect::Redraw];
        if crate::shell::route::Page::Notes.enabled()
            && self.query.text.chars().count() >= 2
            && !self.notes.contains_key(&self.query.text)
        {
            self.pending = search_path(&self.query.text);
            out.push(Effect::Get(self.pending.clone()));
        }
        self.rank(true);
        out
    }

    fn filter(&mut self, kind: Option<Kind>) -> Vec<Effect> {
        if self.query.kind.is_none() {
            self.chip = kind.filter(|&k| self.chip != Some(k));
            self.rank(true);
        }
        vec![Effect::Focus(true), Effect::Redraw]
    }

    fn move_by(&mut self, delta: isize) -> Vec<Effect> {
        let count = self.count() as isize;
        if count > 0 {
            let next = if self.idle() && delta > 0 { 0 } else { (self.active as isize + delta).rem_euclid(count) };
            self.select(next as usize);
            self.reveal = true
        }
        vec![Effect::Redraw]
    }

    fn close(&mut self, next: Effect) -> Vec<Effect> {
        *self = Self::default();
        vec![Effect::Focus(false), next]
    }

    fn choose(&mut self, i: usize) -> Vec<Effect> {
        let Some(row) = self.row(i) else { return vec![] };
        let next = match row.target.as_str() {
            "restart" if row.extra && row.kind == Kind::View => Effect::Restart,
            hash if hash.starts_with("#/") => Effect::Navigate(hash.into()),
            url => Effect::External(url.into()),
        };
        if matches!(next, Effect::External(_)) {
            let mut effects = self.close(Effect::Navigate("#/back".into()));
            effects.push(next);
            effects
        } else {
            self.close(next)
        }
    }
}

impl Screen for Search {
    fn before_caret(&self) -> Option<char> {
        self.field.before_caret()
    }

    fn enter(&mut self, raw: &str) -> Vec<Effect> {
        *self = Self { rows: index::views(), field: Editor::new(raw.into()), ..Default::default() };
        let mut out = vec![Effect::Focus(true)];
        out.extend(
            crate::shell::mods::PAGES
                .iter()
                .filter(|e| e.page.enabled())
                .flat_map(|e| e.sources.iter())
                .map(|p| Effect::Get((*p).into())),
        );
        out.extend(self.changed());
        out
    }

    fn refresh(&mut self) -> Vec<Effect> {
        vec![Effect::Get(STATUS.into())]
    }

    fn update(&mut self, path: &str, status: u16, v: Value) -> Vec<Effect> {
        if self.rows.is_empty() {
            return vec![];
        }
        if status == 401 {
            return self.close(Effect::Navigate("#/back".into()));
        }
        let ok = (200..300).contains(&status);
        if path == STATUS && ok {
            self.ask.enabled = v["ask_enabled"] == true;
            self.rows.retain(|r| r.target != "#/local-models");
        }
        if path == ask::ASK {
            return self.receive(v);
        }
        let (key, error) = match path {
            STATUS => (STATUS, "Fleet unavailable"),
            JOBS => (JOBS, "Jobs unavailable"),
            OPTIONS => (OPTIONS, "Recipes unavailable"),
            BOTS => (BOTS, "Bots unavailable"),
            _ if path == self.pending => ("notes", "Notes unavailable"),
            _ => return vec![],
        };
        self.errors.remove(key);
        if !ok && !(path == BOTS && status == 404) {
            self.errors.insert(key, error);
        }
        match path {
            BOTS => {
                if ok {
                    self.bots = Some(v)
                }
            }
            STATUS | JOBS | OPTIONS => {
                if ok {
                    let rows = match path {
                        STATUS => index::fleet(&v),
                        JOBS => index::jobs(&v),
                        _ => index::repos(&v),
                    };
                    self.rows.retain(|r| match path {
                        JOBS => r.kind != Kind::Job,
                        OPTIONS => r.kind != Kind::Repo,
                        _ if r.target.starts_with("#/settings?machine=") => false,
                        _ => !matches!(
                            r.kind,
                            Kind::Alert
                                | Kind::Host
                                | Kind::Guest
                                | Kind::Storage
                                | Kind::Workload
                                | Kind::Agent
                                | Kind::Session
                                | Kind::Backup
                        ),
                    });
                    self.rows.extend(rows);
                }
            }
            _ => {
                self.pending.clear();
                if ok {
                    if self.notes.len() >= 32 {
                        self.notes.pop_first();
                    }
                    self.notes.insert(self.query.text.clone(), v);
                }
            }
        }
        self.rank(false);
        vec![Effect::Redraw]
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        match event {
            Input::Shortcut('i') => self.ask(),
            Input::Tab if self.ask.visible.is_some() => self.move_by(1),
            Input::Down | Input::Shortcut('n' | 'j') => self.move_by(1),
            Input::Up | Input::Shortcut('p') => self.move_by(-1),
            Input::Escape | Input::Shortcut('k') => self.close(Effect::Navigate("#/back".into())),
            Input::Enter if self.idle() => self.move_by(1),
            Input::Enter => self.choose(self.active),
            Input::Backspace if self.field.text.is_empty() => self.filter(None),
            Input::Hover(x, y) => {
                if let Some((_, Action::Choose(i))) = self.hits.iter().find(|(a, _)| a.contains(x, y))
                    && self.active != *i
                {
                    self.select(*i);
                    return vec![Effect::Redraw];
                }
                vec![]
            }
            Input::Scroll(delta) => {
                self.scroll = self.scroll.saturating_add(delta).max(0);
                self.reveal = false;
                vec![Effect::Redraw]
            }
            Input::Tab => {
                let next = self.ranked.counts.keys().copied().find(|k| self.kind().is_none_or(|on| *k > on));
                self.filter(next)
            }
            _ => {
                let (changed, mut effects) = self.field.input(event, false, true);
                if changed {
                    effects.extend(self.changed());
                }
                effects
            }
        }
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hits.iter().any(|(area, _)| area.contains(x, y))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        match self.hits.iter().find(|(a, _)| a.contains(x, y)).map(|(_, a)| *a) {
            Some(Action::Ask) => self.ask(),
            Some(Action::Query) => {
                self.field.click(x, y);
                vec![Effect::Focus(true), Effect::Redraw]
            }
            Some(Action::Choose(i)) => self.choose(i),
            Some(Action::Filter(k)) => self.filter(k),
            None if self.dialog.is_some_and(|a| a.contains(x, y)) => vec![],
            _ => self.close(Effect::Navigate("#/back".into())),
        }
    }

    fn draw(&mut self, c: &mut Canvas, a: Area) {
        self.render(c, a);
        if !self.idle() {
            self.presented.clear();
            self.presented.extend(self.ranked.shown.iter().map(|&i| self.rows[i].kind));
            self.presented.dedup();
        }
    }
}

#[cfg(test)]
impl Search {
    pub(crate) fn typed(&self) -> &str {
        &self.field.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn owner_settings_vocabulary() {
        crate::settings::catalog::code_present(true);
        let mut rows = index::views();
        crate::settings::catalog::code_present(false);
        // Use a configured installation regardless of the environment of the test runner.
        if !crate::update::configured() {
            let (_, label, _, terms) = crate::settings::catalog::ROWS.iter().find(|r| r.0 == "updates").unwrap();
            let mut row = Row::new(Kind::Setting, label, "Settings", "#/settings?row=updates".into());
            row.terms.extend(terms.split('|').map(fold));
            row.setting("updates");
            rows.push(row);
        }
        let (mut first, mut top, mut total, mut negatives) = (0, 0, 0, 0);
        for line in include_str!("../tests/settings_queries.tsv").lines() {
            let (query, want) = line.split_once('\t').unwrap();
            let hits = rank::rank(&rows, &Query::parse(query), None);
            let targets: Vec<_> = hits.shown.iter().map(|&i| rows[i].target.as_str()).collect();
            if want == "-" {
                if targets.is_empty() {
                    negatives += 1;
                } else {
                    println!("unexpected {query} {targets:?}");
                }
                continue;
            }
            total += 1;
            let wanted = if want == "mods" { "#/settings?tab=mods".into() } else { format!("#/settings?row={want}") };
            let position = targets.iter().position(|v| *v == wanted);
            first += usize::from(position == Some(0));
            top += usize::from(position.is_some_and(|v| v < 3));
            if position != Some(0) {
                println!("miss {query} -> {want}: {:?}", &targets[..targets.len().min(3)]);
            }
        }
        println!("settings first {first}/{total}, top three {top}/{total}, negatives {negatives}/3");
        assert!(total == 64 && first >= 56 && top >= 60 && negatives == 3);
    }

    #[test]
    fn setting_words_allow_typos_and_reordering() {
        let rows = index::views();
        for (phrase, id) in [
            ("scheem colur", "theme"),
            ("theme colour", "theme"),
            ("biger txet", "zoom"),
            ("refersh oftn", "refresh"),
            ("hbu adress", "hub"),
            ("cahce wiep", "clear"),
            ("maintenance enabel", "mods"),
            ("commands spoken", "commands"),
            ("System font", "font"),
            ("10 s", "refresh"),
            ("neutrl", "background"),
        ] {
            let hits = rank::rank(&rows, &Query::parse(phrase), None);
            let target = hits.shown.first().map(|i| rows[*i].target.as_str()).unwrap_or_default();
            assert_eq!(target.split('=').next_back(), Some(id), "{phrase}");
        }
    }

    #[test]
    fn idle_palette_never_opens_an_invisible_result() {
        let mut search = Search::default();
        search.enter("");
        search.update(STATUS, 200, json!({"hosts":[{"id":"macbook","report":{}}]}));
        assert!(search.idle());
        assert!(matches!(search.input(Input::Enter).as_slice(), [Effect::Redraw]));
        assert!(!search.idle());
        assert_eq!(search.active, 0);
        search.input(Input::Up);
        assert_eq!(search.active, search.ranked.shown.len() - 1);
    }

    #[test]
    fn late_notes_keep_the_field_and_keyboard_choice_in_place() {
        let mut search = Search::default();
        search.enter("atlas");
        search.set_extras(vec![
            ("pin".into(), "first".into(), "Atlas board".into(), "Browser".into(), "https://atlas.example/".into()),
            ("pin".into(), "atlas2".into(), "Atlas team".into(), "Browser".into(), "https://team.example/".into()),
        ]);
        let mut canvas = Canvas::new();
        let window = Area { x: 0, y: 0, w: 390, h: 844 };
        canvas.start(390, 844, 1.);
        search.input(Input::Down);
        search.draw(&mut canvas, window);
        let targets = |s: &Search| {
            s.hits
                .iter()
                .filter_map(|(area, action)| match action {
                    Action::Query => Some(*area),
                    Action::Choose(i) if *i == s.active => Some(*area),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let before = targets(&search);
        assert_eq!(before.len(), 2);
        search.update("/api/notes/search?q=atlas", 200, json!([{"path":"Sky/Atlas.md"}]));
        search.draw(&mut canvas, window);
        assert_eq!(targets(&search), before);
        assert_eq!(search.current().unwrap().label, "Atlas team");
        let (filter, _) = search.hits.iter().find(|(_, a)| matches!(a, Action::Filter(Some(Kind::Pin)))).unwrap();
        search.click(filter.x + 1, filter.y + 1);
        assert_eq!(search.kind(), Some(Kind::Pin));
        assert_eq!(search.ranked.shown.len(), 2);
        search.draw(&mut canvas, window);
        let (clear, _) = search.hits.iter().find(|(_, a)| matches!(a, Action::Filter(None))).unwrap();
        search.click(clear.x + 1, clear.y + 1);
        assert_eq!(search.kind(), None);
    }

    #[test]
    fn cut_copies_the_selection_and_updates_results() {
        let mut s = Search::default();
        s.enter("");
        s.input(Input::Text("Мережа".into()));
        s.input(Input::Shortcut('a'));
        let effects = s.input(Input::Shortcut('x'));
        assert!(effects.iter().any(|e| matches!(e, Effect::Copy(text) if text == "Мережа")));
        assert!(s.field.text.is_empty() && s.query.text.is_empty());
    }

    #[test]
    fn indexed_rows_navigate_to_exact_targets() {
        let mut s = Search::default();
        s.enter("");
        s.set_extras(vec![("tab".into(), "t1".into(), "Metrics".into(), "Demo".into(), "#/browser?tab=t1".into())]);
        s.update(STATUS,200,json!({
            "hosts":[{"id":"demo","kind":"proxmox","report":{}},{"id":"ct101","kind":"linux","report":{}}],
            "guests":[{"id":"demo/lxc/101","host":"demo","name":"HomeAssistant","kind":"container","vmid":101,"status":"running"}],
            "storage":[{"host":"other","kind":"nfs","shared":true,"name":"photos","stale":true},{"host":"demo","kind":"nfs","shared":true,"name":"photos","status":"available"}],
            "agents":{"data":[{"name":"runner","pid":123},{"name":"runner","pid":124}]},
            "heartbeats":[{"kind":"ai","id":"task"}],
            "backups":{"hosts":[{"host":"demo"}],"heartbeats":[{"id":"offsite"}]},
            "alerts":[{"kind":"storage","subject":"demo:photos","message":"unavailable","severity":"critical"}],
        }));
        s.update(JOBS, 200, json!([{"id":42,"repo":"app","recipe":"check","state":"failed"}]));
        s.update(OPTIONS, 200, json!({"repos":[{"name":"app","recipes":["lint","check"]}]}));
        s.update(BOTS, 200, json!({"bots":[{"id":"id/1","name":"Café"}]}));
        for (q, route) in [
            ("ct101", "#/fleet?host=demo&guest=demo%2Flxc%2F101"),
            ("g:hmass running", "#/fleet?host=demo&guest=demo%2Flxc%2F101"),
            ("s:photos", "#/storage?pool=demo%2Fphotos"),
            ("al:photos", "#/storage?pool=demo%2Fphotos"),
            ("124", "#/agents?proc=runner"),
            ("session:task", "#/agents?session=ai%2Ftask"),
            ("b:offsite", "#/backups?reporter=offsite"),
            ("activity", "#/activity"),
            ("#42", "#/jobs?view=queue&job=42"),
            ("lint", "#/jobs?repo=app"),
            ("bot:café", "#/bots?bot=id%2F1"),
            ("tab:metrics", "#/browser?tab=t1"),
            ("go:forge", "#/jobs?view=queue"),
        ] {
            s.field = Editor::new(q.into());
            s.changed();
            assert_eq!(s.current().map(|r| r.target.as_str()), Some(route), "{q}");
        }
        for k in [Kind::Storage, Kind::Host, Kind::Agent] {
            assert_eq!(s.rows.iter().filter(|r| r.kind == k).count(), 1);
        }
    }

    #[test]
    fn remote_selection_tracks_the_query_and_keyboard_wraps() {
        let mut s = Search::default();
        s.enter("n: raid");
        s.input(Input::Text("s".into()));
        s.update("/api/notes/search?q=raid", 200, json!([{"path":"old.md"}]));
        assert!(s.current().is_none());
        s.update("/api/notes/search?q=raids", 200, json!([{"path":"other.md"},{"path":"a/b + c.md"}]));
        s.input(Input::Up);
        assert!(
            s.input(Input::Enter).iter().any(|e| matches!(e,Effect::Navigate(p) if p=="#/notes?path=a%2Fb+%2B+c.md"))
        );
        assert!(s.rows.is_empty());
    }
}
