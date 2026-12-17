//! Ops: Forge build jobs and host maintenance behind the authenticated API and the CLI.
//!
//! Everything is off unless a local, trusted JSON config is named by `SUPERLAB_OPS_CONFIG`
//! (or `--ops-config` for the CLI). HTTP callers pick repos, recipes and plans by name or
//! hash only; paths and commands come from that file. Hosts default to the protected role,
//! which never changes the system.
//!
//! With `offload` set, this host keeps no job queue: every submit, list, status and cancel,
//! over HTTP or the CLI, goes to the designated worker over ssh. Submits stream a tracked-file
//! snapshot to its `jobs receive`; the rest use its opt-in `jobs rpc`, which answers from its
//! own queue only. Every remote token is allow-listed, and worker output reaches callers only
//! as parsed, redacted job metadata.
//!
//! An opt-in pool probes only configured workers and reserves each part in a hub
//! routing database before dispatch. A static socket can check the web manifest
//! without any command execution on a protected host.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::extract::{Path as UrlPath, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::forge::{
    self, Forge, ForgeConfig, JobRequest, JobState, JobStatus, OffloadTarget, Origin, Role, Submitted, TrustedRepo,
};
use crate::maintenance::{
    self, Apt, CleanPolicy, CleanPreview, HostGuard, RollbackPoint, UpdatePolicy, UpdatePreview, Worker,
};
use crate::{ApiError, AppState};

pub(crate) mod builds;
mod diagnostics;
use diagnostics::redact;
mod pool;
pub(crate) mod receipts;
mod static_check;
use pool::{Batch, Pool, WorkerConfig, WorkerOption};

pub const CONFIG_ENV: &str = "SUPERLAB_OPS_CONFIG";
const SAFE_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const PROBE_OUTPUT_BYTES: u64 = 4096;
const MAX_CACHED_PLANS: usize = 32;
const WEB_ACTOR: &str = "web-admin";
const REMOTE_REPLY_BYTES: u64 = 1 << 20;
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const SUBMIT_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_ERROR_CHARS: usize = 256;

// ---------------------------------------------------------------------------
// Config

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    forge: Option<JobsConfig>,
    maintenance: Option<MaintConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobsConfig {
    config: ForgeConfig,
    /// Checkout of each trusted repo on this host, the source of web and CLI snapshots.
    #[serde(default)]
    repo_dirs: BTreeMap<String, PathBuf>,
    /// Designated worker queue. When set, all job operations go there.
    offload: Option<OffloadTarget>,
    /// Fixed argv of the worker's `ops jobs rpc`. Required with `offload`.
    rpc_argv: Option<Vec<String>>,
    /// Answer `jobs rpc` from a hub. Only for a worker without `offload`.
    #[serde(default)]
    serve_rpc: bool,
    /// Upper bound for one `jobs work` run. Required.
    max_work_jobs: usize,
    /// Allow job submit and cancel over HTTP. Listing works without it.
    #[serde(default)]
    web_submit: bool,
    /// Fleet host id shown as the job worker. Defaults to the trusted worker or ssh host.
    worker_host: Option<String>,
    #[serde(default)]
    workers: Vec<WorkerConfig>,
    /// Approved independent recipes, in addition to the repo's own allow-list.
    #[serde(default)]
    batch_recipes: Vec<String>,
    /// Explicit subset of trusted repos and recipes available to MCP sessions.
    #[serde(default)]
    mcp_repos: Vec<TrustedRepo>,
    /// Operator opt-in on workers whose fixed recipes produce shareable build diagnostics.
    #[serde(default)]
    share_diagnostics: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintConfig {
    #[serde(default)]
    role: Role,
    state_dir: PathBuf,
    clean: Option<CleanPolicy>,
    update: Option<UpdateConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateConfig {
    policy: UpdatePolicy,
    /// Fixed argv that prints `{"id","created_at","verified"}` for a fresh external backup.
    rollback_probe: Vec<String>,
    /// Fixed argv; exit 0 means the host is healthy.
    health_probe: Vec<String>,
    probe_timeout_secs: u64,
}

struct Source<'a> {
    deadline: Option<i64>,
    origin: Origin,
    commit: Option<&'a str>,
    expected_snapshot: Option<&'a str>,
}
impl From<Origin> for Source<'_> {
    fn from(origin: Origin) -> Self {
        Self { origin, commit: None, expected_snapshot: None, deadline: None }
    }
}

struct Jobs {
    timeouts: BTreeMap<String, u64>,
    purposes: BTreeMap<String, Option<String>>,
    mcp_repos: Vec<TrustedRepo>,
    queue: Queue,
    repos: Vec<TrustedRepo>,
    repo_dirs: BTreeMap<String, PathBuf>,
    serve_rpc: bool,
    web_submit: bool,
    max_work_jobs: usize,
    max_snapshot_bytes: u64,
    /// Public label of the host that runs jobs.
    worker: String,
}

/// Choices offered to web callers: with `web_submit`, repos with a checkout here and their recipes.
#[derive(Serialize)]
struct JobOptions {
    repos: Vec<TrustedRepo>,
    worker: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    workers: Vec<WorkerOption>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    batch_recipes: Vec<String>,
}

struct JobListing {
    jobs: Vec<JobStatus>,
    legacy_unavailable: bool,
}

enum Queue {
    Local(Box<Forge>),
    Remote(Remote),
    Pool(Box<Pool>),
}

/// The designated worker's queue, reached over ssh.
struct Remote {
    ssh_host: String,
    receive_argv: Vec<String>,
    rpc_argv: Vec<String>,
}

/// Fixed metadata reply of `jobs rpc`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Jobs(Vec<JobStatus>),
    Capacity(forge::Capacity),
    Lookup(BTreeMap<String, JobStatus>),
    Job(JobStatus),
    NotFound,
    NotActive,
}

pub struct Ops {
    jobs: Option<Jobs>,
    maint: Option<MaintConfig>,
    plans: Mutex<HashMap<String, Plan>>,
}

enum Plan {
    Clean(CleanPreview),
    Update(UpdatePreview),
}

impl Plan {
    fn expires_at(&self) -> u64 {
        match self {
            Plan::Clean(p) => p.expires_at,
            Plan::Update(p) => p.expires_at,
        }
    }
}

impl Ops {
    pub(crate) fn start_expiry(ops: &Arc<Ops>) {
        if !ops.jobs.as_ref().is_some_and(|j| !matches!(j.queue, Queue::Remote(_))) {
            return;
        }
        let weak = Arc::downgrade(ops);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(ops) = weak.upgrade() else { break };
                let result = tokio::task::spawn_blocking(move || match &ops.jobs.as_ref().unwrap().queue {
                    Queue::Local(f) => f.settle(),
                    Queue::Pool(p) => p.settle(),
                    Queue::Remote(_) => Ok(()),
                })
                .await;
                if !matches!(result, Ok(Ok(()))) {
                    tracing::warn!("Forge expiration sweep unavailable");
                }
            }
        });
    }

    /// Loads the config named by `SUPERLAB_OPS_CONFIG`; `None` when unset.
    pub fn from_env() -> Result<Option<Arc<Self>>> {
        match std::env::var_os(CONFIG_ENV) {
            Some(path) => Ok(Some(Arc::new(Self::load(Path::new(&path))?))),
            None => Ok(None),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let meta = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        ensure!(meta.is_file(), "{} is not a file", path.display());
        ensure!(
            (meta.uid() == euid || meta.uid() == 0) && meta.mode() & 0o022 == 0,
            "{} must be owned by this user or root and not group/world writable",
            path.display()
        );
        let file: FileConfig =
            serde_json::from_slice(&fs::read(path)?).with_context(|| format!("parse {}", path.display()))?;
        let jobs = file.forge.map(open_jobs).transpose()?;
        if let Some(m) = &file.maintenance {
            ensure!(m.state_dir.is_absolute(), "maintenance state_dir must be absolute");
            if let Some(u) = &m.update {
                ensure!(u.probe_timeout_secs > 0 && u.probe_timeout_secs <= 600, "probe_timeout_secs must be 1..=600");
                for argv in [&u.rollback_probe, &u.health_probe] {
                    ensure!(argv.first().is_some_and(|p| p.starts_with('/')), "probe argv[0] must be an absolute path");
                }
            }
        }
        Ok(Self { jobs, maint: file.maintenance, plans: Mutex::new(HashMap::new()) })
    }

    /// Existing durable databases on this host: the local job queue and maintenance state.
    pub fn durable_dbs(&self) -> Vec<PathBuf> {
        let forge = self.jobs.as_ref().and_then(|j| match &j.queue {
            Queue::Local(f) => Some(f.db_path()),
            Queue::Remote(_) => None,
            Queue::Pool(p) => Some(p.path.clone()),
        });
        let maint = self.maint.as_ref().map(|m| m.state_dir.join("maintenance.db"));
        [forge, maint].into_iter().flatten().filter(|p| p.is_file()).collect()
    }

    /// Jobs of the configured queue, newest first, without output. Blocking.
    pub fn list_jobs(&self, state: Option<JobState>, limit: u32) -> Result<Vec<JobStatus>, ApiError> {
        let listing = self.jobs()?.list(state, limit)?;
        if listing.legacy_unavailable {
            tracing::warn!("legacy Forge history unavailable");
        }
        Ok(listing.jobs.into_iter().map(redact).collect())
    }

    /// Power checks need the named worker's whole queue, including legacy and pooled jobs.
    /// The hub's best-effort history can be partial and reconciles routes on read.
    pub(crate) fn worker_active_jobs(&self, worker: &str) -> Result<Vec<JobStatus>, ApiError> {
        const LIMIT: u32 = 100;
        let jobs = self.jobs()?;
        let (host, remote) = match &jobs.queue {
            Queue::Pool(pool) => pool.power_worker(worker)?,
            _ if jobs.worker != worker => return Err(ApiError::not_found("unknown Forge worker")),
            Queue::Remote(r) => (worker, r),
            Queue::Local(f) => {
                return checked_active_jobs(
                    worker,
                    f.list(Some(JobState::Queued), LIMIT)?,
                    f.list(Some(JobState::Running), LIMIT)?,
                    f.capacity(false)?,
                );
            }
        };
        // Query queued first so a job starting between reads cannot slip past both.
        crate::fleet::wait_for_ssh_slot(pool::PROBE)?;
        let queued = remote.list(Some(JobState::Queued), LIMIT, pool::PROBE)?;
        crate::fleet::wait_for_ssh_slot(pool::PROBE)?;
        let running = remote.list(Some(JobState::Running), LIMIT, pool::PROBE)?;
        crate::fleet::wait_for_ssh_slot(pool::PROBE)?;
        let Reply::Capacity(cap) = remote.call(&remote.rpc_argv, &["capacity"], &[], vec![], pool::PROBE)? else {
            return Err(bad_reply("capacity"));
        };
        checked_active_jobs(host, queued, running, cap)
    }

    fn jobs(&self) -> Result<&Jobs, ApiError> {
        self.jobs.as_ref().ok_or_else(|| ApiError::not_found("jobs are not configured"))
    }

    fn maint(&self) -> Result<&MaintConfig, ApiError> {
        self.maint.as_ref().ok_or_else(|| ApiError::not_found("maintenance is not configured"))
    }

    fn cache_plan(&self, plan: Plan, id: String) {
        let now = maintenance::unix_now();
        let mut plans = self.plans.lock().unwrap_or_else(|p| p.into_inner());
        plans.retain(|_, p| p.expires_at() > now);
        if plans.len() >= MAX_CACHED_PLANS {
            let oldest = plans.iter().min_by_key(|(_, p)| p.expires_at()).map(|(k, _)| k.clone());
            oldest.map(|k| plans.remove(&k));
        }
        plans.insert(id, plan);
    }

    /// Removes the plan so each cached plan is applied at most once.
    fn take_plan(&self, id: &str) -> Option<Plan> {
        self.plans.lock().unwrap_or_else(|p| p.into_inner()).remove(id)
    }
}

fn open_jobs(c: JobsConfig) -> Result<Jobs> {
    ensure!(c.max_work_jobs > 0, "forge max_work_jobs must be positive");
    c.config.validate()?;
    for (name, dir) in &c.repo_dirs {
        ensure!(c.config.repos.iter().any(|r| &r.name == name), "repo_dirs: {name} is not a trusted repo");
        ensure!(dir.is_absolute(), "repo_dirs: {name} must be an absolute path");
    }
    if let Some(id) = &c.worker_host {
        ensure!(
            crate::fleet::valid_alias(id) && id.len() <= 64,
            "forge worker_host must be 1-64 chars of [A-Za-z0-9._-]"
        );
    }
    for r in &c.mcp_repos {
        ensure!(
            c.repo_dirs.contains_key(&r.name)
                && !r.recipes.is_empty()
                && c.config
                    .repos
                    .iter()
                    .any(|allowed| allowed.name == r.name && r.recipes.iter().all(|n| allowed.recipes.contains(n))),
            "mcp_repos requires configured checkouts and allowed recipes"
        );
    }
    let purposes = c
        .config
        .recipes
        .iter()
        .filter(|r| c.mcp_repos.iter().any(|repo| repo.recipes.contains(&r.name)))
        .map(|r| (r.name.clone(), r.purpose.as_deref().map(diagnostics::purpose)))
        .collect();
    let timeouts = c.config.recipes.iter().map(|r| (r.name.clone(), r.timeout_ms)).collect();
    let max_snapshot_bytes = c.config.max_snapshot_bytes;
    let repos = c.config.repos.clone();
    ensure!(c.batch_recipes.is_empty() || !c.workers.is_empty(), "batch recipes require a pool");
    let (queue, derived) = match (c.offload, c.rpc_argv) {
        (None, None) if !c.workers.is_empty() => {
            ensure!(!c.serve_rpc && c.worker_host.is_none(), "pool hubs cannot serve RPC or set worker_host");
            (Queue::Pool(Box::new(Pool::open(c.workers, c.config, c.batch_recipes)?)), "auto".into())
        }
        (None, None) => {
            let worker = c.config.trusted_worker.clone().unwrap_or_else(|| "local".into());
            let mut f = Forge::open(c.config)?;
            f.share_diagnostics = c.share_diagnostics;
            (Queue::Local(Box::new(f)), worker)
        }
        (Some(t), Some(rpc_argv)) if c.workers.is_empty() => {
            ensure!(!c.serve_rpc, "serve_rpc is for workers; a host with offload never serves its queue");
            let r = Remote { ssh_host: t.ssh_host, receive_argv: t.remote_argv, rpc_argv };
            r.command(&r.receive_argv, &[], &[])?;
            r.command(&r.rpc_argv, &[], &[])?;
            let worker = r.ssh_host.rsplit('@').next().unwrap_or_default().to_owned();
            (Queue::Remote(r), worker)
        }
        _ => bail!("forge offload and rpc_argv must be set together"),
    };
    let worker = c.worker_host.unwrap_or(derived);
    Ok(Jobs {
        timeouts,
        purposes,
        mcp_repos: c.mcp_repos,
        queue,
        repos,
        repo_dirs: c.repo_dirs,
        serve_rpc: c.serve_rpc,
        web_submit: c.web_submit,
        max_work_jobs: c.max_work_jobs,
        max_snapshot_bytes,
        worker,
    })
}

impl Jobs {
    fn repo_dir(&self, repo: &str) -> Result<&Path> {
        self.repo_dirs
            .get(repo)
            .map(PathBuf::as_path)
            .with_context(|| format!("repo {repo} has no checkout on this host"))
    }

    fn options(&self) -> JobOptions {
        let offered = |r: &&TrustedRepo| self.web_submit && self.repo_dirs.contains_key(&r.name);
        let repos: Vec<_> = self.repos.iter().filter(offered).cloned().collect();
        let (workers, batch_recipes) = match &self.queue {
            Queue::Pool(p) if self.web_submit => (p.options(&repos), p.batch_recipes.clone()),
            _ => (vec![], vec![]),
        };
        JobOptions { repos, worker: self.worker.clone(), workers, batch_recipes }
    }

    fn web(&self) -> Result<&Self, ApiError> {
        if self.web_submit { Ok(self) } else { Err(ApiError::forbidden("web job submission is not enabled")) }
    }

    /// The queue on this host; refused when jobs belong to the designated worker.
    fn local(&self) -> Result<&Forge> {
        match &self.queue {
            Queue::Local(f) => Ok(f),
            Queue::Remote(_) | Queue::Pool(_) => bail!("this host forwards jobs to the designated worker queue"),
        }
    }

    /// Snapshots the server-configured checkout and queues the job.
    fn submit(
        &self,
        repo: &str,
        recipe: &str,
        key: &str,
        origin: Origin,
        worker: Option<&str>,
    ) -> Result<Submitted, ApiError> {
        self.submit_from(repo, recipe, key, origin.into(), worker)
    }

    fn snapshot(&self, repo: &str, source: &Source) -> Result<Vec<u8>, ApiError> {
        let dir = self.repo_dir(repo).map_err(|_| ApiError::bad_request("repository unavailable"))?;
        let snap = match source.commit {
            Some(hash) => forge::commit::pack_commit(dir, hash, self.max_snapshot_bytes),
            None => forge::pack_tracked(dir, self.max_snapshot_bytes),
        }
        .map_err(|e| match e.downcast_ref::<forge::commit::Refusal>() {
            Some(reason) => ApiError::bad_request(format!("snapshot refused: {reason}")),
            None => hidden("snapshot")(e),
        })?;
        if source.expected_snapshot.is_some_and(|sha| sha != hex(&Sha256::digest(&snap))) {
            return Err(ApiError::new(StatusCode::CONFLICT, "Checkout changed. Queue a new build."));
        }
        Ok(snap)
    }

    fn submit_from(
        &self,
        repo: &str,
        recipe: &str,
        key: &str,
        source: Source,
        worker: Option<&str>,
    ) -> Result<Submitted, ApiError> {
        if let Queue::Pool(p) = &self.queue {
            let mut batch = p.submit(self, repo, &[recipe.to_owned()], key, source, worker)?;
            return Ok(Submitted { job: batch.parts.remove(0), duplicate: batch.duplicate });
        }
        if worker.is_some_and(|id| id != self.worker && id != "auto") {
            return Err(ApiError::bad_request("unknown worker"));
        }
        if !self.repos.iter().any(|r| r.name == repo && r.recipes.iter().any(|n| n == recipe)) {
            return Err(ApiError::bad_request("unknown repo or recipe"));
        }
        let snap = self.snapshot(repo, &source)?;
        let origin = source.origin;
        let sha256 = hex(&Sha256::digest(&snap));
        match &self.queue {
            Queue::Pool(_) => unreachable!(),
            Queue::Local(f) => {
                let req = JobRequest {
                    repo: repo.into(),
                    recipe: recipe.into(),
                    snapshot: sha256,
                    idempotency_key: key.into(),
                    origin,
                };
                f.receive_with_budget(&snap[..], &req, false, source.deadline.map(forge::remaining_ms))
                    .map_err(|e| ApiError::bad_request(e.to_string()))
            }
            Queue::Remote(r) => {
                let budget = source
                    .deadline
                    .map(forge::remaining_ms)
                    .unwrap_or_else(|| forge::deadline(origin, 0, self.timeouts[recipe]) as u64)
                    .to_string();
                let flags = [
                    ("--budget-ms", budget.as_str()),
                    ("--repo", repo),
                    ("--recipe", recipe),
                    ("--key", key),
                    ("--sha256", sha256.as_str()),
                    ("--origin", origin.as_str()),
                ];
                let s: Submitted = r.call(&r.receive_argv, &[], &flags, snap, SUBMIT_TIMEOUT)?;
                let j = &s.job;
                if j.id < 1 || j.repo != repo || j.recipe != recipe || j.snapshot != sha256 {
                    return Err(bad_reply("submit"));
                }
                Ok(Submitted { job: redact(s.job), duplicate: s.duplicate })
            }
        }
    }

    fn pool(&self) -> Result<&Pool, ApiError> {
        if let Queue::Pool(p) = &self.queue {
            Ok(p)
        } else {
            Err(ApiError::bad_request("worker pool is not configured"))
        }
    }

    fn batch(&self, body: BatchBody, origin: Origin) -> Result<Batch, ApiError> {
        if !(2..=8).contains(&body.recipes.len()) {
            return Err(ApiError::bad_request("choose 2 to 8 independent recipes"));
        }
        self.pool()?.submit(
            self,
            &body.repo,
            &body.recipes,
            &body.idempotency_key,
            origin.into(),
            body.worker.as_deref(),
        )
    }

    fn list(&self, state: Option<JobState>, limit: u32) -> Result<JobListing, ApiError> {
        let jobs = match &self.queue {
            Queue::Pool(p) => return p.list(state, limit),
            Queue::Local(f) => f.list(state, limit)?,
            Queue::Remote(r) => r.list(state, limit, RPC_TIMEOUT)?,
        };
        Ok(JobListing { jobs, legacy_unavailable: false })
    }

    fn status(&self, id: i64) -> Result<JobStatus, ApiError> {
        let missing = || ApiError::not_found("no such job");
        match &self.queue {
            Queue::Pool(p) => p.job(id, false),
            Queue::Local(f) => f.status(id).map_err(|_| missing()),
            Queue::Remote(_) if id < 1 => Err(missing()),
            Queue::Remote(r) => {
                match r.call(&r.rpc_argv, &["status"], &[("--id", id.to_string().as_str())], Vec::new(), RPC_TIMEOUT)? {
                    Reply::Job(job) if job.id == id => Ok(redact(job)),
                    Reply::NotFound => Err(missing()),
                    _ => Err(bad_reply("status")),
                }
            }
        }
    }

    fn cancel(&self, id: i64) -> Result<JobStatus, ApiError> {
        let inactive = || ApiError::new(StatusCode::CONFLICT, format!("job {id} is not active"));
        match &self.queue {
            Queue::Pool(p) => p.job(id, true),
            Queue::Local(f) => f.cancel(id).map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string())),
            Queue::Remote(_) if id < 1 => Err(inactive()),
            Queue::Remote(r) => {
                match r.call(&r.rpc_argv, &["cancel"], &[("--id", id.to_string().as_str())], Vec::new(), RPC_TIMEOUT)? {
                    Reply::Job(job) if job.id == id => Ok(redact(job)),
                    Reply::NotActive => Err(inactive()),
                    _ => Err(bad_reply("cancel")),
                }
            }
        }
    }
}

/// Worker side of `jobs rpc`: answers from this host's queue only.
fn serve_rpc(f: &Forge, cmd: RpcCommand) -> Result<Reply> {
    Ok(match cmd {
        RpcCommand::Log { id, key } => diagnostics::worker_log(f, id, key)?,
        RpcCommand::LegacyStatus { id } => f.legacy_status(id).map_or(Reply::NotFound, |j| Reply::Job(redact(j))),
        RpcCommand::LegacyCancel { id } => match f.legacy_status(id) {
            Ok(_) => f.cancel(id).map_or(Reply::NotActive, |j| Reply::Job(redact(j))),
            Err(_) => Reply::NotFound,
        },
        RpcCommand::Capacity { legacy_key } => {
            let mut cap = f.capacity(false)?;
            if let Some(key) = legacy_key {
                cap.legacy_job = f.by_key(&key, false)?.map(redact).map(Box::new);
            }
            Reply::Capacity(cap)
        }
        RpcCommand::Lookup { key } => {
            ensure!((1..=128).contains(&key.len()), "invalid lookup size");
            let mut jobs = BTreeMap::new();
            for k in key {
                if let Some(j) = f.by_key(&k, true)? {
                    jobs.insert(k, redact(j));
                }
            }
            Reply::Lookup(jobs)
        }
        RpcCommand::CancelKey { key } => match f.by_key(&key, true)? {
            Some(job) => f.cancel(job.id).map_or(Reply::NotActive, |j| Reply::Job(redact(j))),
            None => Reply::NotFound,
        },
        RpcCommand::History { state, limit } => Reply::Jobs(
            f.history(state.as_deref().map(parse_state).transpose()?, limit, true)?.into_iter().map(redact).collect(),
        ),
        RpcCommand::List { state, limit } => Reply::Jobs(
            f.list(state.as_deref().map(parse_state).transpose()?, limit)?.into_iter().map(redact).collect(),
        ),
        RpcCommand::Status { id } => f.status(id).map_or(Reply::NotFound, |j| Reply::Job(redact(j))),
        RpcCommand::Cancel { id } => f.cancel(id).map_or(Reply::NotActive, |j| Reply::Job(redact(j))),
    })
}

fn checked_active_jobs(
    host: &str,
    queued: Vec<JobStatus>,
    running: Vec<JobStatus>,
    cap: forge::Capacity,
) -> Result<Vec<JobStatus>, ApiError> {
    // Capacity counts both states without a LIMIT. Reject truncation and races between reads.
    if cap.hostname != host
        || cap.sampled_ms <= 0
        || cap.blocked.is_some()
        || cap.active != (queued.len() + running.len()) as u64
    {
        return Err(bad_reply("worker capacity"));
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut jobs = Vec::new();
    for (state, rows) in [(JobState::Queued, queued), (JobState::Running, running)] {
        for job in rows {
            if job.state != state
                || job.id <= 0
                || !ids.insert(job.id)
                || job.worker.is_some()
                || job.dispatch_error.is_some()
            {
                return Err(bad_reply("worker queue"));
            }
            jobs.push(redact(job));
        }
    }
    Ok(jobs)
}

impl Remote {
    fn list(&self, state: Option<JobState>, limit: u32, timeout: Duration) -> Result<Vec<JobStatus>, ApiError> {
        let limit = limit.to_string();
        let mut flags = vec![("--limit", limit.as_str())];
        flags.extend(state.map(|s| ("--state", s.as_str())));
        match self.call(&self.rpc_argv, &["list"], &flags, Vec::new(), timeout)? {
            Reply::Jobs(jobs) => Ok(jobs),
            _ => Err(bad_reply("list")),
        }
    }

    /// ssh with strict host keys, batch mode and all forwarding off. The remote side joins
    /// argv into a shell line, so every token is restricted to shell-inert characters.
    /// Trusted argv may carry flags such as `--ops-config /etc/superlab/ops.json`;
    /// `argv[0]` must be an absolute path.
    fn command(&self, argv: &[String], fixed: &[&str], flags: &[(&str, &str)]) -> Result<Command> {
        ensure!(token(&self.ssh_host, b"@"), "invalid offload ssh host");
        let arg_ok = |a: &String| token(a.trim_start_matches('-'), b"/=");
        ensure!(
            argv.first().is_some_and(|p| p.starts_with('/')) && argv.iter().all(arg_ok),
            "invalid offload remote argv"
        );
        let mut c = Command::new("ssh");
        c.env_clear();
        for k in ["PATH", "HOME", "USER", "SSH_AUTH_SOCK"] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        c.args(["-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=10"])
            .args([
                "-o",
                "ServerAliveInterval=10",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ForwardX11=no",
            ])
            .args(["-o", "ClearAllForwardings=yes"])
            .args(["-o", "PermitLocalCommand=no", "--", self.ssh_host.as_str()])
            .args(argv)
            .args(fixed);
        for (flag, value) in flags {
            ensure!(token(value, b""), "invalid {flag} value");
            c.args([flag, value]);
        }
        Ok(c)
    }

    /// Runs one remote call and parses its stdout. Worker output never reaches errors or logs.
    fn call<T: DeserializeOwned>(
        &self,
        argv: &[String],
        fixed: &[&str],
        flags: &[(&str, &str)],
        input: Vec<u8>,
        timeout: Duration,
    ) -> Result<T, ApiError> {
        let op = fixed.first().copied().unwrap_or("submit");
        let cmd = self.command(argv, fixed, flags).map_err(|e| ApiError::bad_request(e.to_string()))?;
        let out = remote_output(op, run_bounded(cmd, input, REMOTE_REPLY_BYTES, timeout))?;
        serde_json::from_slice(&out).map_err(|_| bad_reply(op))
    }
}

fn remote_output(op: &str, run: Result<Option<(ExitStatus, Vec<u8>)>>) -> Result<Vec<u8>, ApiError> {
    let fail = |status: StatusCode, message: &str| {
        tracing::warn!("remote queue {op}: {message}");
        Err(ApiError::new(status, message))
    };
    match run {
        Err(_) => fail(StatusCode::BAD_GATEWAY, "remote queue could not be started"),
        Ok(None) => fail(StatusCode::GATEWAY_TIMEOUT, "remote queue timed out"),
        Ok(Some((s, _))) if s.code() == Some(255) => fail(StatusCode::SERVICE_UNAVAILABLE, "remote queue unreachable"),
        Ok(Some((s, _))) if !s.success() => fail(StatusCode::BAD_GATEWAY, "remote queue refused the request"),
        Ok(Some((_, out))) if out.len() as u64 > REMOTE_REPLY_BYTES => {
            fail(StatusCode::BAD_GATEWAY, "remote queue reply too large")
        }
        Ok(Some((_, out))) => Ok(out),
    }
}

fn bad_reply(op: &str) -> ApiError {
    tracing::warn!("remote queue {op}: invalid reply");
    ApiError::new(StatusCode::BAD_GATEWAY, "remote queue sent an invalid reply")
}

fn token(s: &str, extra: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b) || extra.contains(&b))
}

fn parse_state(s: &str) -> Result<JobState> {
    serde_json::from_value(serde_json::Value::String(s.into())).map_err(|_| anyhow!("unknown job state {s:?}"))
}

// ---------------------------------------------------------------------------
// Maintenance helpers

fn role_gate(m: &MaintConfig, update: bool) -> Result<(), ApiError> {
    let allowed = match m.role {
        Role::Protected => false,
        Role::Hypervisor => !update,
        Role::Worker => true,
    };
    if allowed { Ok(()) } else { Err(ApiError::forbidden(format!("blocked on a {:?} host", m.role).to_lowercase())) }
}

fn apt_supported() -> bool {
    ["/usr/bin/apt-get", "/usr/bin/dpkg-query", "/usr/bin/dpkg"].iter().all(|p| Path::new(p).is_file())
}

fn update_config(m: &MaintConfig) -> Result<&UpdateConfig, ApiError> {
    role_gate(m, true)?;
    let u = m.update.as_ref().ok_or_else(|| ApiError::not_found("package updates are not configured"))?;
    if !apt_supported() {
        return Err(ApiError::new(StatusCode::NOT_IMPLEMENTED, "package updates are only supported with apt"));
    }
    Ok(u)
}

fn clean_policy(m: &MaintConfig) -> Result<&CleanPolicy, ApiError> {
    role_gate(m, false)?;
    m.clean.as_ref().ok_or_else(|| ApiError::not_found("cache cleaning is not configured"))
}

/// Rollback and health checks through the configured fixed commands. Probe output is
/// parsed, never returned.
struct ProbeGuard<'a>(&'a UpdateConfig);

impl HostGuard for ProbeGuard<'_> {
    fn rollback_point(&self, _host: &str) -> Result<Option<RollbackPoint>> {
        let (ok, out) = run_fixed(&self.0.rollback_probe, Duration::from_secs(self.0.probe_timeout_secs))?;
        ensure!(ok, "rollback probe failed");
        let point: RollbackPoint =
            serde_json::from_slice(&out).map_err(|_| anyhow!("rollback probe returned invalid JSON"))?;
        ensure!(
            !point.id.is_empty() && point.id.len() <= 128 && point.id.bytes().all(|b| b.is_ascii_graphic()),
            "rollback probe returned an invalid id"
        );
        Ok(Some(point))
    }

    fn health(&self, _host: &str) -> Result<Vec<String>> {
        let (ok, _) = run_fixed(&self.0.health_probe, Duration::from_secs(self.0.probe_timeout_secs))?;
        Ok(if ok { Vec::new() } else { vec!["host health probe failed".into()] })
    }
}

/// Runs a fixed argv from trusted config with a clean environment and a hard timeout.
fn run_fixed(argv: &[String], timeout: Duration) -> Result<(bool, Vec<u8>)> {
    let prog = argv.first().filter(|p| p.starts_with('/')).context("probe argv[0] must be an absolute path")?;
    let mut cmd = Command::new(prog);
    cmd.args(&argv[1..]).env_clear().env("PATH", SAFE_PATH).env("LC_ALL", "C");
    let (status, mut out) =
        run_bounded(cmd, Vec::new(), PROBE_OUTPUT_BYTES, timeout)?.with_context(|| format!("{prog} timed out"))?;
    out.truncate(PROBE_OUTPUT_BYTES as usize);
    Ok((status.success(), out))
}

/// Runs `cmd` with `input` on stdin and discarded stderr, keeping at most `cap + 1` bytes of
/// stdout so callers can tell overflow. `None` means it hit `timeout` and was killed.
fn run_bounded(mut cmd: Command, input: Vec<u8>, cap: u64, timeout: Duration) -> Result<Option<(ExitStatus, Vec<u8>)>> {
    let stdin = if input.is_empty() { Stdio::null() } else { Stdio::piped() };
    let mut child = cmd.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("spawn")?;
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || stdin.write_all(&input));
    }
    let stdout = child.stdout.take().context("stdout")?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut r = stdout.take(cap + 1);
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        let _ = tx.send(buf);
        let _ = io::copy(&mut r.into_inner(), &mut io::sink());
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(Some((status, rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default())))
}

#[derive(Serialize)]
struct UpdateSummary {
    plan_id: String,
    host: String,
    rollback_point: String,
    outcome: maintenance::Outcome,
    install_ok: bool,
    packages: Vec<maintenance::PkgResult>,
    health_problems: usize,
}

#[derive(Serialize)]
struct CleanSummary {
    plan_id: String,
    moved_bytes: u64,
    moved: usize,
    failed: usize,
}

fn apply_update(m: &MaintConfig, plan: &UpdatePreview, actor: &str) -> Result<UpdateSummary, ApiError> {
    let u = update_config(m)?;
    let host = maintenance::local_hostname().map_err(hidden("hostname"))?;
    let guard = ProbeGuard(u);
    let problems = guard.health(&host).map_err(hidden("health probe"))?;
    if !problems.is_empty() {
        return Err(ApiError::new(StatusCode::CONFLICT, "host is unhealthy; update refused"));
    }
    let now = maintenance::unix_now();
    let mut worker = Worker::acquire(&m.state_dir).map_err(hidden("maintenance lock"))?;
    worker.store().approve(plan, actor, now).map_err(hidden("approve"))?;
    let r = worker.apply_updates(plan, &u.policy, &Apt, &guard, &host, now).map_err(hidden("update"))?;
    if r.outcome != maintenance::Outcome::Complete {
        tracing::warn!(plan = %r.plan_id, outcome = ?r.outcome, health = ?r.health, "package update incomplete");
    }
    Ok(UpdateSummary {
        plan_id: r.plan_id,
        host: r.host,
        rollback_point: r.rollback_point,
        outcome: r.outcome,
        install_ok: r.install_ok,
        packages: r.packages,
        health_problems: r.health.len(),
    })
}

fn apply_clean(m: &MaintConfig, plan: &CleanPreview, actor: &str) -> Result<CleanSummary, ApiError> {
    let policy = clean_policy(m)?;
    let now = maintenance::unix_now();
    let mut worker = Worker::acquire(&m.state_dir).map_err(hidden("maintenance lock"))?;
    worker.store().approve(plan, actor, now).map_err(hidden("approve"))?;
    let r = worker.apply_clean(plan, policy, now).map_err(hidden("cleanup"))?;
    let failed = r.failed();
    Ok(CleanSummary { plan_id: r.plan_id, moved_bytes: r.moved_bytes, moved: r.items.len() - failed, failed })
}

// ---------------------------------------------------------------------------
// HTTP

/// Routes under `/api/jobs` and `/api/maintenance`; empty when ops is not configured.
pub fn router(ops: Option<Arc<Ops>>) -> Router<AppState> {
    let Some(ops) = ops else { return Router::new() };
    Router::new()
        .route("/api/jobs", get(list_jobs).post(submit_job))
        .route("/api/jobs/options", get(job_options))
        .route("/api/jobs/batches", post(submit_batch))
        .route("/api/jobs/batches/{id}", get(batch_status))
        .route("/api/jobs/{id}", get(job_status))
        .route("/api/jobs/{id}/cancel", post(cancel_job))
        .route("/api/maintenance/policy", get(policy))
        .route("/api/maintenance/quarantine", get(quarantine))
        .route("/api/maintenance/quarantine/{id}/restore", post(restore))
        .route("/api/maintenance/plan", post(plan))
        .route("/api/maintenance/apply", post(apply))
        .layer(Extension(ops))
}

type Ext = Extension<Arc<Ops>>;

async fn blocking<T, F>(f: F) -> Result<T, ApiError>
where
    F: FnOnce() -> Result<T, ApiError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::from(anyhow::Error::from(e)))?
}

/// Logs the full error chain and returns only the stage name.
fn hidden(stage: &'static str) -> impl FnOnce(anyhow::Error) -> ApiError {
    move |e| {
        tracing::warn!("{stage}: {e:#}");
        ApiError::new(StatusCode::CONFLICT, format!("{stage} failed; see server log"))
    }
}

#[derive(Deserialize)]
struct ListQuery {
    state: Option<JobState>,
    limit: Option<u32>,
    idle_after: Option<i64>,
}

async fn list_jobs(
    axum::extract::State(state): axum::extract::State<AppState>,
    Extension(ops): Ext,
    Query(q): Query<ListQuery>,
) -> Result<Response, ApiError> {
    let listing = blocking(move || {
        let jobs = ops.jobs()?;
        if let Some(last) = q.idle_after.filter(|_| q.state.is_none()) {
            let unchanged = match &jobs.queue {
                Queue::Local(f) => f.idle_since(last)?,
                Queue::Pool(p) => p.idle_since(last)?,
                Queue::Remote(_) => false,
            };
            if unchanged {
                return Ok(None);
            }
        }
        jobs.list(q.state, q.limit.unwrap_or(100)).map(Some)
    })
    .await?;
    let Some(listing) = listing else { return Ok(StatusCode::NO_CONTENT.into_response()) };
    let mut headers = HeaderMap::new();
    if listing.legacy_unavailable {
        headers.insert("x-superlab-legacy-history", axum::http::HeaderValue::from_static("unavailable"));
    }
    let jobs = builds::labels(&state.db, listing.jobs.into_iter().map(redact).collect()).await?;
    Ok((headers, Json(jobs)).into_response())
}

async fn job_options(Extension(ops): Ext) -> Result<Json<JobOptions>, ApiError> {
    blocking(move || Ok(Json(ops.jobs()?.options()))).await
}

async fn job_status(
    axum::extract::State(state): axum::extract::State<AppState>,
    Extension(ops): Ext,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<JobStatus>, ApiError> {
    let job = blocking(move || {
        let j = ops.jobs()?;
        Ok(j.detail(j.status(id)?))
    })
    .await?;
    Ok(Json(builds::labels(&state.db, vec![job]).await?.remove(0)))
}

async fn cancel_job(Extension(ops): Ext, UrlPath(id): UrlPath<i64>) -> Result<Json<JobStatus>, ApiError> {
    blocking(move || Ok(Json(redact(ops.jobs()?.web()?.cancel(id)?)))).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitBody {
    expected_snapshot: Option<String>,
    repo: String,
    recipe: String,
    idempotency_key: String,
    worker: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchBody {
    repo: String,
    recipes: Vec<String>,
    idempotency_key: String,
    worker: Option<String>,
}

async fn submit_batch(Extension(ops): Ext, Json(b): Json<BatchBody>) -> Result<(StatusCode, Json<Batch>), ApiError> {
    blocking(move || {
        let batch = ops.jobs()?.web()?.batch(b, Origin::Web)?;
        Ok((if batch.duplicate { StatusCode::OK } else { StatusCode::CREATED }, Json(batch)))
    })
    .await
}

async fn batch_status(Extension(ops): Ext, UrlPath(id): UrlPath<i64>) -> Result<Json<Batch>, ApiError> {
    blocking(move || Ok(Json(ops.jobs()?.pool()?.batch(id)?))).await
}

async fn submit_job(Extension(ops): Ext, Json(b): Json<SubmitBody>) -> Result<(StatusCode, Json<Submitted>), ApiError> {
    blocking(move || {
        let mut s = ops.jobs()?.web()?.submit_from(
            &b.repo,
            &b.recipe,
            &b.idempotency_key,
            Source {
                origin: Origin::Web,
                commit: None,
                expected_snapshot: b.expected_snapshot.as_deref(),
                deadline: None,
            },
            b.worker.as_deref(),
        )?;
        s.job = redact(s.job);
        let status = if s.duplicate { StatusCode::OK } else { StatusCode::CREATED };
        Ok((status, Json(s)))
    })
    .await
}

async fn policy(Extension(ops): Ext) -> Result<Json<serde_json::Value>, ApiError> {
    let m = ops.maint()?;
    Ok(Json(serde_json::json!({
        "role": m.role,
        "clean": m.clean,
        "update": m.update.as_ref().map(|u| serde_json::json!({
            "policy": u.policy,
            "apt_supported": apt_supported(),
        })),
    })))
}

async fn quarantine(Extension(ops): Ext) -> Result<Json<Vec<maintenance::QuarantineEntry>>, ApiError> {
    blocking(move || {
        let db = ops.maint()?.state_dir.join("maintenance.db");
        if !db.is_file() {
            return Ok(Json(Vec::new()));
        }
        let store = maintenance::Store::open(&db).map_err(hidden("quarantine"))?;
        Ok(Json(store.quarantine_entries().map_err(hidden("quarantine"))?))
    })
    .await
}

async fn restore(Extension(ops): Ext, UrlPath(id): UrlPath<i64>) -> Result<StatusCode, ApiError> {
    blocking(move || {
        let m = ops.maint()?;
        let policy = clean_policy(m)?;
        let mut worker = Worker::acquire(&m.state_dir).map_err(hidden("maintenance lock"))?;
        worker.restore(policy, id).map_err(hidden("restore"))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PlanKind {
    Cleanup,
    Update,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanBody {
    kind: PlanKind,
}

async fn plan(Extension(ops): Ext, Json(b): Json<PlanBody>) -> Result<Json<serde_json::Value>, ApiError> {
    blocking(move || {
        let m = ops.maint()?;
        let now = maintenance::unix_now();
        let (plan, view) = match b.kind {
            PlanKind::Cleanup => {
                let p = maintenance::preview_clean(clean_policy(m)?, now).map_err(hidden("cleanup preview"))?;
                let sample: Vec<_> = p.body.candidates.iter().take(100).map(|c| &c.rel_path).collect();
                let view = serde_json::json!({
                    "hash": p.id, "kind": "cleanup", "expires_at": p.expires_at,
                    "files": p.body.candidates.len(), "total_bytes": p.body.total_bytes, "sample": sample,
                });
                (Plan::Clean(p), view)
            }
            PlanKind::Update => {
                let u = update_config(m)?;
                let host = maintenance::local_hostname().map_err(hidden("hostname"))?;
                let p = maintenance::preview_updates(&Apt, &host, &u.policy, now).map_err(hidden("update preview"))?;
                let view = serde_json::json!({
                    "hash": p.id, "kind": "update", "expires_at": p.expires_at,
                    "host": p.body.host, "actions": p.body.actions,
                });
                (Plan::Update(p), view)
            }
        };
        let id = view["hash"].as_str().unwrap_or_default().to_owned();
        ops.cache_plan(plan, id);
        Ok(Json(view))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyBody {
    hash: String,
}

/// Needs a recent token proof; the check runs before the plan is consumed.
async fn apply(
    Extension(ops): Ext,
    Extension(session): Extension<crate::auth::Session>,
    Json(b): Json<ApplyBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    session.require_fresh()?;
    blocking(move || {
        let m = ops.maint()?;
        let plan = ops.take_plan(&b.hash).ok_or_else(|| ApiError::not_found("unknown or already applied plan"))?;
        if maintenance::unix_now() >= plan.expires_at() {
            return Err(ApiError::new(StatusCode::GONE, "plan expired"));
        }
        let report = match &plan {
            Plan::Clean(p) => serde_json::to_value(apply_clean(m, p, WEB_ACTOR)?),
            Plan::Update(p) => serde_json::to_value(apply_update(m, p, WEB_ACTOR)?),
        };
        Ok(Json(report.map_err(anyhow::Error::from)?))
    })
    .await
}

// ---------------------------------------------------------------------------
// CLI

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct OpsArgs {
    /// Trusted ops config (JSON).
    #[arg(long, env = CONFIG_ENV)]
    pub ops_config: PathBuf,
    #[command(subcommand)]
    pub command: OpsCommand,
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum OpsCommand {
    /// Forge build jobs.
    #[command(subcommand)]
    Jobs(JobsCommand),
    /// Cache cleaning quarantine and automation.
    #[command(subcommand)]
    Maintenance(MaintCommand),
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum JobsCommand {
    /// Snapshot the configured checkout of REPO and queue the job (on the designated worker with offload).
    Submit {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        recipe: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        worker: Option<String>,
    },
    /// Dispatch distinct approved recipes over one snapshot.
    Batch {
        #[arg(long)]
        repo: String,
        #[arg(long = "recipe", required = true, value_delimiter = ',')]
        recipes: Vec<String>,
        #[arg(long)]
        key: String,
        #[arg(long)]
        worker: Option<String>,
    },
    BatchStatus {
        id: i64,
    },
    /// Serve the dedicated parse-only web validator.
    StaticServe {
        #[arg(long)]
        socket: PathBuf,
    },
    /// Worker side of offload: read a snapshot on stdin and queue the job.
    Receive {
        #[arg(long)]
        budget_ms: Option<u64>,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        recipe: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        sha256: String,
        #[arg(long, default_value = "cli")]
        origin: String,
        #[arg(long)]
        trusted_worker: Option<String>,
    },
    /// Worker side of the hub's list, status and cancel. Needs `serve_rpc`.
    #[command(subcommand)]
    Rpc(RpcCommand),
    /// Run queued jobs on this host, at most the configured bound.
    Work {
        #[arg(long)]
        max: Option<usize>,
    },
    Status {
        id: i64,
    },
    List {
        #[arg(long)]
        state: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    Cancel {
        id: i64,
    },
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum RpcCommand {
    Capacity {
        #[arg(long)]
        legacy_key: Option<String>,
    },
    Log {
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        key: Option<String>,
    },
    LegacyStatus {
        #[arg(long)]
        id: i64,
    },
    LegacyCancel {
        #[arg(long)]
        id: i64,
    },
    Lookup {
        #[arg(long, required = true)]
        key: Vec<String>,
    },
    CancelKey {
        #[arg(long)]
        key: String,
    },
    History {
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        limit: u32,
    },
    List {
        #[arg(long)]
        state: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: u32,
    },
    Status {
        #[arg(long)]
        id: i64,
    },
    Cancel {
        #[arg(long)]
        id: i64,
    },
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum MaintCommand {
    Quarantine,
    /// Move a quarantined file back into its cache root.
    Restore {
        id: i64,
    },
    /// Purge old quarantine and clean stale caches. Runs only when the policy opts in via `auto`.
    AutoClean,
}

/// Runs an ops subcommand. Blocking; call from `spawn_blocking`.
pub fn run_cli(args: OpsArgs) -> Result<()> {
    let ops = Ops::load(&args.ops_config)?;
    match args.command {
        OpsCommand::Jobs(cmd) => jobs_cli(ops.jobs.as_ref().context("forge is not configured")?, cmd),
        OpsCommand::Maintenance(cmd) => maint_cli(ops.maint.as_ref().context("maintenance is not configured")?, cmd),
    }
}

fn jobs_cli(j: &Jobs, cmd: JobsCommand) -> Result<()> {
    let api = |e: ApiError| anyhow!(e.message);
    match cmd {
        JobsCommand::StaticServe { socket } => static_check::serve(j, &socket)?,
        JobsCommand::BatchStatus { id } => {
            println!("{}", serde_json::to_string(&j.pool().map_err(api)?.batch(id).map_err(api)?)?)
        }
        JobsCommand::Batch { repo, recipes, key, worker } => {
            let body = BatchBody { repo, recipes, idempotency_key: key, worker };
            println!("{}", serde_json::to_string(&j.batch(body, Origin::Cli).map_err(api)?)?);
        }
        JobsCommand::Submit { repo, recipe, key, worker } => {
            let mut s = j.submit(&repo, &recipe, &key, Origin::Cli, worker.as_deref()).map_err(api)?;
            s.job = redact(s.job);
            println!("{}", serde_json::to_string(&s)?);
        }
        JobsCommand::Receive { repo, recipe, key, sha256, origin, trusted_worker, budget_ms } => {
            let origin =
                serde_json::from_value(serde_json::Value::String(origin)).map_err(|_| anyhow!("unknown origin"))?;
            let req = JobRequest { repo, recipe, snapshot: sha256, idempotency_key: key, origin };
            let input = std::io::stdin().lock();
            let mut s = match trusted_worker {
                Some(host) => {
                    ensure!(j.serve_rpc, "pooled receiving requires serve_rpc");
                    j.local()?.receive_pooled(&host, &req, input, budget_ms)?
                }
                None => j.local()?.receive_with_budget(input, &req, false, budget_ms)?,
            };
            s.job = redact(s.job);
            println!("{}", serde_json::to_string(&s)?);
        }
        JobsCommand::Rpc(cmd) => {
            ensure!(j.serve_rpc, "serve_rpc is not enabled on this host");
            println!("{}", serde_json::to_string(&serve_rpc(j.local()?, cmd)?)?);
        }
        JobsCommand::Work { max } => {
            let forge = j.local()?;
            // SAFETY: geteuid has no preconditions.
            ensure!(unsafe { libc::geteuid() } != 0, "refusing to run jobs as root");
            let max = max.unwrap_or(j.max_work_jobs).min(j.max_work_jobs);
            ensure!(max > 0, "--max must be positive");
            let worker = maintenance::local_hostname()?;
            for job in forge.work(&worker, max)? {
                println!("{}", serde_json::to_string(&redact(job))?);
            }
        }
        JobsCommand::Status { id } => println!("{}", serde_json::to_string_pretty(&j.status(id).map_err(api)?)?),
        JobsCommand::List { state, limit } => {
            let listing = j.list(state.as_deref().map(parse_state).transpose()?, limit).map_err(api)?;
            if listing.legacy_unavailable {
                eprintln!("Warning: legacy Forge history unavailable");
            }
            for job in listing.jobs {
                println!("{}", serde_json::to_string(&redact(job))?);
            }
        }
        JobsCommand::Cancel { id } => println!("{}", serde_json::to_string(&redact(j.cancel(id).map_err(api)?))?),
    }
    Ok(())
}

fn maint_cli(m: &MaintConfig, cmd: MaintCommand) -> Result<()> {
    match cmd {
        MaintCommand::Quarantine => {
            let store = maintenance::Store::open(&m.state_dir.join("maintenance.db"))?;
            for e in store.quarantine_entries()? {
                println!("{}", serde_json::to_string(&e)?);
            }
        }
        MaintCommand::Restore { id } => {
            let policy = clean_policy(m).map_err(|e| anyhow!(e.message))?;
            Worker::acquire(&m.state_dir)?.restore(policy, id)?;
            println!("restored quarantine entry {id}");
        }
        MaintCommand::AutoClean => {
            let policy = clean_policy(m).map_err(|e| anyhow!(e.message))?;
            ensure!(policy.auto.is_some(), "auto-clean is not enabled in the cleanup policy");
            let report = Worker::acquire(&m.state_dir)?.auto_clean(policy, maintenance::unix_now())?;
            let (purged, applied) = report.map_or((0, None), |r| (r.purged_bytes, r.applied));
            match applied {
                Some(r) => {
                    println!("purged {purged} bytes; quarantined {} bytes, {} failed", r.moved_bytes, r.failed())
                }
                None => println!("purged {purged} bytes; nothing to clean"),
            }
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub(super) fn tmpdir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d =
            std::env::temp_dir().join(format!("ops-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    pub(crate) fn load(d: &Path, jobs: serde_json::Value) -> Result<Ops> {
        let mut forge = serde_json::json!({
            "config": {
                "data_dir": d.join("data"), "workspace_root": d.join("ws"),
                "repos": [{"name": "app", "recipes": ["build"]}],
                "recipes": [{"name": "build", "argv": ["/bin/true"], "timeout_ms": 1000, "mem_bytes": 1u64 << 30,
                             "cpu_secs": 1, "max_file_bytes": 1 << 20}],
                "lease_ms": 1000, "min_free_disk_bytes": 1, "min_free_ram_bytes": 1,
                "max_output_bytes": 1024, "max_snapshot_bytes": 1 << 20,
            },
            "max_work_jobs": 1,
        });
        forge.as_object_mut().unwrap().extend(jobs.as_object().unwrap().clone());
        let path = d.join("ops.json");
        fs::write(&path, serde_json::json!({ "forge": forge }).to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        Ops::load(&path)
    }

    fn remote() -> serde_json::Value {
        serde_json::json!({
            "offload": {"ssh_host": "builder@guest", "remote_argv": ["/usr/local/bin/superlab", "ops", "jobs", "receive"]},
            "rpc_argv": ["/usr/local/bin/superlab", "ops", "--ops-config", "/etc/superlab/ops.json", "jobs", "rpc"],
        })
    }

    #[test]
    fn offload_routes_every_operation_remotely_without_a_local_queue() {
        let d = tmpdir();
        let ops = load(&d, remote()).unwrap();
        let jobs = ops.jobs.as_ref().unwrap();
        assert!(matches!(jobs.queue, Queue::Remote(_)) && !d.join("data").exists());
        assert!(jobs.local().is_err());
        assert!(jobs.web().is_err());
        let opts = serde_json::to_value(jobs.options()).unwrap();
        assert_eq!(opts, serde_json::json!({"repos": [], "worker": "guest"}));

        let mut named = remote();
        named["worker_host"] = "hvx3".into();
        let opts = serde_json::to_value(load(&tmpdir(), named.clone()).unwrap().jobs.unwrap().options()).unwrap();
        assert_eq!(opts["worker"], "hvx3");
        for bad in ["", "-x", "user@hvx3", "a b", &"x".repeat(65)] {
            named["worker_host"] = bad.into();
            assert!(load(&tmpdir(), named.clone()).is_err(), "{bad}");
        }

        let mut half = remote();
        half.as_object_mut().unwrap().remove("rpc_argv");
        assert!(load(&tmpdir(), half).is_err());
        let mut looped = remote();
        looped["serve_rpc"] = true.into();
        assert!(load(&tmpdir(), looped).is_err());
        let mut bad = remote();
        for argv in [serde_json::json!(["/bin/superlab", "x;id"]), serde_json::json!(["--ops-config", "/x"])] {
            bad["rpc_argv"] = argv;
            assert!(load(&tmpdir(), bad.clone()).is_err());
        }
    }

    #[test]
    fn remote_command_is_strict_and_shell_inert() {
        let r = Remote {
            ssh_host: "builder@guest".into(),
            receive_argv: vec!["/bin/r".into()],
            rpc_argv: vec!["/bin/q".into()],
        };
        let argv: Vec<_> = [
            "/usr/bin/setpriv",
            "--reuid=superlab-forge",
            "--regid=superlab-forge",
            "--init-groups",
            "--reset-env",
            "--no-new-privs",
            "/usr/local/bin/superlab",
            "ops",
            "--ops-config",
            "/etc/superlab/ops.json",
            "jobs",
            "rpc",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        r.command(&argv, &["capacity"], &[]).unwrap();
        let c = r.command(&r.rpc_argv, &["status"], &[("--id", "7")]).unwrap();
        let args: Vec<_> = c.get_args().map(|a| a.to_str().unwrap()).collect();
        for opt in ["BatchMode=yes", "StrictHostKeyChecking=yes", "ForwardAgent=no", "ClearAllForwardings=yes"] {
            assert!(args.contains(&opt), "{opt}");
        }
        assert_eq!(args[args.len() - 5..], ["builder@guest", "/bin/q", "status", "--id", "7"]);
        for v in ["7;id", "-oProxyCommand=x", "$(id)", "a b", ""] {
            assert!(r.command(&r.rpc_argv, &["status"], &[("--id", v)]).is_err(), "{v}");
        }
        let evil = Remote { ssh_host: "-oProxyCommand=x".into(), ..r };
        assert!(evil.command(&evil.rpc_argv, &[], &[]).is_err());
    }

    #[test]
    fn remote_failures_never_echo_worker_output() {
        let secret = b"token=hunter2".to_vec();
        let code = |c: i32| Ok(Some((ExitStatus::from_raw(c << 8), secret.clone())));
        let cases = [
            (remote_output("list", code(255)), StatusCode::SERVICE_UNAVAILABLE),
            (remote_output("list", code(1)), StatusCode::BAD_GATEWAY),
            (remote_output("list", Ok(None)), StatusCode::GATEWAY_TIMEOUT),
            (remote_output("list", Err(anyhow!("spawn"))), StatusCode::BAD_GATEWAY),
        ];
        for (r, status) in cases {
            let e = r.unwrap_err();
            assert_eq!(e.status, status);
            assert!(!e.message.contains("hunter2"));
        }
        let big = vec![b'x'; REMOTE_REPLY_BYTES as usize + 1];
        assert!(remote_output("list", Ok(Some((ExitStatus::from_raw(0), big)))).is_err());
        assert_eq!(remote_output("list", code(0)).unwrap(), secret);
    }

    #[test]
    fn run_bounded_caps_output_and_times_out() {
        let sh = |script: &str| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        };
        let (s, out) = run_bounded(sh("cat"), b"hi".to_vec(), 16, Duration::from_secs(5)).unwrap().unwrap();
        assert!(s.success() && out == b"hi");
        let (_, out) =
            run_bounded(sh("head -c 100000 /dev/zero"), Vec::new(), 10, Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(out.len(), 11);
        assert!(run_bounded(sh("sleep 5"), Vec::new(), 10, Duration::from_millis(100)).unwrap().is_none());
    }

    #[test]
    fn worker_rpc_answers_with_fixed_redacted_metadata() {
        let d = tmpdir();
        let ops = load(&d, serde_json::json!({ "serve_rpc": true })).unwrap();
        let f = ops.jobs.as_ref().unwrap().local().unwrap();
        let wire =
            |cmd| serde_json::from_str::<Reply>(&serde_json::to_string(&serve_rpc(f, cmd).unwrap()).unwrap()).unwrap();
        assert!(
            matches!(wire(RpcCommand::List { state: Some("queued".into()), limit: 10 }), Reply::Jobs(j) if j.is_empty())
        );
        assert!(matches!(wire(RpcCommand::Status { id: 9 }), Reply::NotFound));
        assert!(matches!(wire(RpcCommand::Cancel { id: 9 }), Reply::NotActive));
        assert!(serve_rpc(f, RpcCommand::List { state: Some("bogus".into()), limit: 1 }).is_err());
    }
}
