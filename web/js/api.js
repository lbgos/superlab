// The only module that knows the server's wire format. Views consume the
// normalized model returned here. Missing values stay null so views can show
// "unknown" instead of a false zero.

export class ApiError extends Error {
  /** @param {'offline'|'auth'|'reauth'|'conflict'|'missing'|'http'} kind */
  constructor(kind, message, status = 0, body = null) {
    super(message);
    this.kind = kind;
    this.status = status;
    this.body = body;
  }
}

const UNSAFE = new Set(['POST', 'PUT', 'PATCH', 'DELETE']);
export const NOTE_LIST_LIMIT = 200;
export const JOB_LIST_LIMIT = 100;
/** Server message of the 403 that asks for the admin token again. */
export const REAUTH_REQUIRED = 're-authentication required';

/**
 * `onReauth(purpose)` resolves true once the session proved the token again
 * (through `api.reauth`), false when the operator cancels. The request is then
 * retried once.
 */
export function createApi({ fetchImpl = globalThis.fetch.bind(globalThis), onUnauthorized = () => {}, onReauth = async () => false } = {}) {
  let csrf = '';
  let reauthing = null;

  async function request(method, path, body, opts = {}) {
    try {
      return await send(method, path, body, opts);
    } catch (err) {
      if (err.kind !== 'reauth' || opts.reauth === false) throw err;
      reauthing ??= Promise.resolve(onReauth(opts.purpose ?? 'continue')).finally(() => (reauthing = null));
      if (!(await reauthing)) throw new ApiError('reauth', 'Token not confirmed. Nothing was changed.', 403, err.body);
      return send(method, path, body, { ...opts, reauth: false });
    }
  }

  async function send(method, path, body, { signal, auth = true, onHeaders, redirect } = {}) {
    const headers = { accept: 'application/json' };
    if (body !== undefined) headers['content-type'] = 'application/json';
    if (UNSAFE.has(method) && csrf) headers['x-csrf-token'] = csrf;
    let res;
    try {
      res = await fetchImpl(path, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        credentials: 'same-origin',
        redirect,
        signal,
      });
    } catch (err) {
      if (err?.name === 'AbortError') throw err;
      throw new ApiError('offline', 'Server unreachable');
    }
    const data = res.status === 204 ? null : await res.json().catch(() => null);
    if (res.ok) {
      onHeaders?.(res.headers);
      return data;
    }
    const message = typeof data?.error === 'string' ? data.error : `HTTP ${res.status}`;
    if (res.status === 401) {
      csrf = '';
      if (auth) onUnauthorized();
      throw new ApiError('auth', message, 401, data);
    }
    if (res.status === 403 && message === REAUTH_REQUIRED) throw new ApiError('reauth', message, 403, data);
    if (res.status === 409) throw new ApiError('conflict', message, 409, data);
    if (res.status === 404) throw new ApiError('missing', message, 404, data);
    throw new ApiError('http', message, res.status, data);
  }

  /** Resolves to null when the feature is not configured on the server (404). */
  const optional = (p) => p.catch((err) => (err.kind === 'missing' ? null : Promise.reject(err)));

  return {
    get authenticated() {
      return csrf !== '';
    },
    async login(token) {
      const data = await request('POST', '/api/auth/login', { token }, { auth: false });
      csrf = str(data?.csrf_token);
    },
    /** Proves the token again for this session; a wrong token rejects with status 403 and keeps the session. */
    async reauth(token) {
      const proof = await send('POST', '/api/auth/reauth', { token }, { redirect: 'error' });
      if (proof?.ok !== true) throw new ApiError('http', 'Token verification was not confirmed.');
    },
    async session() {
      try {
        const data = await request('GET', '/api/auth/session', undefined, { auth: false });
        csrf = str(data?.csrf_token);
        return csrf !== '';
      } catch (err) {
        if (err.kind === 'auth') return false;
        throw err;
      }
    },
    async logout() {
      try {
        await request('POST', '/api/auth/logout', {}, { auth: false });
      } finally {
        csrf = '';
      }
    },
    async status(opts) {
      return normalizeStatus(await request('GET', '/api/status', undefined, opts));
    },
    /** CLIProxy traffic as a cached source; null when no usage source is configured. */
    async cliproxy(opts) {
      const data = await optional(request('GET', '/api/cliproxy', undefined, opts));
      return data === null ? null : source(data, normalizeTraffic);
    },
    /** Provider quota accounts as last published; null when the server has no quota source. */
    async quotas(opts) {
      const data = await optional(request('GET', '/api/quotas', undefined, opts));
      return data === null ? null : normalizeQuotas(data);
    },
    /** Asks for fresh quota readings for one account, or for all without an id. The work finishes later; read quotas() for the result. */
    async refreshQuotas(id = null, opts) {
      await request('POST', '/api/quotas/refresh', id === null ? {} : { id }, opts);
    },

    // Power requests never use request()'s automatic reauthentication replay.
    async powerTargets(opts) {
      return optional(send('GET', '/api/power/targets', undefined, opts));
    },
    async previewShutdown(target, opts) {
      const raw = await send('POST', '/api/power/preview', { target: target.id }, { ...opts, redirect: 'error' });
      return shutdownPreview(raw, target);
    },
    async previewGuest(target, action) {
      const raw = await send('POST', '/api/power/preview', { target: target.id, action }, { redirect: 'error' });
      if (raw?.action !== action || !target.vmid || !raw.target?.command) throw new ApiError('http', 'Power action mismatch');
      return shutdownPreview(raw, { ...target, command: raw.target.command }, action);
    },
    async executeShutdown(plan, confirm) {
      const body = { preview_id: plan.previewId, target: plan.target.id, confirm };
      if (plan.action) body.action = plan.action;
      try {
        const data = await send('POST', '/api/power/execute', body, { redirect: 'error' });
        return powerOperation(data?.operation, plan.target);
      } catch (err) {
        if (err.status === 409 && err.body?.operation) return powerOperation(err.body.operation, plan.target);
        throw err;
      }
    },
    async powerOperation(target, id, opts) {
      const data = await send('GET', `/api/power/operations/${id}`, undefined, opts);
      return powerOperation(data, target, id);
    },
    async recentPowerOperations(target, opts) {
      const data = await send('GET', '/api/power/operations?limit=20', undefined, opts);
      return data.filter((op) => op.target === target.id && op.kind === target.kind).map((op) => powerOperation(op, target));
    },

    // ---- notes
    async listNotes(opts) {
      const data = await request('GET', `/api/notes?limit=${NOTE_LIST_LIMIT}`, undefined, opts);
      return list(data).map(normalizeNoteEntry).filter((n) => n.path);
    },
    async searchNotes(q, opts) {
      const data = await request('GET', `/api/notes/search?q=${encodeURIComponent(q)}`, undefined, opts);
      return list(data).map(normalizeNoteEntry).filter((n) => n.path);
    },
    async readNote(path, opts) {
      return normalizeNote(await request('GET', `/api/notes/read?path=${encodeURIComponent(path)}`, undefined, opts));
    },
    /**
     * `revision: null` creates a note and fails with a conflict if the path exists.
     * Conflicts reject with kind 'conflict' and `currentRevision` (null when the note is gone).
     */
    async saveNote({ path, revision, body }) {
      try {
        return normalizeSaved(await request('PUT', '/api/notes', { path, revision, body }));
      } catch (err) {
        if (err.kind === 'conflict') err.currentRevision = err.body?.revision == null ? null : str(err.body.revision);
        throw err;
      }
    },

    async activity(before, opts) {
      const query = new URLSearchParams({ limit: '200' });
      if (before) query.set('before', before);
      const page = await optional(request('GET', `/api/activity?${query}`, undefined, opts));
      if (page === null) return null;
      if (!Array.isArray(page?.entries) || !(page.next === null || typeof page.next === 'string')) {
        throw new ApiError('http', 'Invalid activity log.');
      }
      const entries = page.entries.map((row) => {
        if (!row || !['id', 'agent', 'kind', 'summary', 'result'].every((k) => typeof row[k] === 'string')) {
          throw new ApiError('http', 'Invalid activity entry.');
        }
        return { ...row, at: time(row.at) };
      });
      return { entries, next: page.next };
    },

    // ---- jobs
    /** null when jobs are not configured. */
    async jobOptions(opts) {
      const data = await optional(request('GET', '/api/jobs/options', undefined, opts));
      return data === null ? null : normalizeJobOptions(data);
    },
    /** null when jobs are not configured. */
    async listJobs({ onLegacyUnavailable, ...opts } = {}) {
      const onHeaders = (headers) => onLegacyUnavailable?.(headers?.get('x-superlab-legacy-history') === 'unavailable');
      const data = await optional(request('GET', `/api/jobs?limit=${JOB_LIST_LIMIT}`, undefined, { ...opts, onHeaders }));
      return data === null ? null : list(data).map(normalizeJob);
    },
    async job(id, opts) {
      return normalizeJob(await request('GET', `/api/jobs/${encodeURIComponent(id)}`, undefined, opts));
    },
    async submitJob({ repo, recipe, idempotencyKey, worker }) {
      const data = obj(await request('POST', '/api/jobs', { repo, recipe, idempotency_key: idempotencyKey, ...placement(worker) }));
      return { job: normalizeJob(data.job), duplicate: data.duplicate === true };
    },
    async submitBatch({ repo, recipes, idempotencyKey, worker }) {
      return normalizeBatch(await request('POST', '/api/jobs/batches', { repo, recipes, idempotency_key: idempotencyKey, ...placement(worker) }));
    },
    async jobBatch(id, opts) {
      return normalizeBatch(await request('GET', `/api/jobs/batches/${encodeURIComponent(id)}`, undefined, opts));
    },
    async cancelJob(id) {
      return normalizeJob(await request('POST', `/api/jobs/${encodeURIComponent(id)}/cancel`, {}));
    },

    // ---- triage advice
    /** false when advice is not configured on the server. */
    async triageEnabled(opts) {
      return (await optional(request('GET', '/api/triage', undefined, opts)))?.enabled === true;
    },
    /** Sends only clamped alert counts upstream; resolves to plain-text advice. */
    async triage() {
      return str(obj(await request('POST', '/api/triage', {})).advice);
    },

    // ---- maintenance
    /** null when maintenance is not configured. */
    async maintenancePolicy(opts) {
      const data = await optional(request('GET', '/api/maintenance/policy', undefined, opts));
      return data === null ? null : normalizePolicy(data);
    },
    async quarantine(opts) {
      return list(await request('GET', '/api/maintenance/quarantine', undefined, opts)).map(normalizeQuarantine);
    },
    async restoreQuarantined(id) {
      await request('POST', `/api/maintenance/quarantine/${encodeURIComponent(id)}/restore`, {});
    },
    async planMaintenance(kind) {
      return normalizePlan(await request('POST', '/api/maintenance/plan', { kind }));
    },
    async applyMaintenance(hash) {
      return normalizeApplied(await request('POST', '/api/maintenance/apply', { hash }, { purpose: `apply plan ${hash.slice(0, 12)}` }));
    },
  };
}

// A malformed preview must never turn missing impact or blockers into "safe".
function shutdownPreview(p, target, action) {
  const expected = action === 'start' ? 'stopped' : 'running';
  const invalid = () => new ApiError('http', 'Invalid or mismatched shutdown preview.');
  if (!p?.target || !['id', 'kind', 'host', 'name', 'vmid', 'command'].every((k) => p.target[k] === target[k])) throw invalid();
  if (![p.guests, p.active_jobs, p.warnings, p.blockers].every(Array.isArray) || p.confirm_text !== target.id) throw invalid();
  if (p.guests.some((g) => !['container', 'vm'].includes(g?.kind) || g.id !== `${target.host}/${g.vmid}`) ||
    p.active_jobs.some((j) => typeof j?.blocking !== 'boolean') || p.warnings.some((w) => typeof w !== 'string')) throw invalid();
  const blockers = p.blockers.map((b) => b?.message);
  if (blockers.some((m) => typeof m !== 'string' || !m)) throw invalid();
  const expires = time(p.expires_at);
  const identity = p.identity;
  if (!blockers.length) {
    if (!expires || typeof p.preview_id !== 'string' || !/^[a-f0-9]{64}$/.test(p.preview_id) || !identity?.hostname ||
      identity.kind !== target.kind || identity.vmid !== target.vmid || identity.status !== expected || identity.name !== target.name) throw invalid();
    if (target.kind === 'machine') {
      if (identity.hostname !== target.name) throw invalid();
      if (p.guests.some((g) => g?.status !== 'stopped')) blockers.push('Guests not stopped');
    } else {
      const [g] = p.guests;
      if (p.guests.length !== 1 || g?.status !== expected ||
        !['id', 'vmid', 'kind', 'name'].every((k) => g[k] === target[k])) throw invalid();
    }
    if (p.active_jobs.some((j) => j?.blocking !== false)) blockers.push('Active job');
  }
  return {
    target, action, previewId: p.preview_id, confirmation: p.confirm_text, expires,
    hostname: str(identity?.hostname), sessions: num(p.sessions), guests: p.guests,
    jobs: p.active_jobs, warnings: p.warnings, blockers, blockerCode: p.blockers[0]?.code,
  };
}

function powerOperation(op, target, id) {
  if (!Number.isSafeInteger(op?.id) || (id !== undefined && op.id !== id) || op.target !== target.id || op.kind !== target.kind ||
    !['running', 'accepted', 'failed', 'unknown'].includes(op.state)) throw new ApiError('http', 'Unconfirmed operation.');
  return {
    id: op.id, action: op.action, status: op.guest_status, state: op.state, detail: str(op.detail),
    started: time(op.started_at), finished: time(op.finished_at), finishedUs: num(op.finished_us) ?? (num(op.finished_at) == null ? null : op.finished_at * 1e6 + 999_999),
    deadline_us: num(op.deadline_us), interrupted: op.interrupted === true,
  };
}

// ---- status --------------------------------------------------------------

export function normalizeStatus(raw) {
  const r = obj(raw);
  const guests = list(r.guests).map(normalizeGuest);
  const hosts = list(r.hosts).map((h) => normalizeHost(h, guests));
  const linux = new Set(hosts.filter((h) => h.kind === 'linux').map((h) => h.id));
  const storage = list(r.storage).map((p) => normalizePool(p, linux.has(p?.host)));
  const shares = new Set(storage.filter((p) => p.network).map((p) => `${p.host}:${p.name}`));
  const backups = obj(r.backups);
  return {
    generatedAt: time(r.generated_at),
    intervalSecs: num(obj(r.collector).interval_secs),
    hosts,
    guests,
    storage,
    agents: source(r.agents, (d) => list(d).map(normalizeAgent)),
    heartbeats: list(r.heartbeats).map(normalizeHeartbeat),
    usage: r.usage == null ? null : source(r.usage, (d) => list(d).map(normalizeUsage)),
    gpus: source(r.gpus, (d) => list(d).map(normalizeGpu)),
    backups: {
      hosts: list(backups.hosts).map(normalizeBackupHost),
      heartbeats: list(backups.heartbeats).map(normalizeHeartbeat),
    },
    alerts: list(r.alerts).map((a) => normalizeAlert(a, shares)),
  };
}

/**
 * state: 'up' fresh data; 'stale' data older than the collector allows;
 * 'down' latest attempt failed; 'unknown' never collected.
 */
export function normalizeHost(raw, guests = []) {
  const h = obj(raw);
  const id = str(h.id);
  const rep = h.report && typeof h.report === 'object' ? h.report : null;
  const error = str(h.error);
  const cpu = rep?.cpu ? obj(rep.cpu) : null;
  const mem = rep?.memory ? obj(rep.memory) : null;
  const load = rep?.load ? obj(rep.load) : null;
  const pressure = rep?.pressure ? obj(rep.pressure) : null;
  return {
    id,
    name: id,
    kind: str(h.kind),
    transport: str(h.transport),
    state: error ? 'down' : !rep ? 'unknown' : h.stale === true ? 'stale' : 'up',
    stale: h.stale === true || !rep,
    error,
    okAt: time(h.ok_at),
    attemptAt: time(h.attempt_at),
    hasReport: Boolean(rep),
    collectedAt: time(rep?.collected_at),
    collectedUs: num(rep?.collected_us) ?? num(rep?.collected_at) * 1e6,
    durationMs: num(rep?.duration_ms),
    uptime: num(rep?.uptime_secs),
    cpu: cpu && {
      busy: pctFrac(cpu.busy_pct),
      iowait: pctFrac(cpu.iowait_pct),
      steal: pctFrac(cpu.steal_pct),
      cores: num(cpu.cores),
    },
    mem: mem && {
      used: num(mem.used_bytes),
      total: num(mem.total_bytes),
      available: num(mem.available_bytes),
      swapUsed: num(mem.swap_used_bytes),
      swapTotal: num(mem.swap_total_bytes),
    },
    load: load && { one: num(load.one), five: num(load.five), fifteen: num(load.fifteen) },
    pressure: pressure && {
      cpu: psi(pressure.cpu),
      memory: psi(pressure.memory),
      io: psi(pressure.io),
    },
    errors: list(rep?.errors).map((e) => ({ section: str(obj(e).section), message: str(obj(e).message) })),
    guests: guests.filter((g) => g.host === id),
    guestCount: num(rep?.guests),
  };
}

function psi(raw) {
  if (!raw || typeof raw !== 'object') return null;
  return { some10: num(raw.some_avg10), full10: num(raw.full_avg10) };
}

export function normalizeGuest(raw) {
  const g = obj(raw);
  const kind = str(g.kind);
  const vmid = num(g.vmid);
  return {
    id: str(g.id),
    host: str(g.host),
    stale: g.stale === true,
    vmid,
    name: str(g.name) || (vmid === null ? str(g.id) : String(vmid)),
    kind: kind === 'container' ? 'ct' : kind === 'vm' ? 'vm' : kind || 'guest',
    status: ['running', 'stopped', 'paused', 'missing'].includes(g.status) ? g.status : 'unknown',
    template: g.template === true,
    locked: g.locked === true,
    cpu: pctFrac(g.cpu_pct),
    cpus: num(g.cpus),
    mem: { used: num(g.mem_used_bytes), total: num(g.mem_total_bytes) },
    disk: { used: num(g.disk_used_bytes), total: num(g.disk_total_bytes) },
    uptime: num(g.uptime_secs),
  };
}

// Keep in sync with fleet::is_network_share. Proxmox's shared flag is for
// grouping managed pools, not identifying network filesystems from Linux df.
const NETWORK_FS = new Set([
  'cifs', 'smb3', 'smbfs', 'nfs', 'nfs4', 'sshfs', 'fuse.sshfs', 'davfs', 'davfs2', 'fuse.davfs',
  'ceph', 'cephfs', 'glusterfs', 'fuse.glusterfs', 'fuse.rclone', 'fuse.s3fs',
]);

export function normalizePool(raw, linux = false) {
  const p = obj(raw);
  const host = str(p.host);
  const name = str(p.name);
  const used = num(p.used_bytes);
  const available = num(p.available_bytes);
  // Very large byte counts can round used / (used + available) to 1 while space remains.
  const fraction = used !== null && available !== null && used + available > 0 ? used / (used + available) : null;
  return {
    id: `${host}/${name}`,
    host,
    name,
    kind: str(p.kind),
    status: ['available', 'unavailable'].includes(p.status) ? p.status : 'unknown',
    shared: !linux && p.shared === true,
    network: linux && NETWORK_FS.has(str(p.kind).toLowerCase()),
    stale: p.stale === true,
    total: num(p.total_bytes),
    used,
    available,
    fraction: fraction === 1 && available > 0 ? 1 - Number.EPSILON / 2 : fraction,
  };
}

export function fullestPool(storage, host) {
  let worst = null;
  for (const p of storage ?? []) {
    if (p.host !== host || p.network || p.stale || p.status === 'unavailable' || !Number.isFinite(p.fraction)) continue;
    if (!worst || p.fraction > worst.fraction) worst = p;
  }
  return worst;
}

function normalizeAgent(raw) {
  const a = obj(raw);
  return {
    pid: num(a.pid),
    ppid: num(a.ppid),
    name: str(a.name),
    uid: num(a.uid),
    state: str(a.state),
    cpuSecs: num(a.cpu_secs),
    rssBytes: num(a.rss_kb) === null ? null : num(a.rss_kb) * 1024,
    age: num(a.age_secs),
  };
}

export function normalizeHeartbeat(raw) {
  const b = obj(raw);
  return {
    kind: str(b.kind),
    id: str(b.id),
    state: str(b.state) || 'unknown',
    model: str(b.model),
    metrics: Object.entries(obj(b.metrics)).filter(([, v]) => typeof v === 'number' && Number.isFinite(v)),
    at: time(b.at),
  };
}

function normalizeUsage(raw) {
  const u = obj(raw);
  return { model: str(u.model), requests: num(u.requests), input: num(u.input_tokens), output: num(u.output_tokens) };
}

function normalizeGpu(raw) {
  const g = obj(raw);
  return {
    id: str(g.id),
    name: str(g.name),
    util: pctFrac(g.util_pct),
    mem: { used: mib(g.mem_used_mb), total: mib(g.mem_total_mb) },
    temp: num(g.temp_c),
    power: num(g.power_w),
  };
}

/**
 * vzdump task history for one Proxmox host. It says when tasks last succeeded
 * or failed and which guests no job lists; it cannot tell whether a restore works.
 */
export function normalizeBackupHost(raw) {
  const b = obj(raw);
  const f = b.last_failure && typeof b.last_failure === 'object' ? b.last_failure : null;
  const lastSuccess = time(b.last_success_at);
  const lastFailure = f && { at: time(f.at), vmid: num(f.vmid), status: str(f.status) };
  return {
    host: str(b.host),
    stale: b.stale === true,
    tasks: { seen: num(b.tasks_seen), ok: num(b.ok), warnings: num(b.warnings), failed: num(b.failed), running: num(b.running) },
    lastSuccess,
    lastFailure,
    // Task outcome: a failure newer than the last success, or with no success seen at all.
    failing: Boolean(lastFailure && (!lastSuccess || (lastFailure.at && lastFailure.at > lastSuccess))),
    // Job coverage, independent of outcome: guests no native Proxmox job lists
    // (disabled jobs count as listed). null: the query failed, so coverage is unknown.
    outsideNativeJobs: Array.isArray(b.not_in_native_job_vmids) ? b.not_in_native_job_vmids.map(num).filter((v) => v !== null) : null,
  };
}

function normalizeAlert(raw, shares) {
  const a = obj(raw);
  return {
    level: a.severity === 'critical' ? 'critical' : 'warning',
    kind: str(a.kind),
    subject: str(a.subject),
    network: shares.has(a.subject),
    message: str(a.message),
  };
}

/** A cached source: `data` is the last good value (null if never collected). */
function source(raw, map) {
  const s = obj(raw);
  const has = s.data !== undefined && s.data !== null;
  return {
    data: has ? map(s.data) : null,
    stale: s.stale === true || !has,
    okAt: time(s.ok_at),
    attemptAt: time(s.attempt_at),
    error: str(s.error),
  };
}

// ---- notes ---------------------------------------------------------------

export function normalizeNoteEntry(raw) {
  const n = obj(raw);
  const path = str(n.path);
  return {
    path,
    title: str(n.title) || path.split('/').pop().replace(/\.md$/i, ''),
    snippet: str(n.snippet),
    modified: time(n.modified),
  };
}

export function normalizeNote(raw) {
  const n = obj(raw);
  return {
    path: str(n.path),
    title: str(n.title),
    revision: str(n.revision),
    body: str(n.body),
    truncated: n.truncated === true,
    redacted: n.redacted === true,
  };
}

function normalizeSaved(raw) {
  const r = obj(raw);
  return { note: normalizeNote(r), commit: str(r.commit), commitError: str(r.commit_error) };
}

// ---- jobs ----------------------------------------------------------------

const placement = (worker) => worker && worker !== 'auto' ? { worker } : {};

export function normalizeJobOptions(raw) {
  const o = obj(raw);
  const options = {
    repos: list(o.repos)
      .map((r) => ({ name: str(obj(r).name), recipes: list(obj(r).recipes).map(str).filter(Boolean) }))
      .filter((r) => r.name && r.recipes.length),
    worker: str(o.worker),
  };
  if (Array.isArray(o.workers)) {
    options.workers = o.workers.filter((w) => w?.id).map((w) => ({
      id: str(w.id),
      online: w.online === true,
      active: num(w.active),
      cpuFree: num(w.cpu_free),
      ramFree: num(w.ram_free_bytes),
      recipes: list(w.recipes).filter(Boolean).map((r) => ({
        repo: str(r.repo), recipe: str(r.recipe), eligible: r.eligible === true, reason: str(r.reason),
      })),
    }));
    options.batchRecipes = list(o.batch_recipes).map(str).filter(Boolean);
  }
  return options;
}

const JOB_STATES = new Set(['queued', 'running', 'succeeded', 'failed', 'cancelled']);

export function normalizeJob(raw) {
  const j = obj(raw);
  return {
    id: num(j.id),
    worker: str(j.worker),
    batchId: num(j.batch_id),
    dispatchError: str(j.dispatch_error),
    repo: str(j.repo),
    recipe: str(j.recipe),
    snapshot: str(j.snapshot),
    origin: str(j.origin),
    state: JOB_STATES.has(j.state) ? j.state : 'unknown',
    attempts: num(j.attempts),
    cancelRequested: j.cancel_requested === true,
    exitCode: num(j.exit_code),
    error: str(j.error),
    created: time(j.created_ms),
    updated: time(j.updated_ms),
  };
}

function normalizeBatch(raw) {
  const b = obj(raw);
  return {
    id: num(b.id),
    repo: str(b.repo),
    snapshot: str(b.snapshot),
    state: b.state === 'partial' || JOB_STATES.has(b.state) ? b.state : 'unknown',
    parts: list(b.parts).map(normalizeJob),
    duplicate: b.duplicate === true,
  };
}

export const jobActive = (j) => j.state === 'queued' || j.state === 'running';

// ---- maintenance ---------------------------------------------------------

export function normalizePolicy(raw) {
  const p = obj(raw);
  const role = str(p.role) || 'protected';
  const clean = p.clean && typeof p.clean === 'object' ? p.clean : null;
  const update = p.update && typeof p.update === 'object' ? p.update : null;
  return {
    role,
    cleanup: {
      // Mirrors the server role gate: protected hosts never change, hypervisors only clean.
      allowed: Boolean(clean) && role !== 'protected',
      reason: !clean ? 'Cache cleaning is not configured.' : role === 'protected' ? 'Blocked on a protected host.' : '',
      roots: list(clean?.roots).map((r) => ({ path: str(obj(r).path), maxAge: num(obj(r).max_age_secs) })),
      ttl: num(clean?.ttl_secs),
      auto: Boolean(clean?.auto),
    },
    update: {
      allowed: Boolean(update) && update.apt_supported === true && role === 'worker',
      reason: !update
        ? 'Package updates are not configured.'
        : role !== 'worker'
          ? `Blocked on a ${role} host.`
          : update.apt_supported !== true
            ? 'Package updates need apt.'
            : '',
    },
  };
}

export function normalizePlan(raw) {
  const p = obj(raw);
  const base = { hash: str(p.hash), expires: time(p.expires_at) };
  if (p.kind === 'update') {
    return {
      ...base,
      kind: 'update',
      host: str(p.host),
      actions: list(p.actions).map((a) => {
        const o = obj(a);
        return { name: str(o.name), arch: str(o.arch), from: str(o.from), to: str(o.to) };
      }),
    };
  }
  const sample = list(p.sample).map(str);
  return {
    ...base,
    kind: 'cleanup',
    files: num(p.files) ?? sample.length,
    totalBytes: num(p.total_bytes),
    sample,
  };
}

/** Clean: files moved into quarantine. Update: per-package outcome. */
export function normalizeApplied(raw) {
  const r = obj(raw);
  if ('moved_bytes' in r) {
    return { kind: 'cleanup', planId: str(r.plan_id), movedBytes: num(r.moved_bytes), moved: num(r.moved), failed: num(r.failed) };
  }
  return {
    kind: 'update',
    planId: str(r.plan_id),
    host: str(r.host),
    rollbackPoint: str(r.rollback_point),
    outcome: ['Complete', 'Partial', 'Failed'].includes(r.outcome) ? r.outcome.toLowerCase() : 'unknown',
    installOk: r.install_ok === true,
    healthProblems: num(r.health_problems),
    packages: list(r.packages).map((x) => {
      const o = obj(x);
      const a = obj(o.action);
      return { name: str(a.name), from: str(a.from), to: str(a.to), ...pkgState(o.state) };
    }),
  };
}

function pkgState(v) {
  if (v === 'Updated' || v === 'Unchanged') return { state: v.toLowerCase(), detail: '' };
  const o = obj(v);
  if ('Unexpected' in o) return { state: 'unexpected', detail: str(o.Unexpected) };
  if ('Unknown' in o) return { state: 'unknown', detail: str(o.Unknown) };
  return { state: 'unknown', detail: '' };
}

export function normalizeQuarantine(raw) {
  const q = obj(raw);
  return {
    id: num(q.id),
    planId: str(q.plan_id),
    root: str(q.root),
    path: str(q.rel_path),
    size: num(q.size),
    movedAt: time(q.moved_at),
    state: str(q.state),
  };
}

// ---- CLIProxy traffic ----------------------------------------------------

const MAX_BUCKETS = 400;
const nz = (v) => Math.max(0, num(v) ?? 0);

function normalizeTokens(raw) {
  const t = obj(raw);
  return { input: nz(t.input), output: nz(t.output), cacheRead: nz(t.cache_read), cacheWrite: nz(t.cache_write), reasoning: nz(t.reasoning) };
}

/**
 * List-price estimate over the priced requests. `usd` is null when nothing was priced, which is
 * not the same as a priced total of zero.
 */
function normalizeCost(raw, requests) {
  const c = obj(raw);
  const priced = Math.min(requests, Math.floor(nz(c.priced_requests)));
  const usd = typeof c.estimated_usd === 'number' && Number.isFinite(c.estimated_usd) && c.estimated_usd >= 0 ? c.estimated_usd : null;
  return priced > 0 && usd !== null ? { usd, priced } : { usd: null, priced: 0 };
}

function normalizeGroup(raw) {
  const g = obj(raw);
  return {
    name: str(g.name) || 'unknown',
    cost: normalizeCost(g.cost, nz(g.requests)),
    requests: nz(g.requests),
    failures: nz(g.failures),
    noResponse: nz(g.no_response),
    tokens: normalizeTokens(g.tokens),
    ttfb50: num(g.ttfb_p50_ms),
    peer: str(g.peer),
    peers: nz(g.peers),
  };
}

function normalizePeriod(raw) {
  const p = obj(raw);
  const n = Math.min(MAX_BUCKETS, Math.floor(nz(p.buckets)));
  const fit = (a) => Array.from({ length: n }, (_, j) => nz(list(a)[j]));
  const l = obj(p.latency);
  return {
    key: str(p.key),
    from: nz(p.from),
    step: nz(p.step_secs),
    n,
    oldest: time(p.oldest_at),
    cost: normalizeCost(p.cost, nz(p.requests)),
    requests: nz(p.requests),
    ok: nz(p.ok),
    failures: nz(p.failures),
    noResponse: nz(p.no_response),
    tokens: normalizeTokens(p.tokens),
    modelCount: nz(p.models),
    providerCount: nz(p.providers),
    latency: { ttfb50: num(l.ttfb_p50_ms), ttfb95: num(l.ttfb_p95_ms), dur50: num(l.duration_p50_ms), dur95: num(l.duration_p95_ms) },
    statuses: list(p.statuses).slice(0, 16).map((x) => ({ code: nz(obj(x).status), count: nz(obj(x).count) })),
    topModels: list(p.top_models).slice(0, 20).map(normalizeGroup),
    topProviders: list(p.top_providers).slice(0, 20).map(normalizeGroup),
    series: list(p.series)
      .slice(0, 8)
      .map((raw) => {
        const v = obj(raw);
        return {
          model: v.model === null || v.model === undefined ? null : str(v.model),
          requests: fit(v.requests),
          failures: fit(v.failures),
          input: fit(v.input),
          output: fit(v.output),
          cacheRead: fit(v.cache_read),
          cacheWrite: fit(v.cache_write),
          reasoning: fit(v.reasoning),
        };
      }),
  };
}

/** /api/cliproxy data: aggregates per period (totals, failure codes, top models and providers, per-bucket series). */
export function normalizeTraffic(raw) {
  const d = obj(raw);
  return { newest: time(d.newest_at), periods: list(d.periods).map(normalizePeriod).filter((p) => p.key && p.n > 0 && p.step > 0) };
}

// ---- quotas ---------------------------------------------------------------

const QUOTA_STATUS = new Set(['ok', 'error', 'stale', 'loading']);
const amount = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);

function normalizeWindow(raw) {
  const w = obj(raw);
  const remaining = amount(w.remaining);
  const limit = amount(w.limit);
  const given = amount(w.remaining_pct);
  const pct = given ?? (remaining !== null && limit > 0 ? (100 * remaining) / limit : null);
  return { label: str(w.label), pct: pct === null ? null : Math.min(100, Math.max(0, pct)), resetsAt: time(w.resets_at), remaining, limit, unit: str(w.unit) };
}

function normalizeAccount(raw) {
  const a = obj(raw);
  const extra = a.extra_usage && typeof a.extra_usage === 'object' ? obj(a.extra_usage) : null;
  return {
    id: str(a.id),
    provider: str(a.provider).trim().toLowerCase(),
    label: str(a.label) || str(a.id),
    plan: str(a.plan),
    // A status this client does not know is never shown as loaded.
    status: QUOTA_STATUS.has(a.status) ? a.status : 'stale',
    error: str(a.error),
    updatedAt: time(a.updated_at),
    renewalAt: time(a.renewal_at),
    credits: amount(a.credits),
    resetsRemaining: amount(a.resets_remaining),
    manualResets: list(a.manual_resets)
      .slice(0, 8)
      .map((x) => ({ label: str(obj(x).label), expiresAt: time(obj(x).expires_at) }))
      .filter((x) => x.label || x.expiresAt),
    extraUsage: extra && { enabled: extra.enabled === true, spent: amount(extra.spent), limit: amount(extra.limit), unit: str(extra.unit) },
    modelCount: amount(a.model_count),
    windows: list(a.windows).slice(0, 12).map(normalizeWindow),
    canRefresh: a.can_refresh === true,
  };
}

/** /api/quotas: accounts as the publisher last reported them. Amounts the publisher left out stay null. */
export function normalizeQuotas(raw) {
  const d = obj(raw);
  return {
    accounts: list(d.accounts).slice(0, 200).map(normalizeAccount).filter((a) => a.id),
    updatedAt: time(d.updated_at),
    stale: d.stale === true,
    error: str(d.error),
    canRefreshAll: d.can_refresh_all === true,
  };
}

// ---- primitives ----------------------------------------------------------

const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
const list = (v) => (Array.isArray(v) ? v : []);
const str = (v) => (v === null || v === undefined ? '' : String(v));

/** Finite number or null. */
function num(v) {
  if (typeof v !== 'number' && typeof v !== 'string') return null;
  if (v === '') return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}

const pctFrac = (v) => (num(v) === null ? null : Math.min(1, Math.max(0, num(v) / 100)));
const mib = (v) => (num(v) === null ? null : num(v) * 1024 * 1024);

/** Unix seconds or milliseconds, or an ISO string. */
function time(v) {
  if (v === null || v === undefined || v === '') return null;
  const d = typeof v === 'number' ? new Date(v < 1e12 ? v * 1000 : v) : new Date(String(v));
  return Number.isNaN(d.getTime()) ? null : d;
}
