//! Durable routing for opt-in pools. Reserve an entire request in one transaction,
//! then deliver each part once. A lost SSH reply is reconciled by key on that same worker.
use super::*;
use crate::forge::Capacity;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::BTreeSet;
use std::os::unix::fs::DirBuilderExt;

const FIRST_ID: i64 = 1_000_000_000_000;
pub(super) const PROBE: Duration = Duration::from_secs(10);
const PENDING: &str = "delivery unconfirmed";
const STATIC_MISSING: &str = "static validation receipt unavailable";
const SSH_MISSING: &str = "worker has no receipt for this submission";
const DELIVERY_WINDOW: Duration = SUBMIT_TIMEOUT.saturating_add(RPC_TIMEOUT);
const EXPIRED: &str = "deadline elapsed; worker outcome unavailable";
const OFFLINE: &str = "worker status unavailable";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkerConfig {
    id: String,
    trusted_worker: Option<String>,
    offload: Option<OffloadTarget>,
    rpc_argv: Option<Vec<String>>,
    static_socket: Option<PathBuf>,
    static_uid: Option<u32>,
    #[serde(default)]
    legacy: bool,
    max_active: Option<u64>,
}

enum Target {
    Ssh { host: String, remote: Remote },
    Static { path: PathBuf, uid: u32 },
}

struct Worker {
    target: Target,
    max_active: u64,
}

pub(super) struct Pool {
    pub path: PathBuf,
    pub batch_recipes: Vec<String>,
    workers: BTreeMap<String, Worker>,
    legacy: Option<String>,
    config: ForgeConfig,
}

#[derive(Serialize)]
pub(super) struct WorkerOption {
    id: String,
    online: bool,
    active: Option<u64>,
    cpu_free: Option<f64>,
    ram_free_bytes: Option<u64>,
    recipes: Vec<Eligibility>,
}

#[derive(Serialize)]
struct Eligibility {
    repo: String,
    recipe: String,
    eligible: bool,
    reason: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Batch {
    id: i64,
    repo: String,
    snapshot: String,
    state: &'static str,
    pub parts: Vec<JobStatus>,
    pub duplicate: bool,
}

impl Batch {
    fn new(parts: Vec<JobStatus>, duplicate: bool) -> Self {
        let j = &parts[0];
        let state = if parts.iter().any(|j| j.dispatch_error.is_some() || j.state == JobState::Unknown) {
            "unknown"
        } else if parts.iter().any(|j| j.state == JobState::Running) {
            "running"
        } else if parts.iter().any(|j| j.state == JobState::Queued) {
            "queued"
        } else if parts.iter().all(|p| p.state == j.state) {
            j.state.as_str()
        } else {
            "partial"
        };
        Self {
            id: j.batch_id.unwrap_or(j.id),
            repo: j.repo.clone(),
            snapshot: j.snapshot.clone(),
            state,
            parts,
            duplicate,
        }
    }
}

impl Worker {
    // Capacity is sampled on demand by the worker. Its age is bounded by
    // the timed RPC, independent of the wall time reported in its reply.
    fn probe(&self, legacy_key: Option<&str>) -> Option<Capacity> {
        match &self.target {
            Target::Static { path, uid } => static_check::capacity(path, *uid).ok(),
            Target::Ssh { remote, .. } => {
                let flags: Vec<_> = legacy_key.map(|k| ("--legacy-key", k)).into_iter().collect();
                match remote.call(&remote.rpc_argv, &["capacity"], &flags, vec![], PROBE).ok()? {
                    Reply::Capacity(c) => Some(c),
                    _ => None,
                }
            }
        }
    }

    fn blocked(
        &self,
        cap: Option<&Capacity>,
        recipe: &forge::Recipe,
        repo: &str,
        size: u64,
        reserved: u64,
    ) -> Option<String> {
        let Some(c) = cap else { return Some("worker unreachable or invalid probe".into()) };
        let reason = match &self.target {
            Target::Static { .. } if repo != static_check::REPO || recipe.name != static_check::RECIPE => {
                "static web validation only"
            }
            Target::Ssh { host, .. } if &c.hostname != host => "trusted hostname mismatch",
            _ if c.sampled_ms <= 0 => "stale capacity sample",
            _ if c.blocked.is_some() => return c.blocked.clone(),
            _ if !c.repos.iter().any(|r| r.name == repo && r.recipes.contains(&recipe.name)) => {
                "recipe unavailable for repository"
            }
            _ if recipe.requires.iter().any(|req| !c.capabilities.contains(req)) => "missing required capability",
            _ if c.unavailable.contains(&recipe.name) => "worker lacks recipe capability or executable",
            _ if size > c.max_snapshot_bytes => "snapshot exceeds worker limit",
            _ if c.ram_free_bytes.is_none() => "RAM headroom unknown",
            _ if c.cpu_free.is_some_and(|v| v <= 0.0) => "CPU saturated",
            _ if c.active.saturating_add(reserved) >= self.max_active => "worker queue full",
            _ => return None,
        };
        Some(reason.into())
    }
}

type Samples = BTreeMap<String, Option<Capacity>>;

impl Pool {
    pub fn open(workers: Vec<WorkerConfig>, config: ForgeConfig, batch_recipes: Vec<String>) -> Result<Self> {
        ensure!(
            workers.len() <= 16 && config.data_dir.is_absolute(),
            "pool needs at most 16 workers and absolute data_dir"
        );
        let path = config.data_dir.join("forge-routes.db");
        let mut seen = BTreeSet::new();
        for name in &batch_recipes {
            ensure!(seen.insert(name) && config.repos.iter().any(|r| r.recipes.contains(name)), "invalid batch recipe");
        }
        let mut pool = Self { path, batch_recipes, workers: BTreeMap::new(), legacy: None, config };
        let mut hosts = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        for w in workers {
            ensure!(
                token(&w.id, b"")
                    && w.id.len() <= 64
                    && !w.id.eq_ignore_ascii_case("auto")
                    && aliases.insert(w.id.to_ascii_lowercase()),
                "invalid or duplicate pool id"
            );
            let max_active = w.max_active.unwrap_or(8);
            ensure!(max_active > 0, "invalid queue bound");
            let target = match (w.trusted_worker, w.offload, w.rpc_argv, w.static_socket, w.static_uid) {
                (Some(host), Some(t), Some(rpc_argv), None, None) => {
                    ensure!(
                        token(&host, b"") && hosts.insert(host.to_ascii_lowercase()),
                        "invalid or duplicate worker hostname"
                    );
                    let remote = Remote { ssh_host: t.ssh_host, receive_argv: t.remote_argv, rpc_argv };
                    remote.command(&remote.receive_argv, &[], &[])?;
                    remote.command(&remote.rpc_argv, &[], &[])?;
                    if w.legacy {
                        ensure!(pool.legacy.replace(w.id.clone()).is_none(), "duplicate legacy queue");
                    }
                    Target::Ssh { host, remote }
                }
                (None, None, None, Some(path), Some(uid)) if path.is_absolute() && uid > 0 && !w.legacy => {
                    ensure!(hosts.insert("@static".into()), "multiple local static workers");
                    Target::Static { path, uid }
                }
                _ => bail!("invalid pool worker {}", w.id),
            };
            pool.workers.insert(w.id, Worker { target, max_active });
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&pool.config.data_dir)?;
        let db = pool.db()?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS routes (
                id INTEGER PRIMARY KEY, request TEXT NOT NULL, fingerprint TEXT NOT NULL,
                run INTEGER NOT NULL, worker TEXT NOT NULL, worker_key TEXT NOT NULL UNIQUE,
                data TEXT NOT NULL, pending INTEGER NOT NULL, active INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS requests ON routes(request);
            CREATE INDEX IF NOT EXISTS runs ON routes(run);
            CREATE INDEX IF NOT EXISTS active ON routes(active,id);",
        )?;
        pool.settle()?;
        Ok(pool)
    }

    pub(super) fn settle(&self) -> Result<()> {
        let db = self.db()?;
        let now = forge::now_ms();
        // Tolerate old routes without an explicit deadline, but never reserve capacity forever.
        db.execute("UPDATE routes SET active=0,pending=0,
            data=json_set(data,'$.state','unknown','$.dispatch_error',?2,'$.updated_ms',?1)
            WHERE active=1 AND coalesce(json_extract(data,'$.deadline_ms'),json_extract(data,'$.created_ms')+86400000)<=?1",
            params![now,EXPIRED])?;
        prune(&db)?;
        Ok(())
    }

    fn db(&self) -> Result<Connection> {
        let db = Connection::open(&self.path)?;
        db.busy_timeout(Duration::from_secs(15))?;
        Ok(db)
    }

    fn samples(&self, key: Option<&str>) -> Samples {
        thread::scope(|scope| {
            let probes: Vec<_> = self
                .workers
                .iter()
                .map(|(id, w)| (id, scope.spawn(move || w.probe(key.filter(|_| self.legacy.as_ref() == Some(id))))))
                .collect();
            probes.into_iter().map(|(id, t)| (id.clone(), t.join().unwrap_or(None))).collect()
        })
    }

    fn recipe(&self, name: &str) -> &forge::Recipe {
        self.config.recipes.iter().find(|r| r.name == name).expect("validated recipe")
    }

    pub fn options(&self, repos: &[TrustedRepo]) -> Vec<WorkerOption> {
        let samples = self.samples(None);
        let reservations = self.db().and_then(|db| pending(&db));
        self.workers
            .iter()
            .map(|(id, w)| {
                let cap = samples[id].as_ref();
                let mut recipes = vec![];
                let reserved = reservations.as_ref().ok().and_then(|r| r.get(id)).copied().unwrap_or(0);
                for repo in repos {
                    for name in &repo.recipes {
                        let reason = if reservations.is_err() {
                            Some("reservation store unavailable".into())
                        } else {
                            w.blocked(cap, self.recipe(name), &repo.name, 0, reserved)
                        };
                        recipes.push(Eligibility {
                            repo: repo.name.clone(),
                            recipe: name.clone(),
                            eligible: reason.is_none(),
                            reason,
                        });
                    }
                }
                WorkerOption {
                    id: id.clone(),
                    online: cap.is_some_and(|c| c.sampled_ms > 0),
                    active: cap.map(|c| c.active.saturating_add(reserved)),
                    cpu_free: cap.and_then(|c| c.cpu_free),
                    ram_free_bytes: cap.and_then(|c| c.ram_free_bytes),
                    recipes,
                }
            })
            .collect()
    }

    fn place(
        &self,
        samples: &Samples,
        mut reserved: BTreeMap<String, u64>,
        repo: &str,
        recipes: &[String],
        size: u64,
        pin: Option<&str>,
    ) -> Result<Vec<String>, ApiError> {
        // Place scarce recipes first so flexible checks leave room for specialists.
        let mut choices = Vec::new();
        for (index, name) in recipes.iter().enumerate() {
            let mut eligible = vec![];
            let mut reasons = vec![];
            for (id, w) in &self.workers {
                if pin.is_some_and(|p| p != id) {
                    continue;
                }
                let cap = samples[id].as_ref();
                if let Some(reason) = w.blocked(cap, self.recipe(name), repo, size, *reserved.get(id).unwrap_or(&0)) {
                    reasons.push(format!("{id}: {reason}"));
                } else {
                    eligible.push((id, cap.unwrap()));
                }
            }
            if eligible.is_empty() {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    format!("no eligible worker for {name}: {}", reasons.join(", ")),
                ));
            }
            choices.push((index, eligible));
        }
        choices.sort_by_key(|(_, e)| e.len());
        let mut plan = vec![String::new(); recipes.len()];
        for (idx, eligible) in choices {
            let active = |id: &str, c: &Capacity| c.active.saturating_add(*reserved.get(id).unwrap_or(&0));
            let Some((id, _)) = eligible
                .into_iter()
                .filter(|(id, c)| active(id, c) < self.workers[*id].max_active)
                .min_by(|(a, x), (b, y)| {
                    active(a, x)
                        .cmp(&active(b, y))
                        .then_with(|| y.cpu_free.partial_cmp(&x.cpu_free).unwrap_or(std::cmp::Ordering::Equal))
                        .then_with(|| y.ram_free_bytes.cmp(&x.ram_free_bytes))
                        .then_with(|| a.cmp(b))
                })
            else {
                return Err(ApiError::new(StatusCode::CONFLICT, "insufficient worker queue space"));
            };
            plan[idx] = id.clone();
            *reserved.entry(id.clone()).or_default() += 1;
        }
        Ok(plan)
    }

    pub fn submit(
        &self,
        jobs: &Jobs,
        repo: &str,
        recipes: &[String],
        key: &str,
        source: Source,
        pin: Option<&str>,
    ) -> Result<Batch, ApiError> {
        self.settle()?;
        let pin = pin.filter(|p| *p != "auto");
        if !token(key, b"") || pin.is_some_and(|id| !self.workers.contains_key(id)) {
            return Err(ApiError::bad_request("invalid key or unknown worker"));
        }
        let mut names = BTreeSet::new();
        for name in recipes {
            if !names.insert(name)
                || !jobs.repos.iter().any(|r| r.name == repo && r.recipes.contains(name))
                || (recipes.len() > 1 && !self.batch_recipes.contains(name))
            {
                return Err(ApiError::bad_request("unknown, repeated or unapproved recipe"));
            }
        }
        if self
            .db()?
            .query_row("SELECT count(*) FROM routes WHERE active=1", [], |r| r.get::<_, i64>(0))
            .map_err(anyhow::Error::from)?
            + recipes.len() as i64
            > forge::MAX_ACTIVE
        {
            self.read(Filter::List(0))?;
        }
        let snap = jobs.snapshot(repo, &source)?;
        let sha = hex(&Sha256::digest(&snap));
        let request = hex(&Sha256::digest(key));
        let fingerprint =
            hex(&Sha256::digest(serde_json::to_vec(&(repo, recipes, &sha, pin)).map_err(anyhow::Error::from)?));
        let mut db = self.db()?;
        // A write lock serializes the read of live queue counts and the reservation across CLI and HTTP.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(anyhow::Error::from)?;
        let existing: Option<(i64, String)> = tx
            .query_row("SELECT run,fingerprint FROM routes WHERE request=?1 LIMIT 1", [&request], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
            .map_err(anyhow::Error::from)?;
        if let Some((run, hash)) = existing {
            drop(tx);
            if hash != fingerprint {
                return Err(ApiError::new(StatusCode::CONFLICT, "idempotency key already used for another request"));
            }
            return Ok(Batch::new(self.read(Filter::Run(run))?, true));
        }
        let active: i64 = tx
            .query_row("SELECT count(*) FROM routes WHERE active=1", [], |r| r.get(0))
            .map_err(anyhow::Error::from)?;
        if active + recipes.len() as i64 > forge::MAX_ACTIVE {
            return Err(ApiError::new(StatusCode::CONFLICT, "Forge queue full; wait for a job to finish"));
        }
        let mut samples = self.samples(Some(key));
        // The first retry after upgrading a single queue may predate the routing DB.
        if let Some(worker) = &self.legacy
            && let Some(mut old) = samples.get_mut(worker).and_then(Option::as_mut).and_then(|c| c.legacy_job.take())
        {
            if recipes.len() != 1
                || old.repo != repo
                || old.recipe != recipes[0]
                || old.snapshot != sha
                || !(1..FIRST_ID).contains(&old.id)
                || pin.is_some_and(|id| id != worker)
            {
                return Err(ApiError::new(StatusCode::CONFLICT, "idempotency key already used for another request"));
            }
            old.worker = Some(worker.clone());
            return Ok(Batch::new(vec![redact(*old)], true));
        }
        let plan = self.place(&samples, pending(&tx)?, repo, recipes, snap.len() as u64, pin)?;
        let run: i64 = tx
            .query_row("SELECT coalesce(max(id)+1,?1) FROM routes", [FIRST_ID], |r| r.get(0))
            .map_err(anyhow::Error::from)?;
        let now = forge::now_ms();
        let mut routes = vec![];
        for (i, (recipe, worker)) in recipes.iter().zip(plan).enumerate() {
            let job = JobStatus {
                model_usage: vec![],
                id: run + i as i64,
                worker: Some(worker),
                repo: repo.into(),
                recipe: recipe.clone(),
                snapshot: sha.clone(),
                origin: source.origin,
                timing: None,
                started_ms: None,
                lease_until_ms: None,
                deadline_ms: source
                    .deadline
                    .or_else(|| Some(forge::deadline(source.origin, now, self.recipe(recipe).timeout_ms))),
                diagnostic: None,
                log: None,
                agent: None,
                state: JobState::Queued,
                attempts: 0,
                cancel_requested: false,
                exit_code: None,
                error: None,
                output: None,
                created_ms: now,
                updated_ms: now,
                batch_id: (recipes.len() > 1).then_some(run),
                dispatch_error: Some(PENDING.into()),
            };
            let route = Route {
                key: format!("{request}-{i}"),
                original: serde_json::to_string(&job).map_err(anyhow::Error::from)?,
                job,
            };
            route.reserve(&tx, &request, &fingerprint, run)?;
            routes.push(route);
        }
        tx.commit().map_err(anyhow::Error::from)?;
        thread::scope(|scope| {
            let handles: Vec<_> = routes.into_iter().map(|route| scope.spawn(|| self.dispatch(route, &snap))).collect();
            for h in handles {
                h.join().map_err(|_| anyhow!("dispatch thread failed"))??;
            }
            Ok::<_, anyhow::Error>(())
        })?;
        Ok(Batch::new(self.load(Filter::Run(run))?.into_iter().map(|r| r.job).collect(), false))
    }

    fn dispatch(&self, route: Route, snap: &[u8]) -> Result<()> {
        let j = &route.job;
        match &self.workers[route.worker()].target {
            Target::Static { path, uid } => {
                ensure!(j.repo == static_check::REPO && j.recipe == static_check::RECIPE, "invalid static route");
                let mut result = j.clone();
                result.dispatch_error = None;
                result.attempts = 1;
                result.started_ms = Some(forge::now_ms());
                let check = static_check::check(path, *uid, &j.snapshot, snap);
                result.updated_ms = forge::now_ms();
                result.exit_code = check.as_ref().ok().map(|ok| i32::from(!ok));
                result.state = match check {
                    Ok(true) => JobState::Succeeded,
                    Ok(false) => {
                        result.error = Some("web asset manifest or module reference check failed".into());
                        JobState::Failed
                    }
                    Err(_) => {
                        result.dispatch_error = Some(STATIC_MISSING.into());
                        JobState::Unknown
                    }
                };
                result.measure_at(result.updated_ms);
                if let Some(timing) = &mut result.timing {
                    timing.cached_at_ms = Some(result.updated_ms);
                }
                route.save(&self.db()?, &result)?;
            }
            Target::Ssh { host, remote } => {
                let budget = forge::remaining_ms(j.deadline_ms.context("missing delivery deadline")?).to_string();
                let flags = [
                    ("--budget-ms", budget.as_str()),
                    ("--repo", j.repo.as_str()),
                    ("--recipe", &j.recipe),
                    ("--key", &route.key),
                    ("--sha256", &j.snapshot),
                    ("--origin", j.origin.as_str()),
                    ("--trusted-worker", host),
                ];
                if let Ok(s) =
                    remote.call::<Submitted>(&remote.receive_argv, &[], &flags, snap.to_vec(), SUBMIT_TIMEOUT)
                    && let Some(result) = route.accept(s.job)
                {
                    route.save(&self.db()?, &result)?;
                }
            }
        }
        Ok(())
    }

    fn load(&self, filter: Filter) -> Result<Vec<Route>> {
        let db = self.db()?;
        let (condition, n) = match filter {
            Filter::Run(id) => ("run=?1 ORDER BY id", id),
            Filter::Job(id) => ("id=?1", id),
            Filter::List(limit) => {
                ("active=1 OR id IN (SELECT id FROM routes ORDER BY id DESC LIMIT ?1) ORDER BY id DESC", limit as i64)
            }
            Filter::State(state, limit) => {
                let mut q = db.prepare("SELECT worker_key, data FROM routes WHERE active=1
                    OR json_extract(data,'$.dispatch_error') IN (?3,?4) OR id IN
                    (SELECT id FROM routes WHERE json_extract(data,'$.state')=?1 ORDER BY id DESC LIMIT ?2) ORDER BY id DESC")?;
                return Ok(q
                    .query_map(params![state, limit, SSH_MISSING, EXPIRED], Route::row)?
                    .collect::<rusqlite::Result<_>>()?);
            }
        };
        let mut q = db.prepare(&format!("SELECT worker_key,data FROM routes WHERE {condition}"))?;
        Ok(q.query_map([n], Route::row)?.collect::<rusqlite::Result<_>>()?)
    }

    fn read(&self, filter: Filter) -> Result<Vec<JobStatus>, ApiError> {
        // Expiry releases capacity. Every reader can still reconcile a late
        // terminal receipt by its original worker key, without sending work.
        self.settle()?;
        let mut routes = self.load(filter)?;
        let mut groups = BTreeMap::<String, Vec<&mut Route>>::new();
        for r in &mut routes {
            if r.active() || matches!(r.job.dispatch_error.as_deref(), Some(SSH_MISSING | EXPIRED)) {
                groups.entry(r.worker().to_owned()).or_default().push(r)
            }
        }
        thread::scope(|scope| {
            let tasks: Vec<_> = groups
                .into_iter()
                .map(|(id, mut routes)| {
                    scope.spawn(move || -> Result<()> {
                        let db = self.db()?;
                        let target = self.workers.get(&id).map(|w| &w.target);
                        for chunk in routes.chunks_mut(128) {
                            // Give the original sender its full delivery window before trusting
                            // a missing key. A failed lookup tells us nothing about delivery.
                            let cutoff = forge::now_ms() - DELIVERY_WINDOW.as_millis() as i64;
                            let mut results = match target {
                                Some(Target::Ssh { remote, .. }) => {
                                    let flags: Vec<_> = chunk.iter().map(|r| ("--key", r.key.as_str())).collect();
                                    match remote.call(&remote.rpc_argv, &["lookup"], &flags, vec![], PROBE) {
                                        Ok(Reply::Lookup(found)) => Some(found),
                                        _ => None,
                                    }
                                }
                                _ => None,
                            };
                            for r in chunk {
                                let receipt = results.as_mut().and_then(|jobs| jobs.remove(&r.key));
                                let missing = match target {
                                    Some(Target::Static { .. }) => Some(STATIC_MISSING),
                                    Some(Target::Ssh { .. }) if results.is_some() && receipt.is_none() => {
                                        Some(SSH_MISSING)
                                    }
                                    _ => None,
                                };
                                if let Some(job) = receipt.and_then(|j| r.accept(j)).filter(|job| {
                                    !matches!(job.state, JobState::Queued | JobState::Running)
                                        || job.deadline_ms.is_none_or(|d| d > forge::now_ms())
                                }) {
                                    r.save(&db, &job)?;
                                    r.job = job;
                                } else if let Some(reason) = missing
                                    && r.job.created_ms <= cutoff
                                    && r.job.dispatch_error.as_deref() == Some(PENDING)
                                {
                                    let mut job = r.job.clone();
                                    job.state = JobState::Unknown;
                                    job.dispatch_error = Some(reason.into());
                                    job.updated_ms = forge::now_ms();
                                    r.save(&db, &job)?;
                                    r.job = job;
                                } else if r.job.dispatch_error.is_none() {
                                    r.job.dispatch_error = Some(OFFLINE.into());
                                }
                            }
                        }
                        Ok(())
                    })
                })
                .collect();
            for t in tasks {
                t.join().map_err(|_| anyhow!("status thread failed"))??;
            }
            Ok::<_, anyhow::Error>(())
        })?;
        Ok(routes.into_iter().map(|r| redact(r.job)).collect())
    }

    pub fn batch(&self, id: i64) -> Result<Batch, ApiError> {
        let parts = self.read(Filter::Run(id))?;
        if parts.len() < 2 {
            return Err(ApiError::not_found("no such batch"));
        }
        Ok(Batch::new(parts, false))
    }

    fn legacy(&self) -> Option<(&str, &Remote)> {
        let id = self.legacy.as_ref()?;
        match &self.workers[id].target {
            Target::Ssh { remote, .. } => Some((id, remote)),
            _ => None,
        }
    }

    pub(super) fn power_worker(&self, id: &str) -> Result<(&str, &Remote), ApiError> {
        let Some(Worker { target: Target::Ssh { host, remote }, .. }) = self.workers.get(id) else {
            return Err(ApiError::not_found("unknown Forge queue worker"));
        };
        // During delivery the route can be queued before the worker has a receipt.
        let db = Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(anyhow::Error::from)?;
        if pending(&db)?.contains_key(id) {
            return Err(ApiError::new(StatusCode::CONFLICT, "Forge delivery pending"));
        }
        Ok((host, remote))
    }

    pub(super) fn idle_since(&self, last: i64) -> Result<bool> {
        // A legacy worker can receive jobs outside the local route database.
        if self.legacy.is_some() {
            return Ok(false);
        }
        Ok(self.db()?.query_row(
            "SELECT coalesce(max(id),0)=?1 AND NOT EXISTS (SELECT 1 FROM routes WHERE active=1
              OR json_extract(data,'$.dispatch_error') IN (?2,?3)) FROM routes",
            params![last, SSH_MISSING, EXPIRED],
            |r| r.get(0),
        )?)
    }

    pub fn list(&self, state: Option<JobState>, limit: u32) -> Result<JobListing, ApiError> {
        let mut legacy_unavailable = false;
        let limit = limit.min(1000);
        let mut jobs = self.read(state.map_or(Filter::List(limit), |s| Filter::State(s, limit)))?;
        if let Some((id, remote)) = self.legacy() {
            let n = limit.to_string();
            let mut flags = vec![("--limit", n.as_str())];
            flags.extend(state.map(|s| ("--state", s.as_str())));
            if let Ok(Reply::Jobs(history)) = remote.call(&remote.rpc_argv, &["history"], &flags, vec![], PROBE) {
                for mut job in history.into_iter().filter(|j| (1..FIRST_ID).contains(&j.id)) {
                    job.worker = Some(id.into());
                    jobs.push(redact(job));
                }
            } else {
                legacy_unavailable = true;
            }
        }
        jobs.retain(|j| state.is_none_or(|s| j.state == s));
        jobs.sort_by_key(|j| std::cmp::Reverse((j.created_ms, j.id)));
        jobs.truncate(limit as usize);
        Ok(JobListing { jobs, legacy_unavailable })
    }

    pub(super) fn log(&self, job: &JobStatus) -> Option<String> {
        if job.id < FIRST_ID {
            return self.legacy()?.1.log(job, None);
        }
        let route = self.load(Filter::Job(job.id)).ok()?.pop()?;
        let Target::Ssh { remote, .. } = &self.workers.get(route.worker())?.target else { return None };
        remote.log(job, Some(&route.key))
    }

    pub fn job(&self, id: i64, cancel: bool) -> Result<JobStatus, ApiError> {
        self.settle()?;
        let missing = || ApiError::not_found("no such job");
        let inactive = || ApiError::new(StatusCode::CONFLICT, "job is not active");
        if (1..FIRST_ID).contains(&id) {
            let (worker, r) = self.legacy().ok_or_else(missing)?;
            let op = if cancel { "legacy-cancel" } else { "legacy-status" };
            return match r.call(&r.rpc_argv, &[op], &[("--id", &id.to_string())], vec![], RPC_TIMEOUT)? {
                Reply::Job(mut j) if j.id == id => {
                    j.worker = Some(worker.into());
                    Ok(redact(j))
                }
                Reply::NotFound => Err(missing()),
                Reply::NotActive => Err(inactive()),
                _ => Err(bad_reply(op)),
            };
        }
        if !cancel {
            return self.read(Filter::Job(id))?.pop().ok_or_else(missing);
        }
        let route = self.load(Filter::Job(id))?.pop().ok_or_else(missing)?;
        if !route.active() {
            return Err(inactive());
        }
        let Some(Target::Ssh { remote, .. }) = self.workers.get(route.worker()).map(|w| &w.target) else {
            return Err(ApiError::new(StatusCode::CONFLICT, "worker cancellation unavailable"));
        };
        match remote.call(&remote.rpc_argv, &["cancel-key"], &[("--key", &route.key)], vec![], RPC_TIMEOUT)? {
            Reply::Job(j) => {
                let job = route.accept(j).ok_or_else(|| bad_reply("cancel-key"))?;
                route.save(&self.db()?, &job)?;
                Ok(job)
            }
            Reply::NotFound | Reply::NotActive => Err(inactive()),
            _ => Err(bad_reply("cancel-key")),
        }
    }
}

// Preserve whole batches when a retained row or any active part still refers to them.
fn prune(db: &Connection) -> Result<()> {
    db.execute(
        "DELETE FROM routes WHERE active=0 AND run NOT IN (SELECT run FROM routes WHERE active=1)
      AND run NOT IN (SELECT run FROM routes WHERE active=0 ORDER BY id DESC LIMIT ?1)",
        [forge::HISTORY],
    )?;
    Ok(())
}

enum Filter {
    Job(i64),
    Run(i64),
    List(u32),
    State(JobState, u32),
}

fn pending(db: &Connection) -> Result<BTreeMap<String, u64>> {
    // A crashed sender or a lost receipt must not reserve a slot forever. The
    // route itself remains durable and can only be reconciled, never re-sent.
    let cutoff = forge::now_ms() - DELIVERY_WINDOW.as_millis() as i64;
    let mut q = db.prepare(
        "SELECT worker,count(*) FROM routes WHERE pending=1 AND json_extract(data,'$.created_ms')>?1 GROUP BY worker",
    )?;
    Ok(q.query_map([cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
}

struct Route {
    key: String,
    // Keep the precise compare-and-swap value. SQLite json_set may append
    // dispatch_error in a different field order from serde.
    original: String,
    job: JobStatus,
}

impl Route {
    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let data: String = r.get(1)?;
        let job = serde_json::from_str(&data)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e)))?;
        Ok(Self { key: r.get(0)?, original: data, job })
    }

    fn worker(&self) -> &str {
        self.job.worker.as_deref().expect("pool worker")
    }
    fn active(&self) -> bool {
        matches!(self.job.state, JobState::Queued | JobState::Running)
    }

    fn reserve(&self, db: &Connection, request: &str, fingerprint: &str, run: i64) -> Result<()> {
        db.execute(
            "INSERT INTO routes(id,request,fingerprint,run,worker,worker_key,data,pending,active)
            VALUES (?1,?2,?3,?4,?5,?6,?7,1,1)",
            params![self.job.id, request, fingerprint, run, self.worker(), self.key, self.original],
        )?;
        Ok(())
    }

    fn accept(&self, mut reply: JobStatus) -> Option<JobStatus> {
        let j = &self.job;
        if reply.id <= 0
            || reply.repo != j.repo
            || reply.recipe != j.recipe
            || reply.snapshot != j.snapshot
            || reply.origin != j.origin
        {
            return None;
        }
        if let Some(timing) = &mut reply.timing {
            // The route uses hub timestamps. Reconstruct display times from
            // intervals measured on the worker, including its last heartbeat.
            let now = forge::now_ms();
            timing.cached_at_ms = Some(now);
            reply.updated_ms = now.saturating_sub(timing.updated_ago_ms).max(j.created_ms);
            let end = if matches!(reply.state, JobState::Queued | JobState::Running) { now } else { reply.updated_ms };
            reply.started_ms = reply.started_ms.map(|_| end.saturating_sub(timing.elapsed_ms));
            reply.lease_until_ms = timing.lease_remaining_ms.map(|ms| now.saturating_add(ms));
        }
        reply.id = j.id;
        reply.batch_id = j.batch_id;
        reply.worker = j.worker.clone();
        reply.dispatch_error = None;
        reply.created_ms = j.created_ms;
        reply.deadline_ms = j.deadline_ms;
        Some(redact(reply))
    }

    fn save(&self, db: &Connection, job: &JobStatus) -> Result<()> {
        // A delayed poll must never overwrite a newer cancellation or terminal outcome.
        db.execute(
            "UPDATE routes SET data=?1, pending=0, active=?2 WHERE id=?3 AND data=?4",
            params![
                serde_json::to_string(job)?,
                matches!(job.state, JobState::Queued | JobState::Running),
                job.id,
                self.original
            ],
        )?;
        if !matches!(job.state, JobState::Queued | JobState::Running) {
            prune(db)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tests::{load, tmpdir};
    use serde_json::json;

    fn worker(id: &str) -> serde_json::Value {
        json!({"id":id,"trusted_worker":id,"offload":{"ssh_host":id,"remote_argv":["/bin/receive"]},
               "rpc_argv":["/bin/rpc"],"max_active":2})
    }

    fn sample(host: &str) -> Capacity {
        Capacity {
            legacy_job: None,
            hostname: host.into(),
            sampled_ms: forge::now_ms(),
            active: 0,
            cpu_free: Some(2.0),
            ram_free_bytes: Some(4 << 30),
            max_snapshot_bytes: 1024,
            blocked: None,
            capabilities: vec!["rust".into()],
            unavailable: vec![],
            repos: vec![TrustedRepo { name: "app".into(), recipes: vec!["build".into()] }],
        }
    }

    #[test]
    fn power_checks_only_the_named_workers_pending_deliveries_without_reconciling() {
        let jobs = load(&tmpdir(), json!({"workers":[worker("a"),worker("b")]})).unwrap().jobs.unwrap();
        let Queue::Pool(pool) = jobs.queue else { panic!() };
        let db = pool.db().unwrap();
        db.execute(
            "INSERT INTO routes(id,request,fingerprint,run,worker,worker_key,data,pending,active)
             VALUES (1,'req','hash',1,'a','key',?1,1,1)",
            [json!({"created_ms": forge::now_ms()}).to_string()],
        )
        .unwrap();
        assert!(pool.power_worker("a").is_err());
        assert_eq!(pool.power_worker("b").unwrap().0, "b");
        assert!(pool.power_worker("missing").is_err());
        assert_eq!(pending(&db).unwrap(), BTreeMap::from([("a".into(), 1)]));
    }

    #[test]
    fn placement_and_reasons_agree_on_headroom_reservations_and_compatibility() {
        let d = tmpdir();
        let mut jobs = load(&d, json!({"workers":[worker("b"),worker("a")]})).unwrap().jobs.unwrap();
        let Queue::Pool(p) = &mut jobs.queue else { panic!() };
        p.config.recipes[0].requires.push("rust".into());
        let mut caps = Samples::from([("a".into(), Some(sample("a"))), ("b".into(), Some(sample("b")))]);
        let choose = |caps: &Samples, reserved: u64, pin: Option<&str>| {
            p.place(caps, BTreeMap::from([("a".into(), reserved)]), "app", &["build".into()], 32, pin)
        };
        assert_eq!(choose(&caps, 0, None).unwrap(), ["a"]);
        assert_eq!(choose(&caps, 1, None).unwrap(), ["b"]);
        assert!(choose(&caps, 2, Some("a")).unwrap_err().message.contains("queue full"));
        caps.get_mut("b").unwrap().as_mut().unwrap().ram_free_bytes = Some(8 << 30);
        assert_eq!(choose(&caps, 0, None).unwrap(), ["b"]);
        caps.get_mut("b").unwrap().as_mut().unwrap().cpu_free = Some(1.0);
        assert_eq!(choose(&caps, 0, None).unwrap(), ["a"]);
        let mut reject = |cap: Option<Capacity>, reason: &str| {
            caps.insert("a".into(), cap);
            assert!(choose(&caps, 0, Some("a")).unwrap_err().message.contains(reason));
            assert_eq!(choose(&caps, 0, None).unwrap(), ["b"]);
        };
        reject(None, "unreachable");
        reject(Some(sample("wrong")), "hostname mismatch");
        reject(Some(Capacity { sampled_ms: 0, ..sample("a") }), "stale");
        reject(Some(Capacity { capabilities: vec![], ..sample("a") }), "capability");
        reject(Some(Capacity { repos: vec![], ..sample("a") }), "recipe unavailable");
        reject(Some(Capacity { active: 2, ..sample("a") }), "queue full");
        reject(Some(Capacity { max_snapshot_bytes: 16, ..sample("a") }), "snapshot exceeds");
        reject(Some(Capacity { blocked: Some("RAM headroom too low".into()), ..sample("a") }), "headroom");
    }

    #[test]
    fn config_and_web_body_cannot_inject_destinations_or_commands() {
        let d = tmpdir();
        for invalid in [
            json!([worker("a"), worker("A")]),
            json!([worker("auto")]),
            json!([{"id":"local","static_uid":0,"static_socket":"/run/check.sock"}]),
            json!([{"id":"a","ssh_host":"any"}]),
        ] {
            assert!(load(&d, json!({"workers":invalid})).is_err());
        }
        let j = load(&d, json!({"workers":[worker("a")]})).unwrap().jobs.unwrap();
        assert!(j.web().is_err());
        assert!(j.submit("app", "build", "k", Origin::Web, Some("untrusted")).is_err());
        assert!(j.submit("app", "anything", "k", Origin::Web, None).is_err());
        let body = json!({"repo":"app","recipes":["build","build"],"idempotency_key":"k","argv":["/bin/sh"]});
        assert!(serde_json::from_value::<BatchBody>(body).is_err());
    }
}
