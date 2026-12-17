use super::{Guest, Host, Status};
use serde::Deserialize;

#[derive(Default, Deserialize)]
pub struct Power {
    pub busy: bool,
    guest_slots: Option<usize>,
    #[serde(default)]
    pub active: Vec<Active>,
    #[serde(default)]
    interrupted: Vec<Active>,
    #[serde(default)]
    protected: Protected,
    targets: Vec<Target>,
}

#[derive(Default, Deserialize)]
struct Protected {
    guests: Vec<String>,
    hosts: Vec<String>,
}

#[derive(Deserialize)]
pub struct Active {
    pub id: u64,
    pub deadline_us: Option<u64>,
    finished_us: Option<u64>,
    pub target: String,
    pub kind: String,
    pub action: crate::view::guest_power::Verb,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Target {
    pub id: String,
    pub host: String,
    pub vmid: Option<u32>,
    pub kind: String,
    pub name: String,
    pub command: String,
    pub warning: Option<String>,
}

impl super::Fleet {
    // Interrupted operations appear as unknown in Activity. Count them only
    // during the hub's live hold, never by counting past failures in the log.
    pub fn activity_attention(&self, now: u64) -> (usize, Option<u64>) {
        let mut count = 0usize;
        let mut next = None;
        let mut include = |n: usize, end: u64| {
            if n > 0 && end > now {
                count = count.saturating_add(n);
                next = Some(next.map_or(end, |at: u64| at.min(end)));
            }
        };
        if let Some(legacy) = &self.status.proposals {
            include(legacy.pending, self.status.generated_at.saturating_add(60));
        }
        for deadline in self.power.interrupted.iter().filter_map(|op| op.deadline_us) {
            include(1, deadline.div_ceil(1_000_000));
        }
        (count, next)
    }
}

impl Power {
    /// Use the hub allowlist, never derive permission from inventory alone.
    pub fn target(&self, host: &Host, guest: Option<&Guest>) -> Option<&Target> {
        let vmid = match guest {
            Some(g) if host.kind == "proxmox" && !g.template && g.host == host.id => Some(g.vmid?),
            None if matches!(host.kind.as_str(), "proxmox" | "linux") => None,
            _ => return None,
        };
        let mut matches = self.targets.iter().filter(|t| t.host == host.id && t.vmid == vmid);
        let t = matches.next()?;
        if (if vmid.is_some() { &self.protected.guests } else { &self.protected.hosts }).contains(&t.id) {
            return None;
        }
        let valid = match guest {
            Some(g) => {
                matches!(t.kind.as_str(), "vm" | "container")
                    && Some(&t.kind) == g.kind.as_ref()
                    && Some(&t.name) == g.name.as_ref()
                    && t.id == format!("{}/{}", host.id, g.vmid?)
            }
            None => t.kind == "machine" && t.id == host.id,
        };
        (valid && matches.next().is_none()).then_some(t)
    }

    // Fleet status can arrive just before the hub restarts and targets just after.
    pub fn reconcile_interruptions(&self, status: &mut Status) {
        for op in &self.interrupted {
            if let Some(target) =
                self.targets.iter().find(|t| t.id == op.target && t.kind == op.kind && t.vmid.is_some())
            {
                target.apply_outcome(status, op.finished_us, None);
            }
        }
    }

    pub fn hold(&self, target: &Target) -> Option<u64> {
        let now = crate::maintenance::layout::now();
        self.interrupted
            .iter()
            .filter(|op| {
                op.target == target.id
                    || (op.target.split('/').next() == Some(target.host.as_str())
                        && (target.vmid.is_none() || op.kind == "machine"))
            })
            .filter_map(|op| op.deadline_us)
            .map(|us| us.div_ceil(1_000_000))
            .filter(|end| *end > now)
            .max()
    }

    pub fn guest_available(&self, target: &Target) -> bool {
        self.guest_slots.map_or(!self.busy, |slots| slots > 0) && !self.active.iter().any(|op| op.target == target.id)
    }

    pub fn current(&self, target: &Target, status: &Status, expected: &str) -> bool {
        let mut hosts = status.hosts.iter().filter(|h| h.id == target.host);
        let Some(host) = hosts.next() else { return false };
        if self.hold(target).is_some() || hosts.next().is_some() || host.fresh().is_none() {
            return false;
        }
        let Some(vmid) = target.vmid else { return !self.busy && self.target(host, None) == Some(target) };
        if !self.guest_available(target) {
            return false;
        }
        let mut guests = status.guests.iter().filter(|g| g.host == target.host && g.vmid == Some(vmid));
        guests.next().is_some_and(|g| g.state(host) == expected && self.target(host, Some(g)) == Some(target))
            && guests.next().is_none()
    }
}

impl Target {
    pub fn apply_outcome(&self, status: &mut Status, finished_us: Option<u64>, observed: Option<String>) {
        if status
            .hosts
            .iter()
            .find(|h| h.id == self.host)
            .and_then(|h| h.fresh())
            .and_then(|report| report.collected_us)
            .zip(finished_us)
            .is_some_and(|(at, end)| at >= end)
        {
            return;
        }
        if let Some(g) = status.guests.iter_mut().find(|g| {
            g.host == self.host
                && g.vmid == self.vmid
                && g.name.as_ref() == Some(&self.name)
                && g.kind.as_ref() == Some(&self.kind)
        }) {
            g.status = observed.unwrap_or_else(|| "unknown".into());
            g.cpu_pct = None;
            g.mem_used_bytes = None;
        }
    }

    pub fn identity(&self) -> String {
        match self.vmid {
            Some(id) => format!("{} {id}", if self.kind == "vm" { "VM" } else { "CT" }),
            None => "Physical host".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interruption_between_status_and_targets_hides_only_the_older_reading() {
        let deadline = (crate::maintenance::layout::now() + 60) * 1_000_000;
        let power: Power = serde_json::from_value(json!({
            "busy":false, "targets":[
                {"id":"a/101","host":"a","kind":"container","vmid":101,"name":"lab","command":"shutdown"},
                {"id":"a","host":"a","kind":"machine","name":"a","command":"poweroff"}
            ], "interrupted":[{"id":7,"target":"a/101","action":"shutdown","kind":"container",
                              "finished_us":100_000_002,"deadline_us":deadline}]
        }))
        .unwrap();
        for (sample, expected) in [(100_000_001, "unknown"), (100_000_003, "running")] {
            let mut status = serde_json::from_value(json!({
                "generated_at":100, "storage":[], "alerts":[],
                "hosts":[{"id":"a","kind":"proxmox","stale":false,"report":{"collected_us":sample}}],
                "guests":[{"host":"a","vmid":101,"kind":"container","name":"lab","status":"running","stale":false,"template":false}]
            })).unwrap();
            power.reconcile_interruptions(&mut status);
            assert_eq!(status.guests[0].status, expected);
            for t in &power.targets {
                assert_eq!(power.hold(t), Some(deadline / 1_000_000));
                assert!(!power.current(t, &status, expected));
            }
        }
    }

    #[test]
    fn activity_attention_counts_only_live_holds_and_legacy_pending_approvals() {
        use super::super::Fleet;
        let fleet = |status: serde_json::Value, power: serde_json::Value| Fleet {
            status: serde_json::from_value(status).unwrap(),
            history: None,
            power: serde_json::from_value(power).unwrap(),
        };
        let status = |generated_at: u64, proposals: Option<serde_json::Value>| {
            let mut value = json!({
                "generated_at": generated_at,
                "hosts": [],
                "guests": [],
                "storage": [],
                "alerts": [],
            });
            if let Some(proposals) = proposals {
                value["proposals"] = proposals;
            }
            value
        };
        let power = |interrupted: serde_json::Value| {
            json!({
                "busy": false,
                "targets": [],
                "interrupted": interrupted,
            })
        };
        let op = |id: u64, deadline_us: Option<u64>| {
            json!({
                "id": id,
                "target": "a",
                "kind": "machine",
                "action": "shutdown",
                "finished_us": serde_json::Value::Null,
                "deadline_us": deadline_us,
            })
        };

        let idle = fleet(status(100, None), power(json!([])));
        assert_eq!(idle.activity_attention(10), (0, None));

        let interrupted = fleet(
            status(100, None),
            power(json!([op(1, Some(10_000_000)), op(2, Some(10_500_000)), op(3, Some(5_000_000)), op(4, None),])),
        );
        assert_eq!(interrupted.activity_attention(9), (2, Some(10)));
        assert_eq!(interrupted.activity_attention(10), (1, Some(11)));
        assert_eq!(interrupted.activity_attention(11), (0, None));

        let legacy = fleet(status(100, Some(json!({"pending": 3}))), power(json!([])));
        assert_eq!(legacy.activity_attention(100), (3, Some(160)));
        assert_eq!(legacy.activity_attention(159), (3, Some(160)));
        assert_eq!(legacy.activity_attention(160), (0, None));
        let none_pending = fleet(status(100, Some(json!({"pending": 0}))), power(json!([])));
        assert_eq!(none_pending.activity_attention(100), (0, None));

        let combined = fleet(status(100, Some(json!({"pending": 2}))), power(json!([op(5, Some(150_000_000))])));
        assert_eq!(combined.activity_attention(100), (3, Some(150)));
        assert_eq!(combined.activity_attention(150), (2, Some(160)));
        assert_eq!(combined.activity_attention(160), (0, None));
    }
}
