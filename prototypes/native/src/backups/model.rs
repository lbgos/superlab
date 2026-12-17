use crate::shell::identity::{self, Tenant};
use crate::storage::shared::*;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Report {
    backups: Model,
    alerts: Vec<Alert>,
    guests: Vec<Guest>,
    hosts: Vec<HostId>,
}

#[derive(Deserialize, Clone, serde::Serialize)]
struct HostId {
    id: String,
    #[serde(default)]
    kind: String,
}

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Model {
    pub hosts: Vec<Host>,
    #[serde(rename = "heartbeats")]
    pub reporters: Vec<Reporter>,
}

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Host {
    pub host: String,
    pub stale: bool,
    pub tasks_seen: Option<u32>,
    ok: Option<u32>,
    warnings: Option<u32>,
    failed: Option<u32>,
    running: Option<u32>,
    pub last_success_at: Option<u64>,
    pub last_failure: Option<Failure>,
    #[serde(rename = "not_in_native_job_vmids")]
    pub outside: Option<Vec<u32>>,
    #[serde(skip)]
    pub unread: bool,
    #[serde(skip)]
    pub alerts: Vec<Alert>,
    #[serde(skip)]
    guests: usize,
    #[serde(skip)]
    names: BTreeMap<u32, String>,
}

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Failure {
    pub vmid: Option<u32>,
    pub at: Option<u64>,
    status: String,
}

/// The hub's coverage alert in the words Backups uses, with a noun that agrees. None for any other message.
pub fn uncovered(message: &str) -> Option<String> {
    let (n, rest) = message.split_once(' ')?;
    let n: usize = n.parse().ok()?;
    rest.contains("outside native").then(|| format!("{} outside jobs", crate::ui::count(n, "guest")))
}

impl Failure {
    pub fn detail(&self) -> String {
        match self.vmid {
            Some(id) if !self.status.is_empty() => format!("guest {id}, {}", self.status),
            Some(id) => format!("guest {id}"),
            None => self.status.clone(),
        }
    }
}

impl Host {
    pub fn failing(&self) -> bool {
        self.last_failure.as_ref().is_some_and(|f| self.last_success_at.is_none() || f.at > self.last_success_at)
    }

    pub fn status(&self) -> Option<(&'static str, u32)> {
        if self.failing() {
            Some((if self.stale { "Failed · stale" } else { "Failed" }, CRIT))
        } else if self.stale {
            Some(("Stale", crate::paint::WARN))
        } else if self.unread || self.last_success_at.is_none() {
            Some(("Unknown", crate::paint::WARN))
        } else if !self.alerts.is_empty() {
            Some(("Overdue", crate::paint::WARN))
        } else {
            None
        }
    }

    pub fn coverage(&self) -> String {
        match self.outside.as_deref() {
            None => "Unknown".into(),
            Some([]) => "None".into(),
            Some(ids) => crate::ui::count(ids.len(), "guest"),
        }
    }

    pub fn coverage_detail(&self) -> String {
        match self.outside.as_deref() {
            None => "Job coverage unavailable".into(),
            Some([]) => {
                format!(
                    "{} · Disabled jobs count toward coverage",
                    if self.guests == 0 { "All guests listed".into() } else { format!("{} listed", self.guests) }
                )
            }
            Some(ids) => {
                let guests = ids
                    .iter()
                    .map(|id| {
                        let name = self.names.get(id).cloned().unwrap_or_else(|| format!("Guest {id}"));
                        identity::lookup(&identity::guest_key(&self.host, Some(*id), &name), &name).0
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("No Proxmox backup job · {guests}")
            }
        }
    }

    pub fn counts(&self) -> [Option<u32>; 4] {
        [self.ok, self.warnings, self.failed, self.running]
    }

    pub fn tasks(&self) -> String {
        if self.tasks_seen.is_none() {
            return "—".into();
        }
        let labels = ["ok", if self.warnings == Some(1) { "warning" } else { "warnings" }, "failed", "running"];
        self.counts()
            .into_iter()
            .zip(labels)
            .enumerate()
            .filter(|(i, (n, _))| *i == 0 || *n != Some(0))
            .map(|(_, (n, label))| format!("{} {label}", n.map_or_else(|| "—".into(), |n| n.to_string())))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Reporter {
    pub id: String,
    pub state: String,
    pub metrics: BTreeMap<String, serde_json::Value>,
    pub at: Option<u64>,
    #[serde(skip)]
    pub alerts: Vec<Alert>,
}

impl Reporter {
    pub fn current(&self) -> bool {
        self.state == "ok" && self.alerts.is_empty()
    }
    pub fn critical(&self) -> bool {
        self.alerts.iter().any(|a| a.severity == "critical")
    }
    pub fn reason(&self) -> String {
        reason(&self.alerts)
    }
}

fn reason(alerts: &[Alert]) -> String {
    alerts.iter().map(|a| a.message.as_str()).collect::<Vec<_>>().join(" · ")
}

impl Report {
    pub(super) fn retain_numbers(&mut self) {
        for reporter in &mut self.backups.reporters {
            reporter.metrics.retain(|_, v| v.is_number());
        }
    }
}

impl From<Report> for Model {
    fn from(report: Report) -> Self {
        let mut model = report.backups;
        let hosts: Vec<_> = report.hosts.iter().map(|h| (h.id.as_str(), h.kind.as_str())).collect();
        let tenants: Vec<_> = report
            .guests
            .iter()
            .filter(|g| !g.template)
            .map(|g| Tenant { host: &g.host, vmid: g.vmid, name: g.name.as_deref(), kind: &g.kind })
            .collect();
        identity::learn(&hosts, &tenants);
        // Both sources may use the same subject. Coverage is calculated from the VMID list.
        let mut tasks: BTreeMap<String, Vec<Alert>> = BTreeMap::new();
        let mut beats: BTreeMap<String, Vec<Alert>> = BTreeMap::new();
        for a in report.alerts {
            let msg = a.message.to_lowercase();
            if a.kind != "backup" || msg.contains("outside native") {
                continue;
            }
            let group = if msg.contains("vzdump") { &mut tasks } else { &mut beats };
            group.entry(a.subject.clone()).or_default().push(a);
        }
        for h in &mut model.hosts {
            h.alerts = tasks.remove(&h.host).unwrap_or_default();
            if report.hosts.iter().any(|host| host.id == h.host) {
                for guest in report.guests.iter().filter(|g| !g.template && g.host == h.host) {
                    h.guests += 1;
                    if let Some(id) = guest.vmid {
                        let kind = match guest.kind.as_str() {
                            "vm" => "VM",
                            "container" | "ct" => "CT",
                            _ => "Guest",
                        };
                        let name = guest
                            .name
                            .as_ref()
                            .filter(|s| !s.is_empty())
                            .cloned()
                            .unwrap_or_else(|| format!("{kind} {id}"));
                        h.names.insert(id, name);
                    }
                }
            }
        }
        model.hosts.extend(tasks.into_iter().map(|(host, alerts)| Host {
            host,
            alerts,
            unread: true,
            ..Default::default()
        }));
        for r in &mut model.reporters {
            if r.state.is_empty() {
                r.state = "unknown".into();
            }
            r.alerts = beats.remove(&r.id).unwrap_or_default();
            r.metrics.retain(|_, v| v.is_number());
        }
        model.reporters.extend(beats.into_iter().map(|(id, alerts)| Reporter {
            id,
            alerts,
            state: "missing".into(),
            ..Default::default()
        }));
        model.hosts.sort_by_cached_key(|h| (h.unread, h.host.to_lowercase()));
        model.reporters.sort_by_cached_key(|r| (r.state == "missing", r.id.to_lowercase()));
        model
    }
}
