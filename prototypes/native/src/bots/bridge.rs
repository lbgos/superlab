use super::schedule::{Tap, View, stamp};
use crate::paint::{MINT, SUB, WARN, WHITE};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Environment {
    environment_id: String,
    label: String,
    link_access: String,
    writes: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grant {
    bot_thread_id: String,
    environment_id: String,
    access: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    id: String,
    bot_thread_id: String,
    proposal: Proposal,
    status: String,
    target_title: Option<String>,
    created_at: Option<String>,
    decided_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Proposal {
    kind: String,
    environment_id: String,
    title: Option<String>,
    model_selection: Option<Model>,
    prompt: String,
}

#[derive(Deserialize)]
struct Model {
    model: String,
    #[serde(default)]
    options: Vec<Setting>,
}

#[derive(Deserialize)]
struct Setting {
    id: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Call {
    at: Option<String>,
    bot_thread_id: String,
    environment_id: Option<String>,
    op: String,
    target: Option<String>,
    status: String,
    detail: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct State {
    environments: Vec<Environment>,
    grants: Vec<Grant>,
    requests: Vec<Request>,
    audit: Vec<Call>,
}

impl State {
    pub(super) fn parse(body: Value, bot: &str) -> Option<Self> {
        let mut state: Self = serde_json::from_value(body).ok()?;
        state.grants.retain(|g| g.bot_thread_id == bot);
        state.requests.retain(|r| r.bot_thread_id == bot);
        state.audit.retain(|a| a.bot_thread_id == bot);
        Some(state)
    }

    fn environment(&self, id: &str) -> Option<&str> {
        self.environments.iter().find(|e| e.environment_id == id).map(|e| e.label.as_str())
    }

    fn proposal(&self, v: &mut View, r: &Request) {
        let p = &r.proposal;
        let start = p.kind == "start";
        let kind = match p.kind.as_str() {
            "start" => "Start thread",
            "send" => "Send message",
            _ => "Unknown request",
        };
        let env = self.environment(&p.environment_id);
        v.text(&format!("{kind} · {}", env.unwrap_or("Unlinked")), WHITE);
        let target = r.target_title.as_deref().filter(|s| !s.trim().is_empty());
        let noun = if start { "Project" } else { "Thread" };
        v.text(&format!("{noun} · {}", target.unwrap_or("Unavailable")), SUB);
        if let Some(title) = &p.title {
            v.text(title, WHITE)
        }
        if let Some(model) = &p.model_selection {
            let mut name = model.model.clone();
            for item in &model.options {
                let value = item.value.as_str().map(str::to_owned).unwrap_or_else(|| item.value.to_string());
                name.push_str(&format!(" · {} {value}", item.id));
            }
            v.text(&name, SUB)
        }
        v.text(&p.prompt, WHITE);
        let decision = |approve: bool| Tap::Confirm("bridgeDecide", json!({"requestId":r.id,"approve":approve}));
        let (yes, no) = (decision(true), decision(false));
        let complete = env.is_some()
            && target.is_some()
            && !p.prompt.trim().is_empty()
            && (p.kind == "send" || start && p.title.is_some() && p.model_selection.is_some());
        if !(complete && v.confirming(&yes) || v.confirming(&no)) {
            if complete {
                v.buttons(&[("Approve", MINT, yes), ("Deny", WARN, no)])
            } else {
                v.buttons(&[("Deny", WARN, no)])
            }
        }
        v.rule();
    }

    fn access(&self, v: &mut View, bot: &str, e: &Environment) {
        let current = self.grants.iter().find(|g| g.environment_id == e.environment_id).map(|g| g.access.as_str());
        v.line(&e.label, WHITE);
        let link = if e.link_access == "read-only" { "Read-only link" } else { "Reads blocked" };
        let writes = if e.writes { "Runs enabled" } else { "Runs unavailable" };
        v.line(&format!("{link} · {writes}"), SUB);
        let actions = [("None", None), ("Read", Some("read")), ("Operate", Some("operate"))].map(|(s, access)| {
            let tap = if access == current {
                Tap::Cancel
            } else {
                Tap::Confirm("bridgeGrant", json!({"botThreadId":bot,"environmentId":e.environment_id,"access":access}))
            };
            (s, if access == current { MINT } else { SUB }, tap)
        });
        if !actions.iter().any(|(_, _, tap)| v.confirming(tap)) {
            v.buttons(&actions)
        }
        v.rule();
    }

    pub(super) fn draw(&self, v: &mut View, bot: &str) {
        let pending = self.requests.iter().filter(|r| r.status == "pending");
        let n = pending.clone().count();
        if n > 0 && v.group("Pending", n, false) {
            for r in pending {
                self.proposal(v, r)
            }
        }
        if v.group("Environments", self.environments.len(), false) {
            for e in &self.environments {
                self.access(v, bot, e)
            }
        }
        let history = self.requests.len() - n;
        if history > 0 && v.group("Decisions", history, false) {
            for r in self.requests.iter().rev().filter(|r| r.status != "pending") {
                v.line(r.proposal.title.as_ref().or(r.target_title.as_ref()).map_or("Message", String::as_str), WHITE);
                v.line(
                    &format!(
                        "{} · {}",
                        stamp(if r.decided_at.is_some() { &r.decided_at } else { &r.created_at }),
                        r.status
                    ),
                    if r.status == "failed" { WARN } else { SUB },
                );
            }
        }
        if v.group("Calls", self.audit.len(), false) {
            for a in self.audit.iter().rev() {
                let env = a.environment_id.as_ref().and_then(|id| self.environment(id));
                v.text(
                    &[Some(a.op.as_str()), a.target.as_deref(), env]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · "),
                    WHITE,
                );
                v.line(
                    &format!("{} · {}", stamp(&a.at), a.status),
                    if matches!(a.status.as_str(), "failed" | "refused") { WARN } else { SUB },
                );
                if let Some(s) = &a.detail {
                    v.text(s, SUB)
                }
                v.rule();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_every_per_bot_collection_before_paint() {
        let mut body = json!({"environments":[],"grants":[],"requests":[],"audit":[]});
        for bot in ["other", "t"] {
            body["grants"].as_array_mut().unwrap().push(json!({"botThreadId":bot,"access":"read","environmentId":"e"}));
            body["requests"].as_array_mut().unwrap().push(json!({"botThreadId":bot,"id":"r","status":"pending","proposal":{"kind":"send","environmentId":"e","threadId":"x","prompt":"test"}}));
            body["audit"].as_array_mut().unwrap().push(json!({"botThreadId":bot,"op":"send","status":"ok"}));
        }
        let s = State::parse(body, "t").unwrap();
        assert!(s.requests.len() == 1 && s.requests[0].bot_thread_id == "t");
        assert!(s.grants.len() == 1 && s.grants[0].bot_thread_id == "t");
        assert!(s.audit.len() == 1 && s.audit[0].bot_thread_id == "t");
    }
}
