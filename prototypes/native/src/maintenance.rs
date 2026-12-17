mod resume;
pub(crate) use resume::Saved;
mod art;
pub(crate) mod layout;
mod view;

use crate::paint::{Canvas, MINT, SUB};
use crate::ui::{Area, Effect, Input, Screen};
use layout::{Controls, RED, error, now, reauth, relative};
use serde::Deserialize;
use serde_json::{Value, json};

const POLICY: &str = "/api/maintenance/policy";
const HELD: &str = "/api/maintenance/quarantine";
const PREVIEW: &str = "/api/maintenance/plan";
const APPLY: &str = "/api/maintenance/apply";

#[derive(Clone, Copy, Eq, PartialEq)]
enum Kind {
    Cleanup,
    Update,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Self::Cleanup => "cleanup",
            Self::Update => "update",
        }
    }
}

#[derive(Deserialize)]
struct Plan {
    hash: String,
    expires_at: u64,
    #[serde(flatten)]
    changes: Changes,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Changes {
    Cleanup { files: usize, total_bytes: u64, sample: Vec<String> },
    Update { host: String, actions: Vec<Package> },
}

#[derive(Deserialize)]
struct Package {
    name: String,
    arch: String,
    from: String,
    to: String,
}

impl Plan {
    fn kind(&self) -> Kind {
        match self.changes {
            Changes::Cleanup { .. } => Kind::Cleanup,
            Changes::Update { .. } => Kind::Update,
        }
    }

    fn count(&self) -> usize {
        match &self.changes {
            Changes::Cleanup { files, .. } => *files,
            Changes::Update { actions, .. } => actions.len(),
        }
    }

    fn short(&self) -> &str {
        &self.hash[..self.hash.len().min(12)]
    }

    fn expiry(&self) -> String {
        if self.expires_at <= now() { "expired".into() } else { format!("expires {}", relative(self.expires_at)) }
    }

    fn valid(&self, expected: Kind) -> bool {
        self.kind() == expected
            && !self.hash.is_empty()
            && self.hash.is_ascii()
            && match &self.changes {
                Changes::Cleanup { files, sample, .. } => *files >= sample.len(),
                Changes::Update { host, .. } => !host.is_empty(),
            }
    }
}

#[derive(Deserialize, PartialEq, Clone, serde::Serialize)]
struct Entry {
    id: u64,
    root: String,
    rel_path: String,
    size: u64,
    moved_at: u64,
    state: String,
}

impl Entry {
    fn route(&self) -> String {
        format!("{HELD}/{}/restore", self.id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Preview(Kind),
    Consent,
    Apply,
    Discard,
    Restore(u64),
    Cancel,
    Confirm(u64),
}

#[derive(Default)]
pub struct Maintenance {
    received: u64,
    cached: bool,
    policy: Value,
    unconfigured: bool,
    loaded: bool,
    loading: bool,
    held: Vec<Entry>,
    history: usize,
    plan: Option<Plan>,
    result: Option<Value>,
    confirmed: bool,
    restoring: Option<Entry>,
    busy: Option<Action>,
    message: Option<(u32, String)>,
    load_error: Option<String>,
    controls: Controls<Action>,
}

impl Maintenance {
    fn blocked(&self, kind: Kind) -> Option<&'static str> {
        let role = self.policy["role"].as_str().unwrap_or("protected");
        match kind {
            Kind::Cleanup if !self.policy["clean"].is_object() => Some("Not configured"),
            Kind::Update if !self.policy["update"].is_object() => Some("Not configured"),
            _ if !matches!(role, "worker" | "hypervisor") => Some("Protected host"),
            Kind::Update if role != "worker" => Some("Blocked on hypervisors"),
            Kind::Update if self.policy["update"]["apt_supported"] != true => Some("Requires apt"),
            _ => None,
        }
    }

    fn actionable(&self, p: &Plan) -> bool {
        p.count() > 0 && p.expires_at > now() && self.blocked(p.kind()).is_none()
    }

    fn activate(&mut self, action: Action) -> Vec<Effect> {
        if self.cached || self.busy.is_some() {
            return vec![];
        }
        self.controls.reset();
        let (path, body, label) = match action {
            Action::Preview(kind) if self.blocked(kind).is_none() => {
                self.result = None;
                self.confirmed = false;
                self.restoring = None;
                (PREVIEW.to_owned(), json!({"kind":kind.key()}), format!("Building {} plan…", kind.key()))
            }
            Action::Consent => {
                self.restoring = None;
                self.controls.select(Action::Consent);
                self.confirmed = !self.confirmed && self.plan.as_ref().is_some_and(|p| self.actionable(p));
                return vec![Effect::Redraw];
            }
            Action::Apply if self.confirmed => {
                let Some(p) = self.plan.as_ref().filter(|p| self.actionable(p)) else { return vec![] };
                self.confirmed = false;
                (APPLY.to_owned(), json!({"hash":p.hash}), format!("Applying plan {}…", p.short()))
            }
            Action::Discard => {
                self.plan = None;
                self.confirmed = false;
                self.message = None;
                return vec![Effect::Redraw];
            }
            Action::Restore(id) if self.blocked(Kind::Cleanup).is_none() => {
                self.controls.select(Action::Cancel);
                self.restoring = self.held.iter().find(|e| e.id == id).cloned();
                self.confirmed = false;
                return vec![Effect::Redraw];
            }
            Action::Cancel => {
                self.restoring = None;
                return vec![Effect::Redraw];
            }
            Action::Confirm(id) if self.blocked(Kind::Cleanup).is_none() => {
                let Some(e) = self.restoring.take().filter(|e| e.id == id && self.held.contains(e)) else {
                    return vec![];
                };
                (e.route(), json!({}), format!("Restoring {}…", e.rel_path))
            }
            _ => return vec![],
        };
        self.busy = Some(action);
        self.message = Some((SUB, label));
        vec![Effect::Post(path, body)]
    }

    fn quarantine(&mut self) -> Vec<Effect> {
        self.loading = true;
        vec![Effect::Get(HELD.to_owned())]
    }
}

impl Screen for Maintenance {
    fn enter(&mut self, _: &str) -> Vec<Effect> {
        self.controls = Controls::default();
        self.confirmed = false;
        self.restoring = None;
        self.refresh()
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.loading || self.busy.is_some() {
            return vec![];
        }
        self.loading = true;
        vec![Effect::Get(POLICY.to_owned())]
    }

    fn update(&mut self, path: &str, status: u16, data: Value) -> Vec<Effect> {
        let success = (200..300).contains(&status);
        match path {
            POLICY => {
                self.loading = false;
                self.unconfigured = status == 404;
                if !success || !data.is_object() {
                    self.policy = Value::Null;
                    self.loaded = false;
                    self.confirmed = false;
                    self.restoring = None;
                    self.controls.reset();
                    self.load_error = (!self.unconfigured).then(|| error(status, &data));
                    return vec![];
                }
                if self.policy != data {
                    self.confirmed = false;
                    self.restoring = None;
                    self.controls.reset();
                }
                self.policy = data;
                self.load_error = None;
                return self.quarantine();
            }
            HELD => {
                self.loading = false;
                let entries = if success {
                    serde_json::from_value::<Vec<Entry>>(data).map_err(|_| "Invalid quarantine response.".to_owned())
                } else {
                    Err(error(status, &data))
                };
                match entries {
                    Ok(mut entries) => {
                        let count = entries.len();
                        entries.retain(|e| e.state == "quarantined");
                        entries.sort_by_key(|e| std::cmp::Reverse(e.moved_at));
                        self.history = count - entries.len();
                        if self.restoring.as_ref().is_some_and(|e| !entries.contains(e)) {
                            self.restoring = None;
                        }
                        self.held = entries;
                        self.cached = false;
                        self.received = crate::shell::header::now();
                        self.loaded = true;
                        self.load_error = None;
                    }
                    Err(message) => {
                        self.loaded = false;
                        self.restoring = None;
                        self.load_error = Some(format!("Quarantine unavailable. {message}"));
                    }
                }
                return vec![];
            }
            _ => {}
        }
        let Some(action) = self.busy else { return vec![] };
        let mut refresh = false;
        self.message = match action {
            Action::Preview(kind) if path == PREVIEW => {
                if success {
                    if let Ok(p) = serde_json::from_value::<Plan>(data)
                        && p.valid(kind)
                    {
                        self.plan = Some(p);
                        None
                    } else {
                        Some((RED, "Invalid maintenance preview.".into()))
                    }
                } else {
                    Some((RED, error(status, &data)))
                }
            }
            Action::Apply if path == APPLY => {
                // The token check precedes plan consumption, even on failed installs.
                if reauth(status, &data) {
                    Some((RED, error(status, &data)))
                } else {
                    refresh = self.plan.take().is_some_and(|p| p.kind() == Kind::Cleanup);
                    if success {
                        self.result = Some(data);
                        None
                    } else {
                        Some((RED, format!("{} Preview again before applying.", error(status, &data))))
                    }
                }
            }
            Action::Confirm(id) if path == format!("{HELD}/{id}/restore") => {
                refresh = true;
                if success {
                    let path = self.held.iter().find(|e| e.id == id).map_or("", |e| &e.rel_path);
                    let msg = format!("Restored {path}.");
                    self.held.retain(|e| e.id != id);
                    Some((MINT, msg))
                } else {
                    Some((RED, error(status, &data)))
                }
            }
            _ => return vec![],
        };
        self.busy = None;
        self.controls.reset();
        self.controls.input(Input::Home);
        if refresh { self.quarantine() } else { vec![] }
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        if matches!(event, Input::Hover(..)) {
            return vec![];
        }
        if matches!(event, Input::Escape | Input::Blur) {
            self.restoring = None;
            self.confirmed = false;
        }
        let key = match event {
            Input::Text(s) if s == " " => Input::Enter,
            _ => event,
        };
        if let Some(action) = self.controls.input(key) {
            return self.activate(action);
        }
        vec![Effect::Redraw]
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.controls.hit(x, y).is_some()
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if let Some(action) = self.controls.hit(x, y) {
            return self.activate(action);
        }
        self.controls.focus = None;
        vec![Effect::Redraw]
    }

    fn draw(&mut self, c: &mut Canvas, a: Area) {
        let mut controls = std::mem::take(&mut self.controls);
        self.paint(c, a, &mut controls);
        self.controls = controls;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_requires_current_consent_and_consumes_plan_after_proof() {
        let mut m = Maintenance::default();
        m.update(POLICY, 200, json!({"role":"worker","clean":{}}));
        m.update(HELD, 200, json!([]));
        m.activate(Action::Preview(Kind::Cleanup));
        m.update(
            PREVIEW,
            200,
            json!({"hash":"abcd","kind":"cleanup","files":10,"sample":["one"],"total_bytes":42,"expires_at":now()+300}),
        );
        assert!(m.activate(Action::Apply).is_empty());
        for status in [403, 409] {
            m.activate(Action::Consent);
            let out = m.activate(Action::Apply);
            assert!(matches!(out.as_slice(),[Effect::Post(path,body)] if path==APPLY && body==&json!({"hash":"abcd"})));
            assert!(m.activate(Action::Apply).is_empty());
            m.update(APPLY, status, json!({"error":"re-authentication required"}));
            assert!(!m.confirmed);
            assert_eq!(m.plan.is_some(), status == 403);
        }
    }

    #[test]
    fn cached_quarantine_cannot_start_a_restore() {
        let mut m = Maintenance::default();
        let policy = json!({"role":"worker","clean":{}});
        let entries = json!([{"id":4,"root":"/cache","rel_path":"file","size":1,"moved_at":1,"state":"quarantined"}]);
        m.update(POLICY, 200, policy.clone());
        m.update(HELD, 200, entries.clone());
        let mut c = Maintenance::default();
        c.restore(m.save());
        assert!(c.activate(Action::Restore(4)).is_empty());
        assert!(c.activate(Action::Preview(Kind::Cleanup)).is_empty());
        c.update(POLICY, 200, policy);
        assert!(c.activate(Action::Restore(4)).is_empty());
        c.update(HELD, 200, entries);
        c.activate(Action::Restore(4));
        assert!(matches!(c.activate(Action::Confirm(4)).as_slice(), [Effect::Post(..)]));
    }

    #[test]
    fn restore_requires_the_same_held_entry_and_permitted_role() {
        let mut m = Maintenance::default();
        let entry = json!({"id":4,"root":"/cache","rel_path":"file","size":1,"moved_at":1,"state":"quarantined"});
        m.update(POLICY, 200, json!({"role":"protected","clean":{},"update":{"apt_supported":true}}));
        m.update(HELD, 200, json!([entry]));
        assert!(m.activate(Action::Restore(4)).is_empty());
        m.update(POLICY, 200, json!({"role":"hypervisor","clean":{},"update":{"apt_supported":true}}));
        assert!(m.activate(Action::Preview(Kind::Update)).is_empty());
        m.activate(Action::Restore(4));
        assert!(m.restoring.is_some());
        m.update(HELD, 200, json!([]));
        assert!(m.activate(Action::Confirm(4)).is_empty());
    }
}
