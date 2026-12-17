use super::{Job, Target};
use crate::maintenance::layout::now;
use crate::view::guest_power::Verb;
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) const PREVIEW: &str = "/api/power/preview";
pub(super) const EXECUTE: &str = "/api/power/execute";
pub(super) const HISTORY: &str = "/api/power/operations?limit=20";

pub(super) fn operation(id: u64) -> String {
    format!("/api/power/operations/{id}")
}

pub(super) fn preview(target: &Target) -> Job {
    Job::Request("POST", PREVIEW.into(), json!({"target":target.id}))
}

#[derive(Deserialize)]
pub(super) struct Preview {
    target: Target,
    pub identity: Identity,
    pub guests: Vec<Guest>,
    pub sessions: Option<u64>,
    pub active_jobs: Vec<ActiveJob>,
    pub warnings: Vec<String>,
    pub blockers: Vec<Blocker>,
    preview_id: Option<String>,
    confirm_text: String,
    pub expires_at: u64,
}

#[derive(Deserialize)]
pub(super) struct Identity {
    pub hostname: Option<String>,
    vmid: Option<u32>,
    kind: Option<String>,
    name: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Guest {
    pub id: String,
    pub vmid: u32,
    pub name: Option<String>,
    pub kind: String,
    pub status: String,
}

#[derive(Deserialize)]
pub(super) struct ActiveJob {
    pub source: String,
    pub kind: String,
    pub subject: String,
    pub blocking: bool,
}

#[derive(Deserialize)]
pub(super) struct Blocker {
    pub message: String,
}

#[derive(Deserialize)]
pub(super) struct Operation {
    pub action: Option<Verb>,
    pub guest_status: Option<String>,
    pub finished_us: Option<u64>,
    pub deadline_us: Option<u64>,
    finished_at: Option<u64>,
    pub id: u64,
    target: String,
    kind: String,
    pub state: String,
    pub detail: String,
}

impl Operation {
    pub fn parse(body: Value, target: &Target, id: Option<u64>) -> Option<Self> {
        let mut body = body;
        let mut op: Self =
            serde_json::from_value(if body.get("operation").is_some() { body["operation"].take() } else { body })
                .ok()?;
        if op.finished_us.is_none() {
            op.finished_us = op.finished_at.map(|s| s.saturating_mul(1_000_000).saturating_add(999_999));
        }
        (op.id != 0 && id.is_none_or(|id| id == op.id) && op.target == target.id && op.kind == target.kind)
            .then_some(op)
    }
}

pub(super) enum History {
    Loading,
    Unavailable,
    Recent(Vec<HistoryEntry>),
}

#[derive(Deserialize)]
pub(super) struct HistoryEntry {
    pub id: u64,
    pub started_at: Option<u64>,
    pub state: String,
}

impl History {
    pub fn parse(status: u16, body: Value, target: &Target) -> Self {
        let (200, Value::Array(rows)) = (status, body) else { return Self::Unavailable };
        let mut recent = Vec::new();
        for row in rows.into_iter().take(20) {
            if row["target"] != target.id || row["kind"] != target.kind {
                continue;
            }
            let Ok(entry) = serde_json::from_value::<HistoryEntry>(row) else { return Self::Unavailable };
            if entry.id == 0 || !matches!(entry.state.as_str(), "running" | "accepted" | "failed" | "unknown") {
                return Self::Unavailable;
            }
            recent.push(entry);
        }
        Self::Recent(recent)
    }
}

impl Preview {
    pub fn parse(body: Value, target: &Target) -> Option<Self> {
        Self::parse_for(body, target, "running")
    }

    pub fn guest(body: Value, target: &Target, verb: Verb) -> Option<Self> {
        if body["action"] != json!(verb) || target.vmid.is_none() {
            return None;
        }
        let mut selected = target.clone();
        selected.command = body["target"]["command"].as_str()?.into();
        Self::parse_for(body, &selected, verb.initial())
    }

    fn parse_for(body: Value, target: &Target, expected: &str) -> Option<Self> {
        let preview: Self = serde_json::from_value(body).ok()?;
        if preview.target != *target || preview.confirm_text != target.id {
            return None;
        }
        if !preview.blockers.is_empty() {
            return Some(preview);
        }
        let id = &preview.identity;
        let token = preview.preview_id.as_deref()?;
        let ready = token.len() == 64
            && token.bytes().all(|b| b.is_ascii_hexdigit())
            && id.hostname.as_ref().is_some_and(|h| !h.is_empty())
            && id.kind.as_ref() == Some(&target.kind)
            && id.vmid == target.vmid
            && id.name.as_ref() == Some(&target.name)
            && id.status.as_deref() == Some(expected)
            && !preview.active_jobs.iter().any(|job| job.blocking)
            && match target.vmid {
                None => {
                    id.hostname.as_ref() == Some(&target.name)
                        && preview
                            .guests
                            .iter()
                            .all(|g| g.status == "stopped" && g.id == format!("{}/{}", target.host, g.vmid))
                }
                Some(vmid) => {
                    matches!(&preview.guests[..], [g] if g.id == target.id && g.vmid == vmid && g.name.as_ref() == Some(&target.name)
                    && g.kind == target.kind && g.status == expected)
                }
            };
        ready.then_some(preview)
    }

    pub fn execute(&self, typed: &str) -> Option<Job> {
        if !self.blockers.is_empty() || self.expires_at <= now() || typed != self.confirm_text {
            return None;
        }
        let body = json!({"target":self.target.id,"preview_id":self.preview_id.as_ref()?,"confirm":typed});
        Some(Job::Request("POST", EXECUTE.into(), body))
    }
}
