//! Read-only Linux, Proxmox and macOS telemetry.
//!
//! Each host runs one fixed shell script, fed on stdin to `sh -s` locally or
//! over SSH through an existing config alias. On Linux the script only reads
//! `/proc`, runs `df` and, on Proxmox hosts, `pvesh get`. On macOS it only runs
//! `sysctl`, `vm_stat`, `iostat` and `df` on the data volume. Nothing user
//! supplied is ever interpolated into a command line. Output is split into
//! named sections, so a failing or hanging command costs only its own fields.

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) mod traffic;

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Whole-collection budget that fits the script's own per-command timeouts.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 64;
const MAX_MESSAGE_CHARS: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    Linux,
    Proxmox,
    Macos,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Target {
    Local,
    /// Host alias from the local SSH config, or from `config` when set. Keys and
    /// known hosts come from that config; the collector never prompts or accepts
    /// new host keys.
    Ssh {
        alias: String,
        /// SSH client config read in place of the user and system configs
        /// (`ssh -F`). Must pass [`trusted_ssh_config`]. Never serialized, so the
        /// path stays out of the API, cache and MCP.
        #[serde(default, skip_serializing)]
        config: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSpec {
    /// Stable label, also the scope of guest ids.
    pub id: String,
    pub kind: HostKind,
    pub target: Target,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostReport {
    pub host: String,
    pub kind: HostKind,
    /// Unix seconds when collection started.
    pub collected_at: u64,
    /// Same instant with subsecond precision for ordering polls against power results.
    #[serde(default)]
    pub collected_us: u64,
    pub duration_ms: u64,
    pub reachable: bool,
    pub uptime_secs: Option<u64>,
    pub cpu: Option<CpuUsage>,
    pub memory: Option<Memory>,
    pub load: Option<LoadAvg>,
    pub pressure: Option<Pressure>,
    pub storage: Vec<StoragePool>,
    pub guests: Vec<Guest>,
    pub backups: Option<BackupHealth>,
    pub errors: Vec<CollectError>,
}

/// Share of all CPU time over a roughly one second sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpuUsage {
    pub cores: Option<u32>,
    pub busy_pct: f64,
    /// Linux only.
    pub iowait_pct: Option<f64>,
    /// Linux only.
    pub steal_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub swap_total_bytes: Option<u64>,
    pub swap_used_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadAvg {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
    pub runnable: Option<u32>,
    pub tasks: Option<u32>,
}

/// Linux PSI averages, in percent of wall time. Absent when the kernel has
/// PSI disabled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    pub cpu: Option<PsiResource>,
    pub memory: Option<PsiResource>,
    pub io: Option<PsiResource>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PsiResource {
    pub some_avg10: f64,
    pub some_avg60: f64,
    pub full_avg10: Option<f64>,
    pub full_avg60: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageStatus {
    Available,
    Unavailable,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoragePool {
    /// Mount point for filesystems, storage id on Proxmox.
    pub name: String,
    /// Filesystem type or Proxmox storage plugin.
    pub kind: String,
    pub status: StorageStatus,
    pub shared: bool,
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

impl StoragePool {
    /// Exclude reserved blocks like df. Only zero available bytes means full.
    pub(crate) fn used_fraction(&self) -> Option<f64> {
        let (used, avail) = (self.used_bytes? as f64, self.available_bytes? as f64);
        if avail == 0.0 {
            return (used > 0.0).then_some(1.0);
        }
        Some((used / (used + avail)).min(1.0_f64.next_down()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestKind {
    Vm,
    Container,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestStatus {
    Running,
    Stopped,
    Paused,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Guest {
    #[serde(default)]
    pub traffic: traffic::Traffic,
    /// `<host id>/<vmid>`, unique across the fleet.
    pub id: String,
    pub vmid: u32,
    pub kind: GuestKind,
    pub name: Option<String>,
    pub node: Option<String>,
    pub status: GuestStatus,
    pub template: bool,
    #[serde(default)]
    pub locked: bool,
    /// Share of the guest's allocated cores.
    pub cpu_pct: Option<f64>,
    pub cpus: Option<f64>,
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    /// Unknown for VMs: Proxmox does not track VM disk usage.
    pub disk_used_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub uptime_secs: Option<u64>,
}

/// Summary of the node's most recent vzdump tasks. Task outcomes only: nothing here
/// shows that a backup restores.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BackupHealth {
    pub tasks_seen: u32,
    pub ok: u32,
    pub warnings: u32,
    pub failed: u32,
    pub running: u32,
    pub last_success_at: Option<u64>,
    pub last_failure: Option<BackupFailure>,
    /// Guests outside every native Proxmox backup job, disabled jobs included as coverage.
    /// Backups made outside Proxmox jobs are not seen. None when that query failed.
    pub not_in_native_job_vmids: Option<Vec<u32>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackupFailure {
    pub at: Option<u64>,
    pub vmid: Option<u32>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectError {
    pub section: String,
    pub message: String,
}

impl CollectError {
    fn new(section: &str, message: impl fmt::Display) -> Self {
        Self { section: section.to_string(), message: clip(&message.to_string(), MAX_MESSAGE_CHARS) }
    }
}

/// Collects one host. Never fails: transport and parse problems land in
/// `errors` next to whatever was collected.
pub fn collect(spec: &HostSpec, timeout: Duration) -> HostReport {
    collect_in(spec, &SshRound::new(timeout, 1), &[])
}

pub(crate) fn collect_in(spec: &HostSpec, round: &SshRound, node_lists: &[GuestKind]) -> HostReport {
    let timeout = round.timeout;
    let started = Instant::now();
    let mut report = HostReport::empty(spec);
    let mut script = script_for(spec.kind);
    for kind in node_lists {
        script.push_str(match kind {
            GuestKind::Vm => PROBE_QEMU,
            GuestKind::Container => PROBE_LXC,
        });
    }
    match run_script(&spec.target, &script, round) {
        Err(e) => report.errors.push(CollectError::new("transport", format!("{e:#}"))),
        Ok(run) => {
            let mut quiet = false;
            if run.timed_out {
                report.errors.push(CollectError::new("transport", format!("timed out after {}s", timeout.as_secs())));
                quiet = true;
            }
            if run.truncated {
                report.errors.push(CollectError::new("transport", "output limit reached"));
                quiet = true;
            }
            if let Some(code) = run.exit_code.filter(|c| *c != 0) {
                let what = match (&spec.target, code) {
                    (Target::Ssh { .. }, 255) => "ssh connection failed".to_string(),
                    _ => format!("exit {code}"),
                };
                report.errors.push(CollectError::new("transport", what));
                quiet = true;
            }
            fill_report(&mut report, &run.stdout, quiet, node_lists);
        }
    }
    report.duration_ms = started.elapsed().as_millis() as u64;
    report
}

/// Collects all hosts in parallel, one thread each, preserving order.
pub fn collect_all(specs: &[HostSpec], timeout: Duration) -> Vec<HostReport> {
    let round = &SshRound::new(timeout, ssh_count(specs));
    thread::scope(|s| {
        let handles: Vec<_> = specs.iter().map(|spec| (spec, s.spawn(move || collect_in(spec, round, &[])))).collect();
        handles
            .into_iter()
            .map(|(spec, h)| {
                h.join().unwrap_or_else(|_| {
                    let mut r = HostReport::empty(spec);
                    r.errors.push(CollectError::new("collector", "panicked"));
                    r
                })
            })
            .collect()
    })
}

impl HostReport {
    fn empty(spec: &HostSpec) -> Self {
        let collected_us = unix_micros();
        Self {
            host: spec.id.clone(),
            kind: spec.kind,
            collected_at: collected_us / 1_000_000,
            collected_us,
            duration_ms: 0,
            reachable: false,
            uptime_secs: None,
            cpu: None,
            memory: None,
            load: None,
            pressure: None,
            storage: Vec::new(),
            guests: Vec::new(),
            backups: None,
            errors: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Script and transport

pub(crate) const SECTION_FN: &str = r#"s() { n=$1; shift; echo "@@begin $n"; "$@" </dev/null 2>/dev/null; r=$?; echo; echo "@@end $n $r"; }
"#;

const SCRIPT_BASE: &str = r#"export LC_ALL=C
s stat1 head -n 1 /proc/stat
sleep 1
s stat2 head -n 1 /proc/stat
s ncpu getconf _NPROCESSORS_ONLN
s meminfo cat /proc/meminfo
s loadavg cat /proc/loadavg
s uptime cat /proc/uptime
s psi_cpu cat /proc/pressure/cpu
s psi_memory cat /proc/pressure/memory
s psi_io cat /proc/pressure/io
s df timeout 6 df -P -k -T -x tmpfs -x devtmpfs -x overlay -x squashfs -x efivarfs
"#;

pub(crate) const PROBE_QEMU: &str = r#"s pve_qemu timeout 8 pvesh get "/nodes/$node/qemu" --output-format json
"#;
pub(crate) const PROBE_LXC: &str = r#"s pve_lxc timeout 8 pvesh get "/nodes/$node/lxc" --output-format json
"#;

const SCRIPT_PVE: &str = r#"node=$(uname -n); node=${node%%.*}
s pve_node echo "$node"
s pve_resources timeout 6 pvesh get /cluster/resources --output-format json
s pve_tasks timeout 6 pvesh get "/nodes/$node/tasks" --typefilter vzdump --source all --limit 50 --output-format json
s pve_unprotected timeout 6 pvesh get /cluster/backup-info/not-backed-up --output-format json
"#;

/// Older macOS has no `timeout`; the collector's deadline bounds the run. The
/// first iostat row averages since boot, the second covers one second. vm_stat
/// and df are cut down to the counters the parsers read.
const SCRIPT_MACOS: &str = r#"export LC_ALL=C PATH=/usr/bin:/bin:/usr/sbin:/sbin
vm() { vm_stat | grep -E '^(Mach Virtual Memory Statistics|Anonymous pages|Pages (purgeable|wired down|occupied by compressor)):'; }
data() { df -P -k /System/Volumes/Data | awk 'NR == 2 && NF >= 6 { print $2, $3, $4; ok = 1 } END { exit !ok }'; }
s ncpu sysctl -n hw.logicalcpu
s memsize sysctl -n hw.memsize
s vm_stat vm
s swap sysctl -n vm.swapusage
s loadavg sysctl -n vm.loadavg
s boottime sysctl -n kern.boottime
s now date +%s
s cpu iostat -n 0 -C -c 2 -w 1
s data_volume data
"#;

const MACOS_DATA_VOLUME: &str = "/System/Volumes/Data";

fn script_for(kind: HostKind) -> String {
    match kind {
        HostKind::Linux => format!("{SECTION_FN}{SCRIPT_BASE}"),
        HostKind::Proxmox => format!("{SECTION_FN}{SCRIPT_BASE}{SCRIPT_PVE}"),
        HostKind::Macos => format!("{SECTION_FN}{SCRIPT_MACOS}"),
    }
}

pub(crate) fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 255
        && !alias.starts_with('-')
        && alias.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn command_for(target: &Target, timeout: Duration) -> anyhow::Result<Command> {
    match target {
        Target::Local => {
            let mut cmd = Command::new("sh");
            cmd.arg("-s");
            Ok(cmd)
        }
        Target::Ssh { alias, config } => ssh_command(alias, config.as_deref(), timeout, "sh -s"),
    }
}

/// Non-interactive ssh to a validated alias with forwarding off and host keys checked.
/// `config` is re-checked on every call, so a file swapped after startup is refused.
pub(crate) fn ssh_command(
    alias: &str,
    config: Option<&Path>,
    timeout: Duration,
    remote: &str,
) -> anyhow::Result<Command> {
    if !valid_alias(alias) {
        bail!("invalid ssh alias");
    }
    let connect = format!("ConnectTimeout={}", timeout.as_secs().clamp(1, 10));
    let mut cmd = Command::new("ssh");
    if let Some(config) = config {
        // The error names the path; collector errors reach the API, so keep it generic.
        if trusted_ssh_config(config).is_err() {
            bail!("ssh config rejected");
        }
        cmd.arg("-F").arg(config);
    }
    // Command-line options win over the config file, so it cannot relax these.
    cmd.args(["-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", connect.as_str()]);
    for o in ["ClearAllForwardings=yes", "ForwardAgent=no", "ForwardX11=no", "LogLevel=ERROR"] {
        cmd.args(["-o", o]);
    }
    cmd.args(["--", alias, remote]);
    Ok(cmd)
}

/// An SSH config can run commands (`ProxyCommand`, `Match exec`), so it must be an
/// absolute, symlink-free, single-link regular file owned by this user with mode
/// 0?00, under directories that only root or this user can change.
pub fn trusted_ssh_config(path: &Path) -> anyhow::Result<()> {
    let meta = crate::advice::owner_only(path)?.metadata()?;
    ensure!(meta.nlink() == 1, "{} must not be hard-linked", path.display());
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    for dir in path.ancestors().skip(1) {
        let m = std::fs::symlink_metadata(dir)?;
        let shared_writable = m.mode() & 0o022 != 0;
        // A root-owned sticky directory (like /tmp) lets no one else rename our entries.
        let sticky_root = m.uid() == 0 && m.mode() & 0o1000 != 0;
        ensure!(
            m.is_dir() && (m.uid() == 0 || m.uid() == euid) && (!shared_writable || sticky_root),
            "{} must sit in directories only root or this user can write",
            path.display()
        );
    }
    Ok(())
}

pub(crate) struct RunOutput {
    pub stderr: String,
    pub stdout: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub truncated: bool,
    kex_reset: bool,
}

pub(crate) fn ssh_count(hosts: &[HostSpec]) -> usize {
    hosts.iter().filter(|h| matches!(h.target, Target::Ssh { .. })).count()
}

// Different aliases can pass through the same jump host. Space connection starts only:
// a slow probe must never hold up the next one. Queueing and retries spend the same budget.
const SSH_SPACING: Duration = Duration::from_millis(350);

/// Latest ssh connection start reserved in this process, shared by collection rounds and power operations.
static LAST_SSH_START: Mutex<Option<Instant>> = Mutex::new(None);

/// Reserves a connection start no earlier than `earliest` and at least `spacing` after the
/// previous start anywhere in this process.
fn reserve_ssh_start(earliest: Instant, spacing: Duration, deadline: Instant) -> anyhow::Result<Instant> {
    let mut last = LAST_SSH_START.lock().unwrap_or_else(|e| e.into_inner());
    let start = last.map_or(earliest, |l| earliest.max(l + spacing)).max(Instant::now());
    ensure!(start < deadline, "ssh collection timed out");
    *last = Some(start);
    Ok(start)
}

/// Power checks and writes never reserve a future slot. Collectors can claim
/// their next start while these callers sleep, even during a preview flood.
pub(crate) fn wait_for_ssh_slot(timeout: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let start = {
            let mut last = LAST_SSH_START.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let start = last.map_or(now, |t| t + SSH_SPACING).max(now);
            ensure!(start < deadline, "power ssh slot timed out");
            if start == now {
                *last = Some(now);
                return Ok(());
            }
            start
        };
        thread::sleep(start.saturating_duration_since(Instant::now()));
    }
}

pub(crate) struct SshRound {
    pub timeout: Duration,
    deadline: Instant,
    next: Mutex<Instant>,
    spacing: Duration,
    power: bool,
}

impl SshRound {
    pub fn new(timeout: Duration, sources: usize) -> Self {
        let start = Instant::now();
        // Leave at least half the budget for collection even with a large fleet or short timeout.
        let spacing = SSH_SPACING.min(timeout / 2 / sources.saturating_sub(1).max(1) as u32);
        Self { timeout, deadline: start + timeout, next: Mutex::new(start), spacing, power: false }
    }

    pub fn power(timeout: Duration) -> Self {
        Self { power: true, ..Self::new(timeout, 1) }
    }

    pub fn run(
        &self,
        input: &[u8],
        command: impl Fn(Duration) -> anyhow::Result<Command>,
    ) -> anyhow::Result<RunOutput> {
        let attempt = || -> anyhow::Result<RunOutput> {
            let remaining = || self.deadline.checked_duration_since(Instant::now()).context("ssh collection timed out");
            let mut cmd = if self.power {
                let cmd = command(remaining()?)?;
                wait_for_ssh_slot(remaining()?)?;
                cmd
            } else {
                let start = {
                    let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
                    let start = reserve_ssh_start((*next).max(Instant::now()), self.spacing, self.deadline)?;
                    *next = start + self.spacing;
                    start
                };
                thread::sleep(start.saturating_duration_since(Instant::now()));
                command(remaining()?)?
            };
            cmd.stderr(Stdio::piped());
            run_until(cmd, input, self.deadline)
        };
        let out = attempt()?;
        if out.kex_reset
            && out.exit_code == Some(255)
            && out.stdout.is_empty()
            && Instant::now() + SSH_SPACING < self.deadline
        {
            thread::sleep(SSH_SPACING);
            return attempt();
        }
        Ok(out)
    }
}

fn run_script(target: &Target, script: &str, round: &SshRound) -> anyhow::Result<RunOutput> {
    match target {
        Target::Local => run_bounded(command_for(target, round.timeout)?, script.as_bytes(), round.timeout),
        Target::Ssh { .. } => round.run(script.as_bytes(), |timeout| command_for(target, timeout)),
    }
}

/// Only recognize a dropped connection during OpenSSH identification. A failed jump login,
/// host-key check or config can also end in a disconnect, so reject any other diagnostic.
fn kex_reset(text: &str) -> bool {
    let mut reset = false;
    for line in text.lines() {
        match line {
            "kex_exchange_identification: read: Connection reset by peer"
            | "kex_exchange_identification: Connection closed by remote host" => reset = true,
            _ if line.starts_with("Connection reset by ") || line.starts_with("Connection closed by ") => {}
            _ => return false,
        }
    }
    reset
}

/// Runs a local command once, discarding stderr.
pub(crate) fn run_bounded(mut cmd: Command, input: &[u8], timeout: Duration) -> anyhow::Result<RunOutput> {
    cmd.stderr(Stdio::null());
    run_until(cmd, input, Instant::now() + timeout)
}

/// One attempt only. Bound diagnostics as well as stdout, and never log either stream.
pub(crate) fn run_power(mut cmd: Command, timeout: Duration) -> anyhow::Result<RunOutput> {
    cmd.stderr(Stdio::piped());
    run_until(cmd, b"", Instant::now() + timeout)
}

/// Run in a separate process group. Bound stdin, stdout, stderr and child exit by one deadline.
fn run_until(mut cmd: Command, input: &[u8], deadline: Instant) -> anyhow::Result<RunOutput> {
    cmd.env("LC_ALL", "C").stdin(Stdio::piped()).stdout(Stdio::piped()).process_group(0);
    let mut child = cmd.spawn().with_context(|| format!("spawn {}", cmd.get_program().to_string_lossy()))?;
    let stderr_rx = child.stderr.take().map(|mut stderr| {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if stderr.by_ref().take(4097).read_to_end(&mut bytes).is_ok() && bytes.len() <= 4096 {
                let _ = tx.send(bytes);
            } else {
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            }
        });
        rx
    });

    let mut stdout = child.stdout.take().context("collector stdout")?;
    let buf = Arc::new(Mutex::new(Vec::new()));
    let (done_tx, done_rx) = mpsc::channel();
    let reader_buf = Arc::clone(&buf);
    thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        let mut truncated = false;
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let mut out = reader_buf.lock().unwrap_or_else(|e| e.into_inner());
                    let room = MAX_OUTPUT_BYTES - out.len();
                    if n > room {
                        out.extend_from_slice(&chunk[..room]);
                        truncated = true;
                        break;
                    }
                    out.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = done_tx.send(truncated);
    });

    // A transport that dies early closes stdin; its exit code tells the story.
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_owned();
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }

    let done = done_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    let truncated = matches!(done, Ok(true));
    let mut timed_out = done.is_err();
    let exit_code = loop {
        if timed_out || truncated {
            kill_group(&child);
            let _ = child.wait();
            break None;
        }
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        let left = deadline.saturating_duration_since(Instant::now());
        timed_out = left.is_zero();
        thread::sleep(left.min(Duration::from_millis(10)));
    };
    let stderr = stderr_rx.and_then(|rx| rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok());
    let stderr = String::from_utf8(stderr.unwrap_or_default()).unwrap_or_default();
    let kex_reset = exit_code == Some(255) && kex_reset(&stderr);
    let bytes = std::mem::take(&mut *buf.lock().unwrap_or_else(|e| e.into_inner()));
    Ok(RunOutput {
        stderr,
        stdout: String::from_utf8_lossy(&bytes).into_owned(),
        exit_code,
        kex_reset,
        timed_out,
        truncated,
    })
}

fn kill_group(child: &Child) {
    // The child leads its own process group, so this also stops `sleep`,
    // `pvesh` and friends. Called only before the child is reaped.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
}

// ---------------------------------------------------------------------------
// Sections

#[derive(Debug, PartialEq)]
pub(crate) enum SectionError {
    Missing,
    Incomplete,
    Exit(i32),
}

impl fmt::Display for SectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("missing"),
            Self::Incomplete => f.write_str("incomplete"),
            Self::Exit(124) => f.write_str("timed out"),
            Self::Exit(127) => f.write_str("command not found"),
            Self::Exit(code) => write!(f, "exit {code}"),
        }
    }
}

struct Section {
    body: String,
    /// None when the end marker never arrived.
    rc: Option<i32>,
}

pub(crate) struct Sections(HashMap<String, Section>);

impl Sections {
    pub(crate) fn parse(out: &str) -> Self {
        let mut map = HashMap::new();
        let mut cur: Option<(String, String)> = None;
        for line in out.lines() {
            if let Some(name) = line.strip_prefix("@@begin ") {
                if let Some((n, body)) = cur.take() {
                    map.insert(n, Section { body, rc: None });
                }
                cur = Some((name.trim().to_string(), String::new()));
            } else if let Some(rest) = line.strip_prefix("@@end ") {
                let mut parts = rest.split_whitespace();
                let name = parts.next();
                let rc = parts.next().and_then(|s| s.parse().ok()).unwrap_or(-1);
                if let Some((n, body)) = cur.take() {
                    let rc = (name == Some(n.as_str())).then_some(rc);
                    map.insert(n, Section { body, rc });
                }
            } else if let Some((_, body)) = cur.as_mut() {
                body.push_str(line);
                body.push('\n');
            }
        }
        if let Some((n, body)) = cur {
            map.insert(n, Section { body, rc: None });
        }
        Self(map)
    }

    pub(crate) fn get(&self, name: &str) -> Result<&str, SectionError> {
        match self.0.get(name) {
            None => Err(SectionError::Missing),
            Some(Section { rc: None, .. }) => Err(SectionError::Incomplete),
            Some(Section { rc: Some(0), body }) => Ok(body.as_str()),
            Some(Section { rc: Some(code), .. }) => Err(SectionError::Exit(*code)),
        }
    }

    fn raw(&self, name: &str) -> Option<&Section> {
        self.0.get(name)
    }
}

struct Ctx<'a> {
    sections: &'a Sections,
    errors: Vec<CollectError>,
    /// Missing sections are expected after a transport failure.
    quiet_missing: bool,
}

impl<'a> Ctx<'a> {
    fn need(&mut self, name: &str) -> Option<&'a str> {
        match self.sections.get(name) {
            Ok(body) => Some(body),
            Err(SectionError::Missing) if self.quiet_missing => None,
            Err(e) => {
                self.errors.push(CollectError::new(name, e));
                None
            }
        }
    }

    fn unparseable(&mut self, name: &str) {
        self.errors.push(CollectError::new(name, "unparseable"));
    }
}

fn fill_report(report: &mut HostReport, out: &str, quiet_missing: bool, node_lists: &[GuestKind]) {
    let sections = Sections::parse(out);
    let first = if report.kind == HostKind::Macos { "ncpu" } else { "stat1" };
    report.reachable = sections.raw(first).is_some();
    let mut cx = Ctx { sections: &sections, errors: Vec::new(), quiet_missing };
    match report.kind {
        HostKind::Linux | HostKind::Proxmox => fill_linux(report, &mut cx, node_lists),
        HostKind::Macos => fill_macos(report, &mut cx),
    }
    report.errors.append(&mut cx.errors);
}

fn fill_linux(report: &mut HostReport, cx: &mut Ctx<'_>, node_lists: &[GuestKind]) {
    let sections = cx.sections;
    let cores = cx.need("ncpu").and_then(|b| b.trim().parse().ok());
    if let (Some(a), Some(b)) = (cx.need("stat1"), cx.need("stat2")) {
        match (parse_cpu_line(a), parse_cpu_line(b)) {
            (Some(a), Some(b)) => report.cpu = cpu_usage(&a, &b, cores),
            _ => cx.unparseable("cpu"),
        }
    }
    if let Some(body) = cx.need("meminfo") {
        report.memory = parse_meminfo(body);
        if report.memory.is_none() {
            cx.unparseable("meminfo");
        }
    }
    if let Some(body) = cx.need("loadavg") {
        report.load = parse_loadavg(body);
        if report.load.is_none() {
            cx.unparseable("loadavg");
        }
    }
    if let Some(body) = cx.need("uptime") {
        report.uptime_secs = parse_uptime(body);
    }
    let psi = |name: &str| sections.get(name).ok().and_then(parse_psi);
    let pressure = Pressure { cpu: psi("psi_cpu"), memory: psi("psi_memory"), io: psi("psi_io") };
    if pressure.cpu.is_some() || pressure.memory.is_some() || pressure.io.is_some() {
        report.pressure = Some(pressure);
    }

    let mut have_pve_storage = false;
    if report.kind == HostKind::Proxmox {
        let node = cx.need("pve_node").map(str::trim).filter(|n| !n.is_empty());
        if let Some(body) = cx.need("pve_resources") {
            match parse_pve_resources(body, &report.host, node) {
                Ok((guests, storage)) => {
                    report.guests = guests;
                    report.storage = storage;
                    have_pve_storage = true;
                }
                Err(_) => cx.unparseable("pve_resources"),
            }
        }
        // A new poll of the cluster cache can still predate a completed power
        // action. Query each configured guest kind once in the same SSH round.
        for &kind in node_lists {
            let section = if kind == GuestKind::Vm { "pve_qemu" } else { "pve_lxc" };
            let rows = cx.need(section).and_then(|body| match node_states(body) {
                Ok(rows) => Some(rows),
                Err(_) => {
                    cx.unparseable(section);
                    None
                }
            });
            for guest in report.guests.iter_mut().filter(|g| g.kind == kind) {
                let state = match rows.as_ref().map(|rows| rows.get(&guest.vmid)) {
                    Some(Some((name, status, locked))) if *name == guest.name => {
                        guest.locked |= *locked;
                        *status
                    }
                    Some(None) => GuestStatus::Missing,
                    _ => GuestStatus::Unknown,
                };
                if guest.status != state {
                    guest.status = state;
                    guest.cpu_pct = None;
                    guest.mem_used_bytes = None;
                    guest.disk_used_bytes = None;
                    guest.uptime_secs = None;
                }
            }
        }
        if let Some(body) = cx.need("pve_tasks") {
            match parse_vzdump_tasks(body) {
                Ok(health) => report.backups = Some(health),
                Err(_) => cx.unparseable("pve_tasks"),
            }
        }
        if let Some(body) = cx.need("pve_unprotected") {
            match parse_unprotected(body) {
                Ok(vmids) => {
                    if let Some(b) = report.backups.as_mut() {
                        b.not_in_native_job_vmids = Some(vmids);
                    }
                }
                Err(_) => cx.unparseable("pve_unprotected"),
            }
        }
    }

    if !have_pve_storage {
        // df exits non-zero when one mount is unreadable but still lists the rest.
        match sections.raw("df") {
            Some(Section { body, rc }) => {
                report.storage = parse_df(body);
                if *rc != Some(0) {
                    let e = rc.map_or(SectionError::Incomplete, SectionError::Exit);
                    cx.errors.push(CollectError::new("df", e));
                }
            }
            None if !cx.quiet_missing => cx.errors.push(CollectError::new("df", SectionError::Missing)),
            None => {}
        }
    }
}

fn fill_macos(report: &mut HostReport, cx: &mut Ctx<'_>) {
    let cores = cx.need("ncpu").and_then(|b| b.trim().parse().ok());
    if let Some(body) = cx.need("cpu") {
        report.cpu = parse_iostat_cpu(body, cores);
        if report.cpu.is_none() {
            cx.unparseable("cpu");
        }
    }
    let total = cx.need("memsize").map(|b| b.trim().parse::<u64>().ok().filter(|t| *t > 0));
    if total == Some(None) {
        cx.unparseable("memsize");
    }
    if let (Some(Some(total)), Some(body)) = (total, cx.need("vm_stat")) {
        let swap = cx.need("swap").and_then(parse_swapusage);
        report.memory = parse_vm_stat(body, total, swap);
        if report.memory.is_none() {
            cx.unparseable("vm_stat");
        }
    }
    if let Some(body) = cx.need("loadavg") {
        report.load = parse_sysctl_loadavg(body);
        if report.load.is_none() {
            cx.unparseable("loadavg");
        }
    }
    if let (Some(boot), Some(now)) = (cx.need("boottime"), cx.need("now")) {
        let now = now.trim().parse::<u64>().ok();
        report.uptime_secs = parse_boottime(boot).zip(now).and_then(|(b, n)| n.checked_sub(b));
        if report.uptime_secs.is_none() {
            cx.unparseable("boottime");
        }
    }
    if let Some(body) = cx.need("data_volume") {
        match parse_data_volume(body) {
            Some(pool) => report.storage.push(pool),
            None => cx.unparseable("data_volume"),
        }
    }
}

// ---------------------------------------------------------------------------
// /proc and df parsers

#[derive(Debug, Clone, Copy, PartialEq)]
struct CpuTimes {
    total: u64,
    idle: u64,
    iowait: u64,
    steal: u64,
}

fn parse_cpu_line(body: &str) -> Option<CpuTimes> {
    let line = body.lines().find(|l| l.starts_with("cpu "))?;
    let v: Vec<u64> = line.split_whitespace().skip(1).map(|f| f.parse().ok()).collect::<Option<_>>()?;
    if v.len() < 4 {
        return None;
    }
    let at = |i: usize| v.get(i).copied().unwrap_or(0);
    // user nice system idle iowait irq softirq steal; guest time is already in user.
    let total = (0..8).map(at).sum();
    Some(CpuTimes { total, idle: at(3), iowait: at(4), steal: at(7) })
}

fn cpu_usage(a: &CpuTimes, b: &CpuTimes, cores: Option<u32>) -> Option<CpuUsage> {
    let total = b.total.checked_sub(a.total).filter(|t| *t > 0)? as f64;
    let d = |x: u64, y: u64| y.saturating_sub(x) as f64;
    let idle = d(a.idle, b.idle) + d(a.iowait, b.iowait);
    Some(CpuUsage {
        cores,
        busy_pct: round2(((total - idle) / total * 100.0).clamp(0.0, 100.0)),
        iowait_pct: Some(round2(d(a.iowait, b.iowait) / total * 100.0)),
        steal_pct: Some(round2(d(a.steal, b.steal) / total * 100.0)),
    })
}

fn parse_meminfo(body: &str) -> Option<Memory> {
    let mut kb = HashMap::new();
    for line in body.lines() {
        if let Some((key, rest)) = line.split_once(':')
            && let Some(v) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok())
        {
            kb.insert(key.trim(), v * 1024);
        }
    }
    let total = *kb.get("MemTotal")?;
    let available = match kb.get("MemAvailable") {
        Some(v) => *v,
        None => kb.get("MemFree")? + kb.get("Buffers").unwrap_or(&0) + kb.get("Cached").unwrap_or(&0),
    }
    .min(total);
    let swap_total = kb.get("SwapTotal").copied();
    let swap_used = match (swap_total, kb.get("SwapFree")) {
        (Some(t), Some(f)) => Some(t.saturating_sub(*f)),
        _ => None,
    };
    Some(Memory {
        total_bytes: total,
        available_bytes: available,
        used_bytes: total - available,
        swap_total_bytes: swap_total,
        swap_used_bytes: swap_used,
    })
}

fn parse_loadavg(body: &str) -> Option<LoadAvg> {
    let f: Vec<&str> = body.split_whitespace().collect();
    let (runnable, tasks) = match f.get(3).and_then(|s| s.split_once('/')) {
        Some((r, t)) => (r.parse().ok(), t.parse().ok()),
        None => (None, None),
    };
    Some(LoadAvg {
        one: f.first()?.parse().ok()?,
        five: f.get(1)?.parse().ok()?,
        fifteen: f.get(2)?.parse().ok()?,
        runnable,
        tasks,
    })
}

fn parse_uptime(body: &str) -> Option<u64> {
    body.split_whitespace().next()?.parse::<f64>().ok().map(|s| s as u64)
}

fn parse_psi(body: &str) -> Option<PsiResource> {
    let avgs = |kind: &str| -> Option<(f64, f64)> {
        let line = body.lines().find(|l| l.starts_with(kind))?;
        let field = |key: &str| {
            line.split_whitespace().find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=')?.parse::<f64>().ok())
        };
        Some((field("avg10")?, field("avg60")?))
    };
    let (some10, some60) = avgs("some ")?;
    let full = avgs("full ");
    Some(PsiResource {
        some_avg10: some10,
        some_avg60: some60,
        full_avg10: full.map(|f| f.0),
        full_avg60: full.map(|f| f.1),
    })
}

/// Linux df reports filesystem types. Proxmox plugins can have the same
/// names, but describe managed pools (the shared flag is a separate concern).
pub(crate) fn is_network_share(host: HostKind, kind: &str) -> bool {
    const NETWORK_FS: &[&str] = &[
        "cifs",
        "smb3",
        "smbfs",
        "nfs",
        "nfs4",
        "sshfs",
        "fuse.sshfs",
        "davfs",
        "davfs2",
        "fuse.davfs",
        "ceph",
        "cephfs",
        "glusterfs",
        "fuse.glusterfs",
        "fuse.rclone",
        "fuse.s3fs",
    ];
    host == HostKind::Linux && NETWORK_FS.iter().any(|fs| kind.eq_ignore_ascii_case(fs))
}

/// A running AppImage serves its read-only squashfs through FUSE at
/// `$TMPDIR/.mount_*` with the image name as subtype. It always reads 100% used.
pub(crate) fn is_appimage_mount(kind: &str, mount: &str) -> bool {
    kind.starts_with("fuse.")
        && !is_network_share(HostKind::Linux, kind)
        && mount.rsplit('/').next().is_some_and(|m| m.starts_with(".mount_"))
}

/// Parses `df -P -k -T`, one entry per source device.
fn parse_df(body: &str) -> Vec<StoragePool> {
    let mut seen = Vec::new();
    let mut pools = Vec::new();
    for line in body.lines().skip_while(|l| !l.starts_with("Filesystem")).skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 7 {
            continue;
        }
        let mount = f[6..].join(" ");
        if is_appimage_mount(f[1], &mount) {
            continue;
        }
        let kb = |i: usize| f[i].parse::<u64>().ok().map(|v| v * 1024);
        let (Some(total), used, avail) = (kb(2), kb(3), kb(4)) else { continue };
        if total == 0 || seen.contains(&f[0]) {
            continue;
        }
        seen.push(f[0]);
        pools.push(StoragePool {
            name: clip(&mount, MAX_NAME_CHARS),
            kind: clip(f[1], MAX_NAME_CHARS),
            status: StorageStatus::Available,
            shared: false,
            total_bytes: Some(total),
            used_bytes: used,
            available_bytes: avail,
        });
    }
    pools.sort_by(|a, b| a.name.cmp(&b.name));
    pools
}

// ---------------------------------------------------------------------------
// macOS parsers

/// `iostat -C -c 2`: idle share from the last row. The first row averages since
/// boot, so a single row is no sample.
fn parse_iostat_cpu(body: &str, cores: Option<u32>) -> Option<CpuUsage> {
    let mut rows = body.lines().map(|l| l.split_whitespace().collect::<Vec<_>>());
    let col = rows.by_ref().find_map(|f| f.iter().position(|t| *t == "id"))?;
    let idle: Vec<f64> = rows.filter_map(|f| f.get(col)?.parse().ok()).collect();
    let idle = *idle.get(1..)?.last()?;
    (0.0..=100.0).contains(&idle).then(|| CpuUsage {
        cores,
        busy_pct: round2(100.0 - idle),
        iowait_pct: None,
        steal_pct: None,
    })
}

/// Used memory as Activity Monitor counts it: app memory (anonymous minus
/// purgeable), wired and compressed. File-backed cache counts as available.
/// Page counts use the page size vm_stat reports, 16 KiB on Apple Silicon.
fn parse_vm_stat(body: &str, total: u64, swap: Option<(u64, u64)>) -> Option<Memory> {
    let page: u64 = body
        .lines()
        .find_map(|l| l.split_once("page size of ")?.1.split_whitespace().next()?.parse().ok())
        .filter(|p| *p > 0)?;
    let pages = |key: &str| -> Option<u64> {
        body.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.trim().trim_end_matches('.').parse().ok())
    };
    let app = pages("Anonymous pages")?.saturating_sub(pages("Pages purgeable")?);
    let used_pages = app + pages("Pages wired down")? + pages("Pages occupied by compressor")?;
    let used = used_pages.checked_mul(page)?.min(total);
    Some(Memory {
        total_bytes: total,
        available_bytes: total - used,
        used_bytes: used,
        swap_total_bytes: swap.map(|s| s.0),
        swap_used_bytes: swap.map(|s| s.1),
    })
}

/// `vm.swapusage`: `total = 2048.00M  used = 1156.19M  free = 891.81M  (encrypted)`.
fn parse_swapusage(body: &str) -> Option<(u64, u64)> {
    let f: Vec<&str> = body.split_whitespace().collect();
    let field = |key: &str| {
        let i = f.windows(2).position(|w| w[0] == key && w[1] == "=")?;
        size_with_unit(f.get(i + 2)?)
    };
    Some((field("total")?, field("used")?))
}

fn size_with_unit(s: &str) -> Option<u64> {
    let (num, shift) = match s.chars().last()? {
        'K' => (&s[..s.len() - 1], 10),
        'M' => (&s[..s.len() - 1], 20),
        'G' => (&s[..s.len() - 1], 30),
        'T' => (&s[..s.len() - 1], 40),
        c if c.is_ascii_digit() => (s, 0),
        _ => return None,
    };
    let v: f64 = num.parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| (v * (1u64 << shift) as f64) as u64)
}

/// `vm.loadavg`: `{ 2.78 2.65 2.63 }`.
fn parse_sysctl_loadavg(body: &str) -> Option<LoadAvg> {
    let v: Vec<f64> =
        body.split_whitespace().filter(|t| !matches!(*t, "{" | "}")).map(|t| t.parse().ok()).collect::<Option<_>>()?;
    let [one, five, fifteen] = v[..] else { return None };
    Some(LoadAvg { one, five, fifteen, runnable: None, tasks: None })
}

/// `kern.boottime`: `{ sec = 1797155592, usec = 899414 } <date>`.
fn parse_boottime(body: &str) -> Option<u64> {
    let rest = body.split_once("sec = ")?.1;
    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok().filter(|s| *s > 0)
}

/// `total used available` in KiB for the data volume. APFS volumes share their
/// container's space, so used is everything the container holds, the system
/// volume and snapshots included, and used plus available is the disk.
fn parse_data_volume(body: &str) -> Option<StoragePool> {
    let kb: Vec<u64> =
        body.split_whitespace().map(|t| t.parse::<u64>().ok()?.checked_mul(1024)).collect::<Option<_>>()?;
    let [total, _, avail] = kb[..] else { return None };
    (total > 0 && avail <= total).then(|| StoragePool {
        name: MACOS_DATA_VOLUME.to_string(),
        kind: "apfs".to_string(),
        status: StorageStatus::Available,
        shared: false,
        total_bytes: Some(total),
        used_bytes: Some(total - avail),
        available_bytes: Some(avail),
    })
}

// ---------------------------------------------------------------------------
// pvesh parsers

fn json_array(body: &str) -> anyhow::Result<Vec<Value>> {
    match serde_json::from_str(body.trim())? {
        Value::Array(items) => Ok(items),
        _ => bail!("expected a JSON array"),
    }
}

fn num_u64(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn num_f64(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn text(v: Option<&Value>) -> Option<&str> {
    v?.as_str()
}

type NodeStates = HashMap<u32, (Option<String>, GuestStatus, bool)>;

fn node_states(body: &str) -> anyhow::Result<NodeStates> {
    let mut states = HashMap::new();
    for row in json_array(body)? {
        let id = num_u64(row.get("vmid")).filter(|id| (100..=999_999_999).contains(id)).context("invalid vmid")?;
        let name = text(row.get("name")).map(|n| clip(n, MAX_NAME_CHARS));
        let locked = row.get("lock").is_some_and(|lock| !lock.is_null());
        ensure!(states.insert(id as u32, (name, pve_status(&row), locked)).is_none(), "duplicate vmid");
    }
    Ok(states)
}

fn pve_status(it: &Value) -> GuestStatus {
    match text(it.get("status")) {
        Some("running") => GuestStatus::Running,
        Some("stopped") => GuestStatus::Stopped,
        Some("paused" | "suspended") => GuestStatus::Paused,
        _ => GuestStatus::Unknown,
    }
}

fn parse_pve_resources(body: &str, host: &str, node: Option<&str>) -> anyhow::Result<(Vec<Guest>, Vec<StoragePool>)> {
    let mut guests = Vec::new();
    let mut storage = Vec::new();
    for it in json_array(body)? {
        let item_node = text(it.get("node"));
        if let (Some(have), Some(want)) = (item_node, node)
            && have != want
        {
            continue;
        }
        match text(it.get("type")) {
            Some(t @ ("qemu" | "lxc")) => {
                let Some(vmid) = num_u64(it.get("vmid")).and_then(|v| u32::try_from(v).ok()) else { continue };
                let kind = if t == "qemu" { GuestKind::Vm } else { GuestKind::Container };
                let status = pve_status(&it);
                let running = status == GuestStatus::Running;
                let positive = |v: Option<u64>| v.filter(|n| *n > 0);
                guests.push(Guest {
                    traffic: traffic::Traffic::read(&it),
                    id: format!("{host}/{vmid}"),
                    vmid,
                    kind,
                    name: text(it.get("name")).map(|n| clip(n, MAX_NAME_CHARS)),
                    node: item_node.map(|n| clip(n, MAX_NAME_CHARS)),
                    status,
                    template: num_u64(it.get("template")) == Some(1),
                    locked: it.get("lock").is_some_and(|lock| !lock.is_null()),
                    cpu_pct: num_f64(it.get("cpu")).filter(|_| running).map(|c| round2(c * 100.0)),
                    cpus: num_f64(it.get("maxcpu")),
                    mem_used_bytes: num_u64(it.get("mem")).filter(|_| running),
                    mem_total_bytes: positive(num_u64(it.get("maxmem"))),
                    disk_used_bytes: num_u64(it.get("disk")).filter(|_| kind == GuestKind::Container && running),
                    disk_total_bytes: positive(num_u64(it.get("maxdisk"))),
                    uptime_secs: num_u64(it.get("uptime")).filter(|_| running),
                });
            }
            Some("storage") => {
                let Some(name) = text(it.get("storage")) else { continue };
                let status = match text(it.get("status")) {
                    Some("available") => StorageStatus::Available,
                    Some("unknown") | None => StorageStatus::Unknown,
                    Some(_) => StorageStatus::Unavailable,
                };
                let total = num_u64(it.get("maxdisk")).filter(|t| *t > 0);
                let used = num_u64(it.get("disk")).filter(|_| total.is_some());
                storage.push(StoragePool {
                    name: clip(name, MAX_NAME_CHARS),
                    kind: clip(text(it.get("plugintype")).unwrap_or("unknown"), MAX_NAME_CHARS),
                    status,
                    shared: num_u64(it.get("shared")) == Some(1),
                    total_bytes: total,
                    used_bytes: used,
                    available_bytes: total.zip(used).map(|(t, u)| t.saturating_sub(u)),
                });
            }
            _ => {}
        }
    }
    guests.sort_by_key(|g| g.vmid);
    storage.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((guests, storage))
}

fn parse_vzdump_tasks(body: &str) -> anyhow::Result<BackupHealth> {
    let mut h = BackupHealth::default();
    for task in json_array(body)? {
        if text(task.get("type")).is_some_and(|t| t != "vzdump") {
            continue;
        }
        h.tasks_seen += 1;
        let at = num_u64(task.get("endtime")).or_else(|| num_u64(task.get("starttime")));
        match text(task.get("status")) {
            None => h.running += 1,
            Some(s) if s == "OK" || s.starts_with("WARNINGS") => {
                if s == "OK" {
                    h.ok += 1;
                } else {
                    h.warnings += 1;
                }
                h.last_success_at = h.last_success_at.max(at);
            }
            Some(s) => {
                h.failed += 1;
                if h.last_failure.as_ref().is_none_or(|f| at > f.at) {
                    h.last_failure = Some(BackupFailure {
                        at,
                        vmid: text(task.get("id")).and_then(|id| id.trim().parse().ok()),
                        status: clip(s, MAX_MESSAGE_CHARS),
                    });
                }
            }
        }
    }
    Ok(h)
}

fn parse_unprotected(body: &str) -> anyhow::Result<Vec<u32>> {
    let mut vmids: Vec<u32> =
        json_array(body)?.iter().filter_map(|g| num_u64(g.get("vmid")).and_then(|v| u32::try_from(v).ok())).collect();
    vmids.sort_unstable();
    vmids.dedup();
    Ok(vmids)
}

// ---------------------------------------------------------------------------
// Helpers

fn clip(s: &str, max_chars: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max_chars).collect()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub(crate) fn unix_micros() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn spec(kind: HostKind) -> HostSpec {
        HostSpec { id: "h1".into(), kind, target: Target::Local }
    }

    fn section(name: &str, body: &str, rc: i32) -> String {
        format!("@@begin {name}\n{body}\n\n@@end {name} {rc}\n")
    }

    const MEMINFO: &str = "MemTotal:       16000000 kB\nMemFree:         1000000 kB\nMemAvailable:    6000000 kB\nSwapTotal:       2000000 kB\nSwapFree:        1500000 kB\n";

    #[test]
    fn cpu_usage_from_two_samples() {
        let a = parse_cpu_line("cpu  100 0 100 700 50 0 0 50 0 0\ncpu0 1 2 3 4").unwrap();
        let b = parse_cpu_line("cpu  200 0 200 1300 100 0 0 100 0 0").unwrap();
        let u = cpu_usage(&a, &b, Some(4)).unwrap();
        // delta total 900: idle 600 + iowait 50, steal 50.
        assert_eq!(u.busy_pct, 27.78);
        assert_eq!(u.iowait_pct, Some(5.56));
        assert_eq!(u.steal_pct, Some(5.56));
        assert_eq!(u.cores, Some(4));
        assert!(cpu_usage(&b, &b, None).is_none());
        assert!(parse_cpu_line("cpu  x y z").is_none());
    }

    #[test]
    fn meminfo_with_and_without_memavailable() {
        let m = parse_meminfo(MEMINFO).unwrap();
        assert_eq!(m.total_bytes, 16_000_000 * 1024);
        assert_eq!(m.used_bytes, 10_000_000 * 1024);
        assert_eq!(m.swap_used_bytes, Some(500_000 * 1024));
        let old = parse_meminfo("MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 50 kB\nCached: 250 kB\n").unwrap();
        assert_eq!(old.available_bytes, 400 * 1024);
        assert_eq!(old.swap_total_bytes, None);
        assert!(parse_meminfo("MemFree: 1 kB").is_none());
    }

    #[test]
    fn loadavg_uptime_and_psi() {
        let l = parse_loadavg("0.52 0.58 1.10 3/1234 5678\n").unwrap();
        assert_eq!((l.one, l.fifteen, l.runnable, l.tasks), (0.52, 1.10, Some(3), Some(1234)));
        assert_eq!(parse_uptime("12345.67 99.0"), Some(12345));
        let cpu = parse_psi("some avg10=1.50 avg60=0.75 avg300=0.10 total=1\n").unwrap();
        assert_eq!((cpu.some_avg10, cpu.full_avg10), (1.5, None));
        let io = parse_psi(
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=2.00 avg60=1.00 avg300=0.00 total=0\n",
        )
        .unwrap();
        assert_eq!(io.full_avg60, Some(1.0));
        assert!(parse_psi("").is_none());
    }

    #[test]
    fn df_dedupes_and_keeps_spaced_mounts() {
        let body = "Filesystem Type 1024-blocks Used Available Capacity Mounted on\n\
/dev/sda1 ext4 1000 400 600 40% /\n\
/dev/sda1 ext4 1000 400 600 40% /var/bind\n\
/dev/sdb1 xfs 2000 1000 1000 50% /mnt/my disk\n\
proc proc 0 0 0 - /proc\n";
        let pools = parse_df(body);
        assert_eq!(pools.len(), 2);
        assert_eq!(pools[0].name, "/");
        assert_eq!(pools[1].name, "/mnt/my disk");
        assert_eq!(pools[1].kind, "xfs");
        assert_eq!(pools[1].available_bytes, Some(1000 * 1024));
    }

    #[test]
    fn df_skips_appimage_mounts_and_keeps_network_mounts() {
        let body = "Filesystem Type 1024-blocks Used Available Capacity Mounted on\n\
/dev/sda1 ext4 1000 840 160 84% /\n\
Example.AppImage fuse.Example.AppImage 1000 1000 0 100% /tmp/.mount_Example123\n\
tool fuse.tool 1000 1000 0 100% /run/user/1000/.mount_toolXYZ\n\
//192.0.2.30/share cifs 1000 880 120 88% /mnt/share\n\
user@example.org:/files fuse.sshfs 1000 900 100 90% /mnt/.mount_files\n\
/dev/sdb1 ext4 1000 1000 0 100% /mnt/.mount_not_fuse\n";
        let names: Vec<_> = parse_df(body).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["/", "/mnt/.mount_files", "/mnt/.mount_not_fuse", "/mnt/share"]);
    }

    const RESOURCES: &str = r#"[
 {"id":"node/pve","type":"node","node":"pve","status":"online"},
 {"id":"qemu/101","type":"qemu","vmid":101,"name":"vm","node":"pve","status":"running","cpu":0.25,"maxcpu":4,"mem":1024,"maxmem":4096,"disk":0,"maxdisk":32000,"uptime":60,"template":0},
 {"id":"lxc/100","type":"lxc","vmid":"100","name":"ct","node":"pve","status":"stopped","cpu":0,"maxcpu":2,"mem":0,"maxmem":512,"disk":10,"maxdisk":8000,"uptime":0},
 {"id":"lxc/200","type":"lxc","vmid":200,"node":"other","status":"running"},
 {"id":"qemu/300","type":"qemu","vmid":300,"node":"pve","status":"weird"},
 {"id":"storage/pve/local","type":"storage","storage":"local","node":"pve","status":"available","plugintype":"dir","shared":0,"disk":100,"maxdisk":1000},
 {"id":"storage/pve/nas","type":"storage","storage":"nas","node":"pve","status":"unknown","plugintype":"nfs","shared":1,"disk":0,"maxdisk":0},
 {"id":"storage/other/local","type":"storage","storage":"local","node":"other","status":"available"}
]"#;

    #[test]
    fn either_proxmox_list_can_report_a_guest_lock() {
        let mut report = HostReport::empty(&spec(HostKind::Proxmox));
        for (cluster, local, expected) in [(true, false, true), (false, true, true), (false, false, false)] {
            let list = |locked: bool| {
                let mut g = serde_json::json!({"type":"lxc","vmid":100,"name":"lab","status":"running","node":"pve"});
                if locked {
                    g["lock"] = "backup".into();
                }
                serde_json::json!([g]).to_string()
            };
            let out = section("pve_node", "pve", 0)
                + &section("pve_resources", &list(cluster), 0)
                + &section("pve_lxc", &list(local), 0);
            fill_report(&mut report, &out, true, &[GuestKind::Container]);
            assert_eq!(report.guests[0].locked, expected);
        }
    }

    #[test]
    fn newer_fleet_poll_uses_the_node_when_cluster_power_lags() {
        let snapshots: Value = serde_json::from_str(include_str!("power/tests/ct100.json")).unwrap();
        for (n, status) in [("4", GuestStatus::Stopped), ("8", GuestStatus::Running)] {
            let mut report = HostReport::empty(&spec(HostKind::Proxmox));
            let data = &snapshots[n];
            let out = section("pve_node", "hvx3", 0)
                + &section("pve_resources", &serde_json::json!([data["cluster"]]).to_string(), 0)
                + &section("pve_lxc", &serde_json::json!([data["local"]]).to_string(), 0);
            fill_report(&mut report, &out, true, &[GuestKind::Container]);
            assert_eq!(report.guests[0].status, status);
            let no_guest = out.replace(&serde_json::json!([data["local"]]).to_string(), "[]");
            fill_report(&mut report, &no_guest, true, &[GuestKind::Container]);
            assert_eq!(report.guests[0].status, GuestStatus::Missing);
            let no_reply = out.replace("@@end pve_lxc 0", "@@end pve_lxc 124");
            fill_report(&mut report, &no_reply, true, &[GuestKind::Container]);
            assert_eq!(report.guests[0].status, GuestStatus::Unknown);
        }
    }

    #[test]
    fn pve_resources_scoped_to_node() {
        let (guests, storage) = parse_pve_resources(RESOURCES, "h1", Some("pve")).unwrap();
        assert_eq!(guests.iter().map(|g| g.vmid).collect::<Vec<_>>(), [100, 101, 300]);
        let ct = &guests[0];
        assert_eq!((ct.id.as_str(), ct.kind, ct.status), ("h1/100", GuestKind::Container, GuestStatus::Stopped));
        assert_eq!((ct.mem_used_bytes, ct.disk_used_bytes, ct.mem_total_bytes), (None, None, Some(512)));
        let vm = &guests[1];
        assert_eq!((vm.cpu_pct, vm.mem_used_bytes, vm.disk_used_bytes), (Some(25.0), Some(1024), None));
        assert_eq!(guests[2].status, GuestStatus::Unknown);
        assert_eq!(storage.len(), 2);
        assert_eq!((storage[0].name.as_str(), storage[0].available_bytes), ("local", Some(900)));
        assert_eq!(
            (storage[1].status, storage[1].shared, storage[1].total_bytes),
            (StorageStatus::Unknown, true, None)
        );
        assert!(parse_pve_resources("{}", "h1", None).is_err());
    }

    #[test]
    fn vzdump_task_summary() {
        let body = r#"[
 {"type":"vzdump","id":"","status":"OK","starttime":100,"endtime":200},
 {"type":"vzdump","id":"101","status":"job errors","starttime":300,"endtime":350},
 {"type":"vzdump","id":"102","status":"WARNINGS: 1","starttime":400,"endtime":500},
 {"type":"vzdump","id":"","starttime":600},
 {"type":"qmstart","status":"OK","endtime":900}
]"#;
        let h = parse_vzdump_tasks(body).unwrap();
        assert_eq!((h.tasks_seen, h.ok, h.warnings, h.failed, h.running), (4, 1, 1, 1, 1));
        assert_eq!(h.last_success_at, Some(500));
        let f = h.last_failure.unwrap();
        assert_eq!((f.at, f.vmid, f.status.as_str()), (Some(350), Some(101), "job errors"));
        assert_eq!(parse_unprotected(r#"[{"vmid":5},{"vmid":"3"},{"vmid":5}]"#).unwrap(), [3, 5]);
    }

    #[test]
    fn sections_track_exit_and_truncation() {
        let out = format!("{}{}@@begin c\npartial", section("a", "x", 0), section("b", "", 124));
        let s = Sections::parse(&out);
        assert_eq!(s.get("a").unwrap().trim(), "x");
        assert_eq!(s.get("b"), Err(SectionError::Exit(124)));
        assert_eq!(s.get("c"), Err(SectionError::Incomplete));
        assert_eq!(s.get("d"), Err(SectionError::Missing));
    }

    #[test]
    fn linux_report_with_partial_failures() {
        let out = [
            section("stat1", "cpu  100 0 100 700 0 0 0 0 0 0", 0),
            section("stat2", "cpu  200 0 200 1300 0 0 0 0 0 0", 0),
            section("ncpu", "8", 0),
            section("meminfo", MEMINFO, 0),
            section("loadavg", "garbage", 0),
            section("uptime", "50.0 10.0", 0),
            section("psi_cpu", "", 1),
            section(
                "df",
                "Filesystem Type 1024-blocks Used Available Capacity Mounted on\n/dev/a ext4 10 5 5 50% /",
                1,
            ),
        ]
        .concat();
        let mut r = HostReport::empty(&spec(HostKind::Linux));
        fill_report(&mut r, &out, false, &[]);
        assert!(r.reachable);
        assert_eq!(r.cpu.as_ref().unwrap().busy_pct, 25.0);
        assert_eq!(r.cpu.as_ref().unwrap().cores, Some(8));
        assert!(r.memory.is_some() && r.load.is_none() && r.pressure.is_none());
        assert_eq!(r.uptime_secs, Some(50));
        assert_eq!(r.storage.len(), 1);
        let errs: Vec<_> = r.errors.iter().map(|e| format!("{}: {}", e.section, e.message)).collect();
        assert_eq!(errs, ["loadavg: unparseable", "df: exit 1"]);
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["kind"], "linux");
        assert!(json["backups"].is_null());
    }

    #[test]
    fn proxmox_report_and_quiet_after_transport_failure() {
        let out = [
            section("pve_node", "pve", 0),
            section("pve_resources", RESOURCES, 0),
            section("pve_tasks", r#"[{"type":"vzdump","status":"OK","endtime":10}]"#, 0),
            section("pve_unprotected", r#"[{"vmid":101}]"#, 0),
        ]
        .concat();
        let mut r = HostReport::empty(&spec(HostKind::Proxmox));
        fill_report(&mut r, &out, true, &[]);
        assert!(!r.reachable);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.guests.len(), 3);
        assert_eq!(r.storage.len(), 2);
        let b = r.backups.unwrap();
        assert_eq!((b.ok, b.not_in_native_job_vmids), (1, Some(vec![101])));

        let mut r = HostReport::empty(&spec(HostKind::Proxmox));
        fill_report(&mut r, &section("pve_resources", "", 127), false, &[]);
        assert!(r.errors.iter().any(|e| e.section == "pve_resources" && e.message == "command not found"));
        assert!(r.errors.iter().any(|e| e.section == "stat1" && e.message == "missing"));
    }

    #[test]
    fn review_expired_ssh_attempt_consumes_no_slot() {
        let round = SshRound::new(Duration::ZERO, 1);
        let before = *round.next.lock().unwrap();
        assert!(round.run(b"", |_| panic!("expired round must not launch ssh")).is_err());
        assert_eq!(*round.next.lock().unwrap(), before);
    }

    #[test]
    fn failed_power_probes_cannot_queue_ahead_of_the_collector() {
        for _ in 0..100 {
            let round = SshRound::power(Duration::from_millis(1));
            assert!(round.run(b"", |_| anyhow::bail!("invalid power target")).is_err());
        }
        let collector = SshRound::new(Duration::from_secs(10), 1);
        let out = collector.run(b"", |_| Ok(Command::new("true"))).unwrap();
        assert_eq!(out.exit_code, Some(0));
    }

    /// A quota read or refresh is its own one-source round; it must still queue behind a
    /// collector round's starts rather than land between them.
    #[test]
    fn concurrent_rounds_keep_ssh_spacing_between_them() {
        let starts = Mutex::new(Vec::new());
        let collector = SshRound::new(Duration::from_secs(10), 3);
        let one_off = SshRound::new(Duration::from_secs(10), 1);
        thread::scope(|s| {
            for round in [&collector, &one_off, &collector, &one_off, &collector] {
                let starts = &starts;
                s.spawn(move || {
                    let out = round.run(b"", |_| {
                        starts.lock().unwrap().push(Instant::now());
                        Ok(Command::new("true"))
                    });
                    assert_eq!(out.unwrap().exit_code, Some(0));
                });
            }
        });
        let mut t = starts.into_inner().unwrap();
        t.sort();
        let gaps: Vec<_> = t.windows(2).map(|w| (w[1] - w[0]).as_millis()).collect();
        assert!(gaps.len() == 4 && gaps.iter().all(|g| *g >= 300), "{gaps:?}");
    }

    #[test]
    fn ssh_retry_requires_an_isolated_handshake_reset_and_stops_after_one_retry() {
        let reset = "kex_exchange_identification: Connection closed by remote host";
        for (diagnostic, stdout, code, expected) in [
            ("Permission denied (publickey).\n", "", 255, 1),
            ("Host key verification failed.\n", "", 255, 1),
            ("Bad configuration option\n", "", 255, 1),
            ("", "partial", 255, 1),
            ("", "", 1, 1),
            ("", "", 255, 2),
        ] {
            let calls = std::cell::Cell::new(0);
            let round = SshRound::new(Duration::from_secs(3), 1);
            let out = round
                .run(b"", |_| {
                    calls.set(calls.get() + 1);
                    let mut cmd = Command::new("sh");
                    cmd.arg("-c").arg(format!(
                        "printf '%s' '{stdout}'; printf '%s' '{diagnostic}' >&2; echo '{reset}' >&2; exit {code}"
                    ));
                    Ok(cmd)
                })
                .unwrap();
            assert_eq!(calls.get(), expected, "{diagnostic} {stdout} {code}");
            assert_eq!(out.exit_code, Some(code));
            assert_eq!(out.stdout, stdout);
        }
    }

    #[test]
    fn collector_deadline_covers_blocked_stdin_and_early_stdout_close() {
        for script in ["exec sleep 5", "exec 1>&-; exec sleep 5"] {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            let started = Instant::now();
            let out = run_bounded(cmd, &vec![0; 1024 * 1024], Duration::from_millis(100)).unwrap();
            assert!(out.timed_out);
            assert!(started.elapsed() < Duration::from_secs(1));
        }
    }

    #[test]
    fn ssh_alias_validation() {
        assert!(valid_alias("hvx-1.lan"));
        for bad in ["", "-oProxyCommand=x", "a b", "a;b", "u@h", "$(x)"] {
            assert!(!valid_alias(bad), "{bad}");
        }
        let t = Target::Ssh { alias: "-oProxyCommand=x".into(), config: None };
        assert!(command_for(&t, DEFAULT_TIMEOUT).is_err());
    }

    #[test]
    fn ssh_config_is_private_and_passed_first() {
        let dir = std::env::temp_dir().join(format!("superlab-fleet-ssh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let conf = dir.join("ssh.conf");
        std::fs::write(&conf, "Host a\n").unwrap();
        let target = Target::Ssh { alias: "a".into(), config: Some(conf.clone()) };

        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = command_for(&target, DEFAULT_TIMEOUT).unwrap_err().to_string();
        assert!(err == "ssh config rejected", "{err}");
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600)).unwrap();

        let cmd = command_for(&target, DEFAULT_TIMEOUT).unwrap();
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..2], ["-F".to_string(), conf.display().to_string()]);
        assert_eq!(args[args.len() - 3..], ["--", "a", "sh -s"]);
        assert!(!serde_json::to_string(&target).unwrap().contains("ssh.conf"));

        let link = dir.join("link.conf");
        std::os::unix::fs::symlink(&conf, &link).unwrap();
        assert!(trusted_ssh_config(&link).is_err());
        let hard = dir.join("hard.conf");
        std::fs::hard_link(&conf, &hard).unwrap();
        assert!(trusted_ssh_config(&conf).is_err());
        std::fs::remove_file(&hard).unwrap();
        assert!(trusted_ssh_config(&conf).is_ok());
        assert!(trusted_ssh_config(Path::new("ssh.conf")).is_err());

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(trusted_ssh_config(&conf).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn spec_json_shape() {
        let s: HostSpec =
            serde_json::from_str(r#"{"id":"pve","kind":"proxmox","target":{"type":"ssh","alias":"pve"}}"#).unwrap();
        assert_eq!(s.target, Target::Ssh { alias: "pve".into(), config: None });
        assert!(script_for(HostKind::Proxmox).contains("pvesh get /cluster/resources"));
        assert!(!script_for(HostKind::Linux).contains("pvesh"));
        let mac = script_for(HostKind::Macos);
        assert!(mac.starts_with("s() {") && mac.contains("vm_stat") && !mac.contains("/proc"));
    }

    const VM_STAT: &str = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
Pages purgeable:                                4598.\n\
Pages wired down:                             176553.\n\
Anonymous pages:                              219349.\n\
Pages occupied by compressor:                 380050.\n";

    fn macos_output(iostat: &str) -> String {
        [
            section("ncpu", "8", 0),
            section("memsize", "17179869184", 0),
            section("vm_stat", VM_STAT, 0),
            section("swap", "total = 2048.00M  used = 1156.19M  free = 891.81M  (encrypted)", 0),
            section("loadavg", "{ 2.78 2.65 2.63 }", 0),
            section("boottime", "{ sec = 1797155592, usec = 899414 } Mon Dec  7 10:33:12 2026", 0),
            section("now", "1797189303", 0),
            section("cpu", iostat, 0),
            section("data_volume", "239362496 196610160 16126204", 0),
        ]
        .concat()
    }

    #[test]
    fn macos_report() {
        let iostat = "      cpu    load average\n us sy id   1m   5m   15m\n 15  7 79  2.78 2.65 2.63\n 14  6 80  2.78 2.65 2.63";
        let mut r = HostReport::empty(&spec(HostKind::Macos));
        fill_report(&mut r, &macos_output(iostat), false, &[]);
        assert!(r.reachable);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let cpu = r.cpu.as_ref().unwrap();
        assert_eq!((cpu.busy_pct, cpu.cores, cpu.iowait_pct, cpu.steal_pct), (20.0, Some(8), None, None));
        let m = r.memory.as_ref().unwrap();
        let used = (219_349 - 4_598 + 176_553 + 380_050) * 16_384;
        assert_eq!((m.total_bytes, m.used_bytes, m.available_bytes), (17_179_869_184, used, 17_179_869_184 - used));
        assert_eq!(m.swap_total_bytes, Some(2048 << 20));
        assert_eq!(m.swap_used_bytes, Some((1156.19 * (1u64 << 20) as f64) as u64));
        let l = r.load.as_ref().unwrap();
        assert_eq!((l.one, l.fifteen, l.tasks), (2.78, 2.63, None));
        assert_eq!(r.uptime_secs, Some(1_797_189_303 - 1_797_155_592));
        let disk = &r.storage[0];
        assert_eq!((disk.name.as_str(), disk.kind.as_str()), ("/System/Volumes/Data", "apfs"));
        assert_eq!(disk.used_bytes, Some((239_362_496 - 16_126_204) * 1024));
        assert_eq!(disk.available_bytes, Some(16_126_204 * 1024));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["kind"], "macos");
        assert!(json["cpu"]["iowait_pct"].is_null() && json["pressure"].is_null());
    }

    #[test]
    fn macos_rejects_partial_samples() {
        let since_boot = "      cpu    load average\n us sy id   1m   5m   15m\n 15  7 79  2.78 2.65 2.63";
        let mut r = HostReport::empty(&spec(HostKind::Macos));
        fill_report(&mut r, &macos_output(since_boot), false, &[]);
        assert!(r.cpu.is_none());
        assert!(parse_vm_stat("Pages wired down: 1.\n", 100, None).is_none());
        assert!(parse_data_volume("100 50 200").is_none());
        assert!(parse_sysctl_loadavg("{ 1.0 2.0 }").is_none());
        let errs: Vec<_> = r.errors.iter().map(|e| format!("{}: {}", e.section, e.message)).collect();
        assert_eq!(errs, ["cpu: unparseable"]);

        let mut r = HostReport::empty(&spec(HostKind::Macos));
        fill_report(&mut r, "", true, &[]);
        assert!(!r.reachable && r.errors.is_empty() && r.storage.is_empty());
    }
}
