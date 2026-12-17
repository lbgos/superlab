//! Allow-listed guest power and graceful machine shutdown. Each single-use preview binds
//! the session, target, action and live assessment. Recheck immediately before committing
//! an operation. Never retry writes, even if the connection drops.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::auth::Session;
use crate::fleet::{self, GuestStatus, HostKind, HostSpec, SectionError, Sections, Target};
use crate::ops::Ops;
use crate::status::Settings;
use crate::{ApiError, AppState, now};

mod local;

pub const CONFIG_ENV: &str = "SUPERLAB_POWER_CONFIG";
const MAX_TARGETS: usize = 64;
const MAX_PREVIEWS: usize = 32;
const MAX_TEXT: usize = 64;
const MAX_WARNING: usize = 200;
const SLOT_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// Time the ssh call may take past a guest's own shutdown timeout.
const SEND_MARGIN: Duration = Duration::from_secs(30);
const MACHINE_SEND_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Config

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Container,
    Vm,
    Machine,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Container => "container",
            Kind::Vm => "vm",
            Kind::Machine => "machine",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [Kind::Container, Kind::Vm, Kind::Machine].into_iter().find(|k| k.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MachineCommand {
    /// `/usr/bin/systemctl poweroff` as the ssh user, which must be root.
    SystemctlPoweroff,
    /// `sudo -n /usr/bin/systemctl poweroff` for a sudoers rule that allows exactly that.
    SudoSystemctlPoweroff,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default = "default_ttl")]
    preview_ttl_secs: u64,
    /// Required so that every config names its control plane and dependencies.
    protected: Protected,
    /// Short Proxmox node names for guest-only hosts whose fleet id is an alias.
    #[serde(default)]
    guest_nodes: Vec<GuestNode>,
    targets: Vec<TargetConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestNode {
    host: String,
    hostname: String,
}

fn default_ttl() -> u64 {
    60
}

/// Never targets, whatever the target list says. Hosts need not be fleet hosts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Protected {
    pub hosts: Vec<String>,
    /// Guest ids `<host>/<vmid>`.
    pub guests: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetConfig {
    kind: Kind,
    /// Fleet host id from the status config.
    host: String,
    vmid: Option<u32>,
    /// Guest name exactly as Proxmox reports it.
    name: Option<String>,
    /// Proxmox shutdown timeout for a guest.
    timeout_secs: Option<u32>,
    /// `uname -n` of a machine, without the domain.
    hostname: Option<String>,
    command: Option<MachineCommand>,
    /// Shown with every preview, e.g. the services other hosts use.
    warning: Option<String>,
    /// Forge worker id whose queued and running jobs block this target.
    forge_worker: Option<String>,
}

/// What clients see of a target.
#[derive(Debug, Clone, Serialize)]
pub struct TargetView {
    pub id: String,
    pub kind: Kind,
    pub host: String,
    pub vmid: Option<u32>,
    pub name: String,
    pub command: String,
    pub warning: Option<String>,
}

struct PowerTarget {
    view: TargetView,
    spec: HostSpec,
    /// Guest shutdown timeout.
    timeout_secs: u32,
    machine: Option<MachineCommand>,
    forge_worker: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    #[default]
    Shutdown,
    Restart,
    ForceStop,
}

impl Action {
    fn expected(self) -> GuestStatus {
        match self {
            Self::Start | Self::Restart => GuestStatus::Running,
            Self::Shutdown | Self::ForceStop => GuestStatus::Stopped,
        }
    }
}

impl PowerTarget {
    fn for_action(&self, action: Action) -> Result<TargetView, ApiError> {
        let mut view = self.view.clone();
        if action != Action::Shutdown {
            let id = view.vmid.ok_or_else(|| ApiError::bad_request("machines only support shutdown"))?;
            let tool = if view.kind == Kind::Container { "/usr/sbin/pct" } else { "/usr/sbin/qm" };
            view.command = match action {
                Action::Start => format!("{tool} start {id}"),
                Action::Restart => format!("{tool} reboot {id} --timeout {}", self.timeout_secs),
                Action::ForceStop => format!("{tool} stop {id}"),
                Action::Shutdown => unreachable!(),
            };
        }
        Ok(view)
    }

    fn send_timeout(&self) -> Duration {
        match self.view.kind {
            Kind::Machine => MACHINE_SEND_TIMEOUT,
            _ => Duration::from_secs(self.timeout_secs.into()) + SEND_MARGIN,
        }
    }
}

/// Default command for the target and for pre-action clients.
fn command_for(kind: Kind, vmid: u32, timeout_secs: u32, machine: Option<MachineCommand>) -> String {
    match (kind, machine) {
        (Kind::Container, _) => format!("/usr/sbin/pct shutdown {vmid} --timeout {timeout_secs} --forceStop 0"),
        (Kind::Vm, _) => format!("/usr/sbin/qm shutdown {vmid} --timeout {timeout_secs} --forceStop 0"),
        (Kind::Machine, Some(MachineCommand::SudoSystemctlPoweroff)) => "sudo -n /usr/bin/systemctl poweroff".into(),
        (Kind::Machine, _) => "/usr/bin/systemctl poweroff".into(),
    }
}

fn plain(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

fn host_id(s: &str) -> bool {
    fleet::valid_alias(s) && s.len() <= MAX_TEXT
}

fn guest_id(s: &str) -> bool {
    s.split_once('/').is_some_and(|(h, v)| host_id(h) && v.parse::<u32>().is_ok_and(|n| n.to_string() == v))
}

fn resolve(c: TargetConfig, settings: &Settings, protected: &Protected, ops: bool) -> Result<PowerTarget> {
    let spec =
        settings.hosts.iter().find(|h| h.id == c.host).with_context(|| format!("unknown fleet host {:?}", c.host))?;
    ensure!(matches!(spec.target, Target::Ssh { .. }), "{}: power targets must be reached over ssh", c.host);
    if let Some(w) = &c.warning {
        ensure!(plain(w, MAX_WARNING), "{}: warning must be 1-{MAX_WARNING} printable chars", c.host);
    }
    if let Some(w) = &c.forge_worker {
        ensure!(host_id(w), "{}: invalid forge_worker", c.host);
        ensure!(ops, "{}: forge_worker needs the ops config", c.host);
    }
    let (id, vmid, name, timeout_secs) = match c.kind {
        Kind::Container | Kind::Vm => {
            ensure!(spec.kind == HostKind::Proxmox, "{}: guests need a Proxmox host", c.host);
            ensure!(c.hostname.is_none() && c.command.is_none(), "{}: hostname and command are for machines", c.host);
            let vmid =
                c.vmid.filter(|v| (100..=999_999_999).contains(v)).context("guest vmid must be 100-999999999")?;
            let name = c.name.filter(|n| plain(n, MAX_TEXT)).context("guest name is required")?;
            let timeout = c.timeout_secs.filter(|t| (10..=600).contains(t)).context("timeout_secs must be 10-600")?;
            let id = format!("{}/{vmid}", c.host);
            ensure!(!protected.guests.contains(&id), "{id} is protected");
            (id, Some(vmid), name, timeout)
        }
        Kind::Machine => {
            ensure!(
                matches!(spec.kind, HostKind::Linux | HostKind::Proxmox),
                "{}: only Linux and Proxmox machines are supported",
                c.host
            );
            ensure!(
                c.vmid.is_none() && c.name.is_none() && c.timeout_secs.is_none(),
                "{}: vmid, name and timeout_secs are for guests",
                c.host
            );
            ensure!(c.command.is_some(), "{}: machine command is required", c.host);
            let hostname = c.hostname.filter(|h| host_id(h)).context("machine hostname is required")?;
            ensure!(!protected.hosts.contains(&c.host), "{} is protected", c.host);
            (c.host.clone(), None, hostname, 0)
        }
    };
    let command = command_for(c.kind, vmid.unwrap_or_default(), timeout_secs, c.command);
    Ok(PowerTarget {
        view: TargetView { id, kind: c.kind, host: c.host, vmid, name, command, warning: c.warning },
        spec: spec.clone(),
        timeout_secs,
        machine: c.command,
        forge_worker: c.forge_worker,
    })
}

// ---------------------------------------------------------------------------
// Transport

/// Result of sending one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sent {
    /// ssh never started, so nothing reached the host.
    NotStarted,
    /// The preview expired while waiting to start ssh.
    Expired,
    Exited(i32),
    Refused(String),
    /// ssh failed or the connection closed: the command may or may not have run.
    Lost,
    TimedOut,
}

pub(crate) trait Transport: Send + Sync {
    /// Runs the fixed read-only probe script and returns its stdout. Never echoes host output in errors.
    fn probe(&self, host: &HostSpec, script: &str) -> Result<String, String>;
    /// Sends one command once. Never retries.
    fn send(&self, host: &HostSpec, command: &str, timeout: Duration, expires_at: u64) -> Sent;
}

/// The fleet's own ssh aliases, configs and known hosts, with the fleet's connection pacing.
struct Ssh;

fn ssh_for(host: &HostSpec, timeout: Duration, remote: &str) -> Result<Command> {
    match &host.target {
        Target::Ssh { alias, config } => fleet::ssh_command(alias, config.as_deref(), timeout, remote),
        Target::Local => bail!("power targets must be reached over ssh"),
    }
}

impl Transport for Ssh {
    fn probe(&self, host: &HostSpec, script: &str) -> Result<String, String> {
        let round = fleet::SshRound::power(PROBE_TIMEOUT);
        let out = round.run(script.as_bytes(), |t| ssh_for(host, t, "sh -s")).map_err(|e| {
            tracing::warn!(host = %host.id, "power probe: {e:#}");
            "probe could not run".to_string()
        })?;
        match out.exit_code {
            _ if out.timed_out => Err("probe timed out".into()),
            _ if out.truncated => Err("probe output limit reached".into()),
            Some(0) => Ok(out.stdout),
            Some(255) => Err("ssh connection failed".into()),
            Some(code) => Err(format!("probe exited {code}")),
            None => Err("probe was killed".into()),
        }
    }

    fn send(&self, host: &HostSpec, command: &str, timeout: Duration, expires_at: u64) -> Sent {
        let cmd = match ssh_for(host, timeout, command) {
            Ok(cmd) => cmd,
            Err(e) => {
                tracing::warn!(host = %host.id, "power send: {e:#}");
                return Sent::NotStarted;
            }
        };
        let remaining =
            Duration::from_micros(expires_at.saturating_mul(1_000_000).saturating_sub(fleet::unix_micros()));
        if fleet::wait_for_ssh_slot(remaining.min(SLOT_TIMEOUT)).is_err() || now() >= expires_at {
            return Sent::Expired;
        }
        send_result(fleet::run_power(cmd, timeout))
    }
}

/// Never store arbitrary host diagnostics. Only emit fixed, recognizable reasons.
fn refusal(stderr: &str) -> Option<&'static str> {
    if crate::mcp::secret_like(stderr) {
        return None;
    }
    let lower = stderr.to_ascii_lowercase();
    [
        ("already running", "guest already running"),
        ("not running", "guest not running"),
        ("is locked", "guest is locked"),
        ("can't lock", "guest is locked"),
        ("shutdown timeout", "guest shutdown timeout"),
        ("got timeout", "operation timeout"),
        ("does not exist", "guest does not exist"),
        ("no such file", "file not found"),
        ("permission denied", "permission denied"),
        ("no space left", "no space left"),
        ("not enough memory", "not enough memory"),
        ("out of memory", "out of memory"),
        ("ha managed", "managed by HA"),
    ]
    .into_iter()
    .find_map(|(needle, reason)| lower.contains(needle).then_some(reason))
}

fn send_result(result: Result<fleet::RunOutput>) -> Sent {
    match result {
        // The bounded runner can also fail after spawn, e.g. while waiting for ssh.
        Err(_) => Sent::Lost,
        Ok(out) if out.timed_out => Sent::TimedOut,
        Ok(out) if out.truncated => Sent::Lost,
        Ok(out) => match out.exit_code {
            None => Sent::Lost,
            Some(code) if code != 0 => {
                // Proxmox can also exit 255. Only attribute that code to the guest
                // when there is a specific Proxmox diagnosis, never an SSH error.
                let line = out.stderr.trim().lines().next_back().unwrap_or_default();
                let stopped = match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                    ["CT" | "VM", id, "not", "running"] => id.parse::<u32>().is_ok(),
                    ["stopping", "CT", id, "failed:", "CT", guest, "not", "running"] => {
                        id == guest && id.parse::<u32>().is_ok()
                    }
                    _ => false,
                };
                let missing = line.starts_with("Configuration file 'nodes/") && line.ends_with(".conf' does not exist");
                let pve_error = stopped
                    || missing
                    || line.starts_with("TASK ERROR:")
                    || line.contains("is locked")
                    || line.contains("already running")
                    || line.contains("shutdown timeout");
                if code == 255 && !pve_error {
                    Sent::Lost
                } else {
                    refusal(line).map_or(Sent::Exited(code), |reason| Sent::Refused(reason.into()))
                }
            }
            Some(code) => Sent::Exited(code),
        },
    }
}

// ---------------------------------------------------------------------------
// Probe

const PROBE_BASE: &str = r#"export LC_ALL=C
node=$(uname -n) || exit 1
s hostname printf '%s\n' "$node"
s sessions who
"#;
const PROBE_PVE: &str = r#"node=${node%%.*}
s pve_guests timeout 8 pvesh get /cluster/resources --type vm --output-format json
s pve_active timeout 8 pvesh get "/nodes/$node/tasks" --source active --output-format json
"#;
const PROBE_ZFS: &str = "s zpool timeout 8 zpool status\n";
const PROBE_SUDO: &str = "s sudo_poweroff sudo -n -l /usr/bin/systemctl poweroff\n";

/// Fixed per target shape; no target value appears in it.
fn probe_script(t: &PowerTarget) -> String {
    let mut s = format!("{}{PROBE_BASE}", fleet::SECTION_FN);
    if t.spec.kind == HostKind::Proxmox {
        s.push_str(PROBE_PVE);
        if t.view.kind != Kind::Container {
            s.push_str(fleet::PROBE_QEMU);
        }
        if t.view.kind != Kind::Vm {
            s.push_str(fleet::PROBE_LXC);
        }
    }
    if t.view.kind == Kind::Machine {
        s.push_str(PROBE_ZFS);
    }
    if t.machine == Some(MachineCommand::SudoSystemctlPoweroff) {
        s.push_str(PROBE_SUDO);
    }
    s
}

// Taken from the node during the final identity check, never from the preview.
// A running status alone says nothing about whether reboot happened.
#[derive(Debug, Default, Clone, Copy)]
struct Runtime {
    pid: Option<u64>,
    uptime: Option<u64>,
}

impl Runtime {
    fn changed(self, after: Self) -> bool {
        self.pid.zip(after.pid).is_some_and(|(a, b)| a != b)
            || self.uptime.zip(after.uptime).is_some_and(|(a, b)| b < a)
    }
}

#[derive(Debug, Clone)]
struct ObservedGuest {
    vmid: u32,
    kind: Kind,
    name: Option<String>,
    status: GuestStatus,
    template: bool,
    runtime: Runtime,
    lock: Option<String>,
    ha: Option<String>,
}

#[derive(Debug, Default)]
struct Observation {
    hostname: Option<String>,
    sessions: Option<u32>,
    guests: Vec<ObservedGuest>,
    /// Active Proxmox tasks as (type, id).
    tasks: Vec<(String, String)>,
    /// ZFS scans in progress as (scrub|resilver, pool).
    scans: Vec<(String, String)>,
    sudo_ok: Option<bool>,
    /// Sections that failed or did not parse.
    problems: Vec<String>,
}

fn observe(out: &str, t: &PowerTarget) -> Observation {
    let sections = Sections::parse(out);
    let mut o = Observation::default();
    let mut problems = Vec::new();
    let mut problem = |name: &str| problems.push(name.to_string());
    // The fleet parser keeps the last occurrence. Never let a second section hide a blocker.
    let mut seen = HashSet::new();
    if out.lines().filter_map(|l| l.strip_prefix("@@begin ")).any(|s| !seen.insert(s.trim())) {
        problem("duplicate section");
    }
    match sections.get("hostname").map(|b| b.trim_end_matches('\n')) {
        Ok(host) if host.split('.').all(host_id) => o.hostname = host.split('.').next().map(str::to_owned),
        _ => problem("hostname"),
    }
    o.sessions = sections.get("sessions").ok().map(|b| b.lines().filter(|l| !l.trim().is_empty()).count() as u32);
    if t.spec.kind == HostKind::Proxmox {
        if let Some(node) = &o.hostname {
            match sections.get("pve_guests").ok().and_then(|b| parse_guests(b, node).ok()) {
                Some(guests) => o.guests = guests,
                None => problem("pve_guests"),
            }
        }
        if t.view.kind == Kind::Machine {
            if check_local_guests(&sections, &o.guests).is_err() {
                problem("local guest lists");
            }
        } else if let Some(g) = o.guests.iter_mut().find(|g| Some(g.vmid) == t.view.vmid && g.kind == t.view.kind) {
            // Keep cluster HA, lock and template safeguards. The cluster's power
            // state can lag even after pct/qm has returned and the node has settled.
            match local_guest(&sections, &t.view) {
                Ok(Some(local)) if local.name == g.name => {
                    g.status = local.status;
                    g.runtime = local.runtime;
                    g.template |= local.template;
                    g.lock = local.lock.or(g.lock.take());
                    g.ha = local.ha.or(g.ha.take());
                }
                Ok(None) => o.guests.retain(|g| Some(g.vmid) != t.view.vmid),
                _ => problem("node guest"),
            }
        }
        match sections.get("pve_active").map_err(|_| ()).and_then(|b| parse_tasks(b).map_err(|_| ())) {
            Ok(tasks) => o.tasks = tasks,
            Err(()) => problem("pve_active"),
        }
    }
    if t.view.kind == Kind::Machine {
        if o.sessions.is_none() {
            problem("sessions");
        }
        match sections.get("zpool") {
            Ok(body) => o.scans = parse_scans(body),
            Err(SectionError::Exit(127)) => {}
            Err(_) => problem("zpool"),
        }
    }
    if t.machine == Some(MachineCommand::SudoSystemctlPoweroff) {
        match sections.get("sudo_poweroff") {
            Ok(_) => o.sudo_ok = Some(true),
            Err(SectionError::Exit(_)) => o.sudo_ok = Some(false),
            Err(_) => problem("sudo_poweroff"),
        }
    }
    o.problems = problems;
    o
}

fn clip(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn num(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) if s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        _ => None,
    }
}

fn text(v: Option<&Value>) -> Option<String> {
    v?.as_str().map(|s| clip(s.trim(), MAX_TEXT)).filter(|s| !s.is_empty())
}

fn json_array(body: &str) -> Result<Vec<Value>> {
    match serde_json::from_str(body.trim())? {
        Value::Array(items) => Ok(items),
        _ => bail!("expected a JSON array"),
    }
}

fn guest_state(it: &Value) -> Result<(u32, GuestStatus)> {
    let vmid = num(it.get("vmid")).filter(|n| (100..=999_999_999).contains(n)).context("invalid vmid")?;
    let status = match it.get("status").and_then(Value::as_str) {
        Some("running") => GuestStatus::Running,
        Some("stopped") => GuestStatus::Stopped,
        Some("paused" | "suspended") => GuestStatus::Paused,
        Some("unknown") => GuestStatus::Unknown,
        _ => bail!("invalid guest status"),
    };
    Ok((vmid as u32, status))
}

/// A valid cluster snapshot can still omit a guest or lag behind a local start.
/// Before host power-off require both node APIs to agree, including on empty lists.
fn check_local_guests(sections: &Sections, guests: &[ObservedGuest]) -> Result<()> {
    let mut expected: HashMap<_, _> = guests.iter().map(|g| (g.vmid, (g.kind, g.status))).collect();
    for (name, kind) in [("pve_qemu", Kind::Vm), ("pve_lxc", Kind::Container)] {
        for it in json_array(sections.get(name).ok().context("missing local guests")?)? {
            let (vmid, status) = guest_state(&it)?;
            ensure!(expected.remove(&vmid) == Some((kind, status)), "local guest mismatch");
        }
    }
    ensure!(expected.is_empty(), "incomplete local inventory");
    Ok(())
}

/// Guests on `node` from `pvesh get /cluster/resources --type vm`.
fn parse_guests(body: &str, node: &str) -> Result<Vec<ObservedGuest>> {
    let mut out = Vec::new();
    for it in json_array(body)? {
        let owner = it.get("node").and_then(Value::as_str).context("missing guest node")?;
        ensure!(host_id(owner) && !owner.contains('.'), "invalid guest node");
        if owner != node {
            ensure!(!owner.eq_ignore_ascii_case(node), "ambiguous guest node");
            continue;
        }
        let kind = match it.get("type").and_then(Value::as_str) {
            Some("lxc") => Kind::Container,
            Some("qemu") => Kind::Vm,
            _ => bail!("invalid guest type"),
        };
        out.push(parse_guest(&it, kind)?);
    }
    out.sort_by_key(|g| g.vmid);
    ensure!(out.windows(2).all(|pair| pair[0].vmid != pair[1].vmid), "duplicate local vmid");
    Ok(out)
}

fn parse_guest(it: &Value, kind: Kind) -> Result<ObservedGuest> {
    let (vmid, status) = guest_state(it)?;
    let template = match it.get("template") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(v) => num(Some(v)).filter(|n| *n <= 1).context("invalid template flag")? == 1,
    };
    let field = |key: &str| -> Result<Option<String>> {
        let Some(v) = it.get(key) else { return Ok(None) };
        let s = v.as_str().filter(|s| plain(s, MAX_TEXT)).context("invalid guest field")?;
        Ok(Some(s.to_owned()))
    };
    Ok(ObservedGuest {
        vmid,
        kind,
        name: field("name")?,
        status,
        template,
        runtime: Runtime { pid: num(it.get("pid")).filter(|p| *p > 0), uptime: num(it.get("uptime")) },
        lock: field("lock")?,
        ha: field("hastate")?,
    })
}

/// A missing row in a valid node list is different from an unreadable list.
fn local_guest(sections: &Sections, view: &TargetView) -> Result<Option<ObservedGuest>> {
    let section = if view.kind == Kind::Container { "pve_lxc" } else { "pve_qemu" };
    let mut found = None;
    for row in json_array(sections.get(section).ok().context("node unavailable")?)? {
        let id = num(row.get("vmid")).filter(|n| (100..=999_999_999).contains(n)).context("invalid vmid")?;
        if Some(id) == view.vmid.map(u64::from) {
            ensure!(found.is_none(), "duplicate local vmid");
            found = Some(parse_guest(&row, view.kind)?);
        }
    }
    Ok(found)
}

/// Active tasks from `pvesh get /nodes/<node>/tasks --source active`.
fn parse_tasks(body: &str) -> Result<Vec<(String, String)>> {
    let mut tasks: Vec<_> = json_array(body)?
        .iter()
        .map(|t| (text(t.get("type")).unwrap_or_else(|| "task".into()), text(t.get("id")).unwrap_or_default()))
        .collect();
    tasks.sort();
    Ok(tasks)
}

/// Pools whose `zpool status` scan line says a scrub or resilver is in progress.
fn parse_scans(body: &str) -> Vec<(String, String)> {
    let mut pool = String::new();
    let mut out = Vec::new();
    for line in body.lines().map(str::trim) {
        if let Some(p) = line.strip_prefix("pool:") {
            pool = clip(p.trim(), MAX_TEXT);
        } else if let Some(scan) = line.strip_prefix("scan:")
            && scan.contains("in progress")
        {
            let kind = if scan.contains("resilver") { "resilver" } else { "scrub" };
            out.push((kind.to_string(), pool.clone()));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Assessment

#[derive(Debug, Clone, Default, Serialize)]
pub struct Identity {
    pub hostname: Option<String>,
    pub vmid: Option<u32>,
    pub kind: Option<Kind>,
    pub name: Option<String>,
    pub status: Option<GuestStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GuestView {
    pub id: String,
    pub vmid: u32,
    pub kind: Kind,
    pub name: Option<String>,
    pub status: GuestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ha: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveJob {
    pub source: &'static str,
    pub kind: String,
    pub subject: String,
    pub blocking: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Blocker {
    pub code: &'static str,
    pub message: String,
}

/// Observed identity and impact. Preview and execute must produce the same one.
#[derive(Debug, Clone, Serialize)]
pub struct Assessment {
    #[serde(skip)]
    runtime: Runtime,
    pub identity: Identity,
    pub guests: Vec<GuestView>,
    pub sessions: Option<u32>,
    pub active_jobs: Vec<ActiveJob>,
    pub warnings: Vec<String>,
    pub blockers: Vec<Blocker>,
}

impl Assessment {
    fn block(&mut self, code: &'static str, message: String) {
        self.blockers.push(Blocker { code, message });
    }

    fn fingerprint(&self) -> String {
        hex(&Sha256::digest(serde_json::to_vec(self).unwrap_or_default()))
    }
}

fn status_word(s: GuestStatus) -> &'static str {
    match s {
        GuestStatus::Running => "running",
        GuestStatus::Stopped => "stopped",
        GuestStatus::Paused => "paused",
        GuestStatus::Unknown => "unknown",
        GuestStatus::Missing => "missing",
    }
}

/// Queued and running Forge jobs on the target's worker, when it names one.
type ForgeJobs = Option<Result<Vec<ActiveJob>, ()>>;

fn assess(
    t: &PowerTarget,
    action: Action,
    probe: Result<Observation, String>,
    protected: &Protected,
    forge: ForgeJobs,
) -> Assessment {
    let v = &t.view;
    let mut a = Assessment {
        runtime: Runtime::default(),
        identity: Identity::default(),
        guests: Vec::new(),
        sessions: None,
        active_jobs: Vec::new(),
        warnings: v.warning.iter().cloned().collect(),
        blockers: Vec::new(),
    };
    let o = match probe {
        Ok(o) => o,
        Err(e) => {
            a.block("inventory_unavailable", format!("Unavailable · {e}"));
            return a;
        }
    };
    if !o.problems.is_empty() {
        a.block("inventory_unavailable", format!("Incomplete · {}", o.problems.join(", ")));
    }
    a.identity.hostname = o.hostname.clone();
    let guest_view = |g: &ObservedGuest| GuestView {
        id: format!("{}/{}", v.host, g.vmid),
        vmid: g.vmid,
        kind: g.kind,
        name: g.name.clone(),
        status: g.status,
        lock: g.lock.clone(),
        ha: g.ha.clone(),
    };
    match v.kind {
        Kind::Machine => {
            a.identity.kind = Some(Kind::Machine);
            a.identity.name = o.hostname.clone();
            a.identity.status = o.hostname.as_ref().map(|_| GuestStatus::Running);
            a.sessions = o.sessions;
            if protected.hosts.contains(&v.host) {
                a.block("protected_host", format!("Protected · {}", v.host));
            }
            if o.hostname.as_deref() != Some(v.name.as_str()) {
                let seen = o.hostname.as_deref().unwrap_or("nothing");
                a.block("identity_mismatch", format!("Host mismatch · {seen}"));
            }
            let mut up = Vec::new();
            for g in &o.guests {
                let view = guest_view(g);
                if g.status != GuestStatus::Stopped {
                    if protected.guests.contains(&view.id) {
                        let name = g.name.as_deref().unwrap_or(&view.id);
                        let msg = format!("Protected · {name} · {}", status_word(g.status));
                        a.block("protected_guest", msg);
                    }
                    up.push(view.name.clone().unwrap_or_else(|| view.id.clone()));
                }
                a.guests.push(view);
            }
            if !up.is_empty() {
                let msg = format!("Guests not stopped · {}", up.join(", "));
                a.block("guests_running", msg);
            }
            for (kind, subject) in &o.tasks {
                a.active_jobs.push(ActiveJob {
                    source: "proxmox",
                    kind: kind.clone(),
                    subject: subject.clone(),
                    blocking: true,
                });
            }
            if !o.tasks.is_empty() {
                a.block("task_active", format!("Proxmox busy · {} active", o.tasks.len()));
            }
            for (kind, pool) in &o.scans {
                a.active_jobs.push(ActiveJob {
                    source: "zfs",
                    kind: kind.clone(),
                    subject: pool.clone(),
                    blocking: true,
                });
                a.block("scrub_active", format!("ZFS {kind} · {pool}"));
            }
            if t.machine == Some(MachineCommand::SudoSystemctlPoweroff) && o.sudo_ok == Some(false) {
                let msg = "Power-off denied · sudo password required".into();
                a.block("sudo_not_permitted", msg);
            }
        }
        Kind::Container | Kind::Vm => {
            let vmid = v.vmid.unwrap_or_default();
            a.identity.vmid = Some(vmid);
            if protected.guests.contains(&v.id) {
                a.block("protected_guest", format!("Protected · {}", v.name));
            }
            match o.guests.iter().find(|g| g.vmid == vmid) {
                None => {
                    if o.problems.is_empty() {
                        a.block("identity_mismatch", format!("Missing · {}", v.name));
                    }
                }
                Some(g) => {
                    a.runtime = g.runtime;
                    a.identity.kind = Some(g.kind);
                    a.identity.name = g.name.clone();
                    a.identity.status = Some(g.status);
                    a.guests.push(guest_view(g));
                    if g.kind != v.kind {
                        let msg = format!("Type mismatch · {}", v.name);
                        a.block("identity_mismatch", msg);
                    }
                    if g.name.as_deref() != Some(v.name.as_str()) {
                        let seen = g.name.as_deref().unwrap_or("unnamed");
                        a.block("identity_mismatch", format!("Name mismatch · {seen}"));
                    }
                    if g.template {
                        a.block("template", format!("Template · {}", v.name));
                    }
                    if action == Action::Start {
                        if g.status != GuestStatus::Stopped {
                            a.block("not_stopped", format!("{} · {}", v.name, status_word(g.status)));
                        }
                    } else if g.status != GuestStatus::Running {
                        a.block("not_running", format!("{} · {}", v.name, status_word(g.status)));
                    }
                    if let Some(lock) = &g.lock {
                        a.block("locked", format!("Locked · {lock}"));
                    }
                    if let Some(ha) = &g.ha {
                        a.block("ha_managed", format!("HA managed · {ha}"));
                    }
                }
            }
            let own = vmid.to_string();
            for (kind, subject) in &o.tasks {
                let blocking = *subject == own;
                a.active_jobs.push(ActiveJob {
                    source: "proxmox",
                    kind: kind.clone(),
                    subject: subject.clone(),
                    blocking,
                });
                if blocking {
                    a.block("task_active", format!("Proxmox busy · {kind}"));
                }
            }
        }
    }
    match forge {
        None => {}
        Some(Ok(jobs)) => {
            if !jobs.is_empty() {
                let worker = t.forge_worker.as_deref().unwrap_or_default();
                a.block("forge_job_active", format!("Forge busy · {worker}"));
            }
            a.active_jobs.extend(jobs);
        }
        Some(Err(())) => a.block("inventory_unavailable", "Forge jobs unavailable".into()),
    }
    a
}

// ---------------------------------------------------------------------------
// Service

struct Pending {
    action: Action,
    target: String,
    session: Vec<u8>,
    fingerprint: String,
    expires_at: u64,
}

enum Taken {
    Ok(Pending),
    /// Never issued, expired or already used.
    Missing,
    OtherSession,
}

/// Independent guests may run in parallel. A machine power-off is always exclusive.
/// No command waits in a backlog past its preview or authentication deadline.
const MAX_CONCURRENT: usize = 4;

#[derive(Default)]
struct Active {
    guests: HashSet<String>,
    machine: bool,
}

impl Active {
    fn slots(&self) -> usize {
        if self.machine { 0 } else { MAX_CONCURRENT - self.guests.len() }
    }

    fn allows(&self, t: &TargetView) -> bool {
        if t.kind == Kind::Machine {
            self.slots() == MAX_CONCURRENT
        } else {
            self.slots() > 0 && !self.guests.contains(&t.id)
        }
    }
}

struct Reservation {
    active: Arc<Mutex<Active>>,
    guest: Option<String>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(id) = &self.guest {
            active.guests.remove(id);
        } else {
            active.machine = false;
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PreviewView {
    pub action: Action,
    pub target: TargetView,
    pub observed_at: u64,
    #[serde(flatten)]
    pub assessment: Assessment,
    pub preview_id: Option<String>,
    pub confirm_text: String,
    pub expires_at: u64,
}

pub struct Power {
    local: local::Local,
    ttl: u64,
    protected: Protected,
    node_names: HashMap<String, String>,
    targets: Vec<PowerTarget>,
    transport: Arc<dyn Transport>,
    ops: Option<Arc<Ops>>,
    previews: Mutex<HashMap<String, Pending>>,
    // Only duplicate requests wait for one another, through recheck and the insert.
    submissions: Mutex<HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    preview_slots: Arc<tokio::sync::Semaphore>,
    active: Arc<Mutex<Active>>,
}

impl Power {
    /// Loads the config named by `SUPERLAB_POWER_CONFIG`; `None` when unset.
    pub fn from_env(settings: &Settings, ops: Option<Arc<Ops>>) -> Result<Option<Arc<Self>>> {
        std::env::var_os(CONFIG_ENV).map(|p| Self::load(Path::new(&p), settings, ops).map(Arc::new)).transpose()
    }

    pub fn load(path: &Path, settings: &Settings, ops: Option<Arc<Ops>>) -> Result<Self> {
        let mut file = crate::advice::owner_only(path).context("power config")?;
        let mut raw = Vec::new();
        (&mut file).take(64 << 10).read_to_end(&mut raw)?;
        let c: FileConfig = serde_json::from_slice(&raw).context("parse power config")?;
        Self::new(c, settings, ops, Arc::new(Ssh))
    }

    fn new(c: FileConfig, settings: &Settings, ops: Option<Arc<Ops>>, transport: Arc<dyn Transport>) -> Result<Self> {
        ensure!((15..=300).contains(&c.preview_ttl_secs), "preview_ttl_secs must be 15-300");
        for h in &c.protected.hosts {
            ensure!(host_id(h), "protected host {h:?} must be 1-64 chars of [A-Za-z0-9._-]");
        }
        for g in &c.protected.guests {
            ensure!(guest_id(g), "protected guest {g:?} must be <host>/<vmid>");
        }
        ensure!((1..=MAX_TARGETS).contains(&c.targets.len()), "1-{MAX_TARGETS} targets");
        let mut targets: Vec<PowerTarget> = Vec::new();
        for tc in c.targets {
            let t = resolve(tc, settings, &c.protected, ops.is_some())?;
            ensure!(targets.iter().all(|o| o.view.id != t.view.id), "duplicate target {}", t.view.id);
            targets.push(t);
        }
        // Machine targets already pin their node. Guest-only hosts default to their
        // fleet id. An explicit pin replaces that expectation, never adds a fallback.
        let mut node_names = HashMap::new();
        for node in c.guest_nodes {
            ensure!(
                host_id(&node.hostname) && !node.hostname.contains('.'),
                "guest node hostname must be a short node name"
            );
            ensure!(
                targets.iter().any(|t| t.view.host == node.host && t.view.kind != Kind::Machine),
                "guest node pin requires a configured guest"
            );
            ensure!(node_names.insert(node.host, node.hostname).is_none(), "duplicate guest node pin");
        }
        for t in &targets {
            if t.view.kind == Kind::Machine && t.spec.kind == HostKind::Proxmox {
                ensure!(
                    node_names.insert(t.view.host.clone(), t.view.name.clone()).is_none(),
                    "machine target already pins the guest node"
                );
            }
        }
        let mut seen = HashSet::new();
        for host in settings.hosts.iter().filter(|h| h.kind == HostKind::Proxmox) {
            let expected = node_names.get(&host.id).unwrap_or(&host.id);
            ensure!(seen.insert(expected.to_ascii_lowercase()), "duplicate Proxmox node name");
        }
        Ok(Self {
            local: local::Local::detect(settings),
            ttl: c.preview_ttl_secs,
            protected: c.protected,
            node_names,
            targets,
            transport,
            ops,
            previews: Mutex::new(HashMap::new()),
            submissions: Mutex::default(),
            preview_slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT)),
            active: Arc::default(),
        })
    }

    pub(crate) fn node_lists(&self, host: &str) -> Vec<fleet::GuestKind> {
        let mut kinds = Vec::new();
        for t in self.targets.iter().filter(|t| t.view.host == host) {
            let kind = match t.view.kind {
                Kind::Container => fleet::GuestKind::Container,
                Kind::Vm => fleet::GuestKind::Vm,
                Kind::Machine => continue,
            };
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        kinds
    }

    pub fn target_count(&self) -> usize {
        self.targets.len()
    }

    fn target(&self, id: &str) -> Result<&PowerTarget, ApiError> {
        self.targets.iter().find(|t| t.view.id == id).ok_or_else(|| ApiError::not_found("unknown power target"))
    }

    #[cfg(test)]
    fn is_busy(&self) -> bool {
        self.active.lock().unwrap().slots() != MAX_CONCURRENT
    }

    fn check_placement(&self, monitor: &crate::status::Monitor, id: &str) -> Result<(), ApiError> {
        let target = self.target(id)?;
        let protected = self.local.exclusions(monitor, &self.protected, &self.targets);
        let denied = if target.view.vmid.is_some() { &protected.guests } else { &protected.hosts };
        if denied.contains(&target.view.id) {
            return Err(ApiError::forbidden("Hub or possible hub host"));
        }
        Ok(())
    }

    fn reserve(&self, t: &TargetView) -> Option<Reservation> {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if !active.allows(t) {
            return None;
        }
        let guest = (t.kind != Kind::Machine).then(|| t.id.clone());
        if let Some(id) = &guest {
            active.guests.insert(id.clone());
        } else {
            active.machine = true;
        }
        Some(Reservation { active: self.active.clone(), guest })
    }

    /// Fresh probe plus Forge jobs. Blocking.
    fn assess(&self, t: &PowerTarget, action: Action) -> Assessment {
        let probe = self.transport.probe(&t.spec, &probe_script(t)).map(|out| observe(&out, t));
        let forge = t.forge_worker.as_ref().map(|worker| {
            let ops = self.ops.as_ref().ok_or(())?;
            let jobs = ops.worker_active_jobs(worker).map_err(|e| {
                tracing::warn!("power: forge jobs: {}", e.message);
            })?;
            Ok(jobs
                .into_iter()
                .map(|j| ActiveJob {
                    source: "forge",
                    kind: clip(&j.recipe, MAX_TEXT),
                    subject: format!("{} ({})", j.id, j.state.as_str()),
                    blocking: true,
                })
                .collect())
        });
        let mut a = assess(t, action, probe, &self.protected, forge);
        if self.local.blocks(t, &a) {
            a.block("control_plane", "Hub or possible hub host".into());
        }
        if t.view.kind != Kind::Machine
            && let Some(seen) = &a.identity.hostname
        {
            let expected = self.node_names.get(&t.view.host).unwrap_or(&t.view.host);
            if seen != expected {
                a.block("identity_mismatch", format!("Host mismatch · {seen}"));
            }
        }
        a
    }

    /// Probes the target and, when nothing blocks, issues a single-use preview for this session. Blocking.
    #[cfg(test)]
    pub fn preview(&self, target: &str, session: &[u8], now: u64) -> Result<PreviewView, ApiError> {
        self.plan(target, Action::Shutdown, session, now)
    }

    fn plan(&self, target: &str, action: Action, session: &[u8], now: u64) -> Result<PreviewView, ApiError> {
        let t = self.target(target)?;
        let view = t.for_action(action)?;
        if !self.active.lock().unwrap_or_else(|p| p.into_inner()).allows(&view) {
            return Err(ApiError::new(StatusCode::CONFLICT, "Busy · another power operation"));
        }
        let assessment = self.assess(t, action);
        let expires_at = now + self.ttl;
        let preview_id = if assessment.blockers.is_empty() {
            let id = crate::auth::random_token().map_err(anyhow::Error::from)?;
            let pending = Pending {
                action,
                target: t.view.id.clone(),
                session: session.to_vec(),
                fingerprint: assessment.fingerprint(),
                expires_at,
            };
            let mut previews = self.previews.lock().unwrap_or_else(|p| p.into_inner());
            previews.retain(|_, p| p.expires_at > now);
            if previews.len() >= MAX_PREVIEWS {
                let oldest = previews.iter().min_by_key(|(_, p)| p.expires_at).map(|(k, _)| k.clone());
                oldest.map(|k| previews.remove(&k));
            }
            previews.insert(id.clone(), pending);
            Some(id)
        } else {
            None
        };
        Ok(PreviewView {
            action,
            target: view,
            observed_at: now,
            assessment,
            preview_id,
            confirm_text: t.view.id.clone(),
            expires_at,
        })
    }

    /// Removes the preview so it is used at most once. Another session's preview stays.
    fn take(&self, preview_id: &str, session: &[u8], now: u64) -> Taken {
        let mut previews = self.previews.lock().unwrap_or_else(|p| p.into_inner());
        match previews.get(preview_id) {
            None => Taken::Missing,
            Some(p) if p.session != session => Taken::OtherSession,
            Some(_) => match previews.remove(preview_id) {
                Some(p) if p.expires_at > now => Taken::Ok(p),
                _ => Taken::Missing,
            },
        }
    }

    /// Probes again and requires the same identity and impact as the preview. Blocking.
    fn recheck(&self, pending: &Pending) -> Result<Runtime, ApiError> {
        let t = self.target(&pending.target)?;
        let a = self.assess(t, pending.action);
        if now() >= pending.expires_at {
            return Err(ApiError::not_found("unknown or expired preview"));
        }
        if let Some(b) = a.blockers.first() {
            return Err(ApiError::new(StatusCode::CONFLICT, b.message.clone()));
        }
        if a.fingerprint() != pending.fingerprint {
            return Err(ApiError::new(StatusCode::CONFLICT, "Target changed"));
        }
        Ok(a.runtime)
    }

    /// Read the node API directly. Cluster resources may lag a just-finished command.
    fn readback(&self, t: &PowerTarget) -> Option<(GuestStatus, Runtime)> {
        let local = if t.view.kind == Kind::Container { fleet::PROBE_LXC } else { fleet::PROBE_QEMU };
        let script = format!("{}{PROBE_BASE}node=${{node%%.*}}\n{local}", fleet::SECTION_FN);
        let out = self.transport.probe(&t.spec, &script).ok()?;
        let mut seen = HashSet::new();
        if out.lines().filter_map(|l| l.strip_prefix("@@begin ")).any(|name| !seen.insert(name.trim())) {
            return None;
        }
        let sections = Sections::parse(&out);
        let node = sections.get("hostname").ok()?.trim().split('.').next()?;
        if node != self.node_names.get(&t.view.host).unwrap_or(&t.view.host) {
            return None;
        }
        match local_guest(&sections, &t.view).ok()? {
            Some(g) if g.name.as_deref() == Some(&t.view.name) => Some((g.status, g.runtime)),
            Some(_) => None,
            None => Some((GuestStatus::Missing, Runtime::default())),
        }
    }

    fn run(
        &self,
        view: TargetView,
        action: Action,
        expires_at: u64,
        before: Runtime,
    ) -> (OpState, String, Option<GuestStatus>) {
        let Ok(t) = self.target(&view.id) else { return (OpState::Failed, "Target unavailable".into(), None) };
        let timeout = t.send_timeout();
        let sent = self.transport.send(&t.spec, &view.command, timeout, expires_at);
        let (state, detail) = outcome(view.kind, action, sent, timeout);
        if view.kind == Kind::Machine {
            return (state, detail, None);
        }
        let reading = self.readback(t);
        let observed = reading.map(|(status, _)| status);
        if state != OpState::Accepted {
            return (state, detail, observed);
        }
        match observed {
            Some(GuestStatus::Running) if action == Action::Restart => {
                if reading.is_some_and(|(_, after)| before.changed(after)) {
                    (state, "Restarted".into(), observed)
                } else {
                    (OpState::Unknown, "Restart unconfirmed".into(), observed)
                }
            }
            Some(GuestStatus::Missing) => (OpState::Failed, "Guest does not exist".into(), observed),
            Some(status) if status == action.expected() => (state, status_word(status).into(), observed),
            Some(status) => (OpState::Failed, format!("Guest still {}", status_word(status)), observed),
            None => (OpState::Unknown, "Guest state unavailable".into(), None),
        }
    }
}

// ---------------------------------------------------------------------------
// Operations

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpState {
    Running,
    Accepted,
    Failed,
    Unknown,
}

impl OpState {
    fn as_str(self) -> &'static str {
        match self {
            OpState::Running => "running",
            OpState::Accepted => "accepted",
            OpState::Failed => "failed",
            OpState::Unknown => "unknown",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [OpState::Running, OpState::Accepted, OpState::Failed, OpState::Unknown].into_iter().find(|k| k.as_str() == s)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Operation {
    pub id: i64,
    pub target: String,
    pub kind: Kind,
    pub command: String,
    pub action: Action,
    pub guest_status: Option<GuestStatus>,
    pub state: OpState,
    pub detail: String,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub finished_us: Option<u64>,
    pub deadline_us: Option<u64>,
    pub interrupted: bool,
}

impl Operation {
    fn superseded_by(&self, collected_us: Option<u64>) -> bool {
        let end =
            self.finished_us.or_else(|| self.finished_at.map(|s| s.saturating_mul(1_000_000).saturating_add(999_999)));
        end.zip(collected_us).is_some_and(|(end, at)| at >= end)
    }
}

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS power_operations (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             preview_hash TEXT NOT NULL UNIQUE,
             target TEXT NOT NULL,
             kind TEXT NOT NULL,
             command TEXT NOT NULL,
             state TEXT NOT NULL,
             detail TEXT NOT NULL,
             started_at INTEGER NOT NULL,
             finished_at INTEGER
         ); CREATE INDEX IF NOT EXISTS power_by_target ON power_operations(target, id);",
    )?;
    for (name, def) in [
        ("action", "TEXT NOT NULL DEFAULT 'shutdown'"),
        ("guest_status", "TEXT"),
        ("target_name", "TEXT"),
        ("finished_us", "INTEGER"),
        ("deadline_us", "INTEGER"),
        ("interrupted", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('power_operations') WHERE name=?1)",
            [name],
            |r| r.get::<_, bool>(0),
        )? {
            conn.execute_batch(&format!("ALTER TABLE power_operations ADD COLUMN {name} {def}"))?;
        }
    }
    // The single hub connection can still serve a terminal result when writing
    // the main database fails. The persisted deadline is the final backstop.
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS power_end_errors (id INTEGER PRIMARY KEY, at_us INTEGER NOT NULL);
         CREATE TEMP VIEW IF NOT EXISTS power_results AS
         WITH timed AS (
             SELECT p.*, CASE WHEN p.state='running' THEN
                 coalesce(e.at_us, CASE WHEN p.deadline_us <= unixepoch()*1000000 THEN p.deadline_us END)
             END AS lost_us
             FROM power_operations p LEFT JOIN power_end_errors e ON e.id=p.id
         )
         SELECT id, preview_hash, target, target_name, kind, command, started_at, action, deadline_us,
                CASE WHEN lost_us IS NOT NULL THEN 'unknown' ELSE state END AS state,
                CASE WHEN lost_us IS NOT NULL THEN 'No final record. Outcome unknown.' ELSE detail END AS detail,
                coalesce(lost_us/1000000,finished_at) AS finished_at,
                coalesce(lost_us,finished_us) AS finished_us, guest_status,
                (interrupted OR lost_us IS NOT NULL) AS interrupted
         FROM timed;",
    )?;
    Ok(())
}

const OP_COLS: &str = "id, target, kind, command, state, detail, started_at, finished_at, action, guest_status, finished_us, deadline_us, interrupted";
const PENDING_DETAIL: &str = "Waiting";
const RESTART_DETAIL: &str = "Hub restarted";

fn op_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Operation> {
    let bad = |i: usize| rusqlite::Error::InvalidColumnType(i, "text".into(), rusqlite::types::Type::Text);
    Ok(Operation {
        id: r.get(0)?,
        target: r.get(1)?,
        kind: Kind::parse(&r.get::<_, String>(2)?).ok_or_else(|| bad(2))?,
        command: r.get(3)?,
        action: serde_json::from_value(Value::String(r.get(8)?)).map_err(|_| bad(8))?,
        guest_status: r
            .get::<_, Option<String>>(9)?
            .map(|v| serde_json::from_value(Value::String(v)).map_err(|_| bad(9)))
            .transpose()?,
        state: OpState::parse(&r.get::<_, String>(4)?).ok_or_else(|| bad(4))?,
        detail: {
            let detail: String = r.get(5)?;
            // Older databases may contain unscreened stderr from a refused operation.
            if detail.contains(['/', '\\']) || crate::mcp::secret_like(&detail) {
                refusal(&detail).unwrap_or("Diagnostic withheld").to_owned()
            } else {
                detail
            }
        },
        started_at: r.get::<_, i64>(6)? as u64,
        finished_at: r.get::<_, Option<i64>>(7)?.map(|v| v as u64),
        finished_us: r.get(10)?,
        deadline_us: r.get(11)?,
        interrupted: r.get(12)?,
    })
}

fn insert_op(
    conn: &Connection,
    preview_hash: &str,
    t: &TargetView,
    action: Action,
    now: u64,
    send_timeout: Duration,
) -> Result<Operation> {
    let budget = SLOT_TIMEOUT + send_timeout + PROBE_TIMEOUT + Duration::from_secs(2);
    let deadline_us = (now + budget.as_secs()) * 1_000_000;
    conn.execute(
        "INSERT INTO power_operations (preview_hash, target, kind, command, state, detail, started_at, action, deadline_us, target_name)
         VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7, ?8, ?9)",
        params![
            preview_hash,
            t.id,
            t.kind.as_str(),
            t.command,
            PENDING_DETAIL,
            now as i64,
            serde_json::to_value(action)?.as_str(),
            deadline_us,
            t.name
        ],
    )?;
    get_op(conn, conn.last_insert_rowid())?.context("operation vanished")
}

fn finish_op(
    conn: &Connection,
    id: i64,
    state: OpState,
    detail: &str,
    observed: Option<GuestStatus>,
    finished_us: u64,
) -> Result<()> {
    let written = conn.execute(
        "UPDATE power_operations SET state = ?2, detail = ?3, finished_at = ?4, guest_status = ?5, finished_us = ?6 WHERE id = ?1 AND state = 'running'",
        params![id, state.as_str(), detail, finished_us / 1_000_000, serde_json::to_value(observed)?.as_str(), finished_us],
    )?;
    if written == 0 {
        ensure!(get_op(conn, id)?.is_some_and(|op| op.state != OpState::Running), "missing power outcome");
    }
    Ok(())
}

fn get_op(conn: &Connection, id: i64) -> Result<Option<Operation>> {
    Ok(conn.query_row(&format!("SELECT {OP_COLS} FROM power_results WHERE id = ?1"), [id], op_row).optional()?)
}

fn op_by_preview(conn: &Connection, preview_hash: &str) -> Result<Option<Operation>> {
    let sql = format!("SELECT {OP_COLS} FROM power_results WHERE preview_hash = ?1");
    Ok(conn.query_row(&sql, [preview_hash], op_row).optional()?)
}

fn list_ops(conn: &Connection, limit: u32) -> Result<Vec<Operation>> {
    let mut stmt = conn.prepare(&format!("SELECT {OP_COLS} FROM power_results ORDER BY id DESC LIMIT ?1"))?;
    let rows = stmt.query_map([limit], op_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A poll that began before power finished cannot supersede its direct node readback.
/// Never revive a stale host, or apply a result to a reused ID with a different identity.
pub(crate) fn reconcile(power: &Power, conn: &Connection, status: &mut crate::status::Status) -> Result<()> {
    let mut query =
        conn.prepare(&format!("SELECT {OP_COLS} FROM power_results WHERE target=?1 ORDER BY id DESC LIMIT 1"))?;
    for guest in &mut status.guests {
        let g = &mut guest.item;
        let Ok(t) = power.target(&g.id) else { continue };
        if guest.stale
            || t.view.name.as_str() != g.name.as_deref().unwrap_or_default()
            || !matches!(
                (t.view.kind, g.kind),
                (Kind::Container, fleet::GuestKind::Container) | (Kind::Vm, fleet::GuestKind::Vm)
            )
        {
            continue;
        }
        let Some(op) = query.query_row([&g.id], op_row).optional()? else { continue };
        let collected =
            status.hosts.iter().find(|h| h.id == guest.host).and_then(|h| h.report.as_ref()).map(|r| r.collected_us);
        if op.superseded_by(collected) {
            continue;
        }
        g.status = op.guest_status.unwrap_or(GuestStatus::Unknown);
        g.cpu_pct = None;
        g.mem_used_bytes = None;
        g.uptime_secs = None;
    }
    Ok(())
}

/// Marks operations left running by a previous process as unknown. Call once at startup.
pub fn settle_interrupted(conn: &Connection, at_us: u64) -> Result<usize> {
    // Pre-deadline databases get the longest possible guest timeout plus SSH margin.
    let legacy_until = at_us.saturating_add((600 + SEND_MARGIN.as_secs()) * 1_000_000);
    Ok(conn.execute(
        "UPDATE power_operations SET state='unknown', detail=?1, finished_at=?2, finished_us=?3,
         interrupted=1, deadline_us=coalesce(deadline_us,?4) WHERE state='running'",
        params![RESTART_DETAIL, at_us / 1_000_000, at_us, legacy_until],
    )?)
}

fn interrupted(conn: &Connection) -> Result<Vec<Operation>> {
    let mut stmt =
        conn.prepare(&format!("SELECT {OP_COLS} FROM power_results WHERE interrupted AND deadline_us>?1"))?;
    let rows = stmt.query_map([fleet::unix_micros()], op_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

async fn guard_interrupted(s: &AppState, target: &TargetView) -> Result<(), ApiError> {
    let holds = s.db.call(|conn| interrupted(conn)).await?;
    for op in holds {
        let node = op.target.split_once('/').map_or(op.target.as_str(), |(host, _)| host);
        if op.target == target.id || (node == target.host && (op.kind == Kind::Machine || target.kind == Kind::Machine))
        {
            return Err(ApiError::new(StatusCode::CONFLICT, "Interrupted · waiting"));
        }
    }
    Ok(())
}

fn outcome(kind: Kind, action: Action, sent: Sent, timeout: Duration) -> (OpState, String) {
    let guest = kind != Kind::Machine;
    match sent {
        Sent::NotStarted => (OpState::Failed, "SSH unavailable".into()),
        Sent::Expired => (OpState::Failed, "SSH start timeout".into()),
        Sent::Refused(reason) => (OpState::Failed, reason),
        Sent::Exited(0) if guest => (OpState::Accepted, "Command completed".into()),
        Sent::Exited(0) => (OpState::Accepted, "Power-off accepted".into()),
        Sent::Exited(code) if guest && action == Action::Shutdown => {
            (OpState::Failed, format!("Exit {code} · guest may still stop"))
        }
        Sent::Exited(code) if guest => (OpState::Failed, format!("Proxmox exited {code}")),
        Sent::Exited(code) => (OpState::Failed, format!("Power-off refused (exit {code})")),
        Sent::Lost => (OpState::Unknown, "SSH disconnected".into()),
        Sent::TimedOut => (OpState::Unknown, format!("SSH timeout ({} s)", timeout.as_secs())),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn preview_hash(id: &str) -> String {
    hex(&Sha256::digest(id.as_bytes()))
}

// ---------------------------------------------------------------------------
// HTTP

/// Routes under `/api/power`; absent when power is not configured.
pub fn router(power: Option<Arc<Power>>) -> Router<AppState> {
    let Some(power) = power else { return Router::new() };
    Router::new()
        .route("/api/power/targets", get(targets))
        .route("/api/power/preview", post(preview))
        .route("/api/power/execute", post(execute))
        .route("/api/power/operations", get(operations))
        .route("/api/power/operations/{id}", get(operation))
        .layer(Extension(power))
}

type Ext = Extension<Arc<Power>>;

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, ApiError> + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::from(anyhow::Error::from(e)))?
}

async fn targets(State(s): State<AppState>, Extension(power): Ext) -> Result<Json<Value>, ApiError> {
    // Restore progress after a reload by operation ID, never by guessing from history.
    let (running, holds) =
        s.db.call(|conn| {
            let mut stmt = conn.prepare(&format!("SELECT {OP_COLS} FROM power_results WHERE state='running'"))?;
            let rows = stmt.query_map([], op_row)?;
            Ok((rows.collect::<rusqlite::Result<Vec<_>>>()?, interrupted(conn)?))
        })
        .await?;
    let protected = power.local.exclusions(&s.monitor, &power.protected, &power.targets);
    let slots = power.active.lock().unwrap_or_else(|p| p.into_inner()).slots();
    Ok(Json(serde_json::json!({
        "targets": power.targets.iter().map(|t| &t.view).collect::<Vec<_>>(),
        "protected": protected,
        "preview_ttl_secs": power.ttl,
        "busy": slots != MAX_CONCURRENT,
        "guest_slots": slots,
        "active": running,
        "interrupted": holds,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewBody {
    #[serde(default)]
    action: Action,
    target: String,
}

async fn preview(
    State(s): State<AppState>,
    Extension(power): Ext,
    Extension(session): Extension<Session>,
    Json(b): Json<PreviewBody>,
) -> Result<Json<PreviewView>, ApiError> {
    power.check_placement(&s.monitor, &b.target)?;
    guard_interrupted(&s, power.target(&b.target).map(|t| &t.view)?).await?;
    let key = session.key().to_vec();
    let permit = power
        .preview_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "Too many power checks"))?;
    blocking(move || {
        let _permit = permit;
        power.plan(&b.target, b.action, &key, now()).map(Json)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecuteBody {
    #[serde(default)]
    action: Action,
    preview_id: String,
    target: String,
    confirm: String,
}

/// Only start may use an older session. The action is checked against the single-use preview.
async fn execute(
    State(s): State<AppState>,
    Extension(power): Ext,
    Extension(session): Extension<Session>,
    Json(b): Json<ExecuteBody>,
) -> Result<Response, ApiError> {
    if b.action != Action::Start {
        session.require_fresh()?;
    }
    let hash = preview_hash(&b.preview_id);
    let submission = {
        let mut gates = power.submissions.lock().unwrap_or_else(|e| e.into_inner());
        gates.retain(|_, gate| gate.strong_count() != 0);
        let gate = gates.entry(hash.clone()).or_default();
        gate.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            *gate = Arc::downgrade(&lock);
            lock
        })
    };
    let _claim = submission.lock().await;
    let pending = match power.take(&b.preview_id, session.key(), now()) {
        Taken::Ok(p) => p,
        Taken::OtherSession => return Err(ApiError::forbidden("preview belongs to another session")),
        Taken::Missing => {
            return match s.db.call(move |conn| op_by_preview(conn, &hash)).await? {
                Some(op) => Ok(conflict_with(op)),
                None => Err(ApiError::not_found("unknown or expired preview")),
            };
        }
    };
    if b.action != pending.action {
        return Err(ApiError::bad_request("preview is for a different action"));
    }
    if b.target != pending.target {
        return Err(ApiError::bad_request("preview is for a different target"));
    }
    if b.confirm != pending.target {
        return Err(ApiError::bad_request(format!("type {} exactly to confirm", pending.target)));
    }
    let Some(reservation) = power.reserve(&power.target(&pending.target)?.view) else {
        return Err(ApiError::new(StatusCode::CONFLICT, "Busy · another power operation"));
    };
    guard_interrupted(&s, &power.target(&pending.target)?.view).await?;
    let p = Arc::clone(&power);
    let target = pending.target.clone();
    let expires_at = pending.expires_at;
    let before = blocking(move || p.recheck(&pending)).await?;
    power.check_placement(&s.monitor, &target)?;
    let action = b.action;
    let t = power.target(&target)?;
    let view = t.for_action(action)?;
    let timeout = t.send_timeout();
    let record = view.clone();
    let op = s.db.call(move |conn| insert_op(conn, &hash, &record, action, now(), timeout)).await?;
    tracing::warn!(operation = op.id, target = %op.target, command = %op.command, "power operation recorded");
    let (db, id) = (s.db.clone(), op.id);
    let deadline_us = op.deadline_us.expect("new power operation always has a deadline");
    // A delayed blocking task cannot start a command outside the advertised window.
    let expires_at = expires_at.min(op.started_at + SLOT_TIMEOUT.as_secs());
    tokio::spawn(async move {
        let _reservation = reservation;
        let remaining = Duration::from_micros(deadline_us.saturating_sub(fleet::unix_micros()));
        let command = tokio::task::spawn_blocking(move || power.run(view, action, expires_at, before));
        let (state, detail, observed) = match tokio::time::timeout(remaining, command).await {
            Ok(Ok(result)) => result,
            _ => (OpState::Unknown, "Power operation interrupted".into(), None),
        };
        tracing::warn!(operation = id, state = state.as_str(), "power operation finished");
        let finished_us = fleet::unix_micros();
        if let Err(e) = db
            .call(move |conn| {
                if let Err(e) = finish_op(conn, id, state, &detail, observed, finished_us) {
                    conn.execute(
                        "INSERT OR REPLACE INTO power_end_errors(id, at_us) VALUES (?1,?2)",
                        params![id, finished_us],
                    )?;
                    return Err(e);
                }
                Ok(())
            })
            .await
        {
            tracing::error!(operation = id, "record power outcome: {e:#}");
        }
    });
    Ok((StatusCode::ACCEPTED, Json(serde_json::json!({ "operation": op }))).into_response())
}

fn conflict_with(op: Operation) -> Response {
    let body = serde_json::json!({ "error": "preview already used", "operation": op });
    (StatusCode::CONFLICT, Json(body)).into_response()
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<u32>,
}

async fn operations(State(s): State<AppState>, Query(q): Query<ListQuery>) -> Result<Json<Vec<Operation>>, ApiError> {
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    Ok(Json(s.db.call(move |conn| list_ops(conn, limit)).await?))
}

async fn operation(State(s): State<AppState>, UrlPath(id): UrlPath<i64>) -> Result<Json<Operation>, ApiError> {
    s.db.call(move |conn| get_op(conn, id)).await?.map(Json).ok_or_else(|| ApiError::not_found("no such operation"))
}

#[cfg(test)]
mod tests {
    mod proxmox;
    mod review;
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;

    use axum::body::Body;
    use axum::http::{Request, header};
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;
    use crate::Db;
    use crate::config::Config;
    use crate::status::{Cache, Monitor};

    /// Scripted transport: probe replies in order (the last repeats); sends are recorded.
    #[derive(Default)]
    struct Mock {
        readback: Mutex<Option<String>>,
        probe_delay: Mutex<Option<Duration>>,
        probes: Mutex<VecDeque<Result<String, String>>>,
        scripts: Mutex<Vec<(String, String)>>,
        sends: Mutex<Vec<(String, String, Duration)>>,
        result: Mutex<Option<Sent>>,
        hold: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl Mock {
        fn with(replies: Vec<Result<String, String>>) -> Arc<Self> {
            let m = Arc::new(Self::default());
            m.reply(replies);
            m
        }

        fn reply(&self, replies: Vec<Result<String, String>>) {
            *self.probes.lock().unwrap() = replies.into();
        }

        fn sends(&self) -> Vec<(String, String, Duration)> {
            self.sends.lock().unwrap().clone()
        }
    }

    impl Transport for Mock {
        fn probe(&self, host: &HostSpec, script: &str) -> Result<String, String> {
            if let Some(delay) = self.probe_delay.lock().unwrap().take() {
                std::thread::sleep(delay);
            }
            self.scripts.lock().unwrap().push((host.id.clone(), script.to_string()));
            if script.contains("pve_lxc") && !script.contains("pve_active") {
                if let Some(reply) = self.readback.lock().unwrap().clone() {
                    return Ok(reply);
                }
                if host.id == "hvx3" {
                    return Ok(section("hostname", "hvx3", 0)
                        + &section("pve_lxc", r#"[{"vmid":108,"name":"cache","status":"running"}]"#, 0));
                }
                return Ok(section("hostname", "hvx1", 0)
                    + &section("pve_lxc", r#"[{"vmid":107,"name":"media","status":"stopped"}]"#, 0));
            }
            let mut q = self.probes.lock().unwrap();
            if q.len() > 1 { q.pop_front().unwrap() } else { q.front().cloned().unwrap_or(Err("no reply".into())) }
        }

        fn send(&self, host: &HostSpec, command: &str, timeout: Duration, _expires_at: u64) -> Sent {
            self.sends.lock().unwrap().push((host.id.clone(), command.to_string(), timeout));
            let hold = self.hold.lock().unwrap().take();
            if let Some(rx) = hold {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
            self.result.lock().unwrap().clone().unwrap_or(Sent::Exited(0))
        }
    }

    fn settings() -> Settings {
        let ssh = |a: &str| Target::Ssh { alias: a.into(), config: None };
        let host = |id: &str, kind, target| HostSpec { id: id.into(), kind, target };
        Settings {
            hosts: vec![
                host("local", HostKind::Linux, Target::Local),
                host("hvx1", HostKind::Proxmox, ssh("hvx1")),
                host("hvx2", HostKind::Proxmox, ssh("hvx2")),
                host("hvx3", HostKind::Proxmox, ssh("hvx3")),
                host("laptop", HostKind::Linux, ssh("laptop")),
                host("mac", HostKind::Macos, ssh("mac-dev")),
            ],
            ..Settings::default()
        }
    }

    fn config() -> Value {
        json!({
            "preview_ttl_secs": 60,
            "protected": {"hosts": ["hvx1", "hvx2", "router"], "guests": ["hvx2/726", "hvx1/727", "hvx1/100"]},
            "targets": [
                {"kind": "container", "host": "hvx1", "vmid": 107, "name": "media", "timeout_secs": 120},
                {"kind": "vm", "host": "hvx3", "vmid": 721, "name": "llm", "timeout_secs": 180, "warning": "Serves local models"},
                {"kind": "container", "host": "hvx3", "vmid": 108, "name": "cache", "timeout_secs": 60},
                {"kind": "machine", "host": "hvx3", "hostname": "hvx3", "command": "systemctl_poweroff"},
                {"kind": "machine", "host": "laptop", "hostname": "demo-laptop", "command": "sudo_systemctl_poweroff"}
            ]
        })
    }

    fn build(cfg: Value, mock: &Arc<Mock>) -> Result<Power> {
        let c: FileConfig = serde_json::from_value(cfg)?;
        Power::new(c, &settings(), None, mock.clone())
    }

    fn section(name: &str, body: &str, rc: i32) -> String {
        format!("@@begin {name}\n{body}\n\n@@end {name} {rc}\n")
    }

    fn guest(kind: &str, vmid: u32, name: &str, status: &str, node: &str) -> Value {
        json!({"type": kind, "vmid": vmid, "name": name, "status": status, "node": node, "template": 0})
    }

    const ZPOOL_IDLE: &str = "  pool: rpool\n state: ONLINE\n  scan: scrub repaired 0B in 00:01:00 with 0 errors\n";

    fn pve(host: &str, guests: Value, tasks: Value) -> String {
        let local = |kind: &str| {
            let rows: Vec<_> =
                guests.as_array().unwrap().iter().filter(|g| g["node"] == host && g["type"] == kind).cloned().collect();
            section(&format!("pve_{kind}"), &json!(rows).to_string(), 0)
        };
        [
            section("hostname", &format!("{host}.lan"), 0),
            section("sessions", "", 0),
            section("pve_guests", &guests.to_string(), 0),
            section("pve_active", &tasks.to_string(), 0),
            local("qemu"),
            local("lxc"),
            section("zpool", ZPOOL_IDLE, 0),
        ]
        .concat()
    }

    fn hvx1(media: &str, tasks: Value) -> Result<String, String> {
        let guests = json!([
            guest("lxc", 100, "router-ha", "running", "hvx1"),
            guest("lxc", 107, media, "running", "hvx1"),
            guest("lxc", 727, "demo-wiki", "running", "hvx1"),
        ]);
        Ok(pve("hvx1", guests, tasks))
    }

    fn laptop(sudo_rc: i32) -> Result<String, String> {
        Ok([
            section("hostname", "demo-laptop", 0),
            section("sessions", "demo seat0 2026-12-14 09:00\ndemo tty2 2026-12-14 09:00", 0),
            section("zpool", "", 127),
            section("sudo_poweroff", "/usr/bin/systemctl poweroff", sudo_rc),
        ]
        .concat())
    }

    fn codes(p: &PreviewView) -> Vec<&'static str> {
        p.assessment.blockers.iter().map(|b| b.code).collect()
    }

    fn tmpdir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "power-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn config_is_an_explicit_allowlist_that_never_names_protected_hosts() {
        let mock = Mock::with(vec![]);
        let p = build(config(), &mock).unwrap();
        let ids: Vec<_> = p.targets.iter().map(|t| t.view.id.as_str()).collect();
        assert_eq!(ids, ["hvx1/107", "hvx3/721", "hvx3/108", "hvx3", "laptop"]);

        let target = |t: Value| {
            let mut c = config();
            c["targets"] = json!([t]);
            c
        };
        let bad = [
            target(json!({"kind": "container", "host": "hvx2", "vmid": 726, "name": "mirror", "timeout_secs": 60})),
            target(json!({"kind": "container", "host": "hvx1", "vmid": 727, "name": "demo-wiki", "timeout_secs": 60})),
            target(json!({"kind": "machine", "host": "hvx1", "hostname": "hvx1", "command": "systemctl_poweroff"})),
            target(json!({"kind": "machine", "host": "hvx2", "hostname": "hvx2", "command": "systemctl_poweroff"})),
            target(json!({"kind": "machine", "host": "local", "hostname": "ct726", "command": "systemctl_poweroff"})),
            target(json!({"kind": "machine", "host": "mac", "hostname": "mac", "command": "sudo_systemctl_poweroff"})),
            target(json!({"kind": "machine", "host": "router", "hostname": "router", "command": "systemctl_poweroff"})),
            target(json!({"kind": "container", "host": "laptop", "vmid": 107, "name": "x", "timeout_secs": 60})),
            target(json!({"kind": "container", "host": "hvx9", "vmid": 107, "name": "x", "timeout_secs": 60})),
            target(json!({"kind": "container", "host": "hvx3", "vmid": 99, "name": "x", "timeout_secs": 60})),
            target(json!({"kind": "container", "host": "hvx3", "vmid": 108, "timeout_secs": 60})),
            target(json!({"kind": "container", "host": "hvx3", "vmid": 108, "name": "x", "timeout_secs": 5})),
            target(json!({"kind": "vm", "host": "hvx3", "vmid": 108, "name": "x", "timeout_secs": 601})),
            target(
                json!({"kind": "vm", "host": "hvx3", "vmid": 108, "name": "x", "timeout_secs": 60, "command": "systemctl_poweroff"}),
            ),
            target(json!({"kind": "vm", "host": "hvx3", "vmid": 108, "name": "x", "timeout_secs": 60, "force": true})),
            target(json!({"kind": "machine", "host": "hvx3", "hostname": "hvx3"})),
            target(
                json!({"kind": "machine", "host": "hvx3", "hostname": "hvx3", "vmid": 1, "command": "systemctl_poweroff"}),
            ),
            target(json!({"kind": "machine", "host": "hvx3", "hostname": "hvx3", "command": "reboot"})),
            target(
                json!({"kind": "machine", "host": "hvx3", "hostname": "hvx3", "command": "systemctl_poweroff", "forge_worker": "hvx3"}),
            ),
            target(json!({"kind": "stop", "host": "hvx3", "vmid": 108, "name": "x", "timeout_secs": 60})),
            json!({"protected": {"hosts": [], "guests": ["hvx1/x"]}, "targets": config()["targets"]}),
            json!({"protected": {"hosts": ["a b"], "guests": []}, "targets": config()["targets"]}),
            json!({"targets": config()["targets"]}),
            json!({"preview_ttl_secs": 5, "protected": config()["protected"], "targets": config()["targets"]}),
            json!({"protected": config()["protected"], "targets": []}),
        ];
        for (i, cfg) in bad.into_iter().enumerate() {
            assert!(build(cfg.clone(), &mock).is_err(), "case {i}: {cfg}");
        }
        let mut dup = config();
        dup["targets"].as_array_mut().unwrap().push(config()["targets"][0].clone());
        assert!(build(dup, &mock).is_err());

        let d = tmpdir();
        let path = d.join("power.json");
        std::fs::write(&path, config().to_string()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Power::load(&path, &settings(), None).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(Power::load(&path, &settings(), None).unwrap().target_count(), 5);
    }

    #[test]
    fn commands_are_fixed_graceful_and_reach_only_the_configured_host() {
        let mock = Mock::with(vec![]);
        let p = build(config(), &mock).unwrap();
        let cmd = |id: &str| p.target(id).unwrap();
        let expect = [
            ("hvx1/107", "/usr/sbin/pct shutdown 107 --timeout 120 --forceStop 0", 150),
            ("hvx3/721", "/usr/sbin/qm shutdown 721 --timeout 180 --forceStop 0", 210),
            ("hvx3/108", "/usr/sbin/pct shutdown 108 --timeout 60 --forceStop 0", 90),
            ("hvx3", "/usr/bin/systemctl poweroff", 60),
            ("laptop", "sudo -n /usr/bin/systemctl poweroff", 60),
        ];
        for (id, command, secs) in expect {
            let t = cmd(id);
            assert_eq!(t.view.command, command);
            assert_eq!(t.send_timeout(), Duration::from_secs(secs), "{id}");
            for forbidden in ["forceStop 1", " stop", "reset", "kill", "skiplock", "halt", "reboot", "-i"] {
                assert!(!command.contains(forbidden), "{command}");
            }
            assert_eq!(command.contains("--forceStop 0"), t.view.kind != Kind::Machine);
            let script = probe_script(t);
            assert!(!script.contains(&t.view.name), "{id} probe mentions its name");
            if let Some(vmid) = t.view.vmid {
                assert!(!script.contains(&vmid.to_string()), "{id} probe mentions its vmid");
            }
            let ssh = ssh_for(&t.spec, Duration::from_secs(5), command).unwrap();
            let args: Vec<_> = ssh.get_args().map(|a| a.to_str().unwrap()).collect();
            assert_eq!(args[args.len() - 3..], ["--", t.spec.id.as_str(), command]);
            for opt in ["BatchMode=yes", "StrictHostKeyChecking=yes", "ForwardAgent=no", "ClearAllForwardings=yes"] {
                assert!(args.contains(&opt), "{opt}");
            }
        }
        assert!(probe_script(cmd("hvx1/107")).contains("pvesh get /cluster/resources --type vm"));
        assert!(!probe_script(cmd("hvx1/107")).contains("zpool"));
        assert!(!probe_script(cmd("hvx1/107")).contains("pve_qemu"));
        for kind in ["qemu", "lxc"] {
            assert!(probe_script(cmd("hvx3")).contains(&format!("/nodes/$node/{kind}")));
        }
        assert!(probe_script(cmd("hvx3")).contains("zpool status"));
        assert!(probe_script(cmd("laptop")).contains("sudo -n -l /usr/bin/systemctl poweroff"));
        assert!(!probe_script(cmd("laptop")).contains("pvesh"));
        let local = HostSpec { id: "local".into(), kind: HostKind::Linux, target: Target::Local };
        assert!(ssh_for(&local, Duration::from_secs(5), "true").is_err());
        assert_eq!(Ssh.send(&local, "/usr/bin/systemctl poweroff", Duration::from_secs(1), u64::MAX), Sent::NotStarted);
    }

    #[test]
    fn guest_node_pin_replaces_the_alias_for_preview_and_recheck() {
        let answer = |node: &str| Ok(pve(node, json!([guest("lxc", 107, "media", "running", node)]), json!([])));
        let mock = Mock::with(vec![answer("node-a")]);
        let unpinned = build(config(), &mock).unwrap();
        assert_eq!(codes(&unpinned.preview("hvx1/107", b"s", now()).unwrap()), ["identity_mismatch"]);

        let mut c = config();
        c["guest_nodes"] = json!([{"host":"hvx1","hostname":"node-a"}]);
        let pinned = build(c, &mock).unwrap();
        let preview = pinned.preview("hvx1/107", b"s", now()).unwrap();
        assert!(preview.assessment.blockers.is_empty());
        let Taken::Ok(pending) = pinned.take(preview.preview_id.as_ref().unwrap(), b"s", now()) else {
            panic!("expected a valid guest preview");
        };
        mock.reply(vec![answer("hvx1")]);
        assert!(pinned.recheck(&pending).is_err());
        assert_eq!(codes(&pinned.preview("hvx1/107", b"s", now()).unwrap()), ["identity_mismatch"]);
        assert!(mock.sends.lock().unwrap().is_empty());
    }

    #[test]
    fn guest_node_pins_are_unique_and_only_for_guest_only_hosts() {
        let mock = Mock::with(vec![]);
        for pins in [
            json!([{"host":"hvx1","hostname":"node-a"},{"host":"hvx1","hostname":"node-b"}]),
            json!([{"host":"hvx1","hostname":"HVX2"}]),
            json!([{"host":"hvx1","hostname":"hvx3"}]),
            json!([{"host":"hvx3","hostname":"node-a"}]),
            json!([{"host":"hvx2","hostname":"node-a"}]),
            json!([{"host":"missing","hostname":"node-a"}]),
            json!([{"host":"hvx1","hostname":"node-a.lan"}]),
            json!([{"host":"hvx1","hostname":""}]),
            json!([{"host":"hvx1","hostname":"bad node"}]),
        ] {
            let mut c = config();
            c["guest_nodes"] = pins;
            assert!(build(c, &mock).is_err());
        }
    }

    #[test]
    fn preview_verifies_identity_and_blocks_unsafe_guest_states() {
        let mock = Mock::with(vec![hvx1("media", json!([]))]);
        let p = build(config(), &mock).unwrap();
        let view = p.preview("hvx1/107", b"s", 1000).unwrap();
        assert_eq!(codes(&view), Vec::<&str>::new());
        assert!(view.preview_id.as_ref().is_some_and(|id| id.len() == 64));
        assert_eq!((view.confirm_text.as_str(), view.expires_at), ("hvx1/107", 1060));
        assert_eq!(view.assessment.identity.name.as_deref(), Some("media"));
        assert_eq!(view.assessment.identity.hostname.as_deref(), Some("hvx1"));
        assert_eq!(view.assessment.guests.len(), 1);
        assert_eq!(mock.scripts.lock().unwrap()[0].0, "hvx1");

        let blocked = |reply: Result<String, String>, target: &str| {
            mock.reply(vec![reply]);
            let v = p.preview(target, b"s", 1000).unwrap();
            assert!(v.preview_id.is_none(), "{v:?}");
            codes(&v)
        };
        let one = |g: Value, tasks: Value| Ok(pve("hvx1", json!([g]), tasks));
        let misplaced = pve("hvx2", json!([guest("lxc", 107, "media", "running", "hvx2")]), json!([]));
        assert_eq!(blocked(Ok(misplaced), "hvx1/107"), ["identity_mismatch"]);
        assert_eq!(blocked(hvx1("media-old", json!([])), "hvx1/107"), ["identity_mismatch"]);
        assert_eq!(
            blocked(one(guest("qemu", 107, "media", "running", "hvx1"), json!([])), "hvx1/107"),
            ["identity_mismatch"]
        );
        assert_eq!(
            blocked(one(guest("lxc", 107, "media", "running", "hvx3"), json!([])), "hvx1/107"),
            ["identity_mismatch"]
        );
        assert_eq!(blocked(one(guest("lxc", 107, "media", "stopped", "hvx1"), json!([])), "hvx1/107"), ["not_running"]);
        let mut locked = guest("lxc", 107, "media", "running", "hvx1");
        locked["lock"] = "backup".into();
        assert_eq!(blocked(one(locked, json!([])), "hvx1/107"), ["locked"]);
        let mut ha = guest("lxc", 107, "media", "running", "hvx1");
        ha["hastate"] = "started".into();
        assert_eq!(blocked(one(ha, json!([])), "hvx1/107"), ["ha_managed"]);
        let mut template = guest("lxc", 107, "media", "stopped", "hvx1");
        template["template"] = 1.into();
        assert_eq!(blocked(one(template, json!([])), "hvx1/107"), ["template", "not_running"]);
        let vzdump = json!([{"type": "vzdump", "id": "107", "upid": "UPID:hvx1:1"}]);
        assert_eq!(blocked(hvx1("media", vzdump), "hvx1/107"), ["task_active"]);
        assert_eq!(blocked(Err("ssh connection failed".into()), "hvx1/107"), ["inventory_unavailable"]);
        let cut = hvx1("media", json!([])).unwrap().replace("@@end pve_guests 0\n", "");
        assert_eq!(blocked(Ok(cut), "hvx1/107"), ["inventory_unavailable"]);
        let failed = hvx1("media", json!([])).unwrap().replace("@@end pve_active 0", "@@end pve_active 124");
        assert_eq!(blocked(Ok(failed), "hvx1/107"), ["inventory_unavailable"]);

        // A task on another guest is shown but does not block.
        mock.reply(vec![hvx1("media", json!([{"type": "vzdump", "id": "110"}]))]);
        let v = p.preview("hvx1/107", b"s", 1000).unwrap();
        assert!(v.preview_id.is_some());
        assert_eq!(v.assessment.active_jobs.len(), 1);
        assert!(!v.assessment.active_jobs[0].blocking);

        // A repeated vmid on another node or another host is never this target.
        let mixed =
            json!([guest("qemu", 108, "other", "running", "hvx1"), guest("lxc", 108, "cache", "running", "hvx3")]);
        mock.reply(vec![Ok(pve("hvx3", mixed, json!([])))]);
        let v = p.preview("hvx3/108", b"s", 1000).unwrap();
        assert!(v.preview_id.is_some(), "{v:?}");
        assert_eq!(v.assessment.identity.kind, Some(Kind::Container));
        assert!(matches!(p.preview("hvx1/108", b"s", 1000), Err(e) if e.status == StatusCode::NOT_FOUND));
        assert!(matches!(p.preview("hvx1/107; reboot", b"s", 1000), Err(e) if e.status == StatusCode::NOT_FOUND));
    }

    #[test]
    fn malformed_or_ambiguous_guests_never_count_as_drained() {
        let mock = Mock::with(vec![]);
        let p = build(config(), &mock).unwrap();
        let stopped = guest("qemu", 721, "llm", "stopped", "hvx3");
        let running = guest("lxc", 108, "cache", "running", "hvx3");
        let check = |bad: Value| {
            let rows = json!([stopped, bad]);
            assert!(parse_guests(&rows.to_string(), "hvx3").is_err(), "{rows}");
            mock.reply(vec![Ok(pve("hvx3", rows, json!([])))]);
            let v = p.preview("hvx3", b"s", 1000).unwrap();
            assert!(v.preview_id.is_none() && codes(&v).contains(&"inventory_unavailable"), "{v:?}");
        };
        check(Value::Null);
        check(stopped.clone());
        for key in ["node", "vmid", "type", "status"] {
            let mut row = running.clone();
            row.as_object_mut().unwrap().remove(key);
            check(row);
        }
        for (key, bad) in [
            ("node", json!("")),
            ("node", json!("hvx3 ")),
            ("node", json!(null)),
            ("node", json!("hvx3.lan")),
            ("vmid", json!(99)),
            ("vmid", json!("721")),
            ("vmid", json!(4294967296_u64)),
            ("type", json!("other")),
            ("status", json!(false)),
        ] {
            let mut row = running.clone();
            row[key] = bad;
            check(row);
        }
        for rows in [json!([running, running]), json!([running, stopped, stopped])] {
            mock.reply(vec![Ok(pve("hvx3", rows, json!([])))]);
            assert!(p.preview("hvx3/108", b"s", 1000).unwrap().preview_id.is_none());
        }
        for name in ["cache ", "ca\nche"] {
            mock.reply(vec![Ok(pve("hvx3", json!([guest("lxc", 108, name, "running", "hvx3")]), json!([])))]);
            assert!(p.preview("hvx3/108", b"s", 1000).unwrap().preview_id.is_none());
        }
        assert!(mock.sends().is_empty());
    }

    #[test]
    fn forge_preview_and_recheck_require_a_verified_idle_worker() {
        use std::fs;

        // Isolate the SSH fixture from other tests. The child has no system ssh on PATH.
        if std::env::var_os("FORGE_POWER_FIXTURE").is_none() {
            let dir = tmpdir().canonicalize().unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "power::tests::forge_preview_and_recheck_require_a_verified_idle_worker"])
                .current_dir(&dir)
                .env("PATH", &dir)
                .env("FORGE_POWER_FIXTURE", "1")
                .status()
                .unwrap();
            assert!(status.success() && dir.join("ssh").is_file());
            return;
        }
        let dir = std::env::current_dir().unwrap();
        assert_eq!(std::env::var_os("PATH").as_deref(), Some(dir.as_os_str()));
        fs::write(
            "ssh",
            r#"#!/bin/sh
case "$*" in
  *" -- fixture /bin/rpc list --limit 100 --state queued") exec /bin/cat queued ;;
  *" -- fixture /bin/rpc list --limit 100 --state running") exec /bin/cat running ;;
  *" -- fixture /bin/rpc capacity") test -f capacity || exit 255; exec /bin/cat capacity ;;
  *) echo "$*" >> unexpected; exit 255 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions("ssh", fs::Permissions::from_mode(0o700)).unwrap();
        let worker = |id: &str, host: &str| {
            json!({
                "id": id, "trusted_worker": host, "legacy": id == "hvx3",
                "offload": {"ssh_host": host, "remote_argv": ["/bin/receive"]}, "rpc_argv": ["/bin/rpc"]
            })
        };
        let ops = crate::ops::tests::load(
            &dir,
            json!({"workers": [
                worker("other", "offline"), worker("hvx3", "fixture")
            ]}),
        )
        .unwrap();
        assert!(ops.worker_active_jobs("unknown").is_err());
        let guests = json!([guest("lxc", 108, "cache", "running", "hvx3")]);
        let mock = Mock::with(vec![Ok(pve("hvx3", guests, json!([])))]);
        let mut cfg = config();
        cfg["targets"][2]["forge_worker"] = "hvx3".into();
        let power =
            Power::new(serde_json::from_value(cfg).unwrap(), &settings(), Some(Arc::new(ops)), mock.clone()).unwrap();
        let preview = || power.preview("hvx3/108", b"s", crate::now()).unwrap();
        let capacity = |host: &str, active: u64, sampled_ms: i64| {
            fs::write(
                "capacity",
                json!({"capacity": {
                    "hostname": host, "active": active, "sampled_ms": sampled_ms,
                    "max_snapshot_bytes": 1024, "capabilities": [], "repos": [], "unavailable": []
                }})
                .to_string(),
            )
            .unwrap();
        };
        let job = |id: i64, state: &str| {
            json!({"jobs": [{
                "id": id, "repo": "app", "recipe": "build", "snapshot": "abc", "origin": "cli", "state": state,
                "attempts": 0, "cancel_requested": false, "created_ms": 1, "updated_ms": 1
            }]})
            .to_string()
        };
        let unavailable = || {
            let view = preview();
            assert_eq!(codes(&view), ["inventory_unavailable"]);
            assert!(view.preview_id.is_none() && view.assessment.active_jobs.is_empty());
        };
        let now = crate::forge::now_ms();
        let empty = r#"{"jobs":[]}"#;
        fs::write("queued", empty).unwrap();
        fs::write("running", empty).unwrap();
        capacity("fixture", 0, now);
        let idle = preview();
        let Taken::Ok(pending) = power.take(&idle.preview_id.unwrap(), b"s", crate::now()) else { panic!() };
        fs::write("queued", job(7, "queued")).unwrap();
        capacity("fixture", 1, now);
        assert_eq!(power.recheck(&pending).unwrap_err().status, StatusCode::CONFLICT);
        assert_eq!(codes(&preview()), ["forge_job_active"]);
        fs::write("running", job(8, "running")).unwrap();
        capacity("fixture", 2, now);
        let busy = preview();
        assert_eq!(codes(&busy), ["forge_job_active"]);
        assert!(busy.preview_id.is_none());
        assert_eq!(busy.assessment.active_jobs.len(), 2);
        fs::write("running", job(7, "running")).unwrap();
        unavailable(); // Same job in both replies.
        fs::write("queued", empty).unwrap();
        fs::write("running", empty).unwrap();
        unavailable(); // Count says two, neither list had jobs.
        capacity("offline", 0, now);
        unavailable();
        capacity("fixture", 0, 0);
        unavailable();
        capacity("fixture", 0, now);
        fs::remove_file("running").unwrap();
        unavailable();
        fs::write("running", empty).unwrap();
        fs::remove_file("capacity").unwrap();
        unavailable();
        assert!(!Path::new("unexpected").exists());
        assert!(mock.sends().is_empty());
    }

    #[test]
    fn host_requires_matching_complete_node_lists_and_one_hostname() {
        let mock = Mock::with(vec![]);
        let p = build(config(), &mock).unwrap();
        let rows = json!([guest("qemu", 721, "llm", "stopped", "hvx3"), guest("lxc", 108, "cache", "running", "hvx1")]);
        let drained = pve("hvx3", rows.clone(), json!([]));
        let local = section("pve_qemu", &json!([rows[0]]).to_string(), 0);
        let active = section("pve_qemu", &json!([{"vmid":721, "status":"running"}]).to_string(), 0);
        mock.reply(vec![Ok(drained.clone())]);
        let v = p.preview("hvx3", b"s", 1000).unwrap();
        assert!(v.preview_id.is_some(), "{v:?}");
        assert_eq!(v.assessment.guests.len(), 1);
        for bad in [
            drained.replace(&local, &active),
            drained.replace(&local, ""),
            drained.replace(&local, &section("pve_qemu", "[]", 0)),
            drained.replace(&rows.to_string(), "[]"),
            drained.replace("@@end pve_lxc 0", "@@end pve_lxc 124"),
            drained.replace("@@end sessions 0", "@@end sessions 1"),
            drained.replace("hvx3.lan", "hvx3.lan\nhvx1"),
            drained.replace(&section("hostname", "hvx3.lan", 0), ""),
            format!("{active}{drained}"),
        ] {
            mock.reply(vec![Ok(bad)]);
            let v = p.preview("hvx3", b"s", 1000).unwrap();
            assert!(v.preview_id.is_none() && codes(&v).contains(&"inventory_unavailable"), "{v:?}");
        }
    }

    #[test]
    fn machine_preview_requires_a_quiet_host_with_every_guest_stopped() {
        let mock = Mock::with(vec![]);
        let p = build(config(), &mock).unwrap();
        let stopped =
            json!([guest("qemu", 721, "llm", "stopped", "hvx3"), guest("lxc", 108, "cache", "stopped", "hvx3")]);
        mock.reply(vec![Ok(pve("hvx3", stopped.clone(), json!([])))]);
        let v = p.preview("hvx3", b"s", 1000).unwrap();
        assert_eq!(codes(&v), Vec::<&str>::new());
        assert_eq!(v.assessment.guests.len(), 2);
        assert_eq!(v.assessment.identity.kind, Some(Kind::Machine));

        let check = |reply: String| {
            mock.reply(vec![Ok(reply)]);
            codes(&p.preview("hvx3", b"s", 1000).unwrap())
        };
        let running =
            json!([guest("qemu", 721, "llm", "running", "hvx3"), guest("lxc", 108, "cache", "paused", "hvx3")]);
        assert_eq!(check(pve("hvx3", running, json!([]))), ["guests_running"]);
        assert_eq!(check(pve("hvx3", stopped.clone(), json!([{"type": "vncproxy", "id": "721"}]))), ["task_active"]);
        let scrub = pve("hvx3", stopped.clone(), json!([]))
            .replace(ZPOOL_IDLE, "  pool: tank\n  scan: scrub in progress since Sun Dec 14 00:24:01 2026\n");
        assert_eq!(check(scrub), ["scrub_active"]);
        assert_eq!(check(pve("hvx2", stopped.clone(), json!([]))), ["identity_mismatch"]);

        // A machine hosting a running protected guest is blocked for both reasons.
        let mut cfg = config();
        cfg["protected"]["guests"] = json!(["hvx3/721"]);
        cfg["targets"] = json!([config()["targets"][3].clone()]);
        let q = build(cfg, &mock).unwrap();
        mock.reply(vec![Ok(pve("hvx3", json!([guest("qemu", 721, "llm", "running", "hvx3")]), json!([])))]);
        assert_eq!(codes(&q.preview("hvx3", b"s", 1000).unwrap()), ["protected_guest", "guests_running"]);

        mock.reply(vec![laptop(0)]);
        let v = p.preview("laptop", b"s", 1000).unwrap();
        assert_eq!(codes(&v), Vec::<&str>::new());
        assert_eq!(v.assessment.sessions, Some(2));
        mock.reply(vec![laptop(1)]);
        assert_eq!(codes(&p.preview("laptop", b"s", 1000).unwrap()), ["sudo_not_permitted"]);
    }

    #[test]
    fn previews_are_single_use_session_bound_and_short_lived() {
        let mock = Mock::with(vec![hvx1("media", json!([]))]);
        let p = build(config(), &mock).unwrap();
        let id = p.preview("hvx1/107", b"a", 1000).unwrap().preview_id.unwrap();
        assert!(matches!(p.take(&id, b"b", 1001), Taken::OtherSession));
        assert!(matches!(p.take(&id, b"a", 1060), Taken::Missing), "expired");
        assert!(matches!(p.take(&id, b"a", 1001), Taken::Missing), "expired previews are gone");
        let id = p.preview("hvx1/107", b"a", 1000).unwrap().preview_id.unwrap();
        let Taken::Ok(pending) = p.take(&id, b"a", 1059) else { panic!("still valid") };
        assert_eq!(pending.target, "hvx1/107");
        // The synthetic clock at take() was before expiry, the clock after the probe is past it.
        let probes = mock.scripts.lock().unwrap().len();
        assert_eq!(p.recheck(&pending).unwrap_err().status, StatusCode::NOT_FOUND);
        assert_eq!(mock.scripts.lock().unwrap().len(), probes + 1);
        assert!(mock.sends().is_empty());
        assert!(matches!(p.take(&id, b"a", 1059), Taken::Missing));
        for _ in 0..MAX_PREVIEWS + 5 {
            p.preview("hvx1/107", b"a", 1000).unwrap();
        }
        assert_eq!(p.previews.lock().unwrap().len(), MAX_PREVIEWS);
    }

    #[test]
    fn guest_errors_preserve_proxmox_diagnostics_without_exposing_secrets_or_guessing_shutdown() {
        assert_eq!(refusal("TASK ERROR: /private/key: Permission denied"), Some("permission denied"));
        assert_eq!(refusal(r"failed at C:\keys\key.txt on node-a"), None);
        assert_eq!(refusal("guest already running token=synthetic"), None);
        assert_eq!(refusal("TASK ERROR: guest shutdown timeout on private-node"), Some("guest shutdown timeout"));
        let timeout = Duration::from_secs(5);
        let run = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            send_result(fleet::run_power(cmd, timeout))
        };
        assert_eq!(run("echo 'guest already running' >&2; exit 255"), Sent::Refused("guest already running".into()));
        assert_eq!(run("echo 'ssh: connection closed' >&2; exit 255"), Sent::Lost);
        assert_eq!(run("echo 'token=unused' >&2; exit 1"), Sent::Exited(1));
        for action in [Action::Start, Action::Restart, Action::ForceStop] {
            let (state, reason) = outcome(Kind::Vm, action, Sent::Exited(1), timeout);
            assert_eq!(state, OpState::Failed);
            assert!(!reason.contains("shutdown"));
        }
    }

    #[test]
    fn outcomes_never_overstate_what_happened() {
        let t = Duration::from_secs(150);
        let state = |kind, sent| outcome(kind, Action::Shutdown, sent, t).0;
        assert_eq!(state(Kind::Container, Sent::Exited(0)), OpState::Accepted);
        assert_eq!(state(Kind::Machine, Sent::Exited(0)), OpState::Accepted);
        assert_eq!(state(Kind::Vm, Sent::Exited(2)), OpState::Failed);
        assert_eq!(state(Kind::Machine, Sent::Exited(1)), OpState::Failed);
        assert_eq!(state(Kind::Vm, Sent::NotStarted), OpState::Failed);
        assert_eq!(state(Kind::Machine, send_result(Err(anyhow::anyhow!("wait failed")))), OpState::Unknown);
        assert_eq!(state(Kind::Vm, Sent::Expired), OpState::Failed);
        assert_eq!(state(Kind::Machine, Sent::Lost), OpState::Unknown);
        assert_eq!(state(Kind::Container, Sent::TimedOut), OpState::Unknown);
        assert!(outcome(Kind::Vm, Action::Shutdown, Sent::Exited(2), t).1.contains("may still stop"));
        assert!(outcome(Kind::Vm, Action::Shutdown, Sent::TimedOut, t).1.contains("150 s"));

        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        let p = build(config(), &Mock::with(vec![])).unwrap();
        let view = &p.target("hvx1/107").unwrap().view;
        let a = insert_op(&conn, "h1", view, Action::Shutdown, 10, t).unwrap();
        let b = insert_op(&conn, "h2", view, Action::Shutdown, 11, t).unwrap();
        assert!(insert_op(&conn, "h1", view, Action::Shutdown, 12, t).is_err(), "a preview records one operation");
        finish_op(&conn, b.id, OpState::Accepted, "done", None, 12_000_000).unwrap();
        let finished = get_op(&conn, b.id).unwrap().unwrap();
        assert!(!finished.superseded_by(Some(11_999_999)));
        assert!(finished.superseded_by(Some(12_000_001)));
        assert!(!a.superseded_by(Some(12_500_000)));
        assert_eq!(settle_interrupted(&conn, 20_000_000).unwrap(), 1);
        let a = get_op(&conn, a.id).unwrap().unwrap();
        assert_eq!((a.state, a.finished_at), (OpState::Unknown, Some(20)));
        finish_op(&conn, a.id, OpState::Accepted, "late", None, 30_000_000).unwrap();
        assert_eq!(get_op(&conn, a.id).unwrap().unwrap().state, OpState::Unknown, "settled outcomes stay");
        assert_eq!(get_op(&conn, b.id).unwrap().unwrap().state, OpState::Accepted);
        assert_eq!(op_by_preview(&conn, "h2").unwrap().unwrap().id, b.id);
        assert_eq!(list_ops(&conn, 10).unwrap().iter().map(|o| o.id).collect::<Vec<_>>(), [b.id, a.id]);
    }

    // -----------------------------------------------------------------------
    // HTTP, through the real router, auth and CSRF layers.

    struct App {
        router: Router,
        db: Db,
        token: String,
        mock: Arc<Mock>,
        power: Arc<Power>,
    }

    struct Client {
        cookie: String,
        csrf: String,
    }

    impl App {
        async fn new(mock: Arc<Mock>) -> Self {
            Self::with_config(mock, config()).await
        }

        async fn with_config(mock: Arc<Mock>, cfg: Value) -> Self {
            let dir = tmpdir();
            let config = Config {
                bind: "127.0.0.1:0".parse().unwrap(),
                data_dir: dir,
                allowed_hosts: vec![],
                notes_root: None,
                status_config: None,
                secure_cookies: false,
                mcp_socket: None,
                mcp_notes_scope: vec![],
            };
            let db = Db::open(&config.db_path()).unwrap();
            let c = config.clone();
            db.call(move |conn| crate::auth::ensure_admin_token(conn, &c)).await.unwrap();
            let token = std::fs::read_to_string(config.token_path()).unwrap().trim().to_string();
            // Keep the host running this test out of the synthetic fleet.
            let mut power = build(cfg, &mock).unwrap();
            power.local = local::Local::from_hints(["ct726"].into_iter(), "", "mirror");
            let power = Arc::new(power);
            let state = AppState {
                config: Arc::new(config),
                db: db.clone(),
                notes: None,
                monitor: Arc::new(Monitor::new(settings(), hub_cache())),
                ops: None,
                advice: None,
                bots: None,
                power: Some(power.clone()),
            };
            Self { router: crate::router(state), db, token, mock, power }
        }

        async fn call(
            &self,
            method: &str,
            path: &str,
            c: Option<&Client>,
            csrf: bool,
            body: Option<Value>,
        ) -> (u16, Value) {
            let mut req = Request::builder().method(method).uri(path).header(header::HOST, "localhost");
            if let Some(c) = c {
                req = req.header(header::COOKIE, &c.cookie);
                if csrf {
                    req = req.header("x-csrf-token", &c.csrf);
                }
            }
            let req = match body {
                Some(b) => req.header(header::CONTENT_TYPE, "application/json").body(Body::from(b.to_string())),
                None => req.body(Body::empty()),
            };
            let res = self.router.clone().oneshot(req.unwrap()).await.unwrap();
            let code = res.status().as_u16();
            let cookie = res
                .headers()
                .get(header::SET_COOKIE)
                .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string());
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
            let mut v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if let Some(cookie) = cookie {
                v["cookie"] = cookie.into();
            }
            (code, v)
        }

        async fn login(&self) -> Client {
            let (code, v) = self.call("POST", "/api/auth/login", None, false, Some(json!({"token": self.token}))).await;
            assert_eq!(code, 200, "{v}");
            Client { cookie: v["cookie"].as_str().unwrap().into(), csrf: v["csrf_token"].as_str().unwrap().into() }
        }

        async fn post(&self, c: &Client, path: &str, body: Value) -> (u16, Value) {
            self.call("POST", path, Some(c), true, Some(body)).await
        }

        async fn preview(&self, c: &Client, target: &str) -> String {
            let (code, v) = self.post(c, "/api/power/preview", json!({"target": target})).await;
            assert_eq!(code, 200, "{v}");
            v["preview_id"].as_str().unwrap_or_else(|| panic!("blocked: {v}")).to_string()
        }

        async fn execute(&self, c: &Client, id: &str, target: &str, confirm: &str) -> (u16, Value) {
            self.post(c, "/api/power/execute", json!({"preview_id": id, "target": target, "confirm": confirm})).await
        }

        async fn settled(&self, c: &Client, id: i64) -> Value {
            for _ in 0..500 {
                let (code, op) = self.call("GET", &format!("/api/power/operations/{id}"), Some(c), false, None).await;
                assert_eq!(code, 200, "{op}");
                if op["state"] != "running" {
                    return op;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("operation {id} never settled");
        }

        async fn stale(&self) {
            self.db.call(|conn| Ok(conn.execute("UPDATE sessions SET authenticated_at = 0", [])?)).await.unwrap();
        }
    }

    fn hub_cache() -> Cache {
        let mut cache = Cache::default();
        let report = serde_json::from_value(json!({
            "host":"hvx2","kind":"proxmox","collected_at":now(),"duration_ms":1,"reachable":true,
            "storage":[],"errors":[],"guests":[{"id":"hvx2/726","vmid":726,"kind":"container",
                "name":"mirror","status":"running","template":false}]
        }))
        .unwrap();
        cache.hosts.entry("hvx2".into()).or_default().record(now(), Ok(report));
        cache
    }

    #[test]
    fn discovered_placement_follows_inventory_and_missing_placement_fails_closed_for_nodes() {
        let monitor = Monitor::new(settings(), hub_cache());
        let local = local::Local::from_hints(["ct726"].into_iter(), "", "mirror");
        let empty = Protected { hosts: vec![], guests: vec![] };
        let protected = local.exclusions(&monitor, &empty, &[]);
        assert_eq!(protected.hosts, ["hvx2"]);
        assert_eq!(protected.guests, ["hvx2/726"]);
        monitor.cache.write().unwrap().hosts.clear();
        let unknown = local.exclusions(&monitor, &empty, &[]);
        assert_eq!(unknown.hosts, ["hvx1", "hvx2", "hvx3"]);
    }

    #[test]
    fn local_guest_and_its_node_are_excluded_even_without_protected_entries() {
        let mut cfg = config();
        cfg["protected"] = json!({"hosts":[],"guests":[]});
        let mut identity = settings();
        identity.hosts[0].id = "ct108".into();
        let reply = pve("hvx3", json!([guest("lxc", 108, "cache", "running", "hvx3")]), json!([]));
        let mock = Mock::with(vec![Ok(reply)]);
        let mut power = Power::new(serde_json::from_value(cfg).unwrap(), &identity, None, mock.clone()).unwrap();
        for action in [Action::Shutdown, Action::Restart, Action::ForceStop] {
            let plan = power.plan("hvx3/108", action, b"session", now()).unwrap();
            assert!(codes(&plan).contains(&"control_plane"));
            assert!(plan.preview_id.is_none());
        }
        let stopped = pve("hvx3", json!([guest("lxc", 108, "cache", "stopped", "hvx3")]), json!([]));
        mock.reply(vec![Ok(stopped)]);
        assert!(codes(&power.preview("hvx3", b"session", now()).unwrap()).contains(&"control_plane"));
        power.local = local::Local::from_hints(std::iter::empty(), "", "");
        mock.reply(vec![hvx1("media", json!([]))]);
        assert!(codes(&power.preview("hvx1/107", b"session", now()).unwrap()).contains(&"control_plane"));
        assert!(mock.sends().is_empty());
    }

    #[test]
    fn reservations_are_bounded_exclusive_and_released() {
        let p = build(config(), &Mock::with(vec![])).unwrap();
        let machine = &p.target("hvx3").unwrap().view;
        let mut guest = p.target("hvx1/107").unwrap().view.clone();
        let mut held = Vec::new();
        for i in 0..MAX_CONCURRENT {
            guest.id = format!("hvx1/{}", 100 + i);
            held.push(p.reserve(&guest).unwrap());
            assert!(p.reserve(&guest).is_none());
            assert!(p.reserve(machine).is_none());
        }
        guest.id = "hvx1/200".into();
        assert!(p.reserve(&guest).is_none());
        held.pop();
        assert!(p.reserve(&guest).is_some());
        drop(held);
        let _machine = p.reserve(machine).unwrap();
        assert!(p.reserve(&guest).is_none());
    }

    #[tokio::test]
    async fn only_start_can_use_an_older_session_and_it_cannot_upgrade_the_action() {
        let app = App::new(Mock::with(vec![hvx1("media", json!([]))])).await;
        let c = app.login().await;
        app.stale().await;
        for action in ["shutdown", "restart", "force_stop"] {
            let (_, plan) = app.post(&c, "/api/power/preview", json!({"target":"hvx1/107","action":action})).await;
            let mut body =
                json!({"target":"hvx1/107","confirm":"hvx1/107","action":action,"preview_id":plan["preview_id"]});
            assert_eq!(app.post(&c, "/api/power/execute", body.clone()).await.0, 403);
            body["action"] = json!("start");
            assert_eq!(app.post(&c, "/api/power/execute", body).await.0, 400);
        }
        assert!(app.mock.sends().is_empty());
        app.mock.reply(vec![Ok(pve("hvx3", json!([guest("lxc", 108, "cache", "stopped", "hvx3")]), json!([])))]);
        let (_, plan) = app.post(&c, "/api/power/preview", json!({"target":"hvx3/108","action":"start"})).await;
        let body = json!({"target":"hvx3/108","confirm":"hvx3/108","action":"start","preview_id":plan["preview_id"]});
        assert_eq!(app.call("POST", "/api/power/execute", Some(&c), false, Some(body.clone())).await.0, 403);
        let (code, op) = app.post(&c, "/api/power/execute", body).await;
        assert_eq!(code, 202, "{op}");
        assert_eq!(app.settled(&c, op["operation"]["id"].as_i64().unwrap()).await["state"], "accepted");
    }

    #[tokio::test]
    async fn actions_are_bound_to_preview_and_never_apply_to_protected_targets_or_machines() {
        let app = App::new(Mock::with(vec![hvx1("media", json!([]))])).await;
        let c = app.login().await;
        for action in ["start", "restart", "shutdown", "force_stop"] {
            for target in ["hvx2/726", "hvx2", "hvx1/107; stop 726"] {
                assert_eq!(
                    app.post(&c, "/api/power/preview", json!({ "target": target, "action": action })).await.0,
                    404
                );
            }
            if action != "shutdown" {
                assert_eq!(app.post(&c, "/api/power/preview", json!({"target":"hvx3","action":action})).await.0, 400);
            }
        }
        let id = app.preview(&c, "hvx1/107").await;
        let body = json!({"target":"hvx1/107","confirm":"hvx1/107","preview_id":id,"action":"force_stop"});
        assert_eq!(app.post(&c, "/api/power/execute", body).await.0, 400);
        assert!(app.mock.sends().is_empty());
    }

    #[tokio::test]
    async fn execute_needs_csrf_fresh_token_and_exact_confirmation_and_never_replays() {
        let app = App::new(Mock::with(vec![hvx1("media", json!([]))])).await;
        let c = app.login().await;

        let (code, v) = app.call("GET", "/api/power/targets", Some(&c), false, None).await;
        assert_eq!(code, 200);
        assert_eq!(v["targets"].as_array().unwrap().len(), 5);
        assert_eq!(v["targets"][0]["command"], "/usr/sbin/pct shutdown 107 --timeout 120 --forceStop 0");
        assert_eq!(v["protected"]["guests"], json!(["hvx2/726", "hvx1/727", "hvx1/100"]));
        assert_eq!(v["busy"], false);
        assert_eq!(app.call("GET", "/api/power/targets", None, false, None).await.0, 401);

        let (code, _) =
            app.call("POST", "/api/power/preview", Some(&c), false, Some(json!({"target": "hvx1/107"}))).await;
        assert_eq!(code, 403, "preview without CSRF");
        assert!(app.mock.scripts.lock().unwrap().is_empty());
        assert_eq!(app.post(&c, "/api/power/preview", json!({"target": "hvx1/107; reboot"})).await.0, 404);
        assert_eq!(app.post(&c, "/api/power/preview", json!({"target": "hvx1/107", "force": true})).await.0, 422);

        // A stale token proof is refused before the preview is touched.
        let id = app.preview(&c, "hvx1/107").await;
        app.stale().await;
        let (code, v) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
        assert_eq!((code, v["error"].as_str()), (403, Some(crate::auth::REAUTH_REQUIRED)));
        let (code, _) = app.post(&c, "/api/auth/reauth", json!({"token": app.token})).await;
        assert_eq!(code, 200);

        // Without CSRF the request never reaches the handler.
        let body = json!({"preview_id": id, "target": "hvx1/107", "confirm": "hvx1/107"});
        assert_eq!(app.call("POST", "/api/power/execute", Some(&c), false, Some(body)).await.0, 403);

        // A wrong confirmation burns the preview without sending anything.
        let (code, v) = app.execute(&c, &id, "hvx1/107", "hvx1/10").await;
        assert_eq!((code, v["error"].as_str()), (400, Some("type hvx1/107 exactly to confirm")));
        assert_eq!(app.execute(&c, &id, "hvx1/107", "hvx1/107").await.0, 404);
        let id = app.preview(&c, "hvx1/107").await;
        assert_eq!(app.execute(&c, &id, "hvx3/721", "hvx3/721").await.0, 400);
        assert!(app.mock.sends().is_empty());

        // Another session cannot use this session's preview.
        let other = app.login().await;
        let id = app.preview(&c, "hvx1/107").await;
        assert_eq!(app.execute(&other, &id, "hvx1/107", "hvx1/107").await.0, 403);

        let (code, v) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
        assert_eq!(code, 202, "{v}");
        assert_eq!(v["operation"]["state"], "running");
        let op_id = v["operation"]["id"].as_i64().unwrap();
        let op = app.settled(&c, op_id).await;
        assert_eq!(op["state"], "accepted", "{op}");
        assert_eq!(op["command"], "/usr/sbin/pct shutdown 107 --timeout 120 --forceStop 0");
        let sends = app.mock.sends();
        assert_eq!(sends.len(), 1);
        assert_eq!(
            sends[0],
            ("hvx1".into(), "/usr/sbin/pct shutdown 107 --timeout 120 --forceStop 0".into(), Duration::from_secs(150))
        );

        // Replays, such as a retry after a lost response, point at the operation and send nothing.
        let (code, v) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
        assert_eq!(
            (code, v["error"].as_str(), v["operation"]["id"].as_i64()),
            (409, Some("preview already used"), Some(op_id))
        );
        let (code, v) = app.execute(&c, &"0".repeat(64), "hvx1/107", "hvx1/107").await;
        assert_eq!((code, v["error"].as_str()), (404, Some("unknown or expired preview")));
        assert_eq!(app.mock.sends().len(), 1);
        let (code, list) = app.call("GET", "/api/power/operations", Some(&c), false, None).await;
        assert_eq!((code, list[0]["id"].as_i64()), (200, Some(op_id)));
        assert_eq!(app.call("GET", "/api/power/operations/999", Some(&c), false, None).await.0, 404);
    }

    #[tokio::test]
    async fn execute_refuses_an_omitted_local_guest_even_if_the_cluster_still_looks_empty() {
        let empty = pve("hvx3", json!([]), json!([]));
        let active = section("pve_lxc", r#"[{"vmid":"108","status":"running"}]"#, 0);
        let changed = empty.replace(&section("pve_lxc", "[]", 0), &active);
        let app = App::new(Mock::with(vec![Ok(empty), Ok(changed)])).await;
        let c = app.login().await;
        let id = app.preview(&c, "hvx3").await;
        let (code, body) = app.execute(&c, &id, "hvx3", "hvx3").await;
        assert_eq!(code, 409, "{body}");
        assert!(body["error"].as_str().unwrap().contains("local guest lists"));
        assert!(app.mock.sends().is_empty());
    }

    #[tokio::test]
    async fn execute_refuses_changed_targets_and_reports_uncertain_sends_honestly() {
        let app = App::new(Mock::with(vec![hvx1("media", json!([]))])).await;
        let c = app.login().await;

        // Impact changed between preview and execute: nothing is sent.
        let id = app.preview(&c, "hvx1/107").await;
        app.mock.reply(vec![hvx1("media", json!([{"type": "vzdump", "id": "110"}]))]);
        let (code, v) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
        assert_eq!((code, v["error"].as_str()), (409, Some("Target changed")));
        // Identity changed: blocked, nothing sent.
        app.mock.reply(vec![hvx1("media", json!([])), hvx1("renamed", json!([]))]);
        let id = app.preview(&c, "hvx1/107").await;
        let (code, v) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
        assert_eq!(code, 409);
        assert!(v["error"].as_str().unwrap().starts_with("Name mismatch · renamed"), "{v}");
        // Inventory lost between preview and execute.
        app.mock.reply(vec![hvx1("media", json!([])), Err("ssh connection failed".into())]);
        let id = app.preview(&c, "hvx1/107").await;
        assert_eq!(app.execute(&c, &id, "hvx1/107", "hvx1/107").await.0, 409);
        assert!(app.mock.sends().is_empty());

        app.mock.reply(vec![hvx1("media", json!([]))]);
        for (sent, state) in [
            (Sent::TimedOut, "unknown"),
            (Sent::Lost, "unknown"),
            (Sent::Exited(1), "failed"),
            (Sent::NotStarted, "failed"),
        ] {
            *app.mock.result.lock().unwrap() = Some(sent.clone());
            let id = app.preview(&c, "hvx1/107").await;
            let (code, v) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
            assert_eq!(code, 202, "{v}");
            let op = app.settled(&c, v["operation"]["id"].as_i64().unwrap()).await;
            assert_eq!(op["state"], state, "{sent:?}: {op}");
            assert!(op["finished_at"].is_u64());
        }
        assert_eq!(app.mock.sends().len(), 4, "each operation is sent exactly once");

        // The same guest and a machine remain excluded. An independent guest can run.
        *app.mock.result.lock().unwrap() = None;
        let (tx, rx) = mpsc::channel();
        *app.mock.hold.lock().unwrap() = Some(rx);
        let first = app.preview(&c, "hvx1/107").await;
        let second = app.preview(&c, "hvx1/107").await;
        let (code, v) = app.execute(&c, &first, "hvx1/107", "hvx1/107").await;
        assert_eq!(code, 202);
        let op_id = v["operation"]["id"].as_i64().unwrap();
        while app.mock.sends().len() < 5 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(app.power.is_busy());
        let (code, v) = app.call("GET", "/api/power/targets", Some(&c), false, None).await;
        assert_eq!((code, &v["busy"]), (200, &json!(true)));
        assert_eq!(v["guest_slots"], MAX_CONCURRENT - 1);
        assert_eq!(v["active"][0]["id"], op_id);
        let (code, v) = app.post(&c, "/api/power/preview", json!({"target": "hvx1/107"})).await;
        assert_eq!((code, v["error"].as_str()), (409, Some("Busy · another power operation")));
        assert_eq!(app.execute(&c, &second, "hvx1/107", "hvx1/107").await.0, 409);
        assert_eq!(app.post(&c, "/api/power/preview", json!({"target":"hvx3"})).await.0, 409);
        let stopped = pve("hvx3", json!([guest("lxc", 108, "cache", "stopped", "hvx3")]), json!([]));
        app.mock.reply(vec![Ok(stopped)]);
        let (code, plan) = app.post(&c, "/api/power/preview", json!({"target":"hvx3/108","action":"start"})).await;
        assert_eq!(code, 200);
        let (code, other) = app
            .post(
                &c,
                "/api/power/execute",
                json!({"target":"hvx3/108","action":"start","confirm":"hvx3/108","preview_id":plan["preview_id"]}),
            )
            .await;
        assert_eq!(code, 202, "{other}");
        let other_id = other["operation"]["id"].as_i64().unwrap();
        assert_ne!(other_id, op_id);
        assert_eq!(app.settled(&c, other_id).await["guest_status"], "running");
        tx.send(()).unwrap();
        assert_eq!(app.settled(&c, op_id).await["state"], "accepted");
        while app.power.is_busy() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        app.mock.reply(vec![hvx1("media", json!([]))]);
        app.preview(&c, "hvx1/107").await;
        assert_eq!(app.mock.sends().len(), 6);
    }
}
