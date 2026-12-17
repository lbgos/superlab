//! Aggregate complete snapshots only. Never ask a model to count a search page.
use super::records::{Row, gib};
use crate::{
    AppState,
    fleet::{GuestKind, GuestStatus, HostReport, StorageStatus},
    status::{Cache, Settings},
};
use serde::Deserialize;

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Metric {
    Guests,
    Impact,
    Cpu,
    Memory,
    Cores,
    DiskUsed,
    DiskFree,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Op {
    Count,
    List,
    Max,
    Min,
    Above,
    Below,
    AtLeast,
    AtMost,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    metric: Metric,
    op: Op,
    host: Option<String>,
    status: Option<GuestStatus>,
    kind: Option<GuestKind>,
    value: Option<f64>,
}

fn fresh<'a>(settings: &Settings, cache: &'a Cache, scope: &[&str]) -> Option<Vec<&'a HostReport>> {
    let now = crate::now();
    let mut reports = vec![];
    for spec in &settings.hosts {
        if !scope.is_empty() && !scope.contains(&spec.id.as_str()) {
            continue;
        }
        let entry = cache.hosts.get(&spec.id)?;
        let r = entry.data.as_ref()?;
        if entry.stale(now, settings.max_age()) || !r.reachable || !r.errors.is_empty() || r.host != spec.id {
            return None;
        }
        reports.push(r);
    }
    (!reports.is_empty()).then_some(reports)
}

impl Query {
    pub(super) fn answer(mut self, state: &AppState, q: &str) -> Option<(String, Vec<Row>)> {
        if self.metric == Metric::Impact {
            self.metric = Metric::Guests;
            self.status = Some(GuestStatus::Running);
        }
        let cache = state.monitor.snapshot();
        // Recover the complete scope from actual host identifiers. A model
        // cannot accidentally turn a pairwise comparison into a global max.
        let settings = &state.monitor.settings;
        let named: Vec<_> = settings
            .hosts
            .iter()
            .filter_map(|h| {
                q.split(|c: char| !c.is_alphanumeric() && !"-_.".contains(c))
                    .any(|w| h.id.eq_ignore_ascii_case(w.trim_matches('.')))
                    .then_some(h.id.as_str())
            })
            .collect();
        if self.host.as_ref().is_some_and(|h| !named.iter().any(|id| id.eq_ignore_ascii_case(h))) {
            return None;
        }
        if named.len() == 1 {
            self.host = Some(named[0].to_owned())
        }
        if named.len() > 1 {
            self.host = None;
            if self.metric != Metric::Guests && matches!(self.op, Op::Min | Op::Max) {
                self.op = Op::List
            }
        }
        let reports = fresh(settings, &cache, &named)?;
        self.calculate(q, &reports)
    }

    fn calculate(&self, q: &str, reports: &[&HostReport]) -> Option<(String, Vec<Row>)> {
        let words = || q.split(|c: char| !c.is_alphanumeric() && !"-_.".contains(c)).map(|s| s.trim_matches('.'));
        if self.host.as_ref().is_some_and(|h| !words().any(|w| w.eq_ignore_ascii_case(h)))
            || self.value.is_some_and(|n| !words().any(|w| w.parse::<f64>() == Ok(n)))
            || (self.metric != Metric::Guests && (self.kind.is_some() || self.status.is_some()))
            || self.status == Some(GuestStatus::Unknown)
        {
            return None;
        }
        let mut entries = Vec::new();
        let mut guests = vec![];
        let mut label = match self.kind {
            Some(GuestKind::Container) => "containers",
            Some(GuestKind::Vm) => "VMs",
            None => "guests",
        }
        .to_owned();
        if let Some(status) = self.status {
            label = format!("{} {label}", format!("{status:?}").to_lowercase());
        }
        for r in reports {
            let h = &r.host;
            let mut host_metric = |n, detail: String| {
                entries.push((n, Row { id: format!("fleet:host:{h}"), title: h.clone(), detail }));
            };
            match self.metric {
                Metric::Guests | Metric::Impact => {
                    let before = guests.len();
                    for g in &r.guests {
                        if g.template || self.kind.is_some_and(|k| k != g.kind) {
                            continue;
                        }
                        if self.status.is_some() && g.status == GuestStatus::Unknown {
                            return None;
                        }
                        if self.status.is_some_and(|v| v != g.status) {
                            continue;
                        }
                        let name = g.name.clone().unwrap_or_else(|| g.vmid.to_string());
                        guests.push(Row {
                            id: format!("fleet:guest:{}", g.id),
                            title: name,
                            detail: format!("{h} · {} · {}", g.vmid, format!("{:?}", g.status).to_lowercase()),
                        });
                    }
                    let count = guests.len() - before;
                    host_metric(count as f64, format!("{count} {label}"));
                }
                Metric::Cpu => {
                    let n = r.cpu.as_ref()?.busy_pct;
                    host_metric(n, format!("{n:.0}% CPU busy"));
                }
                Metric::Cores => {
                    let n = r.cpu.as_ref()?.cores?;
                    host_metric(n as f64, format!("{n} cores"));
                }
                Metric::Memory => {
                    let n = r.memory.as_ref()?.available_bytes;
                    host_metric(n as f64 / (1_u64 << 30) as f64, format!("{} free memory", gib(n)));
                }
                Metric::DiskUsed | Metric::DiskFree => {
                    if r.storage.is_empty() {
                        return None;
                    }
                    for pool in &r.storage {
                        if pool.status != StorageStatus::Available {
                            return None;
                        }
                        let pct = pool.used_fraction()? * 100.;
                        let free = pool.available_bytes?;
                        let n = if self.metric == Metric::DiskUsed { pct } else { free as f64 / (1_u64 << 30) as f64 };
                        entries.push((
                            n,
                            Row {
                                id: format!("fleet:storage:{h}:{}", pool.name),
                                title: format!("{h} {}", pool.name),
                                detail: format!("{pct:.0}% used, {} free", gib(free)),
                            },
                        ));
                    }
                }
            }
        }
        if self.metric == Metric::Guests && matches!(self.op, Op::Count | Op::List) {
            let scope = self.host.as_ref().map_or(String::new(), |h| format!(" on {h}"));
            let label = if guests.len() == 1 { label.trim_end_matches('s') } else { &label };
            let text = format!("{} {label}{scope}", guests.len());
            if guests.is_empty() || guests.len() > 10 {
                return Some((format!("{text}."), entries.into_iter().take(10).map(|(_, row)| row).collect()));
            }
            return Some(describe(&text, guests));
        }
        entries.sort_by(|a, b| b.0.total_cmp(&a.0));
        let threshold = match self.op {
            Op::Max => entries.first()?.0,
            Op::Min => entries.last()?.0,
            Op::List | Op::Count => 0.,
            _ => self.value?,
        };
        entries.retain(|(n, _)| match self.op {
            Op::Max | Op::Min => *n == threshold,
            Op::Above => *n > threshold,
            Op::Below => *n < threshold,
            Op::AtLeast => *n >= threshold,
            Op::AtMost => *n <= threshold,
            Op::List | Op::Count => true,
        });
        let unit = if matches!(self.metric, Metric::DiskFree | Metric::DiskUsed) { "pools" } else { "hosts" };
        let text = match self.op {
            Op::Max => "Highest".into(),
            Op::Min => "Lowest".into(),
            _ => format!("{} matching {unit}", entries.len()),
        };
        Some(describe(&text, entries.into_iter().map(|(_, r)| r).collect()))
    }
}

fn describe(prefix: &str, mut rows: Vec<Row>) -> (String, Vec<Row>) {
    let mut line = prefix.to_owned();
    let mut shown = 0;
    for r in rows.iter().take(10) {
        let sep = if shown == 0 { " · " } else { ", " };
        let part = format!("{sep}{} {}", r.title, r.detail);
        if line.chars().count() + part.chars().count() > 270 {
            break;
        }
        line += &part;
        shown += 1;
    }
    if shown < rows.len() {
        line += &format!(" … and {} more", rows.len() - shown)
    }
    rows.truncate(10);
    (line + ".", rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn count_includes_late_records_and_rejects_unknown_states() {
        let mut r: HostReport =
            serde_json::from_value(json!({"host":"a","kind":"proxmox","duration_ms":1,"collected_at":1,
          "reachable":true,"errors":[],"storage":[],"guests":(1..=31).map(|n|json!({"id":format!("a/{n}"),"vmid":n,
          "kind":"vm","template":false,"status":if n<=20 {"running"} else {"stopped"}})).collect::<Vec<_>>() }))
            .unwrap();
        let query: Query = serde_json::from_value(json!({"metric":"guests","op":"count","status":"stopped"})).unwrap();
        assert_eq!(query.calculate("", &[&r]).unwrap().0, "11 stopped guests.");
        r.guests[30].status = GuestStatus::Unknown;
        assert!(query.calculate("", &[&r]).is_none());
    }
}
