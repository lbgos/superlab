//! Remote values stay at their source. Only an acknowledged write changes the controls.
use super::{catalog::Group, t3_catalog};
use crate::engine::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Toggle,
    Text,
    Retention(&'static [(&'static str, &'static str)]),
    Secret,
    Status,
    Providers,
    Model,
    Favorite,
    Hidden,
    Choice(&'static [(&'static str, &'static str)]),
}

pub(super) struct Row {
    pub id: &'static str,
    pub label: &'static str,
    pub aliases: &'static str,
    pub group: Group,
    pub kind: Kind,
    pub key: &'static str,
}
pub(super) struct App {
    pub title: &'static str,
    pub rows: &'static [Row],
    pub groups: &'static [(Group, &'static str)],
    read: &'static str,
    write: &'static str,
}
pub(super) const CODE: App = App {
    title: "T3 Code settings",
    read: "server.getSettings",
    write: "server.updateSettings",
    rows: t3_catalog::ROWS,
    groups: t3_catalog::GROUPS,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    instance_id: String,
    model: String,
    label: String,
    favorite: bool,
    hidden: bool,
}
impl Model {
    fn key(&self) -> Value {
        json!({"instanceId":self.instance_id,"model":self.model})
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct Snapshot {
    pub values: Vec<Value>,
    pub providers: Vec<(String, bool, bool)>,
    models: Vec<Model>,
    rejected: bool,
}

fn value(s: &str) -> Value {
    match s {
        "null" => Value::Null,
        _ => s.parse::<u32>().map_or_else(|_| json!(s), Value::from),
    }
}
impl Snapshot {
    pub(super) fn available(&self, i: usize) -> bool {
        self.values.get(i).is_some_and(|v| v["unavailable"] != true)
    }

    pub(super) fn label(&self, i: usize) -> String {
        if !self.available(i) {
            return "Unavailable".into();
        }
        let v = &self.values[i];
        match CODE.rows[i].kind {
            Kind::Text => v.as_str().filter(|s| !s.is_empty()).unwrap_or("Default").into(),
            Kind::Secret => if v == true { "Set" } else { "Not set" }.into(),
            Kind::Providers => format!("{} providers", self.providers.len()),
            Kind::Favorite => self.models.iter().filter(|m| m.favorite).count().to_string(),
            Kind::Hidden => self.models.iter().filter(|m| m.hidden).count().to_string(),
            Kind::Model if v.is_null() => "Default".into(),
            Kind::Model => self
                .models
                .iter()
                .find(|m| m.key() == *v)
                .map_or_else(|| v["model"].as_str().unwrap_or("Unavailable").into(), |m| m.label.clone()),
            Kind::Choice(choices) | Kind::Retention(choices) => {
                choices.iter().find(|(s, _)| value(s) == *v).map_or_else(
                    || {
                        if let Some(n) = v.as_u64() { n.to_string() } else { "Custom".into() }
                    },
                    |(_, label)| (*label).into(),
                )
            }
            _ => match v {
                Value::Bool(true) => "On",
                Value::Bool(false) => "Off",
                Value::String(s) => match s.as_str() {
                    "approval-required" => "Approval required",
                    "auto-accept-edits" => "Accept edits",
                    "auto" => "Automatic",
                    "full-access" => "Full access",
                    _ => "Unavailable",
                },
                _ => "Unavailable",
            }
            .into(),
        }
    }
    pub(super) fn options(&self, i: usize) -> Vec<(String, bool)> {
        let row = &CODE.rows[i];
        let v = &self.values[i];
        match row.kind {
            Kind::Choice(items) | Kind::Retention(items) => {
                items.iter().map(|(s, label)| ((*label).into(), value(s) == *v)).collect()
            }
            Kind::Model | Kind::Favorite | Kind::Hidden => {
                let mut list: Vec<_> = self
                    .models
                    .iter()
                    .map(|m| {
                        (
                            m.label.clone(),
                            match row.kind {
                                Kind::Favorite => m.favorite,
                                Kind::Hidden => m.hidden,
                                _ => m.key() == *v,
                            },
                        )
                    })
                    .collect();
                if row.kind == Kind::Model && row.key != "textGenerationModelSelection" {
                    list.push(("Use default".into(), v.is_null()));
                }
                list
            }
            _ => vec![],
        }
    }
    fn change(&self, i: usize, index: usize) -> Option<Change> {
        let row = CODE.rows.get(i)?;
        if !self.available(i) {
            return None;
        }
        let current = self.values.get(i)?;
        let next = match row.kind {
            Kind::Toggle => json!(!current.as_bool()?),
            Kind::Choice(items) | Kind::Retention(items) => value(items.get(index)?.0),
            Kind::Model if index == self.models.len() && row.key != "textGenerationModelSelection" => Value::Null,
            Kind::Model => self.models.get(index)?.key(),
            Kind::Favorite | Kind::Hidden => {
                let m = self.models.get(index)?;
                let (method, key, on) = if row.kind == Kind::Favorite {
                    ("setModelFavorites", "favorite", !m.favorite)
                } else {
                    ("setModelsHidden", "hidden", !m.hidden)
                };
                let patch = json!({(method):[{"provider":m.instance_id,"model":m.model,(key):on}]});
                return Some(Change { i, expected: json!(on), model: Some(m.key()), patch });
            }
            _ => return None,
        };
        let patch = match row.key {
            "backgroundActivity.profile" => json!({"backgroundActivityProfile":next}),
            key => key.split('.').rev().fold(next.clone(), |v, k| json!({(k):v})),
        };
        Some(Change { i, expected: next, model: None, patch })
    }
}

struct Change {
    i: usize,
    expected: Value,
    model: Option<Value>,
    patch: Value,
}
impl Change {
    fn matches(&self, data: &Snapshot) -> bool {
        if !data.available(self.i) {
            return false;
        }
        if let Some(key) = &self.model {
            data.models.iter().find(|m| m.key() == *key).is_some_and(|m| {
                self.expected == if CODE.rows[self.i].kind == Kind::Favorite { m.favorite } else { m.hidden }
            })
        } else {
            data.values[self.i] == self.expected
        }
    }
}

pub(crate) struct Request {
    patch: Option<Value>,
    pub reply: mpsc::Sender<Snapshot>,
}
impl Request {
    pub fn script(&self, origin: &str) -> String {
        let keys: Vec<_> = CODE
            .rows
            .iter()
            .map(|r| {
                (
                    r.key,
                    match r.kind {
                        Kind::Providers => "providers",
                        Kind::Secret => "secret",
                        Kind::Model => "model",
                        Kind::Toggle => "toggle",
                        Kind::Text => "text",
                        Kind::Choice(_) | Kind::Retention(_) | Kind::Status => "scalar",
                        _ => "list",
                    },
                )
            })
            .collect();
        let tag = if self.patch.is_some() { CODE.write } else { CODE.read };
        let spec = json!({"origin":origin,"tag":tag,"keys":keys,"patch":self.patch});
        format!("({})({spec})", include_str!("code.js"))
    }
}

#[derive(Default)]
pub(crate) struct Section {
    origin: String,
    pending: Option<mpsc::Receiver<Snapshot>>,
    patch: Option<Change>,
    due: Option<Instant>,
    pub values: Option<Snapshot>,
    pub offline: bool,
    pub menu: Option<usize>,
}
impl Section {
    pub(super) fn set_text(&mut self, text: &str) -> Option<(&'static str, bool)> {
        let i = self.menu?;
        let row = CODE.rows.get(i)?;
        if row.kind != Kind::Text || self.offline || self.values.as_ref().is_some_and(|data| !data.available(i)) {
            return Some(("T3 Code unavailable", true));
        }
        if self.pending.is_some() || self.patch.is_some() {
            return Some(("Busy · try again", true));
        }
        if text.len() > 160 || text.contains("://") {
            return Some(("Invalid value", true));
        }
        self.patch = Some(Change { i, expected: json!(text), model: None, patch: json!({(row.key):text}) });
        self.menu = None;
        self.due = None;
        Some(("Saving…", false))
    }
    pub(super) fn change(&mut self, i: usize, option: Option<usize>) -> Option<(&'static str, bool)> {
        if option.is_none() && CODE.rows[i].kind != Kind::Toggle {
            self.menu = (self.menu != Some(i)).then_some(i);
            return None;
        }
        if self.pending.is_some() || self.patch.is_some() {
            return Some(("Busy · try again", true));
        }
        let change = self.values.as_ref()?.change(i, option.unwrap_or_default())?;
        self.patch = Some(change);
        self.menu = None;
        self.due = None;
        Some(("Saving…", false))
    }
    pub fn poll(
        &mut self,
        engine: &Engine,
        origin: &str,
        now: Instant,
        status: &mut Option<(&'static str, bool)>,
        redraw: &mut bool,
    ) -> Option<Instant> {
        if self.origin != origin {
            engine.close_settings();
            *self = Self { origin: origin.into(), ..Default::default() };
            *redraw = true;
        }
        if origin.is_empty() {
            return None;
        }
        if let Some(rx) = &self.pending {
            let mut rejected = false;
            let values = match rx.try_recv() {
                Ok(v) if v.values.len() == CODE.rows.len() => Some(v),
                Ok(v) if v.rejected => {
                    rejected = true;
                    None
                }
                Err(mpsc::TryRecvError::Empty) if self.due.is_some_and(|at| now < at) => return self.due,
                _ => None,
            };
            self.pending = None;
            self.offline = values.is_none() && !(rejected && self.patch.is_some());
            if let Some(change) = self.patch.take() {
                *status = Some(if values.as_ref().is_some_and(|v| change.matches(v)) {
                    ("Saved", false)
                } else if self.offline {
                    ("T3 Code unavailable", true)
                } else {
                    ("Change rejected", true)
                });
            }
            if values.is_some() {
                self.values = values;
            } else {
                engine.close_settings();
            }
            *redraw = true;
            self.due = Some(now + Duration::from_secs(if self.offline { 10 } else { 4 }));
        }
        if self.due.is_none_or(|due| now >= due) {
            let (reply, rx) = mpsc::channel();
            engine.settings(origin, Request { patch: self.patch.as_ref().map(|c| c.patch.clone()), reply });
            self.pending = Some(rx);
            self.due = Some(now + Duration::from_secs(6));
        }
        self.due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_settings_are_distinct_from_explicit_null_and_missing_models_keep_their_name() {
        let mut data = Snapshot { values: vec![json!({"unavailable":true}); CODE.rows.len()], ..Default::default() };
        for (i, row) in CODE.rows.iter().enumerate() {
            assert_eq!(data.label(i), "Unavailable", "{}", row.label);
            assert!(data.change(i, 0).is_none());
        }
        let index = |id| CODE.rows.iter().position(|r| r.id == id).unwrap();
        data.values[index("logs-keep")] = Value::Null;
        assert_eq!(data.label(index("logs-keep")), "Forever");
        data.values[index("default-model")] = json!({"model":"My model","instanceId":"gone"});
        assert_eq!(data.label(index("default-model")), "My model");
    }

    #[test]
    fn projection_and_mutations_use_only_registered_rows() {
        let rows = CODE.rows;
        let mut names = std::collections::HashSet::new();
        let data = Snapshot {
            values: rows.iter().map(|r| if r.kind == Kind::Toggle { json!(false) } else { Value::Null }).collect(),
            models: vec![Model {
                instance_id: "local".into(),
                model: "fixture".into(),
                label: "Local".into(),
                favorite: false,
                hidden: true,
            }],
            ..Default::default()
        };
        for (i, row) in rows.iter().enumerate() {
            assert!(names.insert(row.id));
            assert!(!crate::settings::catalog::ROWS.iter().any(|r| r.0 == row.id));
            if matches!(row.kind, Kind::Secret | Kind::Providers | Kind::Status) {
                assert!(data.change(i, 0).is_none());
            } else {
                let patch = if row.kind == Kind::Text {
                    let mut section = Section { menu: Some(i), ..Default::default() };
                    assert_eq!(section.set_text("sample"), Some(("Saving…", false)));
                    section.patch.unwrap().patch
                } else {
                    data.change(i, 0).unwrap().patch
                };
                let fields = patch.as_object().unwrap();
                assert_eq!(fields.len(), 1);
                assert!(!fields.contains_key("providerInstances") && !fields.contains_key("cloudSpeechCredentials"));
                let mut path = row.key.split('.');
                let key = match row.kind {
                    Kind::Hidden => "setModelsHidden",
                    Kind::Favorite => "setModelFavorites",
                    _ if row.key == "backgroundActivity.profile" => "backgroundActivityProfile",
                    _ => path.next().unwrap(),
                };
                assert!(fields.contains_key(key), "{}", row.id);
                if row.key.contains('.') && key != "backgroundActivityProfile" {
                    assert_eq!(fields[key].as_object().unwrap().len(), 1);
                }
            }
        }
        let change = |id: &str| data.change(rows.iter().position(|r| r.id == id).unwrap(), 0).unwrap().patch;
        assert_eq!(change("default-model"), json!({"defaultModelSelection":{"instanceId":"local","model":"fixture"}}));
        assert_eq!(
            change("favorite"),
            json!({"setModelFavorites":[{"provider":"local","model":"fixture","favorite":true}]})
        );
        assert_eq!(
            change("hidden"),
            json!({"setModelsHidden":[{"provider":"local","model":"fixture","hidden":false}]})
        );
        assert_eq!(change("logs-keep"), json!({"storageCleanup":{"logsAfterDays":null}}));
        assert_eq!(change("feedback"), json!({"agentFeedback":{"mode":"off"}}));
    }
}
