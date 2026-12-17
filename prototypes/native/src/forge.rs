mod resume;
pub(crate) use resume::Saved;
mod graph;
mod model;
mod view;

use crate::paint::{Canvas, MINT, SUB, WARN};
use crate::ui::{Area, Effect, Input, Screen};
pub(crate) use model::Job;
use model::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Read,
    time::{Duration, Instant},
};

pub(crate) const OPTIONS: &str = "/api/jobs/options";
pub(crate) const LIST: &str = "/api/jobs?limit=100";
const JOBS: &str = "/api/jobs";
const BATCHES: &str = "/api/jobs/batches";
const STATUS: &str = "/api/status";
const ALL: &str = "#/jobs?view=queue";
const RED: u32 = 0xff9393;
const BLUE: u32 = 0x8ab8ff;

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Repos,
    Recipes,
    Workers,
    Machine,
    Job(i64),
    Batch(i64),
}

#[derive(Clone)]
enum Action {
    Workers(bool),
    Refresh,
    Navigate(String),
    Open(Dialog),
    Close,
    SelectRepo(String),
    Pick(String, String),
    Multiple,
    Toggle(String),
    Pin(String),
    Inspect(String),
    Queue,
    Stop(i64),
    Retry(i64),
}

#[derive(Default)]
pub struct Forge {
    cached: Option<u64>,
    pub(crate) workers: bool,
    opts: Options,
    jobs: Vec<Job>,
    fleet: Value,
    received: Option<Instant>,
    checked: Option<Instant>,
    snapshot_at: u64,
    options_at: Option<Instant>,
    options_error: Option<u16>,
    list_error: Option<u16>,
    partial: bool,
    refreshing: bool,
    options_after_list: bool,
    filter: String,
    select_filter: bool,
    run: Run,
    multiple: bool,
    // A lost response may still have created jobs. Only an explicit retry sends this key again.
    keys: HashMap<Run, String>,
    submitting: Option<Run>,
    cancelling: Option<i64>,
    feedback: Option<(String, u32)>,
    notice: Option<(String, u32)>,
    dialog: Option<Dialog>,
    detail: Option<Job>,
    inspected: String,
    batch: Option<Batch>,
    detail_error: bool,
    targets: Vec<(Area, Action)>,
    scroll: i32,
    max_scroll: i32,
    dialog_scroll: i32,
    dialog_max: i32,
    form_top: i32,
}

fn random_key() -> std::io::Result<String> {
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("native-{:032x}", u128::from_be_bytes(bytes)))
}

fn local_time(seconds: u64) -> Option<libc::tm> {
    let seconds = libc::time_t::try_from(seconds).ok()?;
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r initializes the caller's tm on success.
    unsafe {
        if libc::localtime_r(&seconds, tm.as_mut_ptr()).is_null() {
            return None;
        }
        Some(tm.assume_init())
    }
}

pub(crate) fn clock(seconds: u64) -> String {
    let Some(tm) = local_time(seconds) else { return "—".into() };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn filter_link(repo: &str) -> String {
    format!("#/jobs?repo={}", encode(repo))
}

impl Forge {
    fn busy(&self) -> bool {
        self.jobs.iter().any(Job::active)
            || self.batch.as_ref().is_some_and(|b| b.parts.iter().any(Job::active))
            || self.detail.as_ref().is_some_and(Job::active)
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        if self.disabled() {
            return None;
        }
        self.checked.map(|at| at + Duration::from_secs(1))
    }

    pub(crate) fn poll(&mut self) -> Vec<Effect> {
        // The shell only polls visible pages with no outstanding requests.
        let mut out = vec![];
        let busy = self.busy();
        // A detail lookup elsewhere can resolve an unknown outcome without
        // changing the newest id used by the idle probe.
        if busy || self.partial || self.list_error.is_some() || self.jobs.iter().any(|j| j.status() == State::Unknown) {
            out.push(Effect::Get(LIST.into()));
            if let Some(path) = self.detail_path() {
                out.push(Effect::Get(path));
            }
            // Don't queue a capacity request behind a slow list. The shell
            // rechecks visibility when it dispatches the follow-up.
            self.options_after_list = true;
        } else {
            let last = self.jobs.iter().map(|j| j.id).max().unwrap_or_default();
            out.push(Effect::Get(format!("{LIST}&idle_after={last}")));
        }
        out
    }

    fn job(&self, id: i64) -> Option<&Job> {
        self.detail
            .as_ref()
            .filter(|j| j.id == id)
            .or_else(|| self.batch.as_ref()?.parts.iter().find(|p| p.id == id))
            .or_else(|| self.jobs.iter().find(|j| j.id == id))
    }

    fn disabled(&self) -> bool {
        self.options_error == Some(404) || self.list_error == Some(404)
    }

    fn stale(&self) -> bool {
        self.options_error.is_some()
            || self.list_error.is_some()
            || [self.received, self.options_at].into_iter().any(|at| at.is_none_or(|t| t.elapsed().as_secs() > 45))
    }

    fn issue(&self) -> Option<String> {
        if self.run.repo.is_empty() {
            return Some("No repository is offered for web runs on this server.".into());
        }
        if self.multiple && !(2..=8).contains(&self.run.recipes.len()) {
            return Some("Choose 2–8 recipes.".into());
        }
        if self.stale() {
            return Some("Refresh jobs to check availability.".into());
        }
        self.opts.placement(&self.run)
    }

    fn sync_form(&mut self) {
        if self.submitting.is_some() {
            return;
        }
        if self.select_filter && !self.opts.recipes(&self.filter).is_empty() {
            self.run.select(&self.opts, &self.filter);
            self.multiple = false;
            self.run.recipes.truncate(1);
            self.select_filter = false;
        }
        if self.opts.recipes(&self.run.repo).is_empty() {
            let first = self.opts.repos.first().map_or("", |r| r.name.as_str());
            self.run.select(&self.opts, first);
            self.multiple = false;
        }
        let choices = self.opts.choices(&self.run.repo);
        if self.multiple && choices.len() >= 2 {
            self.run.recipes = if choices.len() == 2 {
                choices
            } else {
                choices.into_iter().filter(|n| self.run.recipes.contains(n)).collect()
            };
        } else {
            self.multiple = false;
            self.run.select(&self.opts, &self.run.repo.clone());
            self.run.recipes.truncate(1);
        }
        if self.opts.workers.is_none() {
            self.run.worker.clear();
        }
    }

    fn retryable(&self, j: &Job) -> bool {
        self.cached.is_none()
            && !self.stale()
            && self.submitting.is_none()
            && matches!(j.status(), State::Failed | State::Cancelled)
            && j.snapshot.is_some()
            && self.opts.recipes(&j.repo).contains(&j.recipe)
    }

    fn submit(&mut self) -> Vec<Effect> {
        self.submit_snapshot(None)
    }

    fn submit_snapshot(&mut self, expected_snapshot: Option<String>) -> Vec<Effect> {
        if self.cached.is_some() || self.submitting.is_some() || self.issue().is_some() || self.run.recipes.is_empty() {
            return vec![];
        }
        let run = Run { expected_snapshot, ..self.run.clone() };
        let key = match self.keys.get(&run) {
            Some(k) => k.clone(),
            None => {
                let Ok(k) = random_key() else {
                    self.feedback = Some(("Could not generate a submission key.".into(), RED));
                    return vec![Effect::Redraw];
                };
                self.keys.insert(run.clone(), k.clone());
                k
            }
        };
        self.submitting = Some(run.clone());
        self.feedback = Some(("Queueing…".into(), SUB));
        vec![Effect::Post(if self.multiple { BATCHES } else { JOBS }.into(), run.body(&key))]
    }

    fn merge(&mut self, parts: &[Job]) {
        self.jobs.retain(|j| !parts.iter().any(|p| p.id == j.id));
        self.jobs.splice(0..0, parts.iter().cloned());
    }

    fn submitted(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        let Some(run) = self.submitting.take() else {
            return vec![];
        };
        self.sync_form();
        let duplicate = body["duplicate"] == true;
        let result = match (path, status) {
            (BATCHES, 200 | 201) if run.recipes.len() > 1 => {
                serde_json::from_value::<Batch>(body.clone()).ok().filter(|b| b.matches(&run)).map(|b| {
                    self.merge(&b.parts);
                    let id = b.id;
                    let state = b.status();
                    self.batch = Some(b);
                    self.open(Some(Dialog::Batch(id)));
                    (run.recipes.join(" + "), state)
                })
            }
            (JOBS, 200 | 201) if run.recipes.len() == 1 => {
                serde_json::from_value::<Job>(body["job"].clone()).ok().filter(|j| run.matches(j)).map(|j| {
                    self.merge(std::slice::from_ref(&j));
                    (j.recipe.clone(), j.status())
                })
            }
            _ => None,
        };
        let Some((label, state)) = result else {
            let msg = if (400..500).contains(&status) {
                body["error"].as_str().unwrap_or("Submission rejected.")
            } else {
                "Submission unconfirmed. Check recent jobs. A retry uses the same key."
            };
            self.feedback = Some((msg.into(), RED));
            return vec![Effect::Redraw];
        };
        self.feedback = Some(if state == State::Unknown {
            (format!("{label} · Unconfirmed. Retry to check the same submission."), WARN)
        } else {
            self.keys.remove(&run);
            let prefix = if duplicate { "Already submitted · " } else { "" };
            (format!("{prefix}{label} · {}", state.label()), state.ink())
        });
        if !self.filter.is_empty() && self.filter != run.repo {
            return vec![Effect::Navigate(ALL.into())];
        }
        self.refresh()
    }

    fn cancelled(&mut self, status: u16, body: Value) -> Vec<Effect> {
        let Some(id) = self.cancelling.take() else {
            return vec![];
        };
        let next = serde_json::from_value::<Job>(body)
            .ok()
            .filter(|j| status == 200 && j.id == id && j.status() != State::Unknown);
        self.notice = Some(match next {
            Some(j) => {
                if let Some(row) = self.jobs.iter_mut().find(|r| r.id == id) {
                    *row = j.clone();
                }
                if j.state == State::Cancelled {
                    (format!("{} cancelled.", j.recipe), MINT)
                } else if j.active() && j.cancel_requested {
                    (format!("Asked the worker to stop {}.", j.recipe), SUB)
                } else {
                    (format!("Cancellation unconfirmed. {} is {}.", j.recipe, j.state.label().to_lowercase()), WARN)
                }
            }
            None => ("Cancellation unconfirmed. Check job status.".into(), RED),
        });
        self.refresh()
    }

    fn open(&mut self, dialog: Option<Dialog>) {
        self.dialog = dialog;
        self.dialog_scroll = 0;
        self.detail_error = false;
        self.targets.clear();
        if !matches!(dialog, Some(Dialog::Job(_))) {
            self.detail = None;
        }
        if !matches!(dialog, Some(Dialog::Batch(_))) {
            self.batch = None;
        }
    }

    fn detail_path(&self) -> Option<String> {
        match self.dialog? {
            Dialog::Job(id) => Some(format!("{JOBS}/{id}")),
            Dialog::Batch(id) => Some(format!("{BATCHES}/{id}")),
            _ => None,
        }
    }

    pub(crate) fn select_workers(&mut self, show: bool) {
        self.workers = show;
        self.scroll = 0;
    }

    fn activate(&mut self, action: Action) -> Vec<Effect> {
        use Action::*;
        match action {
            Workers(show) => self.select_workers(show),
            Navigate(url) => return vec![Effect::Navigate(url)],
            Refresh => {
                self.refreshing = true;
                return self.refresh();
            }
            Queue => return self.submit(),
            Retry(id) => {
                let Some(j) = self.job(id).filter(|j| self.retryable(j)).cloned() else { return vec![] };
                self.open(None);
                self.run = Run { repo: j.repo, recipes: vec![j.recipe], ..Run::default() };
                self.multiple = false;
                self.scroll = 0;
                self.feedback = None;
                if let Some(reason) = self.issue() {
                    self.feedback = Some((reason, WARN));
                } else {
                    return self.submit_snapshot(j.snapshot);
                }
            }
            Open(dialog) => {
                if let Dialog::Job(id) = dialog {
                    self.detail = self.job(id).cloned();
                }
                self.open(Some(dialog));
                if let Some(path) = self.detail_path() {
                    return vec![Effect::Get(path)];
                }
            }
            Close => self.open(None),
            Inspect(id) => {
                self.inspected = id;
                self.open(Some(Dialog::Machine));
            }
            Stop(id) => {
                if self.cached.is_some() || self.cancelling.is_some() || !self.job(id).is_some_and(Job::cancellable) {
                    return vec![];
                }
                self.open(None);
                self.cancelling = Some(id);
                self.notice = None;
                return vec![Effect::Post(format!("{JOBS}/{id}/cancel"), json!({}))];
            }
            _ if self.submitting.is_some() => return vec![],
            change => {
                self.feedback = None;
                self.open(None);
                match change {
                    SelectRepo(repo) => {
                        self.multiple = false;
                        self.run.select(&self.opts, &repo);
                        self.run.recipes.truncate(1);
                    }
                    Pick(repo, recipe) => {
                        if self.opts.recipes(&repo).contains(&recipe) {
                            self.run.repo = repo;
                            self.run.recipes = vec![recipe];
                            self.multiple = false;
                            self.workers = false;
                            self.scroll = self.form_top.min(self.max_scroll);
                        }
                    }
                    Pin(worker) => {
                        self.run.worker = worker;
                        self.workers = false;
                        self.scroll = self.form_top.min(self.max_scroll);
                    }
                    Multiple => {
                        self.multiple = true;
                        self.run.recipes = self.opts.choices(&self.run.repo).into_iter().take(2).collect();
                    }
                    Toggle(recipe) => {
                        if self.run.recipes.contains(&recipe) {
                            self.run.recipes.retain(|r| *r != recipe);
                        } else if self.run.recipes.len() < 8 {
                            self.run.recipes.push(recipe);
                        }
                        self.sync_form();
                    }
                    _ => unreachable!(),
                }
            }
        }
        vec![Effect::Redraw]
    }
}

impl Screen for Forge {
    fn popup_open(&self) -> bool {
        self.dialog.is_some()
    }

    fn enter(&mut self, raw: &str) -> Vec<Effect> {
        self.workers = query(raw, "tab") == "workers";
        self.refreshing = false;
        self.filter = query(raw, "repo");
        self.select_filter = !self.filter.is_empty();
        self.sync_form();
        self.scroll = 0;
        let id = query(raw, "job");
        let job = if id.len() <= 15 && id.bytes().all(|b| b.is_ascii_digit()) { id.parse().ok() } else { None };
        if job.is_some() || !self.filter.is_empty() || !matches!(self.dialog, Some(Dialog::Batch(_))) {
            self.open(job.map(Dialog::Job));
        }
        if let Some(id) = job {
            self.detail = self.jobs.iter().find(|j| j.id == id).cloned();
        }
        self.refresh()
    }

    fn refresh(&mut self) -> Vec<Effect> {
        self.options_after_list = false;
        let mut out = vec![Effect::Get(OPTIONS.into()), Effect::Get(LIST.into()), Effect::Get(STATUS.into())];
        if let Some(path) = self.detail_path() {
            out.push(Effect::Get(path));
        }
        out
    }

    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        let probe = path.starts_with("/api/jobs?limit=100&idle_after=");
        let path = if probe { LIST } else { path };
        let mut effects = vec![];
        match path {
            OPTIONS => {
                if let Ok(mut opts) = serde_json::from_value::<Options>(body)
                    && status == 200
                {
                    for r in &mut opts.repos {
                        let mut seen = std::collections::HashSet::new();
                        r.recipes.retain(|n| !n.is_empty() && seen.insert(n.clone()));
                    }
                    opts.repos.retain(|r| !r.name.is_empty() && !r.recipes.is_empty());
                    let unchanged = self.options_error.is_none() && !self.stale() && self.opts == opts;
                    self.opts = opts;
                    self.options_at = Some(Instant::now());
                    self.options_error = None;
                    self.sync_form();
                    if unchanged && self.cached.is_none() {
                        return vec![];
                    }
                } else {
                    self.options_error = Some(status);
                }
            }
            LIST => {
                let options = std::mem::take(&mut self.options_after_list);
                self.refreshing = false;
                self.checked = Some(Instant::now());
                if probe && status == 204 {
                    self.received = self.checked;
                    // Permissions and capacity have their own freshness limit. A
                    // blocked form should recover even without a new submission.
                    if self.options_error.is_some()
                        || self.options_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
                        || self.opts.placement(&self.run).is_some()
                    {
                        return vec![Effect::Get(OPTIONS.into())];
                    }
                    return vec![];
                }
                if let Ok(jobs) = serde_json::from_value::<Vec<Job>>(body)
                    && matches!(status, 200 | 206)
                {
                    if probe || options {
                        effects.push(Effect::Get(OPTIONS.into()));
                    }
                    if self.submitting.is_none() && !self.keys.contains_key(&self.run) {
                        self.feedback = None;
                    }
                    if self.cancelling.is_none() {
                        self.notice = None;
                    }
                    self.jobs = jobs;
                    self.received = self.checked;
                    self.snapshot_at = crate::shell::header::now();
                    self.list_error = None;
                    self.partial = status == 206;
                    if let Some(Dialog::Job(id)) = self.dialog {
                        if let Some(row) = self.jobs.iter().find(|j| j.id == id) {
                            let mut next = row.clone();
                            if let Some(prev) = self.detail.as_ref().filter(|prev| {
                                prev.id == id && prev.snapshot == row.snapshot && prev.state == row.state
                            }) {
                                next.log = prev.log.clone();
                            }
                            self.detail = Some(next);
                        } else if self.cached.is_some() || self.detail.is_some() {
                            self.open(None);
                        }
                    }
                } else {
                    self.list_error = Some(status);
                }
            }
            STATUS => self.fleet = if status == 200 { body } else { Value::Null },
            JOBS | BATCHES => return self.submitted(path, status, body),
            _ if self.cancelling.is_some_and(|id| path == format!("{JOBS}/{id}/cancel")) => {
                return self.cancelled(status, body);
            }
            _ if self.detail_path().as_deref() == Some(path) => {
                self.detail_error = true;
                match self.dialog {
                    Some(Dialog::Job(_)) if matches!(status, 404 | 410) => self.open(None),
                    Some(Dialog::Job(id)) if status == 200 => {
                        if let Ok(j) = serde_json::from_value::<Job>(body)
                            && j.id == id
                        {
                            if let Some(row) = self.jobs.iter_mut().find(|row| row.id == id) {
                                *row = j.clone();
                                row.log = None;
                            }
                            self.detail = Some(j);
                            self.detail_error = false;
                        }
                    }
                    Some(Dialog::Batch(id)) if status == 200 => {
                        if let Ok(b) = serde_json::from_value::<Batch>(body)
                            && b.id == id
                        {
                            self.batch = Some(b);
                            self.detail_error = false;
                        }
                    }
                    _ => {}
                }
            }
            _ => return vec![],
        }
        if matches!(path, OPTIONS | LIST) && status == 404 {
            self.open(None);
            self.workers = false;
            self.cached = None;
            self.jobs.clear();
            self.opts = Options::default();
            self.received = None;
            self.options_at = None;
        }
        if self.received.is_some()
            && self.options_at.is_some()
            && self.options_error.is_none()
            && self.list_error.is_none()
        {
            self.cached = None;
        }
        effects.push(Effect::Redraw);
        effects
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        let (offset, max) = if self.dialog.is_some() {
            (&mut self.dialog_scroll, self.dialog_max)
        } else {
            (&mut self.scroll, self.max_scroll)
        };
        let before = *offset;
        match event {
            Input::Escape if self.dialog.is_some() => {
                self.open(None);
                return vec![Effect::Redraw];
            }
            Input::Scroll(delta) => *offset = offset.saturating_add(delta).clamp(0, max),
            Input::Up => *offset = (*offset - 40).max(0),
            Input::Down => *offset = (*offset + 40).min(max),
            Input::Home => *offset = 0,
            Input::End => *offset = max,
            _ => return vec![],
        }
        if *offset == before { vec![] } else { vec![Effect::Redraw] }
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.targets.iter().any(|(a, _)| a.contains(x, y))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if let Some((_, action)) = self.targets.iter().rev().find(|(area, _)| area.contains(x, y)) {
            let mut effects = self.activate(action.clone());
            if effects.iter().any(|e| matches!(e, Effect::Get(_) | Effect::Post(..))) {
                effects.push(Effect::Redraw);
            }
            effects
        } else {
            vec![]
        }
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        self.render(c, area);
    }
}

#[cfg(test)]
mod tests;
