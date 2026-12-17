//! Forge: durable build jobs executed only on the configured trusted worker guest.
//!
//! Jobs name a trusted repo, an allowed recipe and a content-addressed snapshot of
//! tracked files. Workers claim jobs atomically with an expiring, fenced lease, run the
//! recipe's fixed argv in a fresh per-job workspace under rlimits and a wall-clock
//! timeout, and record bounded output. Each job is PID 1 of its own user and PID
//! namespace, so the kernel kills every descendant when the job ends or is stopped.

use std::ffi::CString;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod capacity;
mod usage;
pub use usage::ModelUsage;
mod clock;
pub(crate) use clock::{now_ms, remaining_ms};
mod lifetime;
pub(crate) use lifetime::{HISTORY, MAX_ACTIVE, deadline};
pub(crate) mod commit;
pub(crate) use capacity::Capacity;

const MAGIC: &[u8] = b"FORGESNAP1\n";
const MAX_ENTRIES: usize = 100_000;
const MAX_PATH: usize = 4096;
const MAX_ATTEMPTS: i64 = 3;
const SAFE_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const POLL: Duration = Duration::from_millis(20);
/// Most tasks (processes and threads) a job may hold at once.
const MAX_JOB_TASKS: u64 = 2048;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS forge_jobs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  idem_key TEXT NOT NULL UNIQUE,
  req_hash TEXT NOT NULL,
  repo TEXT NOT NULL,
  recipe TEXT NOT NULL,
  snapshot TEXT NOT NULL,
  origin TEXT NOT NULL,
  retry_safe INTEGER NOT NULL,
  state TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  fence INTEGER NOT NULL DEFAULT 0,
  worker TEXT,
  lease_until INTEGER,
  cancel_requested INTEGER NOT NULL DEFAULT 0,
  exit_code INTEGER,
  error TEXT,
  output TEXT,
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS forge_jobs_state ON forge_jobs(state, id);
CREATE INDEX IF NOT EXISTS forge_snapshots ON forge_jobs(snapshot);
CREATE TABLE IF NOT EXISTS forge_gc(digest TEXT PRIMARY KEY);
CREATE TRIGGER IF NOT EXISTS forge_collect AFTER DELETE ON forge_jobs BEGIN
  INSERT OR IGNORE INTO forge_gc VALUES(old.snapshot);
END;";

const COLS: &str = "id, repo, recipe, snapshot, origin, state, attempts, cancel_requested, \
                    exit_code, error, output, created_ms, updated_ms, lease_until, started_ms, deadline_ms, model_usage";

macro_rules! text_enum {
    ($name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(ToSqlOutput::Borrowed(ValueRef::Text(self.as_str().as_bytes())))
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                match value.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(FromSqlError::InvalidType),
                }
            }
        }
    };
}

text_enum!(JobState {
    Queued = "queued",
    Running = "running",
    Succeeded = "succeeded",
    Failed = "failed",
    Cancelled = "cancelled",
    Unknown = "unknown",
});

text_enum!(Origin { Cli = "cli", Web = "web", Mcp = "mcp" });

/// Role of the host running this process. Only `Worker` may execute jobs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Protected,
    Hypervisor,
    Worker,
}

/// A named command with a fixed argv and hard limits. Callers can only pick it by name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recipe {
    pub name: String,
    /// Public description for agents. Never infer it from the command or environment.
    #[serde(default)]
    pub purpose: Option<String>,
    /// Fixed argv; `argv[0]` must be an absolute path.
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    pub timeout_ms: u64,
    pub mem_bytes: u64,
    pub cpu_secs: u64,
    pub max_file_bytes: u64,
    /// Whether a job whose lease expired mid-run may be run again.
    #[serde(default)]
    pub retry_safe: bool,
    /// Capabilities the worker must declare.
    #[serde(default)]
    pub requires: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrustedRepo {
    pub name: String,
    pub recipes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForgeConfig {
    pub data_dir: PathBuf,
    pub workspace_root: PathBuf,
    #[serde(default)]
    pub local_role: Role,
    /// Hostname of the single guest allowed to execute jobs.
    #[serde(default)]
    pub trusted_worker: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub repos: Vec<TrustedRepo>,
    pub recipes: Vec<Recipe>,
    pub lease_ms: u64,
    pub min_free_disk_bytes: u64,
    pub min_free_ram_bytes: u64,
    pub max_output_bytes: usize,
    pub max_snapshot_bytes: u64,
}

impl ForgeConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.lease_ms > 0 && self.max_output_bytes > 0 && self.max_snapshot_bytes > 0,
            "forge limits must be positive"
        );
        if let Some(w) = &self.trusted_worker {
            token("trusted worker", w)?;
        }
        for r in &self.recipes {
            token("recipe", &r.name)?;
            if let Some(purpose) = &r.purpose {
                ensure!(
                    !purpose.trim().is_empty() && purpose.len() <= 200 && !purpose.chars().any(crate::mcp::invisible),
                    "recipe {}: purpose must be one visible line up to 200 bytes",
                    r.name
                );
            }
            ensure!(
                r.argv.first().is_some_and(|p| p.starts_with('/')),
                "recipe {}: argv[0] must be an absolute path",
                r.name
            );
            ensure!(
                r.timeout_ms > 0 && r.mem_bytes > 0 && r.cpu_secs > 0 && r.max_file_bytes > 0,
                "recipe {}: limits must be positive",
                r.name
            );
            for (k, _) in &r.env {
                token("env name", k)?;
            }
        }
        for repo in &self.repos {
            token("repo", &repo.name)?;
            for name in &repo.recipes {
                ensure!(self.recipes.iter().any(|r| &r.name == name), "repo {}: unknown recipe {name}", repo.name);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobRequest {
    pub repo: String,
    pub recipe: String,
    /// SHA-256 hex digest of a snapshot already received by this Forge.
    pub snapshot: String,
    pub idempotency_key: String,
    pub origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStatus {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_usage: Vec<ModelUsage>,
    pub id: i64,
    pub repo: String,
    pub recipe: String,
    pub snapshot: String,
    pub origin: Origin,
    pub state: JobState,
    pub attempts: i64,
    pub cancel_requested: bool,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub output: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<Box<JobTiming>>,
}

/// The queue that owns the lease measures every interval before crossing RPC.
/// A hub may assign its own route ID and creation time, but never re-times a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobTiming {
    pub queued_ms: i64,
    pub elapsed_ms: i64,
    pub lease_remaining_ms: Option<i64>,
    pub updated_ago_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cached_at_ms: Option<i64>,
}

impl JobStatus {
    pub(crate) fn measure_at(&mut self, sample: i64) {
        if self.state == JobState::Unknown
            || (self.attempts > 0 && self.started_ms.is_none() && self.state != JobState::Queued)
        {
            return;
        }
        let active = matches!(self.state, JobState::Queued | JobState::Running);
        let end = if active { sample } else { self.updated_ms };
        let start = self.started_ms.unwrap_or(end);
        self.timing = Some(Box::new(JobTiming {
            queued_ms: start.saturating_sub(self.created_ms).max(0),
            elapsed_ms: end.saturating_sub(start).max(0),
            lease_remaining_ms: self.lease_until_ms.map(|until| until.saturating_sub(sample).max(0)),
            updated_ago_ms: sample.saturating_sub(self.updated_ms).max(0),
            cached_at_ms: None,
        }));
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Submitted {
    pub job: JobStatus,
    /// True when the idempotency key matched an identical earlier request.
    pub duplicate: bool,
}

/// Health facts about the executing host. Any missing value fails closed.
#[derive(Clone, Debug, Default)]
pub struct HostFacts {
    pub hostname: Option<String>,
    pub hypervisor: bool,
    pub free_disk: Option<u64>,
    pub avail_ram: Option<u64>,
}

impl HostFacts {
    pub fn probe(workspace_root: &Path) -> Self {
        Self {
            hostname: hostname(),
            hypervisor: ["/etc/pve", "/usr/bin/pveversion"].iter().any(|p| Path::new(p).try_exists().unwrap_or(true)),
            free_disk: free_disk(workspace_root),
            avail_ram: avail_ram(),
        }
    }
}

#[derive(Debug)]
struct Claim {
    deadline: i64,
    id: i64,
    fence: i64,
    repo: String,
    recipe: String,
    snapshot: String,
}

#[derive(Debug)]
struct Outcome {
    state: JobState,
    exit_code: Option<i32>,
    error: Option<String>,
    output: String,
}

impl Outcome {
    fn failed(error: String) -> Self {
        Self { state: JobState::Failed, exit_code: None, error: Some(error), output: String::new() }
    }
}

pub struct Forge {
    cfg: ForgeConfig,
    db: Mutex<Connection>,
    clock: clock::Clock,
    pub(crate) share_diagnostics: bool,
}

impl Forge {
    pub fn open(cfg: ForgeConfig) -> Result<Self> {
        cfg.validate()?;
        for dir in [cfg.data_dir.join("snapshots"), cfg.workspace_root.clone()] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .with_context(|| format!("create {}", dir.display()))?;
        }
        let mut db = Connection::open(cfg.data_dir.join("forge.db"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        db.execute_batch(SCHEMA)?;
        crate::mcp::add_column(&db, "forge_jobs", "started_ms", "INTEGER")?;
        crate::mcp::add_column(&db, "forge_jobs", "deadline_ms", "INTEGER")?;
        crate::mcp::add_column(&db, "forge_jobs", "model_usage", "TEXT")?;
        for r in &cfg.recipes {
            db.execute(
                "UPDATE forge_jobs SET deadline_ms=created_ms+?1+CASE WHEN origin='mcp' THEN 0 ELSE 600000 END
                WHERE deadline_ms IS NULL AND recipe=?2 AND state IN ('queued','running')",
                params![r.timeout_ms, r.name],
            )?;
        }
        db.execute(
            "UPDATE forge_jobs SET deadline_ms=created_ms WHERE deadline_ms IS NULL AND state IN ('queued','running')",
            [],
        )?;
        let f = Self { clock: clock::Clock::open(&mut db)?, cfg, db: Mutex::new(db), share_diagnostics: false };
        f.settle()?;
        Ok(f)
    }

    pub fn db_path(&self) -> PathBuf {
        self.cfg.data_dir.join("forge.db")
    }

    /// Stores a snapshot after checking its digest and every entry. Returns the digest.
    pub fn receive(&self, input: impl Read, expected_sha256: &str) -> Result<String> {
        let bytes = self.validate_snapshot(input, expected_sha256)?;
        let mut db = self.conn()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.store_snapshot(expected_sha256, &bytes)?;
        tx.commit()?;
        Ok(expected_sha256.to_owned())
    }

    fn validate_snapshot(&self, input: impl Read, expected_sha256: &str) -> Result<Vec<u8>> {
        digest_hex(expected_sha256)?;
        let max = self.cfg.max_snapshot_bytes;
        let mut buf = Vec::new();
        input.take(max + 1).read_to_end(&mut buf)?;
        ensure!(buf.len() as u64 <= max, "snapshot exceeds {max} bytes");
        let digest = hex(&Sha256::digest(&buf));
        ensure!(digest == expected_sha256, "snapshot digest mismatch");
        decode(&buf, max, |_, _, _| Ok(()))?;
        Ok(buf)
    }

    fn store_snapshot(&self, digest: &str, buf: &[u8]) -> Result<()> {
        let path = self.snapshot_path(digest);
        if !path.is_file() {
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            fs::write(&tmp, buf)?;
            fs::rename(&tmp, &path)?;
        }
        Ok(())
    }

    /// Remote end of CLI offload: read a snapshot from `input`, then submit the job.
    pub fn receive_and_submit(&self, input: impl Read, req: &JobRequest) -> Result<Submitted> {
        self.receive_with_budget(input, req, false, None)
    }

    pub(crate) fn receive_with_budget(
        &self,
        input: impl Read,
        req: &JobRequest,
        pooled: bool,
        budget_ms: Option<u64>,
    ) -> Result<Submitted> {
        let until = budget_ms.map(|ms| self.now_ms().saturating_add(ms.min(i64::MAX as u64) as i64));
        self.authorize(&req.repo, &req.recipe)?;
        let bytes = self.validate_snapshot(input, &req.snapshot)?;
        self.submit_at(req, self.now_ms(), pooled, until, Some(&bytes))
    }

    pub fn submit(&self, req: &JobRequest) -> Result<Submitted> {
        self.submit_at(req, self.now_ms(), false, None, None)
    }

    fn submit_at(
        &self,
        req: &JobRequest,
        now: i64,
        pooled: bool,
        until: Option<i64>,
        bytes: Option<&[u8]>,
    ) -> Result<Submitted> {
        token("idempotency key", &req.idempotency_key)?;
        // ':' is disallowed in external keys, keeping all legacy job IDs addressable.
        let key = if pooled { format!("pool:{}", req.idempotency_key) } else { req.idempotency_key.clone() };
        let recipe = self.authorize(&req.repo, &req.recipe)?;
        digest_hex(&req.snapshot)?;
        let hash = hex(&Sha256::digest(format!("{}\0{}\0{}", req.repo, req.recipe, req.snapshot)));
        let mut db = self.conn()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.expire(&tx, now, None)?;
        let existing: Option<(i64, String)> = tx
            .query_row("SELECT id, req_hash FROM forge_jobs WHERE idem_key = ?1", [&key], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let (id, duplicate) = match existing {
            Some((id, h)) if h == hash => (id, true),
            Some(_) => bail!("idempotency key {} was used for a different request", req.idempotency_key),
            None => {
                let deadline = deadline(req.origin, now, recipe.timeout_ms).min(until.unwrap_or(i64::MAX));
                ensure!(deadline > self.now_ms(), "delivery expired");
                let count: i64 =
                    tx.query_row("SELECT count(*) FROM forge_jobs WHERE state IN ('queued','running')", [], |r| {
                        r.get(0)
                    })?;
                ensure!(count < MAX_ACTIVE, "worker queue full; wait for a build to finish");
                if let Some(buf) = bytes {
                    self.store_snapshot(&req.snapshot, buf)?;
                }
                ensure!(self.snapshot_path(&req.snapshot).is_file(), "unknown snapshot {}", req.snapshot);
                tx.execute(
                    "INSERT INTO forge_jobs (idem_key, req_hash, repo, recipe, snapshot, origin, retry_safe, state, created_ms, updated_ms, deadline_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)",
                    params![key, hash, req.repo, req.recipe, req.snapshot, req.origin, recipe.retry_safe, JobState::Queued, now,deadline],
                )?;
                (tx.last_insert_rowid(), false)
            }
        };
        let job = get_job(&tx, id, self.now_ms())?;
        tx.commit()?;
        self.prune(&db)?;
        Ok(Submitted { job, duplicate })
    }

    pub(crate) fn legacy_status(&self, id: i64) -> Result<JobStatus> {
        let db = self.conn()?;
        self.expire(&db, self.now_ms(), Some(id))?;
        Ok(db.query_row(
            &format!("SELECT {COLS} FROM forge_jobs WHERE id=?1 AND idem_key NOT GLOB 'pool:*'"),
            [id],
            |r| row_job(r, self.now_ms()),
        )?)
    }

    pub fn status(&self, id: i64) -> Result<JobStatus> {
        let db = self.conn()?;
        self.expire(&db, self.now_ms(), Some(id))?;
        get_job(&db, id, self.now_ms()).map(|j| self.diagnose(j))
    }

    pub(crate) fn idle_since(&self, last: i64) -> Result<bool> {
        Ok(self.conn()?.query_row(
            "SELECT coalesce(max(id),0)=?1 AND NOT EXISTS
              (SELECT 1 FROM forge_jobs WHERE state IN ('queued','running')) FROM forge_jobs",
            [last],
            |r| r.get(0),
        )?)
    }

    pub fn list(&self, state: Option<JobState>, limit: u32) -> Result<Vec<JobStatus>> {
        self.history(state, limit, false)
    }

    pub(crate) fn history(&self, state: Option<JobState>, limit: u32, legacy: bool) -> Result<Vec<JobStatus>> {
        let db = self.conn()?;
        self.expire(&db, self.now_ms(), None)?;
        let mut stmt = db.prepare(&format!(
            "SELECT {COLS} FROM forge_jobs WHERE (?1 IS NULL OR state = ?1)
             AND (NOT ?3 OR idem_key NOT GLOB 'pool:*') ORDER BY id DESC LIMIT ?2"
        ))?;
        let jobs = stmt
            .query_map(params![state, limit.min(1000), legacy], |r| row_job(r, self.now_ms()))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(jobs.into_iter().map(|j| self.diagnose(j)).collect())
    }

    /// Cancels a queued job, or asks the worker running it to kill it.
    pub fn cancel(&self, id: i64) -> Result<JobStatus> {
        let db = self.conn()?;
        let now = self.now_ms();
        self.expire(&db, now, Some(id))?;
        let queued = db.execute(
            "UPDATE forge_jobs SET state = 'cancelled', updated_ms = ?2 WHERE id = ?1 AND state = 'queued'",
            params![id, now],
        )?;
        if queued == 0 {
            let running = db.execute(
                "UPDATE forge_jobs SET cancel_requested = 1, updated_ms = ?2 WHERE id = ?1 AND state = 'running'",
                params![id, now],
            )?;
            ensure!(running == 1, "job {id} is not active");
        }
        let job = get_job(&db, id, self.now_ms())?;
        self.prune(&db)?;
        Ok(job)
    }

    /// Runs up to `max_jobs` queued jobs on this host, stopping when the queue is empty.
    pub fn work(&self, worker: &str, max_jobs: usize) -> Result<Vec<JobStatus>> {
        let mut done = Vec::new();
        while done.len() < max_jobs {
            match self.work_once(worker)? {
                Some(job) => done.push(job),
                None => break,
            }
        }
        Ok(done)
    }

    pub fn work_once(&self, worker: &str) -> Result<Option<JobStatus>> {
        self.work_once_with(worker, &HostFacts::probe(&self.cfg.workspace_root))
    }

    fn work_once_with(&self, worker: &str, facts: &HostFacts) -> Result<Option<JobStatus>> {
        token("worker id", worker)?;
        self.host_gate(facts)?;
        let Some(claim) = self.claim_at(worker, self.now_ms())? else { return Ok(None) };
        let recipe = match self.authorize(&claim.repo, &claim.recipe) {
            Ok(r) => r.clone(),
            Err(e) => {
                self.finish_at(&claim, Outcome::failed(format!("{e:#}")), self.now_ms())?;
                return self.status(claim.id).map(Some);
            }
        };
        if let Err(e) = self.capability_gate(&recipe) {
            self.release(&claim)?;
            return Err(e);
        }
        let outcome = self.execute(&claim, &recipe);
        let now = self.now_ms();
        // Expiry itself publishes a terminal result. A worker returning at
        // the cutoff must read it instead of trying to write past its fence.
        if now < claim.deadline {
            self.finish_at(&claim, outcome, now)?;
        }
        self.status(claim.id).map(Some)
    }

    fn host_gate(&self, f: &HostFacts) -> Result<()> {
        ensure!(self.cfg.local_role == Role::Worker, "execution refused: host role is {:?}", self.cfg.local_role);
        ensure!(!f.hypervisor, "execution refused: hypervisor detected");
        let trusted = self.cfg.trusted_worker.as_deref().context("execution refused: no trusted worker configured")?;
        let host = f.hostname.as_deref().context("health unknown: hostname")?;
        ensure!(host == trusted, "execution refused: {host} is not the trusted worker");
        self.headroom(f)
    }

    fn headroom(&self, f: &HostFacts) -> Result<()> {
        let disk = f.free_disk.context("health unknown: free disk")?;
        ensure!(disk >= self.cfg.min_free_disk_bytes, "disk headroom too low: {disk} bytes free");
        let ram = f.avail_ram.context("health unknown: available RAM")?;
        ensure!(ram >= self.cfg.min_free_ram_bytes, "RAM headroom too low: {ram} bytes available");
        Ok(())
    }

    fn capability_gate(&self, r: &Recipe) -> Result<()> {
        if let Some(missing) = r.requires.iter().find(|c| !self.cfg.capabilities.contains(c)) {
            bail!("missing capability {missing}");
        }
        let meta = fs::metadata(&r.argv[0]).with_context(|| format!("missing capability: {}", r.argv[0]))?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            "missing capability: {} is not executable",
            r.argv[0]
        );
        Ok(())
    }

    fn authorize(&self, repo: &str, recipe: &str) -> Result<&Recipe> {
        token("repo", repo)?;
        token("recipe", recipe)?;
        let trusted =
            self.cfg.repos.iter().find(|r| r.name == repo).with_context(|| format!("repo {repo} is not trusted"))?;
        ensure!(trusted.recipes.iter().any(|r| r == recipe), "recipe {recipe} is not allowed for repo {repo}");
        self.cfg.recipes.iter().find(|r| r.name == recipe).with_context(|| format!("unknown recipe {recipe}"))
    }

    fn claim_at(&self, worker: &str, now: i64) -> Result<Option<Claim>> {
        let mut db = self.conn()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.expire(&tx, now, None)?;
        let next: Option<(i64, String, String, String,i64)> = tx
            .query_row(
                "SELECT id, repo, recipe, snapshot, deadline_ms FROM forge_jobs WHERE state = 'queued' ORDER BY id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?,r.get(4)?)),
            )
            .optional()?;
        let claim = match next {
            None => None,
            Some((id, repo, recipe, snapshot, deadline)) => {
                let fence = tx.query_row(
                    "UPDATE forge_jobs SET state = 'running', model_usage=NULL, attempts = attempts + 1, fence = fence + 1, worker = ?2,
                            lease_until = min(?3,deadline_ms), error = NULL, updated_ms = ?4, started_ms = ?4
                     WHERE id = ?1 RETURNING fence",
                    params![id, worker, now + self.cfg.lease_ms as i64, now],
                    |r| r.get(0),
                )?;
                Some(Claim { id, fence, repo, recipe, snapshot, deadline })
            }
        };
        tx.commit()?;
        Ok(claim)
    }

    /// Extends the lease. Returns whether cancellation was requested; errors once fenced out.
    fn renew_at(&self, c: &Claim, now: i64) -> Result<bool> {
        self.conn()?
            .query_row(
                "UPDATE forge_jobs SET lease_until = min(?3,deadline_ms), updated_ms = ?4
                 WHERE id = ?1 AND fence = ?2 AND state = 'running' AND lease_until > ?4 RETURNING cancel_requested",
                params![c.id, c.fence, now + self.cfg.lease_ms as i64, now],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("lease lost for job {}", c.id))
    }

    fn release(&self, c: &Claim) -> Result<()> {
        self.conn()?.execute(
            "UPDATE forge_jobs SET state = CASE WHEN cancel_requested THEN 'cancelled' ELSE 'queued' END,
             attempts = attempts - 1, worker = NULL, lease_until = NULL, started_ms = NULL, updated_ms = ?3
             WHERE id = ?1 AND fence = ?2 AND state = 'running'",
            params![c.id, c.fence, self.now_ms()],
        )?;
        Ok(())
    }

    fn finish_at(&self, c: &Claim, o: Outcome, now: i64) -> Result<()> {
        // A stop may be accepted between the last heartbeat and child exit.
        // Resolve it in the same write that publishes the outcome.
        let db = self.conn()?;
        let n = db.execute(
            "UPDATE forge_jobs SET state = CASE WHEN cancel_requested THEN 'cancelled' ELSE ?3 END,
             exit_code = CASE WHEN cancel_requested THEN NULL ELSE ?4 END,
             error = CASE WHEN cancel_requested THEN 'cancelled' ELSE ?5 END,
             output = ?6, worker = NULL, lease_until = NULL, updated_ms = ?7
             WHERE id = ?1 AND fence = ?2 AND state = 'running' AND lease_until > ?7",
            params![c.id, c.fence, o.state, o.exit_code, o.error, o.output, now],
        )?;
        if n == 0 {
            self.expire(&db, now, Some(c.id))?;
            bail!("stale fence {} for job {}", c.fence, c.id);
        }
        self.prune(&db)
    }

    fn execute(&self, c: &Claim, r: &Recipe) -> Outcome {
        let ws = self.cfg.workspace_root.join(format!("job-{}-{}", c.id, c.fence));
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&ws) {
            return Outcome::failed(format!("create workspace: {e}"));
        }
        let outcome = self.execute_in(&ws, c, r).unwrap_or_else(|e| Outcome::failed(format!("{e:#}")));
        let _ = fs::remove_dir_all(&ws);
        outcome
    }

    fn execute_in(&self, ws: &Path, c: &Claim, r: &Recipe) -> Result<Outcome> {
        let (src, tmp) = (ws.join("src"), ws.join("tmp"));
        for d in [&src, &tmp] {
            fs::DirBuilder::new().mode(0o700).create(d)?;
        }
        let snap = fs::read(self.snapshot_path(&c.snapshot)).context("read snapshot")?;
        ensure!(hex(&Sha256::digest(&snap)) == c.snapshot, "snapshot digest mismatch");
        unpack(&snap, &src, self.cfg.max_snapshot_bytes)?;

        ensure!(self.now_ms() < c.deadline, "recipe deadline elapsed");
        let usage_path = ws.join("model-usage.json");
        let usage = fs::File::options().read(true).write(true).create_new(true).mode(0o600).open(&usage_path)?;
        let mut cmd = Command::new(&r.argv[0]);
        cmd.args(&r.argv[1..])
            .current_dir(&src)
            .env_clear()
            .env("PATH", SAFE_PATH)
            .env("HOME", &tmp)
            .env("TMPDIR", &tmp)
            .env("FORGE_MODEL_USAGE", &usage_path)
            .env("FORGE_JOB_ID", c.id.to_string())
            .envs(r.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let limits = [
            (libc::RLIMIT_AS, r.mem_bytes),
            (libc::RLIMIT_CPU, r.cpu_secs),
            (libc::RLIMIT_FSIZE, r.max_file_bytes),
            (libc::RLIMIT_CORE, 0),
            (libc::RLIMIT_NOFILE, 1024),
        ];
        // SAFETY: setsid and setrlimit are async-signal-safe and touch no parent state.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                for (res, v) in limits {
                    let l = libc::rlimit { rlim_cur: v as libc::rlim_t, rlim_max: v as libc::rlim_t };
                    if libc::setrlimit(res, &l) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let (mut child, ctl) = spawn_contained(&mut cmd)
            .with_context(|| format!("spawn {} in a new user and PID namespace", r.argv[0]))?;
        let cap = (self.cfg.max_output_bytes / 2).max(1);
        let (tx, rx) = mpsc::channel();
        let (out, err) = (child.stdout.take().context("stdout")?, child.stderr.take().context("stderr")?);
        let tx2 = tx.clone();
        thread::spawn(move || tx.send(read_tail(out, cap)));
        thread::spawn(move || tx2.send(read_tail(err, cap)));

        let started = Instant::now();
        let remaining = c.deadline.saturating_sub(self.now_ms()).max(0) as u64;
        let timeout = Duration::from_millis(r.timeout_ms.min(remaining));
        let renew_every = Duration::from_millis((self.cfg.lease_ms / 3).max(1));
        let mut renewed = Instant::now();
        let (status, stop) = loop {
            match child.try_wait() {
                Ok(Some(s)) => break (s, None),
                Ok(None) => {}
                Err(e) => {
                    drop(ctl);
                    let _ = child.wait();
                    return Err(e.into());
                }
            }
            let stop = if started.elapsed() >= timeout {
                Some((JobState::Failed, format!("timed out after {} ms", r.timeout_ms)))
            } else if renewed.elapsed() >= renew_every {
                renewed = Instant::now();
                self.record_usage(c, &usage);
                match self.renew_at(c, self.now_ms()) {
                    Ok(false) => None,
                    Ok(true) => Some((JobState::Cancelled, "cancelled".to_string())),
                    Err(e) => Some((JobState::Failed, format!("{e:#}"))),
                }
            } else {
                None
            };
            if let Some(stop) = stop {
                // Closing the control pipe makes the supervisor kill the namespace.
                drop(ctl);
                break (child.wait()?, Some(stop));
            }
            thread::sleep(POLL);
        };
        self.record_usage(c, &usage);
        let mut output = String::new();
        for _ in 0..2 {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(bytes) => output.push_str(&String::from_utf8_lossy(&bytes)),
                Err(_) => break,
            }
        }
        Ok(match stop {
            Some((state, error)) => Outcome { state, exit_code: None, error: Some(error), output },
            None => Outcome {
                state: if status.success() { JobState::Succeeded } else { JobState::Failed },
                exit_code: status.code(),
                error: status.signal().map(|s| format!("killed by signal {s}")),
                output,
            },
        })
    }

    fn snapshot_path(&self, digest: &str) -> PathBuf {
        self.cfg.data_dir.join("snapshots").join(digest)
    }

    fn conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| anyhow!("forge database lock poisoned"))
    }
}

/// SSH destination of the trusted worker guest and the fixed Forge receive command on it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OffloadTarget {
    pub ssh_host: String,
    pub remote_argv: Vec<String>,
}

/// Snapshot of the working-tree contents of files tracked by git under `repo_dir`.
/// Reads only, never through a symlink, and keeps the encoded snapshot within `max_bytes`.
pub fn pack_tracked(repo_dir: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["-c", "core.fsmonitor=false", "ls-files", "-z", "--cached"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .context("run git ls-files")?;
    ensure!(out.status.success(), "git ls-files failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    let root = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(repo_dir)
        .with_context(|| format!("open {}", repo_dir.display()))?;
    let mut entries: Vec<(String, bool, Vec<u8>)> = Vec::new();
    let mut total = (MAGIC.len() + 4) as u64;
    for raw in out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let rel = std::str::from_utf8(raw).context("tracked path is not UTF-8")?;
        if entries.last().is_some_and(|e| e.0 == rel) {
            continue;
        }
        safe_rel_path(rel)?;
        let Some(file) = open_beneath(&root, rel).with_context(|| format!("open {rel} without following symlinks"))?
        else {
            continue;
        };
        let meta = file.metadata().with_context(|| format!("stat {rel}"))?;
        if meta.is_dir() {
            continue; // submodule
        }
        ensure!(meta.is_file(), "unsupported tracked file type: {rel}");
        ensure!(entries.len() < MAX_ENTRIES, "snapshot has more than {MAX_ENTRIES} files");
        total += (4 + rel.len() + 1 + 8) as u64;
        let mut data = Vec::new();
        file.take(max_bytes.saturating_sub(total) + 1).read_to_end(&mut data).with_context(|| format!("read {rel}"))?;
        total += data.len() as u64;
        ensure!(total <= max_bytes, "snapshot exceeds {max_bytes} bytes");
        entries.push((rel.to_string(), meta.permissions().mode() & 0o111 != 0, data));
    }
    Ok(encode(&entries))
}

/// Opens `rel` read-only beneath `root` one component at a time, refusing a symlink anywhere in the path.
/// Returns `None` when the path no longer exists.
fn open_beneath(root: &fs::File, rel: &str) -> io::Result<Option<fs::File>> {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|c| c.is_empty() || *c == "." || *c == "..") {
        return Err(io::Error::new(ErrorKind::InvalidInput, format!("invalid relative path {rel:?}")));
    }
    let mut dir: Option<OwnedFd> = None;
    for (i, part) in parts.iter().enumerate() {
        let name = CString::new(*part).map_err(io::Error::other)?;
        let flags = if i + 1 < parts.len() {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        } else {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC
        };
        let at = dir.as_ref().map_or(root.as_raw_fd(), |d| d.as_raw_fd());
        // SAFETY: valid directory fd and a NUL-terminated single path component.
        let fd = unsafe { libc::openat(at, name.as_ptr(), flags) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == ErrorKind::NotFound { Ok(None) } else { Err(e) };
        }
        // SAFETY: openat returned a new descriptor owned from here on.
        dir = Some(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    Ok(dir.map(fs::File::from))
}

pub(crate) fn encode(entries: &[(String, bool, Vec<u8>)]) -> Vec<u8> {
    let mut b = MAGIC.to_vec();
    for (path, exec, data) in entries {
        b.extend_from_slice(&(path.len() as u32).to_be_bytes());
        b.extend_from_slice(path.as_bytes());
        b.push(u8::from(*exec));
        b.extend_from_slice(&(data.len() as u64).to_be_bytes());
        b.extend_from_slice(data);
    }
    b.extend_from_slice(&0u32.to_be_bytes());
    b
}

pub(crate) fn decode(buf: &[u8], max_total: u64, mut f: impl FnMut(&Path, bool, &[u8]) -> Result<()>) -> Result<()> {
    let mut paths = std::collections::BTreeSet::new();
    let mut rest = buf.strip_prefix(MAGIC).context("bad snapshot header")?;
    let (mut total, mut count) = (0u64, 0usize);
    loop {
        let n = u32::from_be_bytes(take(&mut rest, 4)?.try_into()?) as usize;
        if n == 0 {
            ensure!(rest.is_empty(), "trailing bytes after snapshot");
            return Ok(());
        }
        ensure!(n <= MAX_PATH, "snapshot path too long");
        let path = safe_rel_path(std::str::from_utf8(take(&mut rest, n)?).context("snapshot path is not UTF-8")?)?;
        ensure!(paths.insert(path.clone()), "duplicate snapshot path");
        let mode = take(&mut rest, 1)?[0];
        ensure!(mode <= 1, "bad snapshot entry mode");
        let len = u64::from_be_bytes(take(&mut rest, 8)?.try_into()?);
        total = total.saturating_add(len);
        count += 1;
        ensure!(total <= max_total && count <= MAX_ENTRIES, "snapshot too large");
        f(&path, mode == 1, take(&mut rest, usize::try_from(len)?)?)?;
    }
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    ensure!(b.len() >= n, "truncated snapshot");
    let (head, tail) = b.split_at(n);
    *b = tail;
    Ok(head)
}

/// Extracts into an empty `dest`, creating only real directories and new regular files.
fn unpack(buf: &[u8], dest: &Path, max_total: u64) -> Result<()> {
    decode(buf, max_total, |rel, exec, data| {
        let mut dir = dest.to_path_buf();
        for c in rel.parent().into_iter().flat_map(Path::components) {
            dir.push(c);
            match fs::DirBuilder::new().mode(0o755).create(&dir) {
                Ok(()) => {}
                Err(e)
                    if e.kind() == ErrorKind::AlreadyExists && fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) => {
                }
                Err(e) => return Err(e).with_context(|| format!("create {}", rel.display())),
            }
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if exec { 0o755 } else { 0o644 })
            .custom_flags(libc::O_NOFOLLOW)
            .open(dest.join(rel))
            .and_then(|mut f| f.write_all(data))
            .with_context(|| format!("write {}", rel.display()))
    })
}

fn safe_rel_path(p: &str) -> Result<PathBuf> {
    let ok = !p.is_empty()
        && p.len() <= MAX_PATH
        && !p.starts_with('/')
        && !p.contains(['\0', '\\'])
        && p.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && !c.eq_ignore_ascii_case(".git"));
    ensure!(ok, "unsafe snapshot path {p:?}");
    Ok(PathBuf::from(p))
}

fn read_tail(mut r: impl Read, cap: usize) -> Vec<u8> {
    let (mut buf, mut chunk, mut dropped) = (Vec::new(), [0u8; 8192], false);
    loop {
        match r.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 2 * cap {
                    buf.drain(..buf.len() - cap);
                    dropped = true;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    if buf.len() > cap {
        buf.drain(..buf.len() - cap);
        dropped = true;
    }
    if dropped {
        buf.splice(0..0, b"[output truncated]\n".iter().copied());
    }
    buf
}

/// Spawns `cmd` under a per-job supervisor as PID 1 of a new user and PID namespace,
/// with the caller's uid and gid mapped to themselves and at most `MAX_JOB_TASKS` tasks.
/// The returned `Child` is the supervisor. It exits only after PID 1 has been reaped,
/// and the kernel empties a PID namespace before its PID 1 can be reaped, so no
/// descendant outlives `Child::wait`. Dropping the returned fd, or the caller dying,
/// makes the supervisor kill the job. Fails when the namespaces cannot be created.
fn spawn_contained(cmd: &mut Command) -> io::Result<(Child, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for both descriptors.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 returned two new descriptors owned from here on.
    let (ctl_read, ctl_write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let ctl = ctl_read.as_raw_fd();
    // SAFETY: geteuid and getegid cannot fail.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let maps = [
        (c"/proc/self/setgroups", b"deny".to_vec()),
        (c"/proc/self/uid_map", format!("{uid} {uid} 1").into_bytes()),
        (c"/proc/self/gid_map", format!("{gid} {gid} 1").into_bytes()),
    ];
    // SAFETY: the closure runs in the forked child and makes only async-signal-safe
    // syscalls on data prepared before the fork.
    unsafe {
        cmd.pre_exec(move || {
            if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWPID) != 0 {
                return Err(io::Error::last_os_error());
            }
            for (path, data) in &maps {
                let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                let ok = fd >= 0 && libc::write(fd, data.as_ptr().cast(), data.len()) == data.len() as isize;
                let err = io::Error::last_os_error();
                if fd >= 0 {
                    libc::close(fd);
                }
                if !ok {
                    return Err(err);
                }
            }
            // Set after unshare so the cap counts only this job's tasks.
            let tasks =
                libc::rlimit { rlim_cur: MAX_JOB_TASKS as libc::rlim_t, rlim_max: MAX_JOB_TASKS as libc::rlim_t };
            if libc::setrlimit(libc::RLIMIT_NPROC, &tasks) != 0 {
                return Err(io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(io::Error::last_os_error()),
                0 => {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                }
                job => supervise(job, ctl),
            }
        });
    }
    let child = cmd.spawn()?;
    drop(ctl_read);
    Ok((child, ctl_write))
}

/// Body of the forked supervisor. Waits for the job, or kills it once `ctl` reports EOF,
/// then exits the way the job did. Async-signal-safe calls only; never returns.
fn supervise(job: libc::pid_t, ctl: RawFd) -> ! {
    let interrupted = || io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
    // SAFETY: plain syscalls on this process's own descriptors and child.
    unsafe {
        // Drop inherited fds, including the control write end and the spawn error pipe.
        let keep = ctl as libc::c_uint;
        let closed = (keep == 0
            || libc::syscall(libc::SYS_close_range, 0 as libc::c_uint, keep - 1, 0 as libc::c_uint) == 0)
            && libc::syscall(libc::SYS_close_range, keep + 1, libc::c_uint::MAX, 0 as libc::c_uint) == 0;
        if !closed {
            for fd in (0..1 << 16).filter(|&fd| fd != ctl) {
                libc::close(fd);
            }
        }
        let mut status = 0;
        loop {
            let r = libc::waitpid(job, &mut status, libc::WNOHANG);
            if r == job {
                break;
            }
            if r < 0 && !interrupted() {
                libc::_exit(125);
            }
            let mut p = libc::pollfd { fd: ctl, events: libc::POLLIN, revents: 0 };
            if libc::poll(&mut p, 1, 50) > 0 {
                libc::kill(job, libc::SIGKILL);
                while libc::waitpid(job, &mut status, 0) < 0 && interrupted() {}
                break;
            }
        }
        if libc::WIFSIGNALED(status) {
            let sig = libc::WTERMSIG(status);
            libc::signal(sig, libc::SIG_DFL);
            libc::kill(libc::getpid(), sig);
        }
        libc::_exit(if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) })
    }
}

fn get_job(db: &Connection, id: i64, now: i64) -> Result<JobStatus> {
    db.query_row(&format!("SELECT {COLS} FROM forge_jobs WHERE id = ?1"), [id], |r| row_job(r, now))
        .optional()?
        .with_context(|| format!("job {id} not found"))
}

fn row_job(r: &Row<'_>, now: i64) -> rusqlite::Result<JobStatus> {
    let mut job = JobStatus {
        model_usage: r.get::<_, Option<String>>(16)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        id: r.get(0)?,
        repo: r.get(1)?,
        recipe: r.get(2)?,
        snapshot: r.get(3)?,
        origin: r.get(4)?,
        state: r.get(5)?,
        attempts: r.get(6)?,
        cancel_requested: r.get(7)?,
        exit_code: r.get(8)?,
        error: r.get(9)?,
        output: r.get(10)?,
        created_ms: r.get(11)?,
        updated_ms: r.get(12)?,
        worker: None,
        batch_id: None,
        dispatch_error: None,
        started_ms: r.get(14)?,
        lease_until_ms: r.get(13)?,
        deadline_ms: r.get(15)?,
        diagnostic: None,
        agent: None,
        log: None,
        timing: None,
    };
    job.measure_at(now);
    Ok(job)
}

fn token(kind: &str, s: &str) -> Result<()> {
    token_with(kind, s, b"")
}

fn token_with(kind: &str, s: &str, extra: &[u8]) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b) || extra.contains(&b));
    ensure!(ok, "invalid {kind}: {s:?}");
    Ok(())
}

fn digest_hex(s: &str) -> Result<()> {
    ensure!(s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')), "invalid snapshot digest");
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hostname() -> Option<String> {
    let mut b = [0u8; 256];
    // SAFETY: buffer and length match.
    if unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len()) } != 0 {
        return None;
    }
    let n = b.iter().position(|&c| c == 0)?;
    String::from_utf8(b[..n].to_vec()).ok().filter(|s| !s.is_empty())
}

fn free_disk(p: &Path) -> Option<u64> {
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs is plain data; zeroed is a valid initial value.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

fn avail_ram() -> Option<u64> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let kb = info
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(kb * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn tmpdir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "forge-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn recipe(name: &str, script: &str, timeout_ms: u64, retry_safe: bool, requires: &[&str]) -> Recipe {
        Recipe {
            name: name.into(),
            purpose: None,
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![],
            timeout_ms,
            mem_bytes: 1 << 30,
            cpu_secs: 10,
            max_file_bytes: 1 << 20,
            retry_safe,
            requires: requires.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn config(d: &Path) -> ForgeConfig {
        ForgeConfig {
            data_dir: d.join("data"),
            workspace_root: d.join("ws"),
            local_role: Role::Worker,
            trusted_worker: Some("guest".into()),
            capabilities: vec!["sh".into()],
            repos: vec![
                TrustedRepo {
                    name: "app".into(),
                    recipes: ["cat", "sleep", "noisy", "flaky", "gpu"].map(String::from).to_vec(),
                },
                TrustedRepo { name: "other".into(), recipes: vec![] },
            ],
            recipes: vec![
                recipe("cat", "cat hello.txt; echo $HOME | grep -q /tmp$", 5000, false, &["sh"]),
                recipe("sleep", "sleep 5", 200, false, &[]),
                recipe("noisy", "yes x | head -c 100000", 5000, false, &[]),
                recipe("flaky", "true", 5000, true, &[]),
                recipe("gpu", "true", 5000, false, &["gpu"]),
                recipe("secret", "id", 5000, false, &[]),
            ],
            lease_ms: 60_000,
            min_free_disk_bytes: 1,
            min_free_ram_bytes: 1,
            max_output_bytes: 1024,
            max_snapshot_bytes: 1 << 20,
        }
    }

    fn forge() -> (Forge, PathBuf) {
        let d = tmpdir();
        (Forge::open(config(&d)).unwrap(), d)
    }

    fn healthy() -> HostFacts {
        HostFacts {
            hostname: Some("guest".into()),
            hypervisor: false,
            free_disk: Some(1 << 40),
            avail_ram: Some(1 << 40),
        }
    }

    fn snap(f: &Forge, files: &[(&str, &[u8])]) -> String {
        let buf = encode(&files.iter().map(|(p, d)| (p.to_string(), false, d.to_vec())).collect::<Vec<_>>());
        f.receive(&buf[..], &hex(&Sha256::digest(&buf))).unwrap()
    }

    fn req(repo: &str, recipe: &str, snapshot: &str, key: &str) -> JobRequest {
        JobRequest {
            repo: repo.into(),
            recipe: recipe.into(),
            snapshot: snapshot.into(),
            idempotency_key: key.into(),
            origin: Origin::Web,
        }
    }

    fn entry(p: &str, data: &[u8]) -> (String, bool, Vec<u8>) {
        (p.into(), false, data.to_vec())
    }

    #[test]
    fn rejects_malicious_snapshot_paths() {
        for p in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "./a",
            "a/.",
            ".git/hooks/pre-commit",
            "sub/.GIT/config",
            "a\\..\\b",
            "a\0b",
        ] {
            assert!(safe_rel_path(p).is_err(), "{p:?}");
        }
        assert!(safe_rel_path("src/.github/ci.yml").is_ok());

        let (f, d) = forge();
        let duplicate = encode(&[entry("ok.txt", b"1"), entry("ok.txt", b"2")]);
        assert!(f.receive(&duplicate[..], &hex(&Sha256::digest(&duplicate))).is_err());
        let evil = encode(&[entry("ok.txt", b"1"), entry("../escape", b"x")]);
        let digest = hex(&Sha256::digest(&evil));
        assert!(f.receive(&evil[..], &digest).is_err());
        assert!(!f.snapshot_path(&digest).exists());

        let dest = |n: &str| {
            let p = d.join(n);
            fs::create_dir(&p).unwrap();
            p
        };
        assert!(unpack(&evil, &dest("a"), 1 << 20).is_err());
        assert!(!d.join("escape").exists());
        assert!(unpack(&encode(&[entry("f", b""), entry("f/g", b"")]), &dest("b"), 1 << 20).is_err());
        assert!(unpack(&encode(&[entry("f", b""), entry("f", b"")]), &dest("c"), 1 << 20).is_err());

        let planted = dest("d");
        fs::create_dir(d.join("outside")).unwrap();
        std::os::unix::fs::symlink(d.join("outside"), planted.join("link")).unwrap();
        std::os::unix::fs::symlink(d.join("outside/file"), planted.join("flink")).unwrap();
        assert!(unpack(&encode(&[entry("link/x", b"")]), &planted, 1 << 20).is_err());
        assert!(unpack(&encode(&[entry("flink", b"")]), &planted, 1 << 20).is_err());
        assert!(fs::read_dir(d.join("outside")).unwrap().next().is_none());

        assert!(unpack(&encode(&[entry("big", &[0; 2048])]), &dest("e"), 1024).is_err());
        let mut truncated = encode(&[entry("a", b"abc")]);
        truncated.truncate(truncated.len() - 6);
        assert!(decode(&truncated, 1 << 20, |_, _, _| Ok(())).is_err());
        let good = encode(&[entry("a", b"")]);
        assert!(f.receive(&good[..], &"0".repeat(64)).is_err());
    }

    #[test]
    fn idle_probe_observes_new_and_active_jobs_until_final() {
        let (f, _) = forge();
        assert!(f.idle_since(0).unwrap());
        let s = snap(&f, &[("hello.txt", b"hi")]);
        let id = f.submit(&req("app", "cat", &s, "new")).unwrap().job.id;
        assert!(!f.idle_since(0).unwrap());
        assert!(!f.idle_since(id).unwrap());
        f.cancel(id).unwrap();
        assert!(!f.idle_since(0).unwrap());
        assert!(f.idle_since(id).unwrap());
    }

    #[test]
    fn idempotent_submit_rejects_conflicting_reuse() {
        let (f, _) = forge();
        let s = snap(&f, &[("hello.txt", b"hi")]);
        let a = f.submit(&req("app", "cat", &s, "k1")).unwrap();
        let b = f.submit(&req("app", "cat", &s, "k1")).unwrap();
        assert!(!a.duplicate && b.duplicate);
        assert_eq!(a.job.id, b.job.id);
        assert!(f.submit(&req("app", "sleep", &s, "k1")).is_err());
        assert_eq!(f.list(None, 10).unwrap().len(), 1);
    }

    #[test]
    fn expired_lease_is_fenced_and_unsafe_job_not_retried() {
        let (f, _) = forge();
        let s = snap(&f, &[("hello.txt", b"hi")]);
        let unsafe_id = f.submit(&req("app", "cat", &s, "u")).unwrap().job.id;
        let safe_id = f.submit(&req("app", "flaky", &s, "s")).unwrap().job.id;
        let t0 = 1_000_000;
        let c1 = f.claim_at("w1", t0).unwrap().unwrap();
        let c2 = f.claim_at("w1", t0).unwrap().unwrap();
        assert_eq!((c1.id, c2.id), (unsafe_id, safe_id));
        assert!(f.claim_at("w2", t0).unwrap().is_none());

        let late = t0 + 60_001;
        assert!(f.renew_at(&c1, late).is_err());
        let c3 = f.claim_at("w2", late).unwrap().unwrap();
        assert_eq!(c3.id, safe_id);
        assert!(c3.fence > c2.fence);
        let failed = f.status(unsafe_id).unwrap();
        assert_eq!(failed.state, JobState::Failed);
        assert!(failed.error.unwrap().contains("not retried"));

        let ok = || Outcome { state: JobState::Succeeded, exit_code: Some(0), error: None, output: String::new() };
        assert!(f.finish_at(&c1, ok(), late).is_err());
        assert!(f.finish_at(&c2, ok(), late).is_err());
        f.finish_at(&c3, ok(), late).unwrap();
        let done = f.status(safe_id).unwrap();
        assert_eq!((done.state, done.attempts), (JobState::Succeeded, 2));
    }

    #[test]
    fn fails_closed_on_missing_health_or_low_headroom() {
        let (f, _) = forge();
        let s = snap(&f, &[("hello.txt", b"hi")]);
        let id = f.submit(&req("app", "cat", &s, "k")).unwrap().job.id;
        for facts in [
            HostFacts { avail_ram: Some(0), ..healthy() },
            HostFacts { free_disk: Some(0), ..healthy() },
            HostFacts { avail_ram: None, ..healthy() },
            HostFacts { free_disk: None, ..healthy() },
            HostFacts { hostname: None, ..healthy() },
        ] {
            assert!(f.work_once_with("w", &facts).is_err());
        }
        let job = f.status(id).unwrap();
        assert_eq!((job.state, job.attempts), (JobState::Queued, 0));

        let (g, _) = forge();
        let s = snap(&g, &[("x", b"")]);
        let id = g.submit(&req("app", "gpu", &s, "k")).unwrap().job.id;
        assert!(g.work_once_with("w", &healthy()).unwrap_err().to_string().contains("capability"));
        let job = g.status(id).unwrap();
        assert_eq!((job.state, job.attempts), (JobState::Queued, 0));
    }

    #[test]
    fn refuses_unauthorized_submission_and_execution() {
        let (f, d) = forge();
        let s = snap(&f, &[("hello.txt", b"hi")]);
        assert!(f.submit(&req("app", "secret", &s, "a")).is_err());
        assert!(f.submit(&req("nope", "cat", &s, "b")).is_err());
        assert!(f.submit(&req("other", "cat", &s, "c")).is_err());
        assert!(f.submit(&req("app", "cat;id", &s, "d")).is_err());
        assert!(f.submit(&req("app", "cat", &"a".repeat(64), "e")).is_err());
        assert!(f.submit(&req("app", "cat", &s, "$(id)")).is_err());
        let id = f.submit(&req("app", "cat", &s, "ok")).unwrap().job.id;

        assert!(f.work_once_with("w", &HostFacts { hostname: Some("intruder".into()), ..healthy() }).is_err());
        assert!(f.work_once_with("w", &HostFacts { hypervisor: true, ..healthy() }).is_err());
        for (role, trusted) in
            [(Role::Protected, Some("guest")), (Role::Hypervisor, Some("guest")), (Role::Worker, None)]
        {
            let cfg = ForgeConfig { local_role: role, trusted_worker: trusted.map(String::from), ..config(&d) };
            assert!(Forge::open(cfg).unwrap().work_once_with("w", &healthy()).is_err());
        }
        let job = f.status(id).unwrap();
        assert_eq!((job.state, job.attempts), (JobState::Queued, 0));
    }

    #[test]
    fn only_recipe_counters_reach_the_job_and_history() {
        let d = tmpdir();
        let mut cfg = config(&d);
        cfg.recipes[0].argv[2] =
            r#"echo '[{"model":"oak","input_tokens":200,"output_tokens":73}]' > "$FORGE_MODEL_USAGE""#.into();
        let f = Forge::open(cfg).unwrap();
        f.submit(&req("app", "cat", &snap(&f, &[("hello", b"ok")]), "usage")).unwrap();
        let job = f.work_once_with("w", &healthy()).unwrap().unwrap();
        assert_eq!(
            job.model_usage,
            [ModelUsage { model: "oak".into(), input_tokens: Some(200), output_tokens: Some(73) }]
        );
        assert_eq!(f.list(None, 1).unwrap()[0].model_usage, job.model_usage);
        let path = d.join("bad");
        for bad in [
            r#"[{"model":"oak","prompt":"private"}]"#,
            r#"[{"model":"oak"},{"model":"oak"}]"#,
            r#"[{"model":"../file"}]"#,
            r#"[{"model":"oak","output_tokens":-1}]"#,
        ] {
            fs::write(&path, bad).unwrap();
            assert!(usage::report(&fs::File::open(&path).unwrap()).is_none());
        }
    }

    #[test]
    fn runs_recipes_isolated_with_limits() {
        let (f, _) = forge();
        let s = snap(&f, &[("hello.txt", b"hi from snapshot\n")]);
        for (recipe, key) in [("cat", "1"), ("sleep", "2"), ("noisy", "3")] {
            f.submit(&req("app", recipe, &s, key)).unwrap();
        }
        let ok = f.work_once_with("w", &healthy()).unwrap().unwrap();
        assert_eq!((ok.state, ok.exit_code), (JobState::Succeeded, Some(0)), "{ok:?}");
        assert!(ok.output.unwrap().contains("hi from snapshot"));

        let slow = f.work_once_with("w", &healthy()).unwrap().unwrap();
        assert_eq!(slow.state, JobState::Failed);
        assert!(slow.error.unwrap().contains("timed out"));

        let noisy = f.work_once_with("w", &healthy()).unwrap().unwrap();
        let out = noisy.output.unwrap();
        assert!(out.starts_with("[output truncated]") && out.len() <= 1024 + 64);

        assert!(f.work_once_with("w", &healthy()).unwrap().is_none());
        assert!(fs::read_dir(&f.cfg.workspace_root).unwrap().next().is_none());
    }

    /// Pids of live processes whose argv contains `mark`.
    fn marked(mark: &str) -> Vec<i32> {
        let procs = fs::read_dir("/proc").unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok());
        procs
            .filter(|pid| {
                fs::read(format!("/proc/{pid}/cmdline"))
                    .is_ok_and(|c| c.split(|&b| b == 0).any(|a| a == mark.as_bytes()))
            })
            .collect()
    }

    #[test]
    fn detached_descendants_die_with_the_job() {
        let d = tmpdir();
        let mark = format!("forge-mark-{}", std::process::id());
        let detach = format!("setsid sh -c 'sleep 30; :' {mark} </dev/null >/dev/null 2>&1 &");
        let mut cfg = config(&d);
        cfg.lease_ms = 300;
        cfg.repos[0].recipes = ["exits", "hangs", "waits"].map(String::from).to_vec();
        cfg.recipes = vec![
            recipe("exits", &format!("{detach} sleep 0.2"), 5000, false, &[]),
            recipe("hangs", &format!("{detach} sleep 30"), 500, false, &[]),
            recipe("waits", &format!("{detach} sleep 30"), 10_000, false, &[]),
        ];
        let f = Forge::open(cfg).unwrap();
        let s = snap(&f, &[("x", b"")]);
        let mut results = Vec::new();
        thread::scope(|scope| {
            for (recipe, key) in [("exits", "1"), ("hangs", "2"), ("waits", "3")] {
                let id = f.submit(&req("app", recipe, &s, key)).unwrap().job.id;
                let (f, mark) = (&f, &mark);
                let canceller = (recipe == "waits").then(|| {
                    scope.spawn(move || {
                        let started = Instant::now();
                        while (f.status(id).unwrap().state != JobState::Running || marked(mark).is_empty())
                            && started.elapsed() < Duration::from_secs(5)
                        {
                            thread::sleep(POLL);
                        }
                        f.cancel(id).unwrap();
                    })
                });
                let job = f.work_once_with("w", &healthy()).unwrap().unwrap();
                if let Some(c) = canceller {
                    c.join().unwrap();
                }
                results.push((job.state, marked(mark)));
            }
        });
        let leaked = marked(&mark);
        for pid in &leaked {
            // SAFETY: plain syscall; cleans up after a failed assertion below.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        let states: Vec<_> = results.iter().map(|r| r.0).collect();
        assert_eq!(states, [JobState::Succeeded, JobState::Failed, JobState::Cancelled]);
        assert!(results.iter().all(|r| r.1.is_empty()) && leaked.is_empty(), "leaked {results:?}");
    }

    #[test]
    fn cancels_queued_and_flags_running() {
        let (f, _) = forge();
        let s = snap(&f, &[("hello.txt", b"hi")]);
        let a = f.submit(&req("app", "cat", &s, "a")).unwrap().job.id;
        assert_eq!(f.cancel(a).unwrap().state, JobState::Cancelled);
        assert!(f.cancel(a).is_err());
        f.submit(&req("app", "cat", &s, "b")).unwrap();
        let c = f.claim_at("w", now_ms()).unwrap().unwrap();
        let job = f.cancel(c.id).unwrap();
        assert!(job.cancel_requested && job.state == JobState::Running);
        assert!(f.renew_at(&c, now_ms()).unwrap());
    }

    #[test]
    fn stop_wins_the_race_with_child_exit_and_late_workers_cannot_publish_success() {
        let (f, _) = forge();
        let s = snap(&f, &[("hello.txt", b"hi")]);
        let success = || Outcome { state: JobState::Succeeded, exit_code: Some(0), error: None, output: String::new() };
        for key in ["stop", "lost"] {
            let id = f.submit(&req("app", "cat", &s, key)).unwrap().job.id;
            let now = now_ms();
            let c = f.claim_at("w", now).unwrap().unwrap();
            if key == "stop" {
                f.cancel(id).unwrap();
                f.finish_at(&c, success(), now_ms()).unwrap();
                let stopped = f.status(id).unwrap();
                assert_eq!((stopped.state, stopped.exit_code), (JobState::Cancelled, None));
            } else {
                assert!(f.finish_at(&c, success(), now + 60_001).is_err());
                let lost = f.status(id).unwrap();
                assert_eq!(lost.state, JobState::Failed);
                assert!(lost.error.unwrap().starts_with("lease expired"));
            }
        }
    }

    #[test]
    fn packs_only_tracked_files() {
        let d = tmpdir();
        let git = |args: &[&str]| {
            assert!(Command::new("git").arg("-C").arg(&d).args(args).output().unwrap().status.success())
        };
        git(&["init", "-q"]);
        fs::create_dir(d.join("src")).unwrap();
        fs::write(d.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(d.join("untracked.txt"), "no").unwrap();
        git(&["add", "src/main.rs"]);
        let snap = pack_tracked(&d, 1 << 20).unwrap();
        let mut seen = Vec::new();
        decode(&snap, 1 << 20, |p, _, data| {
            seen.push((p.to_path_buf(), data.to_vec()));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, vec![(PathBuf::from("src/main.rs"), b"fn main() {}".to_vec())]);
        assert_eq!(snap.len(), pack_tracked(&d, snap.len() as u64).unwrap().len());
        assert!(pack_tracked(&d, snap.len() as u64 - 1).is_err());

        let outside = tmpdir();
        fs::write(outside.join("main.rs"), "secret").unwrap();
        fs::rename(d.join("src"), d.join("moved")).unwrap();
        std::os::unix::fs::symlink(&outside, d.join("src")).unwrap();
        assert!(pack_tracked(&d, 1 << 20).is_err());
    }

    #[test]
    fn open_beneath_walks_without_links() {
        let d = tmpdir();
        fs::create_dir(d.join("a")).unwrap();
        fs::write(d.join("a/f"), "x").unwrap();
        std::os::unix::fs::symlink(d.join("a/f"), d.join("a/l")).unwrap();
        let root = fs::File::open(&d).unwrap();
        assert!(open_beneath(&root, "a/f").unwrap().is_some());
        assert!(open_beneath(&root, "a/missing").unwrap().is_none());
        assert!(open_beneath(&root, "a/l").is_err());
        for bad in ["", "/a/f", "a//f", "./a/f", "a/../a/f", "a/f/"] {
            assert!(open_beneath(&root, bad).is_err(), "{bad:?}");
        }
    }
}
