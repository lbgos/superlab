use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn encode(s: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    utf8_percent_encode(s, SET).to_string()
}

pub fn query(raw: &str, key: &str) -> String {
    raw.trim_start_matches('?')
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().trim().to_owned())
        .unwrap_or_default()
}

#[derive(Default, Deserialize, serde::Serialize, PartialEq)]
pub struct Options {
    pub repos: Vec<Repo>,
    #[serde(default)]
    pub worker: String,
    pub workers: Option<Vec<Worker>>,
    #[serde(default)]
    pub batch_recipes: Vec<String>,
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
pub struct Repo {
    pub name: String,
    pub recipes: Vec<String>,
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
pub struct Worker {
    pub id: String,
    pub online: bool,
    pub active: Option<u64>,
    pub cpu_free: Option<f64>,
    pub ram_free_bytes: Option<u64>,
    #[serde(default)]
    pub recipes: Vec<Capability>,
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
pub struct Capability {
    pub repo: String,
    pub recipe: String,
    pub eligible: bool,
    pub reason: Option<String>,
}

impl Worker {
    pub fn issue(&self, repo: &str, recipe: &str) -> Option<&str> {
        if !self.online {
            return Some("Offline");
        }
        let route = self.recipes.iter().find(|r| r.repo == repo && r.recipe == recipe);
        match route {
            Some(c) if c.eligible => None,
            _ => Some(route.and_then(|c| c.reason.as_deref()).unwrap_or("Unsupported")),
        }
    }

    pub fn placement(&self, run: &Run) -> Option<String> {
        if !self.online {
            return Some("Offline".into());
        }
        run.recipes.iter().find_map(|n| self.issue(&run.repo, n).map(|reason| format!("{n} · {reason}")))
    }
}

impl Options {
    pub fn recipes(&self, repo: &str) -> &[String] {
        self.repos.iter().find(|r| r.name == repo).map_or(&[], |r| &r.recipes)
    }

    pub fn choices(&self, repo: &str) -> Vec<String> {
        let mut choices = vec![];
        if self.workers.is_some() {
            for n in &self.batch_recipes {
                if self.recipes(repo).contains(n) && !choices.contains(n) {
                    choices.push(n.clone());
                }
            }
        }
        choices
    }

    pub fn placement(&self, run: &Run) -> Option<String> {
        let pool = self.workers.as_ref()?;
        if !run.worker.is_empty() {
            return match pool.iter().find(|w| w.id == run.worker) {
                Some(w) => w.placement(run),
                None => Some(format!("{} is unavailable", run.worker)),
            };
        }
        run.recipes
            .iter()
            .find(|n| !pool.iter().any(|w| w.issue(&run.repo, n).is_none()))
            .map(|n| format!("No available worker for {n}"))
    }
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct Run {
    pub expected_snapshot: Option<String>,
    pub repo: String,
    pub recipes: Vec<String>,
    pub worker: String,
}

impl Run {
    pub fn matches(&self, job: &Job) -> bool {
        job.id > 0
            && job.repo == self.repo
            && self.recipes.contains(&job.recipe)
            && (self.worker.is_empty() || job.worker.as_deref() == Some(self.worker.as_str()))
    }

    pub fn body(&self, key: &str) -> Value {
        let mut body = json!({"repo":self.repo, "idempotency_key":key});
        if let Some(sha) = &self.expected_snapshot {
            body["expected_snapshot"] = json!(sha);
        }
        if self.recipes.len() > 1 {
            body["recipes"] = json!(self.recipes);
        } else {
            body["recipe"] = json!(self.recipes[0]);
        }
        if !self.worker.is_empty() && self.worker != "auto" {
            body["worker"] = json!(self.worker);
        }
        body
    }

    pub fn select(&mut self, opts: &Options, name: &str) {
        if self.repo != name {
            self.recipes.clear();
        }
        self.repo = name.into();
        let offered = opts.recipes(name);
        self.recipes.retain(|n| offered.contains(n));
        if self.recipes.is_empty() {
            self.recipes.extend(offered.first().cloned());
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Running,
    Queued,
    Succeeded,
    Partial,
    Failed,
    Cancelled,
    #[default]
    #[serde(other)]
    Unknown,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Queued => "Queued",
            Self::Succeeded => "Succeeded",
            Self::Partial => "Partial failure",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::Unknown => "Unconfirmed",
        }
    }
}

#[derive(Clone, Deserialize, serde::Serialize)]
pub struct Timing {
    pub queued_ms: u64,
    pub elapsed_ms: u64,
    pub updated_ago_ms: u64,
}

#[derive(Clone, Deserialize, serde::Serialize)]
pub struct ModelUsage {
    pub model: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl ModelUsage {
    pub fn tokens(&self) -> String {
        let count = |n: Option<u64>| n.map_or("—".into(), crate::local_models::number);
        format!("{} in · {} out", count(self.input_tokens), count(self.output_tokens))
    }
}

#[derive(Clone, Deserialize, serde::Serialize)]
pub struct Job {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_usage: Vec<ModelUsage>,
    pub id: i64,
    pub repo: String,
    pub recipe: String,
    #[serde(default)]
    pub state: State,
    pub dispatch_error: Option<String>,
    pub worker: Option<String>,
    pub batch_id: Option<i64>,
    #[serde(default)]
    pub cancel_requested: bool,
    pub attempts: Option<i64>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub origin: Option<String>,
    pub agent: Option<String>,
    pub started_ms: Option<u64>,
    pub timing: Option<Timing>,
    pub diagnostic: Option<String>,
    #[serde(skip_serializing)]
    pub log: Option<String>,
    pub snapshot: Option<String>,
    pub created_ms: Option<u64>,
    pub updated_ms: Option<u64>,
}

impl Job {
    pub fn elapsed(&self) -> Option<u64> {
        if self.status() == State::Unknown {
            return None;
        }
        if let Some(t) = &self.timing {
            return Some(if self.state == State::Queued { t.queued_ms } else { t.elapsed_ms });
        }
        // Older workers lack live measurements. Only the two worker-side
        // timestamps of a completed run can be compared safely.
        if self.active() {
            return None;
        }
        Some(self.updated_ms?.saturating_sub(self.started_ms?))
    }

    pub fn active(&self) -> bool {
        matches!(self.state, State::Queued | State::Running)
    }

    pub fn cancellable(&self) -> bool {
        self.active() && !self.cancel_requested
    }

    pub fn status(&self) -> State {
        if self.dispatch_error.as_deref().is_some_and(|e| !e.is_empty()) || self.state == State::Partial {
            State::Unknown
        } else {
            self.state
        }
    }

    pub fn label(&self) -> String {
        if self.status() == State::Unknown {
            return State::Unknown.label().into();
        }
        let word = if self.active() && self.cancel_requested { "Cancelling" } else { self.state.label() };
        match self.attempts {
            Some(n) if n > 1 => format!("{word} · try {n}"),
            _ => word.into(),
        }
    }

    pub fn requester(&self) -> String {
        self.agent.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| self.origin())
    }

    pub fn origin(&self) -> String {
        self.origin.as_deref().unwrap_or("—").to_uppercase()
    }
}

#[derive(Deserialize, serde::Serialize)]
pub struct Batch {
    pub id: i64,
    pub repo: String,
    pub snapshot: Option<String>,
    #[serde(default)]
    pub state: State,
    pub parts: Vec<Job>,
}

impl Batch {
    pub fn status(&self) -> State {
        if self.parts.len() < 2 || self.parts.iter().any(|p| p.status() == State::Unknown) {
            State::Unknown
        } else {
            self.state
        }
    }

    pub fn matches(&self, run: &Run) -> bool {
        self.id > 0
            && self.repo == run.repo
            && self.parts.len() == run.recipes.len()
            && self.parts.iter().enumerate().all(|(i, p)| {
                run.matches(p)
                    && p.batch_id.is_none_or(|id| id == self.id)
                    && !self.parts[..i].iter().any(|q| p.id == q.id)
                    && !self.parts[..i].iter().any(|q| p.recipe == q.recipe)
                    && self.snapshot.as_ref().zip(p.snapshot.as_ref()).is_none_or(|(a, b)| a == b)
            })
    }
}

pub struct Location {
    pub title: String,
    pub sub: String,
    pub warn: bool,
    pub href: Option<String>,
}

fn text<'a>(v: &'a Value, field: &str) -> &'a str {
    v[field].as_str().unwrap_or_default()
}

fn warning(host: &Value) -> Option<&'static str> {
    if !host["error"].is_null() {
        Some("Unreachable")
    } else if host["stale"] == true {
        Some("Stale")
    } else if host["report"].is_null() {
        Some("No data yet")
    } else {
        None
    }
}

// Match a Fleet host first. Only link to a nested guest when its identity is unique.
pub fn locate(status: &Value, worker: &str) -> Location {
    let hosts = status["hosts"].as_array().into_iter().flatten();
    let host = hosts.clone().find(|h| text(h, "id").eq_ignore_ascii_case(worker));
    let mut at = Location {
        title: worker.into(),
        sub: if worker == "local" {
            "This server"
        } else if status.is_null() {
            ""
        } else {
            "Not in fleet status"
        }
        .into(),
        warn: false,
        href: None,
    };
    if let Some(h) = host {
        at.sub = warning(h).unwrap_or_else(|| text(h, "kind")).into();
        at.warn = warning(h).is_some();
        at.href = Some(format!("#/fleet?host={}", encode(text(h, "id"))));
        if h["kind"] == "proxmox" {
            return at;
        }
    }
    let lower = worker.to_ascii_lowercase();
    let vm = [("vm", "vm"), ("ct", "container"), ("lxc", "container")].into_iter().find_map(|(prefix, kind)| {
        let tail = lower.strip_prefix(prefix)?;
        Some((kind, tail.strip_prefix('-').unwrap_or(tail).parse::<u64>().ok()?))
    });
    let guests = status["guests"].as_array().into_iter().flatten().filter(|g| {
        g["template"] != true
            && (host.is_none() || hosts.clone().any(|h| h["id"] == g["host"] && h["kind"] == "proxmox"))
    });
    let mut matched: Vec<_> = guests
        .clone()
        .filter(|g| {
            vm.is_some_and(|(kind, id)| {
                g["vmid"] == id && (g["kind"] == kind || kind == "container" && g["kind"] == "ct")
            })
        })
        .collect();
    if vm.is_none() || host.is_some() && matched.is_empty() {
        matched = guests.filter(|g| text(g, "name").eq_ignore_ascii_case(worker)).collect();
    }
    if let [g] = matched.as_slice() {
        let parent = text(g, "host");
        let kind = if g["kind"] == "container" { "CT".into() } else { text(g, "kind").to_uppercase() };
        let id = g["vmid"].as_u64().map_or(String::new(), |n| format!(" {n}"));
        if !text(g, "name").is_empty() {
            at.title = text(g, "name").into();
        }
        if !at.warn {
            let stale =
                g["stale"] == true || hosts.clone().find(|h| h["id"] == parent).is_none_or(|h| warning(h).is_some());
            let state = text(g, "status");
            at.warn = stale || state != "running";
            let note = if stale {
                format!("Last known {state} · ")
            } else if at.warn {
                format!("{state} · ")
            } else {
                String::new()
            };
            at.sub = format!("{note}{} · {kind}{id}", parent.to_uppercase());
        }
        at.href = Some(format!("#/fleet?host={}&guest={}", encode(parent), encode(text(g, "id"))));
    }
    at
}
