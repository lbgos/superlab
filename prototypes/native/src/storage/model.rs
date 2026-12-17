use super::shared::*;
use crate::shell::identity::{self, Tenant};
use serde::Deserialize;
use std::{cmp::Ordering, collections::BTreeMap};

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Report {
    hosts: Vec<Host>,
    guests: Vec<Guest>,
    storage: Vec<Pool>,
    alerts: Vec<Alert>,
}

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Host {
    pub id: String,
    kind: String,
    #[serde(serialize_with = "presence")]
    report: Option<serde::de::IgnoredAny>,
    stale: bool,
    error: Option<String>,
    pub ok_at: Option<u64>,
    #[serde(skip)]
    pub parent: Option<String>,
}

fn presence<S: serde::Serializer>(report: &Option<serde::de::IgnoredAny>, s: S) -> Result<S::Ok, S::Error> {
    if report.is_some() { s.serialize_bool(true) } else { s.serialize_none() }
}

impl Host {
    pub fn kind(&self) -> String {
        match self.kind.as_str() {
            "macos" => "macOS".into(),
            "" => "Host".into(),
            other => title_case(other),
        }
    }
    pub fn down(&self) -> bool {
        self.error.as_ref().is_some_and(|s| !s.is_empty())
    }
    pub fn up(&self) -> bool {
        !self.down() && self.report.is_some() && !self.stale
    }
    pub fn state(&self) -> String {
        if self.up() {
            return String::new();
        }
        match self.ok_at {
            Some(at) => format!(
                "{} · {}",
                if self.stale && !self.down() && self.report.is_some() { "Stale" } else { "Unreachable" },
                ago(at, false)
            ),
            None if self.down() => "Unreachable".into(),
            None => "No data yet".into(),
        }
    }
}

fn fleet_order(mut hosts: Vec<Host>, guests: &[Guest]) -> Vec<Host> {
    let tenants: Vec<_> = guests
        .iter()
        .filter(|g| !g.template)
        .map(|g| Tenant { host: &g.host, vmid: g.vmid, name: g.name.as_deref(), kind: &g.kind })
        .collect();
    let ids: Vec<_> = hosts.iter().map(|h| (h.id.clone(), h.kind.clone())).collect();
    let ids: Vec<_> = ids.iter().map(|(id, kind)| (id.as_str(), kind.as_str())).collect();
    identity::learn(&ids, &tenants);
    for h in &mut hosts {
        h.parent = identity::parent(&h.id, &h.kind, &ids, &tenants).map(str::to_owned);
    }
    hosts.sort_by_cached_key(|h| (h.parent.is_some(), h.kind != "proxmox", h.id.to_lowercase()));
    hosts
}

#[derive(Default, Deserialize, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Available,
    Unavailable,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Default, Deserialize, Clone, serde::Serialize)]
#[serde(default)]
pub(super) struct Pool {
    pub host: String,
    pub name: String,
    pub kind: String,
    pub shared: bool,
    #[serde(skip)]
    pub network: bool,
    pub stale: bool,
    pub status: State,
    #[serde(rename = "used_bytes")]
    pub used: Option<u64>,
    #[serde(rename = "available_bytes")]
    pub free: Option<u64>,
    #[serde(rename = "total_bytes")]
    pub size: Option<u64>,
}

impl Pool {
    pub fn fraction(&self) -> Option<f64> {
        let used = self.used? as f64;
        let total = used + self.free? as f64;
        (total > 0.).then_some(used / total)
    }
    pub fn percent(&self) -> String {
        self.fraction().map_or_else(|| "—".into(), |f| disk_percent(100. * f, self.free))
    }
    pub fn kind_name(&self) -> &str {
        match self.kind.as_str() {
            "zfspool" => "ZFS pool",
            "zfs" => "ZFS",
            "dir" => "Directory",
            "lvm" => "LVM",
            "lvmthin" => "LVM-thin",
            "nfs" => "NFS",
            "cifs" => "SMB/CIFS",
            "pbs" => "Proxmox Backup Server",
            "cephfs" => "CephFS",
            "rbd" => "Ceph RBD",
            "iscsi" | "iscsidirect" => "iSCSI",
            "glusterfs" => "GlusterFS",
            "btrfs" => "Btrfs",
            "apfs" => "APFS",
            "xfs" => "XFS",
            "" | "unknown" => "Unknown type",
            kind => kind,
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Copy, Clone, Debug)]
pub(super) enum Risk {
    Unavailable,
    Critical,
    Warning,
    Unknown,
    Stale,
    Ok,
}

pub(super) struct Unit {
    pub key: String,
    pub members: Vec<Pool>,
    rep: usize,
    pub state: State,
    pub risk: Risk,
    pub level: Option<Risk>,
    pub same: Vec<String>,
    pub ok_at: Option<u64>,
}

impl Unit {
    pub fn pool(&self) -> &Pool {
        &self.members[self.rep]
    }
    pub fn partial(&self) -> Option<String> {
        let down: Vec<_> =
            self.members.iter().filter(|m| m.status == State::Unavailable).map(|m| display(&m.host)).collect();
        (self.pool().shared && !down.is_empty() && down.len() < self.members.len()).then(|| down.join(", "))
    }
    pub fn matches(&self, target: &str) -> bool {
        target
            .strip_prefix("pool:")
            .is_some_and(|id| self.members.iter().any(|m| id == format!("{}/{}", m.host, m.name)))
    }
    pub fn stale_note(&self) -> String {
        self.ok_at.map_or_else(|| "Last known".into(), |at| format!("Last known · {}", ago(at, false)))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
pub(super) enum Sort {
    #[default]
    Risk,
    Name,
    Util,
    Free,
    Size,
}
impl Sort {
    pub const ALL: [Self; 5] = [Self::Risk, Self::Name, Self::Util, Self::Free, Self::Size];
    pub fn label(self) -> &'static str {
        match self {
            Self::Risk => "Risk",
            Self::Name => "Pool",
            Self::Util => "Utilization",
            Self::Free => "Free",
            Self::Size => "Size",
        }
    }
    pub fn compare(self, a: &Unit, b: &Unit) -> Ordering {
        let (x, y) = (a.pool(), b.pool());
        let utilization = || y.fraction().partial_cmp(&x.fraction()).unwrap_or(Ordering::Equal);
        match self {
            Self::Risk => a.risk.cmp(&b.risk).then_with(utilization),
            Self::Name => Ordering::Equal,
            Self::Util => utilization(),
            Self::Size => y.size.cmp(&x.size),
            Self::Free => (x.free.is_none(), x.free).cmp(&(y.free.is_none(), y.free)),
        }
        .then_with(|| x.name.to_lowercase().cmp(&y.name.to_lowercase()))
        .then_with(|| x.host.cmp(&y.host))
    }
}

#[derive(Default)]
pub(super) struct Model {
    pub hosts: Vec<Host>,
    pub units: Vec<Unit>,
}

impl From<Report> for Model {
    fn from(report: Report) -> Self {
        let hosts = fleet_order(report.hosts, &report.guests);
        let mut groups: BTreeMap<String, Vec<Pool>> = BTreeMap::new();
        for mut p in report.storage {
            p.network = hosts.iter().any(|h| h.id == p.host && h.kind == "linux") && crate::hub::network_share(&p.kind);
            if p.network {
                p.shared = false;
            }
            let key = if p.shared { format!("shared/{}/{}", p.kind, p.name) } else { format!("{}/{}", p.host, p.name) };
            groups.entry(key).or_default().push(p);
        }
        let mut units: Vec<_> = groups
            .into_iter()
            .map(|(key, members)| {
                // Prefer a readable live mount, but flag the entire unit if any mount is down.
                let rep = members
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, p)| match (p.stale, p.status, p.fraction()) {
                        (false, State::Available, Some(_)) => 0,
                        (false, State::Available, _) => 1,
                        (false, _, _) => 2,
                        _ => 3,
                    })
                    .unwrap()
                    .0;
                let p = &members[rep];
                let state =
                    if members.iter().any(|m| m.status == State::Unavailable) { State::Unavailable } else { p.status };
                let level = report
                    .alerts
                    .iter()
                    .filter(|a| {
                        a.kind == "disk" && members.iter().any(|m| a.subject == format!("{}:{}", m.host, m.name))
                    })
                    .map(|a| if a.severity == "critical" { Risk::Critical } else { Risk::Warning })
                    .min();
                let risk = match (state, level) {
                    (State::Unavailable, _) => Risk::Unavailable,
                    (_, Some(level)) => level,
                    (State::Unknown, _) => Risk::Unknown,
                    _ if p.stale => Risk::Stale,
                    _ => Risk::Ok,
                };
                let ok_at = hosts.iter().find(|h| h.id == p.host).and_then(|h| h.ok_at);
                Unit { key, members, rep, state, risk, level, ok_at, same: vec![] }
            })
            .collect();
        let mut free_by_host = BTreeMap::new();
        for u in &units {
            let p = u.pool();
            if !p.shared && !p.network && p.free.is_some_and(|b| b > 0) {
                free_by_host.entry((p.host.clone(), p.free)).or_insert_with(Vec::new).push(p.name.clone());
            }
        }
        for u in &mut units {
            let p = u.pool();
            if !p.shared
                && !p.network
                && let Some(names) = free_by_host.get(&(p.host.clone(), p.free))
            {
                u.same = names.iter().filter(|n| **n != p.name).cloned().collect();
            }
        }
        Self { hosts, units }
    }
}

pub(super) fn bytes(n: Option<u64>) -> String {
    let Some(n) = n else { return "—".into() };
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024. && i < units.len() - 1 {
        v /= 1024.;
        i += 1;
    }
    if v >= 100. || i == 0 {
        format!("{} {}", v.round() as u64, units[i])
    } else {
        format!("{:.1} {}", (v * 10.).round() / 10., units[i])
    }
}
