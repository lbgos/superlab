//! A fresh worker-side advertisement. Never send paths, command lines or environment values.
use super::*;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Capacity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_job: Option<Box<JobStatus>>,
    pub hostname: String,
    pub sampled_ms: i64,
    pub active: u64,
    pub cpu_free: Option<f64>,
    pub ram_free_bytes: Option<u64>,
    pub max_snapshot_bytes: u64,
    pub blocked: Option<String>,
    pub capabilities: Vec<String>,
    pub repos: Vec<TrustedRepo>,
    pub unavailable: Vec<String>,
}

impl Forge {
    pub(crate) fn capacity(&self, static_only: bool) -> Result<Capacity> {
        let facts = HostFacts::probe(&self.cfg.workspace_root);
        let blocked = if static_only {
            ensure!(self.cfg.local_role == Role::Protected, "static service needs protected role");
            self.headroom(&facts).err()
        } else {
            self.host_gate(&facts).err()
        };
        let unavailable = self
            .cfg
            .recipes
            .iter()
            .filter(|r| !static_only && self.capability_gate(r).is_err())
            .map(|r| r.name.clone())
            .collect();
        self.settle()?;
        let active =
            self.conn()?
                .query_row("SELECT count(*) FROM forge_jobs WHERE state IN ('queued','running')", [], |r| r.get(0))?;
        Ok(Capacity {
            legacy_job: None,
            hostname: facts.hostname.unwrap_or_default(),
            active,
            cpu_free: cpu_free(),
            ram_free_bytes: facts.avail_ram,
            sampled_ms: now_ms(),
            max_snapshot_bytes: self.cfg.max_snapshot_bytes,
            blocked: blocked.map(|e| e.to_string()),
            capabilities: self.cfg.capabilities.clone(),
            repos: self.cfg.repos.clone(),
            unavailable,
        })
    }

    pub(crate) fn receive_pooled(
        &self,
        hostname: &str,
        req: &JobRequest,
        input: impl Read,
        budget_ms: Option<u64>,
    ) -> Result<Submitted> {
        ensure!(self.cfg.trusted_worker.as_deref() == Some(hostname), "wrong destination");
        self.host_gate(&HostFacts::probe(&self.cfg.workspace_root))?;
        self.capability_gate(self.authorize(&req.repo, &req.recipe)?)?;
        self.receive_with_budget(input, req, true, budget_ms)
    }

    pub(crate) fn by_key(&self, key: &str, pooled: bool) -> Result<Option<JobStatus>> {
        token("idempotency key", key)?;
        let key = if pooled { format!("pool:{key}") } else { key.to_owned() };
        self.settle()?;
        let db = self.conn()?;
        Ok(db
            .query_row(&format!("SELECT {COLS} FROM forge_jobs WHERE idem_key = ?1"), [key], |r| {
                row_job(r, self.now_ms())
            })
            .optional()?
            .map(|j| self.diagnose(j)))
    }

    pub(crate) fn static_limit(&self) -> Result<u64> {
        ensure!(
            self.cfg.local_role == Role::Protected && self.cfg.trusted_worker.is_none(),
            "need isolated protected config"
        );
        self.authorize("superlab", "validate-web")?;
        Ok(self.cfg.max_snapshot_bytes)
    }
}

// Idle CPU equivalents over a short interval. Guest time is included in user/nice.
fn cpu_free() -> Option<f64> {
    let read = || {
        let stat = fs::read_to_string("/proc/stat").ok()?;
        let times: Vec<u64> =
            stat.lines().next()?.split_whitespace().skip(1).take(8).map(str::parse).collect::<Result<_, _>>().ok()?;
        Some((times.iter().sum::<u64>(), *times.get(3)?))
    };
    let (total, idle) = read()?;
    thread::sleep(Duration::from_millis(100));
    let (t, i) = read()?;
    let delta = t.checked_sub(total)?;
    let cores = thread::available_parallelism().ok()?.get();
    (delta > 0).then(|| cores as f64 * i.saturating_sub(idle).min(delta) as f64 / delta as f64)
}
