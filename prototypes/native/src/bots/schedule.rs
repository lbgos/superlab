use super::{
    Area, Bot, Bots, Editor, Effect, Input, Screen, Scroll, Value, bridge,
    chat::wrap,
    data,
    draw::{bar, label},
    panel::Destination,
};
use crate::paint::*;
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(super) fn panel(dest: Destination, bot: Option<&Bot>) -> Box<dyn Screen> {
    Box::new(Panel {
        bot: bot.map(|b| b.id.clone()).unwrap_or_default(),
        bridge: dest == Destination::Bridge,
        ..Default::default()
    })
}

fn local(t: i64) -> Option<libc::tm> {
    let mut out = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r fills the caller's buffer on success.
    unsafe { if libc::localtime_r(&t, out.as_mut_ptr()).is_null() { None } else { Some(out.assume_init()) } }
}

pub(super) fn local_clock(at: i64) -> String {
    local(at).map_or_else(|| data::clock(at), |tm| format!("{:02}:{:02}", tm.tm_hour, tm.tm_min))
}

pub(super) fn stamp(iso: &Option<String>) -> String {
    let Some(t) = data::time(iso) else { return "—".into() };
    local(t).map_or_else(|| "—".into(), |tm| data::stamp(t + tm.tm_gmtoff))
}

fn date_text(iso: &Option<String>) -> String {
    let Some(t) = data::time(iso).and_then(local) else { return String::new() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min)
}

fn date_input(s: &str, original: &Option<String>) -> Option<String> {
    if !s.is_empty() && original.is_some() && date_text(original) == s {
        return original.clone();
    }
    if s.len() != 16 || s.as_bytes()[10] != b' ' {
        return None;
    }
    let s_iso = s.replace(' ', "T");
    let wall = data::time(&Some(s_iso.clone()))?;
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: gmtime_r initializes a private tm, then mktime interprets its fields in the device zone.
    let at = unsafe {
        if libc::gmtime_r(&wall, tm.as_mut_ptr()).is_null() {
            return None;
        }
        let mut tm = tm.assume_init();
        tm.tm_isdst = -1;
        libc::mktime(&mut tm)
    };
    let zone = local(at)?.tm_gmtoff;
    let minutes = zone.unsigned_abs() / 60;
    let iso = format!("{s_iso}:00{}{:02}:{:02}", if zone < 0 { "-" } else { "+" }, minutes / 60, minutes % 60);
    // Reject normalized times in a daylight-saving gap.
    (date_text(&Some(iso.clone())) == s).then_some(iso)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEK: [usize; 7] = [1, 2, 3, 4, 5, 6, 0];

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
enum Rule {
    Once {
        run_at: String,
    },
    FixedTime {
        time_of_day: String,
        #[serde(default)]
        weekdays: Vec<usize>,
    },
    Interval {
        every_ms: u64,
    },
}

fn interval(ms: u64) -> (u64, &'static str) {
    for (div, unit) in [(86_400_000, "day"), (3_600_000, "hour"), (60_000, "min"), (1000, "sec")] {
        if ms.is_multiple_of(div) {
            return (ms / div, unit);
        }
    }
    (ms, "ms")
}

impl Rule {
    fn summary(&self, zone: &str) -> String {
        match self {
            Self::Once { run_at } => format!("Once · {}", stamp(&Some(run_at.clone()))),
            Self::Interval { every_ms } => {
                let (n, u) = interval(*every_ms);
                let suffix = if n != 1 && matches!(u, "day" | "hour") { "s" } else { "" };
                format!("Every {n} {u}{suffix}")
            }
            Self::FixedTime { time_of_day, weekdays } => {
                let days: Vec<_> = WEEK.into_iter().filter(|n| weekdays.contains(n)).map(|n| DAYS[n]).collect();
                let days = match days.as_slice() {
                    [] | [_, _, _, _, _, _, _] => "Daily".into(),
                    ["Mon", "Tue", "Wed", "Thu", "Fri"] => "Weekdays".into(),
                    ["Sat", "Sun"] => "Weekends".into(),
                    _ => days.join(", "),
                };
                format!("{days} · {time_of_day} {zone}").trim_end().into()
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    id: String,
    thread_id: String,
    title: String,
    prompt: String,
    enabled: bool,
    schedule: Rule,
    next_run_at: Option<String>,
    last_run_at: Option<String>,
    last_run_status: String,
    last_run_error: Option<String>,
    last_run_output: Option<String>,
    expires_at: Option<String>,
    blocked_by_policy: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wake {
    id: String,
    bot_thread_id: String,
    kind: String,
    status: String,
    paused_by: Option<String>,
    running: bool,
    last_run_at: Option<String>,
    last_outcome: Option<String>,
    last_output: Option<String>,
    last_error: Option<String>,
}

#[derive(Default)]
struct Schedule {
    zone: String,
    tasks: Vec<Task>,
    wakes: HashMap<String, Wake>,
}

impl Schedule {
    fn next(&self) -> Option<&Task> {
        self.tasks
            .iter()
            .filter(|t| t.enabled)
            .filter_map(|t| Some((data::time(&t.next_run_at)?, t)))
            .min_by_key(|(at, _)| *at)
            .map(|(_, t)| t)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Fixed,
    Interval,
    Once,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Field {
    Title,
    Prompt,
    Time,
    Expiry,
}

struct Form {
    id: Option<String>,
    enabled: bool,
    kind: Kind,
    days: [bool; 7],
    original_once: Option<String>,
    original_expiry: Option<String>,
    title: Editor,
    prompt: Editor,
    time: Editor,
    expiry: Editor,
    focus: Option<Field>,
}

impl Form {
    fn new(task: Option<&Task>) -> Self {
        let mut form = Self {
            id: task.map(|t| t.id.clone()),
            enabled: task.is_none_or(|t| t.enabled),
            kind: Kind::Fixed,
            days: [true; 7],
            original_once: None,
            original_expiry: task.and_then(|t| t.expires_at.clone()),
            title: Editor::new(task.map(|t| t.title.clone()).unwrap_or_default()),
            prompt: Editor::new(task.map(|t| t.prompt.clone()).unwrap_or_default()),
            time: Editor::new("09:00".into()),
            expiry: Editor::default(),
            focus: Some(Field::Title),
        };
        if let Some(t) = task {
            form.expiry = Editor::new(date_text(&t.expires_at));
            form.time = Editor::new(match &t.schedule {
                Rule::FixedTime { time_of_day, weekdays } => {
                    form.days = std::array::from_fn(|i| weekdays.is_empty() || weekdays.contains(&i));
                    time_of_day.clone()
                }
                Rule::Interval { every_ms } => {
                    form.kind = Kind::Interval;
                    if every_ms.is_multiple_of(60_000) {
                        (every_ms / 60_000).to_string()
                    } else {
                        format!("{every_ms}ms")
                    }
                }
                Rule::Once { run_at } => {
                    form.kind = Kind::Once;
                    form.original_once = Some(run_at.clone());
                    date_text(&form.original_once)
                }
            });
        }
        form
    }

    fn editor(&mut self, field: Field) -> &mut Editor {
        match field {
            Field::Title => &mut self.title,
            Field::Prompt => &mut self.prompt,
            Field::Time => &mut self.time,
            Field::Expiry => &mut self.expiry,
        }
    }

    fn body(&self, bot: &str) -> Result<Value, &'static str> {
        let title = self.title.text.trim();
        let prompt = self.prompt.text.trim();
        if title.is_empty() || prompt.is_empty() {
            return Err("Title and prompt required");
        }
        let time = self.time.text.trim();
        let schedule = match self.kind {
            Kind::Once => {
                json!({"type":"once","runAt":date_input(time,&self.original_once).ok_or("Invalid local date or time")?})
            }
            Kind::Interval => {
                let ms = if let Some(ms) = time.strip_suffix("ms") {
                    ms.parse::<u64>().ok()
                } else {
                    time.parse::<u64>().ok().and_then(|m| m.checked_mul(60_000))
                }
                .filter(|&n| (300_000..=9_007_199_254_740_991).contains(&n))
                .ok_or("Interval · at least 5 minutes")?;
                json!({"type":"interval","everyMs":ms})
            }
            Kind::Fixed => {
                let valid = time.split_once(':').is_some_and(|(h, m)| {
                    (1..=2).contains(&h.len())
                        && m.len() == 2
                        && h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit())
                        && h.parse::<u8>().is_ok_and(|v| v < 24)
                        && m.parse::<u8>().is_ok_and(|v| v < 60)
                });
                if !valid {
                    return Err("Time · HH:MM");
                }
                let mut rule = json!({"type":"fixed_time","timeOfDay":time});
                let days: Vec<_> = (0..7).filter(|&i| self.days[i]).collect();
                if days.is_empty() {
                    return Err("Select a weekday");
                }
                if days.len() != 7 {
                    rule["weekdays"] = json!(days)
                }
                rule
            }
        };
        let mut body = json!({"threadId":bot,"title":title,"prompt":prompt,"enabled":self.enabled,"schedule":schedule});
        if let Some(id) = &self.id {
            body["id"] = json!(id)
        }
        let end = self.expiry.text.trim();
        if end.is_empty() {
            if self.original_expiry.is_some() {
                body["expiresAt"] = Value::Null
            }
        } else {
            body["expiresAt"] = json!(date_input(end, &self.original_expiry).ok_or("Invalid expiry")?)
        }
        Ok(body)
    }
}

#[derive(Clone, PartialEq)]
pub(super) enum Tap {
    Group(&'static str),
    Edit(Option<String>),
    Cancel,
    Save,
    Field(Field),
    Kind(Kind),
    Day(usize),
    Post(&'static str, Value),
    Confirm(&'static str, Value),
    Retry,
}

pub(super) struct View<'a> {
    c: &'a mut Canvas,
    area: Area,
    y: i32,
    hits: &'a mut Vec<(Area, Tap)>,
    closed: &'a HashSet<&'static str>,
    confirm: Option<&'a Tap>,
    locked: bool,
}

impl View<'_> {
    fn next(&mut self, h: i32) -> Area {
        let a = Area { x: self.area.x + 12, y: self.y, w: self.area.w - 24, h };
        self.y += h;
        a
    }

    fn button(&mut self, a: Area, action: Tap) {
        if self.locked {
            return;
        }
        let top = a.y.max(self.area.y);
        let bottom = (a.y + a.h).min(self.area.y + self.area.h);
        if bottom <= top {
            return;
        }
        let hit = Area { y: top, h: bottom - top, ..a };
        self.c.control(hit, 4);
        self.hits.push((hit, action));
    }

    pub(super) fn line(&mut self, s: &str, ink: u32) {
        let a = self.next(21);
        if a.y + a.h <= self.area.y || a.y >= self.area.y + self.area.h {
            return;
        }
        label(self.c, a.x, a.y + 15, BODY, ink, s, a.w);
    }

    pub(super) fn text(&mut self, s: &str, ink: u32) {
        for range in wrap(self.c, s, self.area.w - 24, BODY) {
            self.line(&s[range], ink)
        }
    }

    pub(super) fn rule(&mut self) {
        let a = self.next(10);
        self.c.rect(a.x, a.y + 4, a.w, 1, EDGE);
    }

    pub(super) fn group(&mut self, title: &'static str, n: usize, add: bool) -> bool {
        let a = self.next(BAR);
        let open = !self.closed.contains(title);
        let w = a.w - if add { 56 } else { 0 };
        self.button(Area { w, ..a }, Tap::Group(title));
        self.c.icon(if open { Icon::Down } else { Icon::Right }, a.x + 6, a.y + 18, 14, SUB);
        label(self.c, a.x + 20, a.y + 23, 14, WHITE, &format!("{title} · {n}"), w - 20);
        if add {
            self.button(Area { x: a.x + w, w: 56, ..a }, Tap::Edit(None));
            self.c.text(a.x + w + 17, a.y + 23, BODY, MINT, "Add", 36);
        }
        open
    }

    pub(super) fn buttons(&mut self, actions: &[(&str, u32, Tap)]) {
        let a = self.next(32);
        let count = actions.len() as i32;
        for (i, (s, ink, action)) in actions.iter().enumerate() {
            let x = a.x + a.w * i as i32 / count;
            let w = a.x + a.w * (i as i32 + 1) / count - x;
            self.button(Area { x, w, ..a }, action.clone());
            let offset = ((w - self.c.measure(BODY, s)) / 2).max(0);
            label(self.c, x + offset, a.y + 21, BODY, if self.locked { DIM } else { *ink }, s, w);
        }
    }

    pub(super) fn confirming(&mut self, action: &Tap) -> bool {
        if self.confirm != Some(action) {
            return false;
        }
        let Tap::Confirm(ep, b) = action else { return false };
        let verb = match *ep {
            "taskDelete" => "Confirm delete",
            "bridgeDecide" if b["approve"] == true => "Confirm approval",
            "bridgeDecide" => "Confirm denial",
            "bridgeGrant" if b["access"].is_null() => "Revoke access",
            "bridgeGrant" if b["access"] == "read" => "Grant read",
            _ => "Grant operate",
        };
        self.buttons(&[(verb, WARN, Tap::Post(ep, b.clone())), ("Cancel", SUB, Tap::Cancel)]);
        true
    }

    fn field(&mut self, form: &mut Form, f: Field, name: &str, hint: &str) {
        let focused = form.focus == Some(f);
        self.line(name, if focused { MINT } else { SUB });
        let a = self.next(if f == Field::Prompt { 92 } else { 32 });
        self.button(a, Tap::Field(f));
        let editor = form.editor(f);
        if f == Field::Prompt {
            editor.body(self.c, Area { y: a.y + 4, h: 84, ..a }, focused);
        } else {
            editor.field(self.c, a, BODY, focused, hint);
        }
        self.c.rect(a.x, a.y + a.h - 1, a.w, 1, if focused { MINT } else { EDGE });
        self.y += 6;
    }

    fn form(&mut self, form: &mut Form, zone: &str) {
        self.field(form, Field::Title, "Title", "");
        self.field(form, Field::Prompt, "Prompt", "");
        self.buttons(
            &[(Kind::Fixed, "Fixed time"), (Kind::Interval, "Interval"), (Kind::Once, "Once")]
                .map(|(kind, s)| (s, if form.kind == kind { MINT } else { SUB }, Tap::Kind(kind))),
        );
        let date = "YYYY-MM-DD HH:MM";
        match form.kind {
            Kind::Fixed => {
                let name = if zone.is_empty() { "Time".into() } else { format!("Time · {zone}") };
                self.field(form, Field::Time, &name, "HH:MM");
                self.buttons(&WEEK.map(|i| (DAYS[i], if form.days[i] { MINT } else { DIM }, Tap::Day(i))));
            }
            Kind::Interval => self.field(form, Field::Time, "Every · minutes", "5 or more"),
            Kind::Once => self.field(form, Field::Time, "Run · local time", date),
        }
        self.field(form, Field::Expiry, "Expires · local time (optional)", date);
        self.buttons(&[
            (if form.id.is_some() { "Save" } else { "Create" }, MINT, Tap::Save),
            ("Cancel", SUB, Tap::Cancel),
        ]);
    }
}

impl Schedule {
    fn draw(&self, v: &mut View) {
        let next = self.next();
        if let Some(t) = next {
            v.line(&format!("Next wake · {} local", stamp(&t.next_run_at)), MINT);
        }
        if v.group("Schedules", self.tasks.len(), true) {
            for t in &self.tasks {
                let wake = self.wakes.get(&t.id);
                let paused = wake.and_then(|w| w.paused_by.as_deref());
                let blocked = t.blocked_by_policy.is_some() || paused.is_some_and(|p| p != "user");
                let done = wake.is_some_and(|w| w.status == "done");
                let running = t.last_run_status == "running" || wake.is_some_and(|w| w.running);
                let status = if running {
                    "Running"
                } else if done {
                    "Done"
                } else if blocked {
                    match paused {
                        Some("cap") => "Token cap",
                        Some("sign_in") => "Sign-in required",
                        _ => "Policy",
                    }
                } else if !t.enabled || wake.is_some_and(|w| w.status == "paused") {
                    "Paused"
                } else {
                    ""
                };
                let a = v.next(24);
                let width = v.c.measure(BODY, status);
                label(v.c, a.x, a.y + 17, 14, WHITE, &t.title, a.w - width - 6);
                v.c.text(a.x + a.w - width, a.y + 17, BODY, if running { MINT } else { WARN }, status, width + 1);
                v.text(&t.schedule.summary(&self.zone), SUB);
                if t.enabled && t.next_run_at.is_some() && !matches!(t.schedule, Rule::Once { .. }) {
                    v.line(
                        &format!("Next · {}", stamp(&t.next_run_at)),
                        if next.is_some_and(|n| n.id == t.id) { MINT } else { SUB },
                    );
                }
                if t.expires_at.is_some() {
                    v.line(&format!("Expires · {}", stamp(&t.expires_at)), SUB)
                }
                let delete = Tap::Confirm("taskDelete", json!({"threadId":t.thread_id,"id":t.id}));
                if !v.confirming(&delete) {
                    let mut actions = vec![("Edit", MINT, Tap::Edit(Some(t.id.clone())))];
                    if !blocked && !done {
                        actions.push((
                            if t.enabled { "Pause" } else { "Resume" },
                            SUB,
                            Tap::Post("taskSetEnabled", json!({"threadId":t.thread_id,"id":t.id,"enabled":!t.enabled})),
                        ));
                    }
                    if !running && !blocked {
                        actions.push((
                            "Run now",
                            MINT,
                            Tap::Post("taskRunNow", json!({"threadId":t.thread_id,"id":t.id})),
                        ));
                    }
                    actions.push(("Delete", WARN, delete));
                    v.buttons(&actions);
                }
                v.rule();
            }
        }
        let mut runs: Vec<_> = self
            .tasks
            .iter()
            .filter_map(|t| {
                let w = self.wakes.get(&t.id);
                let at = w.and_then(|w| w.last_run_at.as_ref()).or(t.last_run_at.as_ref());
                if at.is_none() && t.last_run_status == "never" && !w.is_some_and(|w| w.running) {
                    return None;
                }
                Some((t, w, at.cloned()))
            })
            .collect();
        runs.sort_by_key(|(_, _, at)| std::cmp::Reverse(data::time(at)));
        if v.group("Last wakes", runs.len(), false) {
            for (t, w, at) in runs {
                let outcome = if t.last_run_status == "running" || w.is_some_and(|w| w.running) {
                    "running"
                } else {
                    w.and_then(|w| w.last_outcome.as_deref()).unwrap_or(&t.last_run_status)
                };
                v.line(&t.title, WHITE);
                let failed = matches!(outcome, "failed" | "missed");
                v.line(&format!("{} · {outcome}", stamp(&at)), if failed { WARN } else { SUB });
                let result = if failed {
                    w.and_then(|w| w.last_error.as_ref()).or(t.last_run_error.as_ref())
                } else {
                    w.and_then(|w| w.last_output.as_ref()).or(t.last_run_output.as_ref())
                };
                if let Some(s) = result.filter(|_| outcome != "running") {
                    v.text(s, SUB)
                }
                v.rule();
            }
        }
    }
}

#[derive(Default)]
struct Panel {
    bot: String,
    bridge: bool,
    state: Option<bridge::State>,
    schedule: Schedule,
    loaded: bool,
    closed: HashSet<&'static str>,
    scroll: Scroll,
    hits: Vec<(Area, Tap)>,
    form: Option<Form>,
    confirm: Option<Tap>,
    pending: HashMap<String, &'static str>,
    writing: bool,
    reloading: bool,
    read_error: Option<&'static str>,
    notice: Option<&'static str>,
}

impl Panel {
    fn request(&mut self, endpoint: &'static str, body: Value) -> Effect {
        let path = Bots::tagged("/api/bots/native/call");
        self.pending.insert(path.clone(), endpoint);
        Effect::Post(path, json!({"endpoint":endpoint,"body":body}))
    }

    fn load(&mut self) -> Vec<Effect> {
        self.read_error = None;
        if self.bridge {
            vec![self.request("bridgeState", json!({}))]
        } else {
            vec![
                self.request("scheduledTasks", json!({"threadId":self.bot})),
                self.request("wakes", json!({"threadId":self.bot})),
            ]
        }
    }

    fn receive(&mut self, ep: &str, mut body: Value) -> Option<()> {
        match ep {
            "scheduledTasks" => {
                let mut tasks: Vec<Task> = serde_json::from_value(body["tasks"].take()).ok()?;
                tasks.retain(|t| t.thread_id == self.bot && !t.id.is_empty());
                self.schedule.tasks = tasks;
                self.schedule.zone = body["timeZone"].as_str().unwrap_or_default().into();
                self.loaded = true;
            }
            "wakes" => {
                let wakes: Vec<Wake> = serde_json::from_value(body["automations"].take()).ok()?;
                self.schedule.wakes = wakes
                    .into_iter()
                    .filter(|w| w.bot_thread_id == self.bot && w.kind == "schedule")
                    .filter_map(|w| Some((w.id.strip_prefix("task:")?.to_owned(), w)))
                    .collect();
            }
            "bridgeState" => {
                self.state = Some(bridge::State::parse(body, &self.bot)?);
                self.loaded = true;
            }
            _ => return None,
        }
        Some(())
    }

    fn activate(&mut self, tap: Tap, x: i32, y: i32) -> Vec<Effect> {
        self.hits.clear();
        self.notice = None;
        self.confirm = None;
        match tap {
            Tap::Retry => return self.refresh(),
            Tap::Group(key) => {
                if !self.closed.remove(key) {
                    self.closed.insert(key);
                }
            }
            Tap::Edit(id) => {
                let t = if let Some(id) = id {
                    let Some(t) = self.schedule.tasks.iter().find(|t| t.id == id) else { return vec![] };
                    Some(t)
                } else {
                    None
                };
                self.form = Some(Form::new(t));
                self.scroll.y = 0;
            }
            Tap::Cancel => {
                if self.form.take().is_some() {
                    self.scroll.y = 0
                }
            }
            Tap::Field(field) => {
                if let Some(form) = &mut self.form {
                    form.editor(field).click(x, y);
                    form.focus = Some(field);
                }
            }
            Tap::Day(day) => {
                if let Some(form) = &mut self.form {
                    form.days[day] = !form.days[day]
                }
            }
            Tap::Kind(kind) => {
                if let Some(form) = &mut self.form
                    && form.kind != kind
                {
                    form.kind = kind;
                    form.time = Editor::new(
                        match kind {
                            Kind::Fixed => "09:00",
                            Kind::Interval => "60",
                            Kind::Once => "",
                        }
                        .into(),
                    );
                    form.focus = Some(Field::Time);
                }
            }
            Tap::Save => {
                if let Some(form) = &self.form {
                    match form.body(&self.bot) {
                        Ok(body) => return self.activate(Tap::Post("taskUpsert", body), x, y),
                        Err(error) => {
                            self.notice = Some(error);
                            self.scroll.y = 0
                        }
                    }
                }
            }
            Tap::Confirm(..) => {
                // A late poll must not replace the proposal or task under a confirmation.
                self.pending.clear();
                self.confirm = Some(tap);
            }
            Tap::Post(ep, b) => {
                self.pending.clear();
                self.writing = true;
                if let Some(form) = &mut self.form {
                    form.focus = None
                }
                return vec![Effect::Focus(false), self.request(ep, b), Effect::Redraw];
            }
        }
        vec![Effect::Focus(self.form.as_ref().is_some_and(|f| f.focus.is_some())), Effect::Redraw]
    }
}

impl Screen for Panel {
    fn enter(&mut self, _: &str) -> Vec<Effect> {
        self.refresh()
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.bot.is_empty() || !self.pending.is_empty() || self.form.is_some() || self.confirm.is_some() {
            return vec![];
        }
        self.load()
    }

    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        let Some(ep) = self.pending.remove(path) else { return vec![] };
        let ok = status == 200 && body["v"] == 1;
        self.hits.clear();
        if self.writing {
            self.writing = false;
            self.reloading = true;
            self.scroll.y = 0;
            let success = ok
                && if ep == "bridgeDecide" {
                    matches!(body["request"]["status"].as_str(), Some("approved" | "denied" | "failed"))
                } else {
                    body["ok"] == true
                };
            if success {
                self.form = None;
                self.notice = (body["request"]["status"] == "failed").then_some("Run failed");
            } else {
                self.notice = Some(match status {
                    400 => "Invalid input",
                    403 | 409 => "Change refused",
                    _ => "Change unconfirmed",
                });
            }
            let mut effects = self.load();
            effects.push(Effect::Redraw);
            return effects;
        }
        if self.pending.is_empty() {
            self.reloading = false;
        }
        if !ok || self.receive(ep, body).is_none() {
            self.read_error = Some(match ep {
                "wakes" => "Wakes unavailable",
                "bridgeState" => "Bridge unavailable",
                _ => "Schedules unavailable",
            });
        }
        vec![Effect::Redraw]
    }

    fn before_caret(&self) -> Option<char> {
        let f = self.form.as_ref()?;
        match f.focus? {
            Field::Title => &f.title,
            Field::Prompt => &f.prompt,
            Field::Time => &f.time,
            Field::Expiry => &f.expiry,
        }
        .before_caret()
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        if let Input::Scroll(delta) = event {
            self.scroll.shift(delta);
            return vec![Effect::Redraw];
        }
        let Some(form) = &mut self.form else { return vec![] };
        if matches!(event, Input::Blur) {
            form.focus = None;
            return vec![Effect::Redraw];
        }
        if !self.writing
            && (matches!(event, Input::Tab | Input::BackTab)
                || matches!(event, Input::Enter) && form.focus.is_some_and(|f| f != Field::Prompt))
        {
            let fields = [Field::Title, Field::Prompt, Field::Time, Field::Expiry];
            form.focus = super::tab_target(&fields, form.focus, matches!(event, Input::BackTab));
            return vec![Effect::Focus(true), Effect::Redraw];
        }
        let Some(field) = form.focus else { return vec![] };
        form.editor(field).input(event, field == Field::Prompt, true).1
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hits.iter().any(|(a, _)| a.contains(x, y))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if let Some((_, tap)) = self.hits.iter().find(|(a, _)| a.contains(x, y)) {
            return self.activate(tap.clone(), x, y);
        }
        if let Some(form) = &mut self.form {
            form.focus = None
        }
        vec![Effect::Focus(false), Effect::Redraw]
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        c.set_clip(Some(area));
        loop {
            self.hits.clear();
            c.rect(area.x + 1, area.y, area.w - 1, area.h, PANEL);
            let top = area.y - self.scroll.y;
            let mut v = View {
                c,
                area,
                y: top + 6,
                hits: &mut self.hits,
                closed: &self.closed,
                confirm: self.confirm.as_ref(),
                locked: self.writing || self.reloading,
            };
            if self.writing || self.reloading {
                v.line(if self.writing { "Saving…" } else { "Refreshing…" }, SUB)
            }
            if let Some(error) = self.notice {
                v.line(error, WARN)
            }
            if let Some(form) = &mut self.form {
                v.form(form, &self.schedule.zone)
            } else {
                if let Some(error) = self.read_error {
                    v.buttons(&[(error, WARN, Tap::Retry), ("Retry", MINT, Tap::Retry)]);
                }
                if !self.loaded {
                    if self.read_error.is_none() {
                        v.line("Loading…", SUB)
                    }
                } else if let Some(state) = &self.state {
                    state.draw(&mut v, &self.bot)
                } else {
                    self.schedule.draw(&mut v)
                }
            }
            self.scroll.fit(v.y - top + 8, area.h);
            if top == area.y - self.scroll.y {
                break;
            }
        }
        bar(c, area, &self.scroll);
        c.set_clip(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_use_device_time_and_keep_seconds_on_untouched_edits() {
        let at = Some("2026-12-31T23:45:32.123-04:00".into());
        let utc = Some("2027-01-01T03:45:32Z".into());
        assert_eq!(stamp(&at), stamp(&utc));
        let s = date_text(&at);
        assert_eq!(date_input(&s, &at), at);
        assert_eq!(date_text(&date_input(&s, &None)), s);
        assert!(date_input("2026-02-29 09:30", &None).is_none());
        assert!(date_input("2026-03-01 24:00", &None).is_none());
        assert_eq!(stamp(&None), "—");
        if std::env::var("TZ").as_deref() == Ok("Europe/Kyiv") {
            assert_eq!(stamp(&at), "Jan 1, 5:45");
            assert_eq!(stamp(&Some("2026-07-01T21:15:00Z".into())), "Jul 2, 0:15");
            assert!(date_input("2026-03-29 03:15", &None).is_none());
        }
    }

    #[test]
    fn recurrence_keeps_wall_time_in_scheduler_zone_and_sunday_zero() {
        let fixed = |weekdays| Rule::FixedTime { time_of_day: "09:30".into(), weekdays }.summary("Europe/Kyiv");
        assert_eq!(fixed(vec![]), "Daily · 09:30 Europe/Kyiv");
        assert_eq!(fixed(vec![5, 2, 1, 4, 3]), "Weekdays · 09:30 Europe/Kyiv");
        assert_eq!(fixed(vec![0, 6]), "Weekends · 09:30 Europe/Kyiv");
        assert_eq!(fixed(vec![0, 4, 1]), "Mon, Thu, Sun · 09:30 Europe/Kyiv");
        for (ms, label) in [
            (300_000, "5 min"),
            (5_400_000, "90 min"),
            (3_600_000, "1 hour"),
            (172_800_000, "2 days"),
            (306_000, "306 sec"),
        ] {
            assert_eq!(Rule::Interval { every_ms: ms }.summary(""), format!("Every {label}"))
        }
    }

    fn task(id: &str, bot: &str, at: &str, enabled: bool) -> Value {
        json!({"id":id,"threadId":bot,"nextRunAt":at,"title":"Test","prompt":"Check","enabled":enabled,
        "lastRunStatus":"never","schedule":{"type":"interval","everyMs":300001}})
    }

    #[test]
    fn next_wake_compares_instants_and_ignores_paused_and_other_bots() {
        let mut p = Panel { bot: "t".into(), ..Default::default() };
        p.receive(
            "scheduledTasks",
            json!({"tasks":[
                task("foreign","x","2026-01-01T01:00Z",true),
                task("paused","t","2026-01-01T02:00Z",false),
                task("later","t","2026-01-01T06:00Z",true),
                task("first","t","2026-01-01T07:00+02:00",true)
            ]}),
        )
        .unwrap();
        assert_eq!(p.schedule.tasks.len(), 3);
        assert!(p.schedule.next().unwrap().id == "first");
        let mut f = Form::new(Some(&p.schedule.tasks[0]));
        assert!(
            f.body("t").unwrap()
                == json!({"id":"paused","threadId":"t","title":"Test","prompt":"Check","enabled":false,"schedule":{"type":"interval","everyMs":300001}})
        );
        f.time = Editor::new("4".into());
        assert!(f.body("t").is_err());
        f.time = Editor::new("5".into());
        assert!(f.body("t").unwrap()["schedule"]["everyMs"] == 300_000);
        f.kind = Kind::Fixed;
        f.time = Editor::new("08:00".into());
        f.days = [false; 7];
        assert!(f.body("t").is_err());
        f.days[0] = true;
        assert!(f.body("t").unwrap()["schedule"]["weekdays"] == json!([0]));
    }

    #[test]
    fn tab_moves_both_ways_through_the_schedule_prompt() {
        let mut p = Panel { form: Some(Form::new(None)), ..Default::default() };
        p.input(Input::Tab);
        p.input(Input::Text("Check".into()));
        p.input(Input::Tab);
        let form = p.form.as_ref().unwrap();
        assert!(form.focus == Some(Field::Time) && form.prompt.text == "Check");
        p.input(Input::BackTab);
        assert!(p.form.unwrap().focus == Some(Field::Prompt));
    }

    #[test]
    fn confirmation_has_no_write_until_clicked_and_refresh_drops_old_reads() {
        let mut p = Panel { bot: "t".into(), ..Default::default() };
        p.enter("");
        let old = p.pending.keys().next().unwrap().clone();
        let b = json!({"id":"one","threadId":"t"});
        let confirm = Tap::Confirm("taskDelete", b.clone());
        assert!(!p.activate(confirm.clone(), 0, 0).iter().any(|e| matches!(e, Effect::Post(..))));
        assert!(p.refresh().is_empty());
        p.activate(Tap::Cancel, 0, 0);
        assert!(p.confirm.is_none());
        p.activate(confirm, 0, 0);
        let effects = p.activate(Tap::Post("taskDelete", b), 0, 0);
        let path = effects.iter().find_map(|e| if let Effect::Post(path, _) = e { Some(path) } else { None }).unwrap();
        assert!(p.update(&old, 200, json!({"v":1,"tasks":[]})).is_empty());
        assert!(!p.loaded);
        let reload = p.update(path, 502, json!({"error":"unreachable"}));
        assert!(p.notice.is_some());
        assert_eq!(reload.iter().filter(|e|matches!(e,Effect::Post(_,body) if body["endpoint"]=="scheduledTasks" || body["endpoint"]=="wakes")).count(),2);
        assert!(p.refresh().is_empty());
    }
}
