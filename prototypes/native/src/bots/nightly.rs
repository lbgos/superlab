use super::{Action as Tap, Memory, Note, Request, Scope, View};
use crate::bots::schedule::stamp;
use crate::{paint::*, ui::Effect};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dreams {
    enabled: bool,
    running: bool,
    next_run_at: Option<String>,
    model_selection: Option<Model>,
    fallback_model_selection: Option<Model>,
    last_run: Option<Last>,
    changes: Vec<Change>,
}

#[derive(Deserialize)]
struct Last {
    at: Option<String>,
    summary: String,
    errors: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    id: String,
    thread_id: Option<String>,
    at: Option<String>,
    op: String,
    before: Vec<Note>,
    after: Vec<Note>,
    reason: Option<String>,
    #[serde(default)]
    undone: bool,
}

#[derive(Deserialize)]
struct Run {
    at: Option<String>,
    model: Model,
    outcome: String,
    result: String,
}

#[derive(Deserialize)]
struct Model {
    model: String,
}

struct Choice {
    title: String,
    selection: Value,
}

#[derive(Default)]
pub(super) struct Nightly {
    dreams: Option<Dreams>,
    next_poll: Option<Instant>,
    models: Option<Vec<Choice>>,
    runs: Option<Vec<Run>>,
    show_runs: bool,
    history_collapsed: bool,
    pub(super) confirm: Option<String>,
}

#[derive(Clone)]
pub(super) enum Action {
    Toggle,
    Run,
    Models,
    Choose(Option<usize>),
    History,
    Undo(String),
    Cancel,
    Runs,
}

impl Nightly {
    pub(super) fn status(&self) -> String {
        match &self.dreams {
            None => String::new(),
            Some(d) if d.running => "Checking…".into(),
            Some(Dreams { last_run: Some(last), .. }) => stamp(&last.at),
            Some(d) if d.enabled => "On".into(),
            _ => "Off".into(),
        }
    }

    fn catalog(&mut self, body: &Value) {
        let mut models = vec![];
        for provider in body["providers"].as_array().into_iter().flatten() {
            if provider["enabled"] != true
                || provider
                    .get("supportedRuntimeModes")
                    .is_some_and(|m| !m.as_array().is_some_and(|m| m.iter().any(|v| v == "full-access")))
            {
                continue;
            }
            let Some(id) = provider["instanceId"].as_str() else { continue };
            let name = provider["displayName"].as_str().or(provider["driver"].as_str()).unwrap_or("");
            for model in provider["models"].as_array().into_iter().flatten() {
                let Some(slug) = model["slug"].as_str() else { continue };
                let title = format!("{} · {name}", model["name"].as_str().unwrap_or(slug));
                models.push(Choice { title, selection: json!({"instanceId":id,"model":slug}) });
            }
        }
        self.models = Some(models);
    }
}

impl Memory {
    pub(super) fn close_models(&mut self) -> Vec<Effect> {
        self.nightly.models = None;
        self.pending.retain(|(_, r)| *r != Request::Catalog);
        self.presence.close()
    }

    pub(super) fn load_models(&mut self) -> Vec<Effect> {
        if self.presence.client.is_empty() {
            self.error = Some("Models unavailable");
            return vec![];
        }
        self.nightly.models = None;
        vec![self.presence.ensure().unwrap_or_else(|| self.post(Request::Catalog, "serverConfig", json!({})))]
    }

    pub(super) fn poll_nightly(&mut self) -> Vec<Effect> {
        if self.draft.is_some()
            || self.confirm.is_some()
            || self.nightly.confirm.is_some()
            || self.nightly.next_poll.is_none_or(|t| t > Instant::now())
            || self.busy()
            || self.waiting(Request::Dreams)
        {
            return vec![];
        }
        self.nightly.next_poll = Some(Instant::now() + Duration::from_secs(3));
        vec![self.post(Request::Dreams, "dreams", json!({}))]
    }

    fn load_runs(&mut self) -> Vec<Effect> {
        let Scope::Bot(id) = &self.lists[0].scope else { return vec![] };
        let body = json!({"threadId":id});
        vec![self.post(Request::Runs, "editor", body)]
    }

    pub(super) fn nightly_reply(&mut self, request: Request, mut body: Value) -> Vec<Effect> {
        let state = &mut self.nightly;
        match request {
            Request::Dreams | Request::Change => {
                let Ok(d) = serde_json::from_value::<Dreams>(body) else {
                    self.error = Some("Nightly check unavailable");
                    return vec![];
                };
                let finished = state.dreams.as_ref().is_some_and(|old| old.running) && !d.running;
                state.next_poll = d.running.then(|| Instant::now() + Duration::from_secs(3));
                let running = d.running;
                state.dreams = Some(d);
                state.confirm = None;
                if finished || request == Request::Change {
                    state.runs = None;
                    let mut effects = if state.show_runs { self.load_runs() } else { vec![] };
                    self.confirm = None;
                    effects.extend(self.load_lists());
                    return effects;
                }
                if running {
                    return self.close_models();
                }
            }
            Request::Catalog => state.catalog(&body),
            Request::Runs => {
                let Some(bot) = body.get_mut("bot").filter(|b| b.is_object()) else {
                    self.error = Some("Runs unavailable");
                    return vec![];
                };
                if matches!(&self.lists[0].scope, Scope::Bot(id) if bot["threadId"]==*id) {
                    state.runs = if bot["dreams"].is_null() {
                        Some(vec![])
                    } else {
                        serde_json::from_value(bot["dreams"].take()).ok()
                    };
                }
                if state.runs.is_none() {
                    self.error = Some("Runs unavailable");
                }
            }
            _ => (),
        }
        vec![]
    }

    pub(super) fn nightly_action(&mut self, a: Action) -> Vec<Effect> {
        use Action::*;
        let loading = self.waiting(Request::Dreams);
        let state = &mut self.nightly;
        let confirm = state.confirm.take();
        let Some(d) = &state.dreams else { return vec![] };
        let (endpoint, body) = match a {
            History => {
                state.history_collapsed = !state.history_collapsed;
                return vec![];
            }
            Runs => {
                state.show_runs = !state.show_runs;
                if state.show_runs && state.runs.is_none() {
                    return self.load_runs();
                }
                return vec![];
            }
            Cancel => return self.close_models(),
            Models if self.presence.active() => return self.close_models(),
            _ if d.running || loading => return vec![],
            Toggle => ("setDreams", json!({"enabled":!d.enabled})),
            Run => ("dreamNow", json!({})),
            Models => return self.load_models(),
            Choose(index) => {
                let selection = if let Some(i) = index {
                    let Some(choice) = state.models.as_ref().and_then(|m| m.get(i)) else { return vec![] };
                    choice.selection.clone()
                } else {
                    Value::Null
                };
                ("setDreams", json!({"modelSelection":selection}))
            }
            Undo(id) => {
                if !d.changes.iter().any(|c| c.id == id && !c.undone) {
                    return vec![];
                }
                if confirm.as_ref() != Some(&id) {
                    state.confirm = Some(id);
                    return vec![];
                }
                ("undoDream", json!({"id":id}))
            }
        };
        let mut effects = self.close_models();
        effects.push(self.post(Request::Change, endpoint, body));
        effects
    }

    pub(super) fn paint_nightly(&self, v: &mut View) {
        use Action::*;
        use Tap::Nightly as N;
        let state = &self.nightly;
        let Some(d) = &state.dreams else {
            if self.waiting(Request::Dreams) {
                v.line("Loading…", DIM)
            } else {
                v.buttons(&[("Reload", MINT, Tap::Refresh)])
            }
            return;
        };
        if d.running {
            v.buttons(&[("Checking…", MINT, Tap::Refresh), ("Refresh", SUB, Tap::Refresh)]);
        } else {
            let toggle = if d.enabled { "Every night · On" } else { "Every night · Off" };
            v.buttons(&[(toggle, if d.enabled { MINT } else { SUB }, N(Toggle)), ("Run now", MINT, N(Run))]);
        }
        if d.enabled && d.next_run_at.is_some() {
            v.line(&format!("Next   {} local", stamp(&d.next_run_at)), SUB);
        }
        let model = d.model_selection.as_ref().or(d.fallback_model_selection.as_ref());
        let name = model.map_or("Default", |m| m.model.as_str());
        if !d.running {
            v.header("Model", name, self.presence.active(), N(Models));
            if self.presence.active() && state.models.is_none() {
                v.line("Loading…", DIM)
            }
            if let Some(models) = &state.models {
                v.buttons(&[("Use default", MINT, N(Choose(None))), ("Cancel", SUB, N(Cancel))]);
                if models.is_empty() {
                    v.line("No models", DIM)
                }
                for (i, m) in models.iter().enumerate() {
                    let a = v.row(ROW);
                    v.button(a, &m.title, WHITE, N(Choose(Some(i))));
                }
            }
        }
        v.rule();
        if let Some(last) = &d.last_run {
            v.line(&format!("Last check   {} local", stamp(&last.at)), SUB);
            v.paragraph(&last.summary, WHITE);
            if !last.errors.is_empty() {
                v.line(&format!("Failed checks   {}", last.errors.len()), WARN)
            }
            v.y += 6;
        } else {
            v.line("No previous check", DIM)
        }
        if matches!(&self.lists[0].scope, Scope::Bot(_)) {
            v.header(&format!("{} · Runs", self.lists[0].title), "", state.show_runs, N(Runs));
            if state.show_runs {
                if self.waiting(Request::Runs) {
                    v.line("Loading…", DIM)
                }
                if let Some(runs) = &state.runs {
                    if runs.is_empty() {
                        v.line("No runs", DIM)
                    }
                    for run in runs {
                        v.line(&format!("{} · {} · {}", stamp(&run.at), run.model.model, run.outcome), SUB);
                        if run.outcome != "failed" {
                            v.paragraph(&run.result, WHITE)
                        }
                    }
                }
            }
        }
        v.header("History", &d.changes.len().to_string(), !state.history_collapsed, N(History));
        if state.history_collapsed {
            return;
        }
        for change in &d.changes {
            v.rule();
            let owner = change.thread_id.as_ref().map_or("You", |id| {
                self.roster.iter().find(|b| b.id == *id).map_or("Removed bot", |b| b.name.as_str())
            });
            let op = match change.op.as_str() {
                "confirm" => "Kept",
                "rewrite" => "Corrected",
                "merge" => "Merged",
                "stale" => "Stale",
                "contradicted" => "Contradicted",
                "delete" => "Deleted",
                "expire" => "Expired",
                "add" => "Added",
                "pin" => "Pinned",
                "unpin" => "Unpinned",
                _ => "Changed",
            };
            v.line(&format!("{op} · {owner} · {}", stamp(&change.at)), SUB);
            for note in &change.before {
                v.paragraph(&format!("− {}", note.text), DIM)
            }
            for note in &change.after {
                v.paragraph(&format!("+ {}", note.text), WHITE)
            }
            if let Some(reason) = &change.reason {
                v.paragraph(reason, SUB)
            }
            if change.undone {
                v.line("Undone", DIM)
            } else if !d.running {
                let undo = N(Undo(change.id.clone()));
                if state.confirm.as_ref() == Some(&change.id) {
                    v.buttons(&[("Confirm undo", WARN, undo), ("Cancel", SUB, N(Cancel))]);
                } else {
                    v.buttons(&[("Undo", MINT, undo)])
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Destination;
    use super::*;
    use crate::ui::Screen;

    #[test]
    fn polling_is_single_flight_and_stops_on_completion() {
        let mut m = Memory::new(Destination::You, None);
        m.nightly_reply(Request::Dreams, json!({"enabled":true,"running":true,"changes":[]}));
        assert!(m.enter("poll").is_empty());
        m.nightly.next_poll = Some(Instant::now());
        let effects = m.enter("poll");
        let [Effect::Post(path, body)] = effects.as_slice() else { panic!("missing poll") };
        assert!(body == &json!({"endpoint":"dreams","body":{}}));
        m.nightly.next_poll = Some(Instant::now());
        assert!(m.enter("poll").is_empty());
        let effects = m.update(path, 200, json!({"v":1,"enabled":true,"running":false,"changes":[]}));
        assert!(effects.iter().any(|e| matches!(e,Effect::Post(_,b) if b["endpoint"]=="notes")));
        assert!(m.nightly.next_poll.is_none() && m.enter("poll").is_empty());
    }

    #[test]
    fn only_selectable_models_can_be_sent() {
        let mut m = Memory::new(Destination::You, None);
        m.nightly_reply(Request::Dreams, json!({"enabled":false,"running":false,"changes":[]}));
        m.nightly_reply(
            Request::Catalog,
            json!({"providers":[
                {"instanceId":"disabled","enabled":false,"models":[{"slug":"m"}]},
                {"instanceId":"limited","enabled":true,"supportedRuntimeModes":["read"],"models":[{"slug":"m"}]},
                {"instanceId":"p","enabled":true,"driver":"Test","models":[{"slug":"m","name":"Small"}]}
            ]}),
        );
        assert!(m.nightly_action(Action::Choose(Some(1))).is_empty());
        let effects = m.nightly_action(Action::Choose(Some(0)));
        assert!(
            matches!(effects.as_slice(),[Effect::Post(_,body)] if body==&json!({"endpoint":"setDreams","body":{"modelSelection":{"instanceId":"p","model":"m"}}}))
        );
    }
}
