//! Fleet and activity status. A background collector refreshes one cache entry
//! per source (each host, agent processes, model usage, GPUs) and persists the
//! cache to the database. Readers build [`Status`] from that cache plus the
//! heartbeat table, so they never wait on a host. A source that
//! fails keeps its last good data, marked stale, next to the error.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::activity::{self, AgentProc, Clickhouse, Gpu, Heartbeat, Kind, ModelUsage};
use crate::cliproxy;
use crate::fleet::{self, BackupHealth, Guest, HostKind, HostReport, HostSpec, StoragePool, StorageStatus, Target};
use crate::quotas::{self, QuotaSsh};
use crate::usage_feed::UsageSsh;
use crate::{Db, now};

const MAX_HOSTS: usize = 64;
const TRIAGE_SCHEMA: &str = "superlab.triage.v1";
const TRIAGE_AUTHORITY: &str =
    "Advisory only. Suggest likely causes and read-only checks for a human operator. Nothing you output is executed.";

/// Contents of the private `--status-config` JSON file. Every field is optional.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub home_assistant: Option<crate::home::Config>,
    pub local_models: Option<crate::local_models::Config>,
    pub services: Vec<crate::services::Service>,
    /// Hosts to collect. Default: this machine as a plain Linux host.
    pub hosts: Vec<HostSpec>,
    pub interval_secs: u64,
    /// Per-host collection budget; at most `interval_secs`.
    pub host_timeout_secs: u64,
    /// Process names (`comm`) counted as agents.
    pub agents: Vec<String>,
    /// Opt-in: accept and show `session` heartbeats.
    pub track_sessions: bool,
    /// Opt-in: aggregate model usage from ClickHouse. Runs a local `clickhouse-client`
    /// unless `usage_ssh` is set.
    pub usage: Option<Clickhouse>,
    /// Opt-in: run the usage query in a Proxmox container over SSH.
    pub usage_ssh: Option<UsageSsh>,
    /// Opt-in: read provider quotas from the CLIProxy quota publisher in a Proxmox container.
    pub quotas: Option<QuotaSsh>,
    /// Backup heartbeat ids that must report; a missing one is an alert.
    pub expected_backups: Vec<String>,
    /// Session and inference heartbeats older than this are stale.
    pub stale_after_secs: u64,
    pub backup_max_age_secs: u64,
    /// Used fraction of a filesystem or storage pool that warns / is critical.
    pub disk_warn: f64,
    pub disk_crit: f64,
    /// PSI `some avg10` percentage that warns.
    pub pressure_warn: f64,
    /// PSI `full avg10` percentage that is critical.
    pub pressure_crit: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            home_assistant: None,
            local_models: None,
            services: Vec::new(),
            hosts: vec![HostSpec { id: "local".into(), kind: HostKind::Linux, target: Target::Local }],
            interval_secs: 60,
            host_timeout_secs: 30,
            agents: activity::DEFAULT_AGENTS.iter().map(|s| s.to_string()).collect(),
            track_sessions: false,
            usage: None,
            usage_ssh: None,
            quotas: None,
            expected_backups: Vec::new(),
            stale_after_secs: 300,
            backup_max_age_secs: 26 * 3600,
            disk_warn: 0.85,
            disk_crit: 0.95,
            pressure_warn: 10.0,
            pressure_crit: 5.0,
        }
    }
}

impl Settings {
    /// Reads the settings file, which must be owner-only. `None` gives the defaults.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let Some(path) = path else { return Ok(Self::default()) };
        let meta = fs::metadata(path).with_context(|| format!("status config {}", path.display()))?;
        ensure!(meta.is_file(), "status config {} is not a file", path.display());
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "status config {} must be owner-only (chmod 600)",
            path.display()
        );
        let text = fs::read_to_string(path)?;
        let settings: Self =
            serde_json::from_str(&text).with_context(|| format!("parse status config {}", path.display()))?;
        settings.validate()?;
        Ok(settings)
    }

    fn validate(&self) -> Result<()> {
        if let Some(home) = &self.home_assistant {
            home.validate()?;
        }
        if let Some(models) = &self.local_models {
            models.validate()?;
        }
        crate::services::validate(&self.services)?;
        ensure!(self.hosts.len() <= MAX_HOSTS, "at most {MAX_HOSTS} hosts");
        let mut seen = HashSet::new();
        for h in &self.hosts {
            ensure!(
                fleet::valid_alias(&h.id) && h.id.len() <= 64,
                "host id {:?} must be 1-64 chars of [A-Za-z0-9._-]",
                h.id
            );
            ensure!(seen.insert(&h.id), "duplicate host id {:?}", h.id);
            if let Target::Ssh { alias, config } = &h.target {
                ensure!(fleet::valid_alias(alias), "host {:?}: invalid ssh alias", h.id);
                if let Some(path) = config {
                    fleet::trusted_ssh_config(path).with_context(|| format!("host {:?}: ssh config", h.id))?;
                }
            }
        }
        ensure!((10..=86_400).contains(&self.interval_secs), "interval_secs must be 10-86400");
        ensure!(
            (1..=120).contains(&self.host_timeout_secs) && self.host_timeout_secs <= self.interval_secs,
            "host_timeout_secs must be 1-120 and at most interval_secs"
        );
        ensure!(self.agents.len() <= 64, "at most 64 agent names");
        ensure!(
            0.0 < self.disk_warn && self.disk_warn <= self.disk_crit && self.disk_crit <= 1.0,
            "need 0 < disk_warn <= disk_crit <= 1"
        );
        ensure!(self.pressure_warn > 0.0 && self.pressure_crit > 0.0, "pressure thresholds must be positive");
        if let Some(ch) = &self.usage {
            activity::usage_query(ch)?;
            ensure!(
                ch.connection.is_none() || self.usage_ssh.is_none(),
                "usage.connection does not apply with usage_ssh"
            );
        }
        if let Some(u) = &self.usage_ssh {
            u.validate()?;
        }
        if let Some(q) = &self.quotas {
            q.validate()?;
        }
        Ok(())
    }

    /// The usage source, when either usage option is set.
    pub fn usage_source(&self) -> Option<Clickhouse> {
        (self.usage.is_some() || self.usage_ssh.is_some()).then(|| self.usage.clone().unwrap_or_default())
    }

    fn host_timeout(&self) -> Duration {
        Duration::from_secs(self.host_timeout_secs)
    }

    /// Data older than this counts as stale even without an error.
    pub fn max_age(&self) -> u64 {
        2 * self.interval_secs + self.host_timeout_secs
    }
}

// ---------------------------------------------------------------------------
// Cache

/// Last outcome of one source. `data` is the last good value and survives errors.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry<T> {
    pub data: Option<T>,
    /// When `data` was collected.
    pub ok_at: Option<u64>,
    pub attempt_at: Option<u64>,
    /// Error of the latest attempt; None when it succeeded.
    pub error: Option<String>,
}

impl<T> Default for Entry<T> {
    fn default() -> Self {
        Self { data: None, ok_at: None, attempt_at: None, error: None }
    }
}

impl<T> Entry<T> {
    pub(crate) fn record(&mut self, at: u64, result: Result<T, String>) {
        self.attempt_at = Some(at);
        match result {
            Ok(v) => {
                self.data = Some(v);
                self.ok_at = Some(at);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub fn stale(&self, now: u64, max_age: u64) -> bool {
        self.error.is_some() || self.ok_at.is_none_or(|t| now.saturating_sub(t) > max_age)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Round {
    pub started_at: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cache {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<crate::services::Readings>,
    pub hosts: BTreeMap<String, Entry<HostReport>>,
    pub agents: Entry<Vec<AgentProc>>,
    pub usage: Entry<Vec<ModelUsage>>,
    /// Same source as `usage`, served by `/api/cliproxy`. Memory only: MCP parses the persisted
    /// cache on every fleet lookup, and the first round refills this after a restart.
    #[serde(skip)]
    pub cliproxy: Entry<cliproxy::Traffic>,
    /// Served by `/api/quotas`. Memory only, like `cliproxy`.
    #[serde(skip)]
    pub quotas: Entry<quotas::Snapshot>,
    pub gpus: Entry<Vec<Gpu>>,
    pub last_round: Option<Round>,
}

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS status_cache (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             data TEXT NOT NULL,
             saved_at INTEGER NOT NULL
         );",
    )
}

/// Last persisted cache, limited to the configured hosts.
pub fn load_cache(conn: &Connection, settings: &Settings) -> Result<Cache> {
    let text: Option<String> =
        conn.query_row("SELECT data FROM status_cache WHERE id = 1", [], |r| r.get(0)).optional()?;
    let Some(text) = text else { return Ok(Cache::default()) };
    let mut cache: Cache = match serde_json::from_str(&text) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("ignoring unreadable status cache: {e}");
            return Ok(Cache::default());
        }
    };
    cache
        .hosts
        .retain(|id, e| settings.hosts.iter().any(|h| h.id == *id && e.data.as_ref().is_none_or(|r| r.kind == h.kind)));
    // Old snapshots can outlive the collector that included AppImages.
    for r in cache.hosts.values_mut().filter_map(|e| e.data.as_mut()) {
        if r.kind == HostKind::Linux {
            r.storage.retain(|p| !fleet::is_appimage_mount(&p.kind, &p.name));
        }
    }
    Ok(cache)
}

fn save_cache(conn: &Connection, cache: &Cache) -> Result<()> {
    conn.execute(
        "INSERT INTO status_cache (id, data, saved_at) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET data = excluded.data, saved_at = excluded.saved_at",
        params![serde_json::to_string(cache)?, now() as i64],
    )?;
    Ok(())
}

/// Settings plus the live cache, shared by the collector and the HTTP handlers.
pub struct Monitor {
    pub settings: Settings,
    pub cache: RwLock<Cache>,
    pub quota: quotas::Refresher,
}

impl Monitor {
    pub fn new(settings: Settings, cache: Cache) -> Self {
        Self { settings, cache: RwLock::new(cache), quota: quotas::Refresher::default() }
    }

    pub fn snapshot(&self) -> Cache {
        self.cache.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn update(&self, f: impl FnOnce(&mut Cache)) {
        f(&mut self.cache.write().unwrap_or_else(|e| e.into_inner()));
    }

    /// One blocking collection round. Sources run in parallel and each lands in
    /// the cache as soon as it finishes; the round is bounded by the host timeout.
    fn collect_round(&self, power: Option<&crate::power::Power>) {
        let started = Instant::now();
        let at = now();
        let s = &self.settings;
        let sources =
            fleet::ssh_count(&s.hosts) + usize::from(s.quotas.is_some()) + if s.usage_ssh.is_some() { 2 } else { 0 };
        let round = &fleet::SshRound::new(s.host_timeout(), sources);
        thread::scope(|sc| {
            if !s.services.is_empty() {
                sc.spawn(move || {
                    let old = self.cache.read().unwrap_or_else(|e| e.into_inner()).services.clone();
                    let readings = crate::services::collect(&s.services, old, at, s.host_timeout_secs);
                    self.update(|c| c.services = Some(readings));
                });
            }
            for spec in &s.hosts {
                sc.spawn(move || {
                    let kinds = power.map(|p| p.node_lists(&spec.id)).unwrap_or_default();
                    let report = fleet::collect_in(spec, round, &kinds);
                    let result = if report.reachable {
                        Ok(report)
                    } else {
                        let errors: Vec<String> =
                            report.errors.iter().map(|e| format!("{}: {}", e.section, e.message)).collect();
                        Err(if errors.is_empty() { "unreachable".to_string() } else { errors.join("; ") })
                    };
                    self.update(|c| {
                        let entry = c.hosts.entry(spec.id.clone()).or_default();
                        let mut result = result;
                        if entry.error.is_none()
                            && let (Ok(new), Some(old)) = (&mut result, &entry.data)
                            && let Some(dt) = new.collected_at.checked_sub(old.collected_at)
                        {
                            fleet::traffic::sample(&mut new.guests, &old.guests, dt, s.interval_secs);
                        }
                        entry.record(at, result);
                    });
                });
            }
            sc.spawn(move || {
                let r = activity::agents(Path::new("/proc"), &s.agents).map_err(|e| format!("{e:#}"));
                self.update(|c| c.agents.record(at, r));
            });
            sc.spawn(move || {
                let r = Ok(activity::gpus(Path::new("/sys")));
                self.update(|c| c.gpus.record(at, r));
            });
            if let Some(ch) = s.usage_source() {
                let traffic = ch.clone();
                sc.spawn(move || {
                    let r = match &s.usage_ssh {
                        Some(u) => u.fetch(&ch, round),
                        None => activity::usage(&ch),
                    }
                    .map_err(|e| format!("{e:#}"));
                    self.update(|c| c.usage.record(at, r));
                });
                sc.spawn(move || {
                    let r = cliproxy::collect(&traffic, s.usage_ssh.as_ref(), round, at).map_err(|e| format!("{e:#}"));
                    self.update(|c| c.cliproxy.record(at, r));
                });
            }
            if let Some(q) = &s.quotas {
                sc.spawn(move || {
                    let r = q.fetch(round).map_err(|e| format!("{e:#}"));
                    self.update(|c| quotas::store(&mut c.quotas, at, r));
                });
            }
        });
        let duration_ms = started.elapsed().as_millis() as u64;
        self.update(|c| c.last_round = Some(Round { started_at: at, duration_ms }));
    }

    /// Runs a round and persists the cache.
    pub async fn refresh(self: &Arc<Self>, db: &Db, power: Option<Arc<crate::power::Power>>) -> Result<()> {
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || me.collect_round(power.as_deref())).await?;
        let cache = self.snapshot();
        let samples = crate::history::samples(&cache);
        db.call(move |conn| {
            save_cache(conn, &cache)?;
            crate::history::record(conn, &samples, now())
        })
        .await
    }

    /// Background loop: one round every `interval_secs`, never overlapping.
    pub fn spawn(self: Arc<Self>, db: Db, power: Option<Arc<crate::power::Power>>) {
        if self.settings.quotas.is_some() {
            tokio::spawn(quotas::follow(Arc::clone(&self)));
        }
        tokio::spawn(async move {
            let interval = Duration::from_secs(self.settings.interval_secs);
            loop {
                let started = Instant::now();
                if let Err(e) = self.refresh(&db, power.clone()).await {
                    tracing::warn!("status collection: {e:#}");
                }
                tokio::time::sleep(interval.saturating_sub(started.elapsed())).await;
            }
        });
    }

    /// Builds the status from the cache and the database. Fast: no host is contacted.
    pub async fn status(&self, db: &Db) -> Result<Status> {
        let track = self.settings.track_sessions;
        let tables = db.call(move |conn| Tables::read(conn, track)).await?;
        Ok(build(&self.settings, &self.snapshot(), tables, now()))
    }
}

/// Heartbeats, read from the database for each status.
pub struct Tables {
    pub heartbeats: Vec<Heartbeat>,
}

impl Tables {
    pub fn read(conn: &Connection, track_sessions: bool) -> Result<Self> {
        Ok(Self { heartbeats: activity::heartbeats(conn, track_sessions)? })
    }
}

// ---------------------------------------------------------------------------
// Status

#[derive(Debug, Serialize)]
pub struct Status {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_models: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub services: Option<crate::services::Report>,
    pub generated_at: u64,
    pub collector: CollectorInfo,
    pub hosts: Vec<HostStatus>,
    pub guests: Vec<Scoped<Guest>>,
    pub storage: Vec<Scoped<StoragePool>>,
    pub agents: Source<Vec<AgentProc>>,
    /// Session (opt-in) and inference heartbeats.
    pub heartbeats: Vec<Heartbeat>,
    /// Absent unless usage analytics are configured.
    pub usage: Option<Source<Vec<ModelUsage>>>,
    pub gpus: Source<Vec<Gpu>>,
    pub backups: Backups,
    /// Most severe first.
    pub alerts: Vec<Alert>,
}

#[derive(Debug, Serialize)]
pub struct CollectorInfo {
    pub interval_secs: u64,
    pub host_timeout_secs: u64,
    pub last_round: Option<Round>,
}

#[derive(Debug, Serialize)]
pub struct HostStatus {
    pub id: String,
    pub kind: HostKind,
    /// `local` or `ssh`.
    pub transport: &'static str,
    /// True when the latest attempt failed or the data is older than two rounds.
    pub stale: bool,
    pub ok_at: Option<u64>,
    pub attempt_at: Option<u64>,
    pub error: Option<String>,
    /// Last good report without guests, storage and backups (listed at the top level).
    pub report: Option<HostSummary>,
}

#[derive(Debug, Serialize)]
pub struct HostSummary {
    pub collected_at: u64,
    pub collected_us: u64,
    pub duration_ms: u64,
    pub uptime_secs: Option<u64>,
    pub cpu: Option<fleet::CpuUsage>,
    pub memory: Option<fleet::Memory>,
    pub load: Option<fleet::LoadAvg>,
    pub pressure: Option<fleet::Pressure>,
    /// Sections that failed in an otherwise successful collection.
    pub errors: Vec<fleet::CollectError>,
    pub guests: usize,
    pub storage: usize,
}

/// A record from one host's last good report.
#[derive(Debug, Serialize)]
pub struct Scoped<T> {
    pub host: String,
    pub stale: bool,
    #[serde(flatten)]
    pub item: T,
}

#[derive(Debug, Serialize)]
pub struct Source<T> {
    pub stale: bool,
    #[serde(flatten)]
    pub entry: Entry<T>,
}

#[derive(Debug, Serialize)]
pub struct Backups {
    /// vzdump summary per Proxmox host.
    pub hosts: Vec<Scoped<BackupHealth>>,
    pub heartbeats: Vec<Heartbeat>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Warn,
    Critical,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AlertKind {
    Host,
    Source,
    Pressure,
    Disk,
    Storage,
    Backup,
    Stale,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Alert {
    pub severity: Severity,
    pub kind: AlertKind,
    pub subject: String,
    pub message: String,
}

fn alert(severity: Severity, kind: AlertKind, subject: impl Into<String>, message: impl Into<String>) -> Alert {
    Alert { severity, kind, subject: subject.into(), message: message.into() }
}

pub fn build(s: &Settings, cache: &Cache, tables: Tables, now: u64) -> Status {
    use Severity::*;
    let max_age = s.max_age();
    let mut alerts = Vec::new();
    let (mut hosts, mut guests, mut storage, mut backup_hosts) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());

    for spec in &s.hosts {
        let entry = cache.hosts.get(&spec.id).cloned().unwrap_or_default();
        let stale = entry.stale(now, max_age);
        // A Mac that sleeps or leaves the network is expected to go offline.
        let offline = if spec.kind == HostKind::Macos { Warn } else { Critical };
        match (&entry.error, entry.ok_at) {
            (Some(e), Some(t)) => alerts.push(alert(
                offline,
                AlertKind::Host,
                &spec.id,
                format!("unreachable: {e}; showing data from {}s ago", now.saturating_sub(t)),
            )),
            (Some(e), None) => alerts.push(alert(offline, AlertKind::Host, &spec.id, format!("unreachable: {e}"))),
            (None, Some(t)) if stale => alerts.push(alert(
                Warn,
                AlertKind::Stale,
                &spec.id,
                format!("no fresh data for {}s", now.saturating_sub(t)),
            )),
            _ => {}
        }
        let report = entry.data.map(|r| {
            host_alerts(s, &r, &mut alerts, now);
            let summary = HostSummary {
                collected_at: r.collected_at,
                collected_us: r.collected_us.max(r.collected_at.saturating_mul(1_000_000)),
                duration_ms: r.duration_ms,
                uptime_secs: r.uptime_secs,
                cpu: r.cpu,
                memory: r.memory,
                load: r.load,
                pressure: r.pressure,
                errors: r.errors,
                guests: r.guests.len(),
                storage: r.storage.len(),
            };
            let host = || spec.id.clone();
            guests.extend(r.guests.into_iter().map(|mut item| {
                if stale {
                    item.traffic = fleet::traffic::Traffic::default();
                }
                Scoped { host: host(), stale, item }
            }));
            storage.extend(r.storage.into_iter().map(|item| Scoped { host: host(), stale, item }));
            backup_hosts.extend(r.backups.map(|item| Scoped { host: host(), stale, item }));
            summary
        });
        hosts.push(HostStatus {
            id: spec.id.clone(),
            kind: spec.kind,
            transport: match spec.target {
                Target::Local => "local",
                Target::Ssh { .. } => "ssh",
            },
            stale,
            ok_at: entry.ok_at,
            attempt_at: entry.attempt_at,
            error: entry.error,
            report,
        });
    }

    let (backup_beats, heartbeats): (Vec<_>, Vec<_>) =
        tables.heartbeats.into_iter().partition(|h| h.kind == Kind::Backup);
    heartbeat_alerts(s, &backup_beats, &heartbeats, &mut alerts, now);

    for (name, error) in [("agents", &cache.agents.error), ("usage", &cache.usage.error)] {
        if let Some(e) = error {
            alerts.push(alert(Warn, AlertKind::Source, name, e.clone()));
        }
    }
    let usage = s.usage_source().map(|_| Source { stale: cache.usage.stale(now, max_age), entry: cache.usage.clone() });
    alerts.sort_by_key(|a| std::cmp::Reverse(a.severity));

    Status {
        home: s.home_assistant.as_ref().map(|_| true),
        local_models: s.local_models.as_ref().map(|_| true),
        services: crate::services::report(&s.services, cache.services.as_ref(), now, max_age),
        generated_at: now,
        collector: CollectorInfo {
            interval_secs: s.interval_secs,
            host_timeout_secs: s.host_timeout_secs,
            last_round: cache.last_round,
        },
        hosts,
        guests,
        storage,
        agents: Source { stale: cache.agents.stale(now, max_age), entry: cache.agents.clone() },
        heartbeats,
        usage,
        gpus: Source { stale: cache.gpus.stale(now, max_age), entry: cache.gpus.clone() },
        backups: Backups { hosts: backup_hosts, heartbeats: backup_beats },
        alerts,
    }
}

fn host_alerts(s: &Settings, r: &HostReport, out: &mut Vec<Alert>, now: u64) {
    use Severity::*;
    let host = &r.host;
    if let Some(p) = &r.pressure {
        for (name, res) in [("cpu", &p.cpu), ("memory", &p.memory), ("io", &p.io)] {
            let Some(res) = res else { continue };
            let subject = format!("{host}:{name}");
            if let Some(full) = res.full_avg10.filter(|f| *f >= s.pressure_crit) {
                out.push(alert(Critical, AlertKind::Pressure, subject, format!("{name} full pressure {full:.1}%")));
            } else if res.some_avg10 >= s.pressure_warn {
                let some = res.some_avg10;
                out.push(alert(Warn, AlertKind::Pressure, subject, format!("{name} pressure {some:.1}%")));
            }
        }
    }
    for pool in &r.storage {
        let subject = format!("{host}:{}", pool.name);
        let share = fleet::is_network_share(r.kind, &pool.kind);
        if pool.status == StorageStatus::Unavailable {
            let message = if share { "Network share unavailable" } else { "storage unavailable" };
            out.push(alert(Warn, AlertKind::Storage, subject, message));
            continue;
        }
        let Some(frac) = pool.used_fraction() else { continue };
        let sev = if frac >= s.disk_crit {
            Critical
        } else if frac >= s.disk_warn {
            Warn
        } else {
            continue;
        };
        let prefix = if share { "Network share " } else { "" };
        let pct = if (0.995..1.0).contains(&frac) { "<100".into() } else { (frac * 100.0).round().to_string() };
        out.push(alert(sev, AlertKind::Disk, subject, format!("{prefix}{pct}% used")));
    }
    if r.kind == HostKind::Proxmox {
        backup_alerts(s, host, r.backups.as_ref(), out, now);
    }
}

/// vzdump task outcomes only. No tasks seen means unknown, never fine.
fn backup_alerts(s: &Settings, host: &str, b: Option<&BackupHealth>, out: &mut Vec<Alert>, now: u64) {
    use Severity::*;
    let Some(b) = b else {
        out.push(alert(Warn, AlertKind::Backup, host, "vzdump state unknown: task list unavailable"));
        return;
    };
    // A failure counts only when it is known to be newer than the last success.
    let failure = b.last_failure.as_ref().filter(|f| match (f.at, b.last_success_at) {
        (Some(f), Some(ok)) => f > ok,
        (_, None) => true,
        (None, Some(_)) => false,
    });
    if let Some(f) = failure {
        let guest = f.vmid.map(|v| format!(" for {v}")).unwrap_or_default();
        out.push(alert(Critical, AlertKind::Backup, host, format!("newest vzdump{guest} failed: {}", f.status)));
    } else {
        match b.last_success_at {
            Some(t) if now.saturating_sub(t) > s.backup_max_age_secs => {
                let hours = now.saturating_sub(t) / 3600;
                out.push(alert(Warn, AlertKind::Backup, host, format!("last successful vzdump {hours}h ago")));
            }
            Some(_) => {}
            None => out.push(alert(Warn, AlertKind::Backup, host, "vzdump state unknown: no finished tasks seen")),
        }
    }
    if let Some(v) = b.not_in_native_job_vmids.as_ref().filter(|v| !v.is_empty()) {
        let n = v.len();
        out.push(alert(Warn, AlertKind::Backup, host, format!("{n} guests outside native Proxmox backup jobs")));
    }
}

fn heartbeat_alerts(s: &Settings, backups: &[Heartbeat], others: &[Heartbeat], out: &mut Vec<Alert>, now: u64) {
    use Severity::*;
    for h in backups {
        let age = now.saturating_sub(h.at);
        if h.state != "ok" {
            out.push(alert(Critical, AlertKind::Backup, &h.id, format!("backup reported {}", h.state)));
        } else if age > s.backup_max_age_secs {
            out.push(alert(Critical, AlertKind::Backup, &h.id, format!("last backup report {}h ago", age / 3600)));
        }
    }
    for id in &s.expected_backups {
        if !backups.iter().any(|h| h.id == *id) {
            out.push(alert(Critical, AlertKind::Backup, activity::label(id), "expected backup never reported"));
        }
    }
    for h in others {
        let age = now.saturating_sub(h.at);
        if age > s.stale_after_secs {
            let subject = format!("{}:{}", h.kind.as_str(), h.id);
            out.push(alert(Warn, AlertKind::Stale, subject, format!("no heartbeat for {age}s")));
        }
    }
}

// ---------------------------------------------------------------------------
// Triage

#[derive(Serialize)]
struct Triage<'a> {
    schema: &'static str,
    authority: &'static str,
    at: u64,
    alerts: &'a [Alert],
    hosts: &'a [TriageHost<'a>],
    /// Running agent processes by name.
    agents: BTreeMap<&'a str, usize>,
    /// Heartbeats by `kind:state`.
    heartbeats: BTreeMap<String, usize>,
    usage: &'a [ModelUsage],
    gpus: &'a [Gpu],
    /// Entries dropped to fit the size bound.
    omitted: usize,
}

#[derive(Serialize)]
struct TriageHost<'a> {
    id: &'a str,
    stale: bool,
    busy_pct: Option<f64>,
    mem_used_pct: Option<f64>,
    load1: Option<f64>,
}

/// Structured, size-bounded input for an external advisory model. Counts, alerts and
/// sanitized labels only: no session ids, pids or agent requests. Usage and GPUs
/// drop first, then the least severe alerts.
pub fn triage_input(s: &Status, max_bytes: usize) -> Result<String> {
    let usage = s.usage.as_ref().and_then(|u| u.entry.data.as_deref()).unwrap_or(&[]);
    let gpus = s.gpus.entry.data.as_deref().unwrap_or(&[]);
    let mut agents = BTreeMap::new();
    for a in s.agents.entry.data.iter().flatten() {
        *agents.entry(a.name.as_str()).or_insert(0) += 1;
    }
    let mut heartbeats = BTreeMap::new();
    for h in s.heartbeats.iter().chain(&s.backups.heartbeats) {
        *heartbeats.entry(format!("{}:{}", h.kind.as_str(), h.state)).or_insert(0) += 1;
    }
    let hosts: Vec<_> = s
        .hosts
        .iter()
        .map(|h| {
            let r = h.report.as_ref();
            TriageHost {
                id: &h.id,
                stale: h.stale,
                busy_pct: r.and_then(|r| r.cpu.as_ref()).map(|c| c.busy_pct),
                mem_used_pct: r
                    .and_then(|r| r.memory.as_ref())
                    .filter(|m| m.total_bytes > 0)
                    .map(|m| (m.used_bytes as f64 / m.total_bytes as f64 * 1000.0).round() / 10.0),
                load1: r.and_then(|r| r.load.as_ref()).map(|l| l.one),
            }
        })
        .collect();
    let (mut na, mut nu, mut ng) = (s.alerts.len().min(32), usage.len().min(10), gpus.len().min(8));
    let total = s.alerts.len() + usage.len() + gpus.len();
    loop {
        let json = serde_json::to_string(&Triage {
            schema: TRIAGE_SCHEMA,
            authority: TRIAGE_AUTHORITY,
            at: s.generated_at,
            alerts: &s.alerts[..na],
            hosts: &hosts,
            agents: agents.clone(),
            heartbeats: heartbeats.clone(),
            usage: &usage[..nu],
            gpus: &gpus[..ng],
            omitted: total - na - nu - ng,
        })?;
        if json.len() <= max_bytes {
            return Ok(json);
        }
        if nu > 0 {
            nu -= 1;
        } else if ng > 0 {
            ng -= 1;
        } else if na > 0 {
            na -= 1;
        } else {
            bail!("triage input does not fit in {max_bytes} bytes");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::{BackupFailure, CollectError, CpuUsage, PsiResource};

    fn report(host: &str, kind: HostKind) -> HostReport {
        serde_json::from_value(serde_json::json!({
            "host": host, "kind": kind, "collected_at": 1000, "duration_ms": 5, "reachable": true,
            "uptime_secs": 10, "cpu": null, "memory": null, "load": null, "pressure": null,
            "storage": [], "guests": [], "backups": null, "errors": []
        }))
        .unwrap()
    }

    fn ssh(alias: &str) -> Target {
        Target::Ssh { alias: alias.into(), config: None }
    }

    fn settings() -> Settings {
        Settings {
            hosts: vec![
                HostSpec { id: "pve".into(), kind: HostKind::Proxmox, target: ssh("pve") },
                HostSpec { id: "nas".into(), kind: HostKind::Linux, target: ssh("nas") },
                HostSpec { id: "new".into(), kind: HostKind::Linux, target: Target::Local },
                HostSpec { id: "mac".into(), kind: HostKind::Macos, target: ssh("mac") },
            ],
            expected_backups: vec!["notes".into(), "pg".into()],
            ..Settings::default()
        }
    }

    fn tables(heartbeats: Vec<Heartbeat>) -> Tables {
        Tables { heartbeats }
    }

    fn hb(kind: Kind, id: &str, state: &str, at: u64) -> Heartbeat {
        Heartbeat { kind, id: id.into(), state: state.into(), model: None, metrics: BTreeMap::new(), at }
    }

    #[test]
    fn network_mounts_keep_their_own_alerts_and_only_full_disks_show_100_percent() {
        let mut r = report("nas", HostKind::Linux);
        let pool = |name: &str, kind: &str, used| StoragePool {
            name: name.into(),
            kind: kind.into(),
            status: StorageStatus::Available,
            shared: false,
            total_bytes: Some(1000),
            used_bytes: Some(used),
            available_bytes: Some(1000 - used),
        };
        r.storage = vec![
            pool("/", "ext4", 840),
            pool("/mnt/share", "cifs", 880),
            pool("/mnt/files", "fuse.sshfs", 999),
            pool("/srv", "xfs", 1000),
            pool("/tmp/.mount_Example", "fuse.Example.AppImage", 1000),
        ];
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        let mut cache = Cache::default();
        cache.hosts.entry("nas".into()).or_default().record(1000, Ok(r));
        save_cache(&conn, &cache).unwrap();
        let settings = settings();
        let st = build(&settings, &load_cache(&conn, &settings).unwrap(), tables(vec![]), 1001);
        assert_eq!(st.storage.len(), 4);
        let disks: Vec<_> = st.alerts.into_iter().filter(|a| a.kind == AlertKind::Disk).collect();
        assert_eq!(
            disks,
            [
                alert(Severity::Critical, AlertKind::Disk, "nas:/mnt/files", "Network share <100% used"),
                alert(Severity::Critical, AlertKind::Disk, "nas:/srv", "100% used"),
                alert(Severity::Warn, AlertKind::Disk, "nas:/mnt/share", "Network share 88% used"),
            ]
        );
    }

    #[test]
    fn failed_host_keeps_last_good_data_marked_stale() {
        let s = settings();
        let mut cache = Cache::default();
        let mut pve = report("pve", HostKind::Proxmox);
        pve.guests = serde_json::from_value(serde_json::json!([{
            "id": "pve/101", "vmid": 101, "kind": "vm", "name": "web", "node": "pve", "status": "running",
            "template": false, "cpu_pct": 1.0, "cpus": 2.0, "mem_used_bytes": 1, "mem_total_bytes": 2,
            "disk_used_bytes": null, "disk_total_bytes": 3, "uptime_secs": 4
        }]))
        .unwrap();
        pve.storage = vec![StoragePool {
            name: "local".into(),
            kind: "dir".into(),
            status: StorageStatus::Available,
            shared: false,
            total_bytes: Some(100),
            used_bytes: Some(97),
            available_bytes: Some(3),
        }];
        pve.backups = Some(BackupHealth {
            tasks_seen: 2,
            ok: 1,
            failed: 1,
            last_success_at: Some(900),
            last_failure: Some(BackupFailure { at: Some(950), vmid: Some(101), status: "job errors".into() }),
            not_in_native_job_vmids: Some(vec![]),
            ..BackupHealth::default()
        });
        cache.hosts.entry("pve".into()).or_default().record(1000, Ok(pve));
        cache.hosts.entry("pve".into()).or_default().record(1060, Err("transport: ssh connection failed".into()));
        let mut nas = report("nas", HostKind::Linux);
        nas.cpu = Some(CpuUsage { cores: Some(4), busy_pct: 12.0, iowait_pct: Some(0.0), steal_pct: Some(0.0) });
        nas.pressure = Some(fleet::Pressure {
            cpu: None,
            memory: Some(PsiResource { some_avg10: 20.0, some_avg60: 0.0, full_avg10: Some(1.0), full_avg60: None }),
            io: None,
        });
        nas.errors = vec![CollectError { section: "df".into(), message: "exit 1".into() }];
        cache.hosts.entry("nas".into()).or_default().record(1060, Ok(nas));
        cache.hosts.entry("mac".into()).or_default().record(1060, Err("transport: ssh connection failed".into()));

        let st = build(&s, &cache, tables(vec![]), 1070);
        let pve = &st.hosts[0];
        assert!(pve.stale && pve.error.as_deref() == Some("transport: ssh connection failed"));
        assert_eq!((pve.ok_at, pve.attempt_at), (Some(1000), Some(1060)));
        assert_eq!(pve.report.as_ref().unwrap().guests, 1);
        let nas = &st.hosts[1];
        assert!(!nas.stale && nas.report.as_ref().unwrap().errors.len() == 1, "partial success is fresh");
        let new = &st.hosts[2];
        assert!(new.stale && new.report.is_none() && new.error.is_none());

        assert_eq!((st.guests.len(), st.guests[0].host.as_str(), st.guests[0].stale), (1, "pve", true));
        assert_eq!(st.storage[0].host, "pve");
        assert_eq!(st.backups.hosts.len(), 1);

        let got: Vec<_> = st.alerts.iter().map(|a| (a.severity, a.kind, a.subject.as_str())).collect();
        assert_eq!(
            got,
            [
                (Severity::Critical, AlertKind::Host, "pve"),
                (Severity::Critical, AlertKind::Disk, "pve:local"),
                (Severity::Critical, AlertKind::Backup, "pve"),
                (Severity::Critical, AlertKind::Backup, "notes"),
                (Severity::Critical, AlertKind::Backup, "pg"),
                (Severity::Warn, AlertKind::Pressure, "nas:memory"),
                (Severity::Warn, AlertKind::Host, "mac"),
            ]
        );
        assert!(st.alerts[0].message.contains("showing data from 70s ago"));
        let json = serde_json::to_value(&st).unwrap();
        assert_eq!(json["guests"][0]["id"], "pve/101");
        assert!(json["usage"].is_null());
        assert_eq!(json["hosts"][0]["transport"], "ssh");
    }

    #[test]
    fn data_goes_stale_with_age() {
        let s = settings();
        let mut cache = Cache::default();
        cache.hosts.entry("nas".into()).or_default().record(1000, Ok(report("nas", HostKind::Linux)));
        let fresh = build(&s, &cache, tables(vec![]), 1000 + s.max_age());
        assert!(!fresh.hosts[1].stale);
        let old = build(&s, &cache, tables(vec![]), 1001 + s.max_age());
        assert!(old.hosts[1].stale);
        assert!(old.alerts.iter().any(|a| a.kind == AlertKind::Stale && a.subject == "nas"));
    }

    #[test]
    fn heartbeat_alerts_cover_failed_old_missing_and_stale() {
        let s = settings();
        let now = 200_000;
        let beats = vec![
            hb(Kind::Backup, "notes", "ok", now - s.backup_max_age_secs - 1),
            hb(Kind::Backup, "pg", "failed", now),
            hb(Kind::Inference, "vllm", "up", now - s.stale_after_secs - 1),
            hb(Kind::Inference, "llama", "up", now),
        ];
        let st = build(&Settings { hosts: vec![], ..s }, &Cache::default(), tables(beats), now);
        let got: Vec<_> = st.alerts.iter().map(|a| (a.kind, a.subject.as_str())).collect();
        assert_eq!(
            got,
            [(AlertKind::Backup, "notes"), (AlertKind::Backup, "pg"), (AlertKind::Stale, "inference:vllm")]
        );
        assert_eq!((st.backups.heartbeats.len(), st.heartbeats.len()), (2, 2));
    }

    #[test]
    fn source_errors_alert_and_usage_is_opt_in() {
        let mut s = Settings { hosts: vec![], ..Settings::default() };
        let mut cache = Cache::default();
        cache.usage.record(10, Ok(vec![]));
        cache.usage.record(70, Err("clickhouse-client failed".into()));
        let st = build(&s, &cache, tables(vec![]), 80);
        assert!(st.usage.is_none());
        assert_eq!(st.alerts[0].subject, "usage");
        s.usage = Some(Clickhouse::default());
        let st = build(&s, &cache, tables(vec![]), 80);
        let u = st.usage.unwrap();
        assert!(u.stale && u.entry.data == Some(vec![]));
        s.usage = None;
        s.usage_ssh = Some(UsageSsh { ssh_alias: "pve".into(), ctid: 108 });
        assert!(build(&s, &cache, tables(vec![]), 80).usage.is_some());
    }

    #[test]
    fn backup_alerts_never_assume_success() {
        let s = Settings::default();
        let day = 86_400;
        let now = 10 * day;
        let fail = |at| Some(BackupFailure { at, vmid: Some(101), status: "job errors".into() });
        let health =
            |ok: Option<u64>, f| BackupHealth { last_success_at: ok, last_failure: f, ..BackupHealth::default() };
        type Case = (Option<BackupHealth>, &'static [(Severity, &'static str)]);
        let cases: [Case; 7] = [
            (None, &[(Severity::Warn, "vzdump state unknown: task list unavailable")]),
            (Some(health(None, None)), &[(Severity::Warn, "vzdump state unknown: no finished tasks seen")]),
            (Some(health(Some(now - 60), None)), &[]),
            (Some(health(Some(now - 2 * day), None)), &[(Severity::Warn, "last successful vzdump 48h ago")]),
            (Some(health(Some(now - 60), fail(Some(now - 120)))), &[]),
            (
                Some(health(Some(now - 60), fail(Some(now - 30)))),
                &[(Severity::Critical, "newest vzdump for 101 failed: job errors")],
            ),
            (Some(health(None, fail(None))), &[(Severity::Critical, "newest vzdump for 101 failed: job errors")]),
        ];
        for (i, (b, want)) in cases.into_iter().enumerate() {
            let mut out = Vec::new();
            backup_alerts(&s, "pve", b.as_ref(), &mut out, now);
            let got: Vec<_> = out.iter().map(|a| (a.severity, a.message.as_str())).collect();
            assert_eq!(got, want, "case {i}");
        }
        let b = BackupHealth {
            last_success_at: Some(now),
            not_in_native_job_vmids: Some(vec![101, 102]),
            ..BackupHealth::default()
        };
        let mut out = Vec::new();
        backup_alerts(&s, "pve", Some(&b), &mut out, now);
        assert_eq!(out[0].message, "2 guests outside native Proxmox backup jobs");
    }

    #[test]
    fn settings_validation() {
        let parse = |v: serde_json::Value| {
            serde_json::from_value::<Settings>(v).map_err(anyhow::Error::from).and_then(|s| s.validate().map(|_| s))
        };
        let ok = parse(serde_json::json!({
            "hosts": [{"id":"pve","kind":"proxmox","target":{"type":"ssh","alias":"pve.lan"}}],
            "interval_secs": 30, "host_timeout_secs": 20, "track_sessions": true,
            "usage": {"connection": "ro", "window_hours": 6}
        }))
        .unwrap();
        assert_eq!((ok.hosts.len(), ok.usage.unwrap().window_hours), (1, 6));
        assert_eq!(Settings::default().hosts[0].target, Target::Local);
        for bad in [
            serde_json::json!({"hosts": [{"id":"a b","kind":"linux","target":{"type":"local"}}]}),
            serde_json::json!({"hosts": [{"id":"a","kind":"linux","target":{"type":"ssh","alias":"-oProxyCommand=x"}}]}),
            serde_json::json!({"hosts": [{"id":"a","kind":"linux","target":{"type":"ssh","alias":"a","config":"ssh.conf"}}]}),
            serde_json::json!({"hosts": [{"id":"a","kind":"linux","target":{"type":"local"}},{"id":"a","kind":"linux","target":{"type":"local"}}]}),
            serde_json::json!({"interval_secs": 5}),
            serde_json::json!({"interval_secs": 30, "host_timeout_secs": 60}),
            serde_json::json!({"usage": {"model_column": "x; DROP TABLE y"}}),
            serde_json::json!({"usage_ssh": {"ssh_alias": "u@h", "ctid": 108}}),
            serde_json::json!({"usage_ssh": {"ssh_alias": "pve", "ctid": 108}, "usage": {"connection": "ro"}}),
            serde_json::json!({"unknown": 1}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn settings_file_must_be_private_and_cache_round_trips() {
        let dir = std::env::temp_dir().join(format!("superlab-status-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("status.json");
        fs::write(&path, r#"{"hosts":[{"id":"nas","kind":"linux","target":{"type":"local"}}]}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Settings::load(Some(&path)).unwrap_err().to_string().contains("owner-only"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let s = Settings::load(Some(&path)).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        let mut cache = Cache::default();
        cache.hosts.entry("nas".into()).or_default().record(5, Ok(report("nas", HostKind::Linux)));
        cache.hosts.entry("gone".into()).or_default().record(5, Ok(report("gone", HostKind::Linux)));
        save_cache(&conn, &cache).unwrap();
        let loaded = load_cache(&conn, &s).unwrap();
        assert_eq!(loaded.hosts.keys().collect::<Vec<_>>(), ["nas"]);
        assert_eq!(loaded.hosts["nas"].ok_at, Some(5));
    }

    #[test]
    fn triage_input_is_bounded_and_advisory() {
        let s = Settings { hosts: vec![], ..Settings::default() };
        let beats: Vec<_> = (0..200).map(|i| hb(Kind::Inference, &format!("srv-{i}"), "up", 0)).collect();
        let mut beats = beats;
        beats.push(hb(Kind::Backup, "notes", "failed", 1_000_000));
        let st = build(&s, &Cache::default(), tables(beats), 1_000_000);
        assert_eq!(st.alerts[0].severity, Severity::Critical);
        let json = triage_input(&st, 2_000).unwrap();
        assert!(json.len() <= 2_000);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["schema"], TRIAGE_SCHEMA);
        assert!(v["authority"].as_str().unwrap().starts_with("Advisory only"));
        assert_eq!(v["alerts"][0]["subject"], "notes");
        assert!(v["omitted"].as_u64().unwrap() >= 169);
        assert_eq!(v["heartbeats"]["inference:up"], 200);
        assert!(!json.contains("srv-199"));
        assert!(triage_input(&st, 50).is_err());
    }
}
