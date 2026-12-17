import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createApi, normalizeStatus, normalizePlan, normalizePolicy, normalizeApplied } from '../js/api.js';

const fixture = JSON.parse(await readFile(new URL('./fixtures/status.json', import.meta.url), 'utf8'));

function fakeFetch(routes) {
  const calls = [];
  const fn = async (path, init) => {
    calls.push({ path, ...init, headers: { ...init.headers } });
    const [status, body] = routes[`${init.method} ${path.split('?')[0]}`] ?? [404, { error: 'no route' }];
    if (status === 0) throw new TypeError('Failed to fetch');
    return { ok: status >= 200 && status < 300, status, json: async () => body };
  };
  return { fn, calls };
}

async function signedIn(routes) {
  const f = fakeFetch({ 'GET /api/auth/session': [200, { csrf_token: 'tok' }], ...routes });
  const api = createApi({ fetchImpl: f.fn });
  await api.session();
  return { api, calls: f.calls };
}

test('hosts read nested metrics and keep stale and unknown apart', () => {
  const { hosts } = normalizeStatus(fixture);
  const [a, b, c] = hosts;
  assert.equal(a.state, 'up');
  assert.equal(a.cpu.busy, 0.315);
  assert.equal(a.cpu.cores, 16);
  assert.equal(a.mem.used, 41875931136);
  assert.equal(a.load.five, 1.8);
  assert.equal(a.pressure.memory, null);
  assert.deepEqual(a.errors, [{ section: 'pve_unprotected', message: 'exit 1' }]);
  assert.deepEqual(a.guests.map((g) => g.id), ['pve-a/101', 'pve-a/110']);

  assert.equal(b.state, 'down', 'a failed attempt beats older data');
  assert.equal(b.cpu, null, 'missing sections stay null, not zero');
  assert.equal(b.uptime, null);
  assert.equal(c.state, 'unknown');
  assert.equal(c.hasReport, false);
});

test('guests, storage and sources never invent zeroes', () => {
  const st = normalizeStatus(fixture);
  const [ct, vm] = st.guests;
  assert.equal(ct.kind, 'ct');
  assert.equal(ct.cpu, 0.04);
  assert.equal(vm.name, '110');
  assert.equal(vm.cpu, null);
  assert.equal(vm.disk.used, null);
  assert.equal(st.storage[0].fraction, 0.25);
  assert.equal(st.storage[1].fraction, null);
  assert.equal(st.storage[1].stale, true);
  assert.equal(st.agents.data[0].rssBytes, 204800 * 1024);
  assert.equal(st.usage.data, null);
  assert.equal(st.usage.error, 'clickhouse unreachable');
  assert.equal(st.gpus.data[0].util, 0, 'a reported zero stays zero');
  assert.equal(st.gpus.data[0].power, null);
  assert.equal(normalizeStatus({ ...fixture, usage: null }).usage, null, 'usage not configured');
  assert.equal(st.alerts[1].level, 'warning');
  assert.equal('proposals' in st, false);
});

test('backups separate last success, last failure and unknown coverage', () => {
  const [b] = normalizeStatus(fixture).backups.hosts;
  assert.equal(b.lastSuccess.getTime(), 1765590000000);
  assert.equal(b.lastFailure.vmid, 110);
  assert.equal(b.failing, true, 'failure newer than success');
  assert.equal(b.outsideNativeJobs, null, 'failed coverage query is unknown, not none');
  const ok = normalizeStatus({ backups: { hosts: [{ host: 'x', last_success_at: 20, last_failure: { at: 10, vmid: null, status: 'err' }, not_in_native_job_vmids: [] }] } }).backups.hosts[0];
  assert.equal(ok.failing, false);
  assert.deepEqual(ok.outsideNativeJobs, []);
});

test('malformed status normalizes to empty sections', () => {
  const st = normalizeStatus(null);
  assert.deepEqual(st.hosts, []);
  assert.equal(st.agents.data, null);
  assert.equal(st.agents.stale, true);
});

test('jobs: options, submit with idempotency key, duplicate, cancel', async () => {
  const job = { id: 5, repo: 'web', recipe: 'test', snapshot: 'ab', origin: 'web', state: 'queued', attempts: 0, cancel_requested: false, exit_code: null, error: null, output: null, created_ms: 1765619000000, updated_ms: 1765619000000 };
  const { api, calls } = await signedIn({
    'GET /api/jobs/options': [200, { repos: [{ name: 'web', recipes: ['test', 'build'] }, { name: 'empty', recipes: [] }], worker: 'builder' }],
    'POST /api/jobs': [200, { job, duplicate: true }],
    'POST /api/jobs/5/cancel': [200, { ...job, cancel_requested: true }],
  });
  assert.deepEqual(await api.jobOptions(), { repos: [{ name: 'web', recipes: ['test', 'build'] }], worker: 'builder' });
  const res = await api.submitJob({ repo: 'web', recipe: 'test', idempotencyKey: 'k1' });
  assert.deepEqual(JSON.parse(calls.at(-1).body), { repo: 'web', recipe: 'test', idempotency_key: 'k1' });
  assert.equal(calls.at(-1).headers['x-csrf-token'], 'tok');
  assert.equal(res.duplicate, true);
  assert.equal(res.job.created.getTime(), 1765619000000);
  assert.equal((await api.cancelJob(5)).cancelRequested, true);
});

test('jobs and maintenance resolve to null when not configured', async () => {
  const { api } = await signedIn({});
  assert.equal(await api.jobOptions(), null);
  assert.equal(await api.listJobs(), null);
  assert.equal(await api.maintenancePolicy(), null);
});

test('maintenance policy mirrors the server role gate', () => {
  const clean = { roots: [{ path: '/var/cache/x', max_age_secs: 86400 }], quarantine_dir: '/q', ttl_secs: 600, auto: null };
  const update = { policy: {}, apt_supported: true };
  const hv = normalizePolicy({ role: 'hypervisor', clean, update });
  assert.equal(hv.cleanup.allowed, true);
  assert.equal(hv.update.allowed, false);
  assert.match(hv.update.reason, /hypervisor/);
  const prot = normalizePolicy({ role: 'protected', clean, update: null });
  assert.equal(prot.cleanup.allowed, false);
  assert.match(prot.update.reason, /not configured/);
  assert.equal(normalizePolicy({ role: 'worker', clean: null, update }).update.allowed, true);
});

test('cleanup plan keeps the full count next to the sample', () => {
  const p = normalizePlan({ hash: 'h', kind: 'cleanup', expires_at: 1765620600, files: 250, total_bytes: 9000, sample: ['a/1', 'a/2'] });
  assert.equal(p.kind, 'cleanup');
  assert.equal(p.files, 250);
  assert.equal(p.sample.length, 2);
  const u = normalizePlan({ hash: 'u', kind: 'update', host: 'w1', actions: [{ name: 'curl', arch: 'amd64', from: '1', to: '2' }] });
  assert.deepEqual(u.actions[0], { name: 'curl', arch: 'amd64', from: '1', to: '2' });
});

test('apply results: quarantine move and per-package update states', () => {
  assert.deepEqual(normalizeApplied({ plan_id: 'h', moved_bytes: 100, moved: 3, failed: 1 }), { kind: 'cleanup', planId: 'h', movedBytes: 100, moved: 3, failed: 1 });
  const u = normalizeApplied({
    plan_id: 'u', host: 'w1', rollback_point: 'snap-1', outcome: 'Partial', install_ok: true, health_problems: 0,
    packages: [
      { action: { name: 'a', arch: 'amd64', from: '1', to: '2' }, state: 'Updated' },
      { action: { name: 'b', arch: 'amd64', from: '1', to: '2' }, state: { Unexpected: '1.5' } },
      { action: { name: 'c', arch: 'amd64', from: '1', to: '2' }, state: { Unknown: 'dpkg-query failed' } },
    ],
  });
  assert.equal(u.outcome, 'partial');
  assert.deepEqual(u.packages.map((p) => [p.state, p.detail]), [['updated', ''], ['unexpected', '1.5'], ['unknown', 'dpkg-query failed']]);
});

test('notes: create with null revision, commit error, conflict revision', async () => {
  const saved = { path: 'ops/new.md', title: 'new', revision: 'r1', body: 'x', truncated: false, redacted: false, commit: null, commit_error: 'nothing to commit' };
  const { api, calls } = await signedIn({ 'PUT /api/notes': [200, saved] });
  const res = await api.saveNote({ path: 'ops/new.md', revision: null, body: 'x' });
  assert.deepEqual(JSON.parse(calls.at(-1).body), { path: 'ops/new.md', revision: null, body: 'x' });
  assert.equal(res.note.revision, 'r1');
  assert.equal(res.commitError, 'nothing to commit');

  const { api: api2 } = await signedIn({ 'PUT /api/notes': [409, { error: 'note changed since it was read', revision: 'r2' }] });
  await assert.rejects(api2.saveNote({ path: 'a.md', revision: 'r1', body: 'mine' }), (err) => err.kind === 'conflict' && err.currentRevision === 'r2');
  const { api: api3 } = await signedIn({ 'PUT /api/notes': [409, { error: 'note changed since it was read', revision: null }] });
  await assert.rejects(api3.saveNote({ path: 'a.md', revision: 'r1', body: 'mine' }), (err) => err.currentRevision === null);
});

test('notes: list and read flags', async () => {
  const { api, calls } = await signedIn({
    'GET /api/notes': [200, [{ path: 'a/b.md', title: '', size: 10, modified: 1765619000 }]],
    'GET /api/notes/read': [200, { path: 'a/b.md', title: 'b', revision: 'r', body: '…', truncated: true, redacted: false }],
  });
  const [entry] = await api.listNotes();
  assert.equal(entry.title, 'b');
  assert.match(calls.at(-1).path, /limit=\d+/);
  const n = await api.readNote('a/b.md');
  assert.equal(n.truncated, true);
});

test('401 clears the session and notifies; network failure is offline', async () => {
  let expired = 0;
  const { fn } = fakeFetch({ 'GET /api/auth/session': [200, { csrf_token: 'tok' }], 'GET /api/status': [401, { error: 'no session' }] });
  const api = createApi({ fetchImpl: fn, onUnauthorized: () => expired++ });
  await api.session();
  await assert.rejects(api.status(), { kind: 'auth' });
  assert.equal(expired, 1);
  assert.equal(api.authenticated, false);

  const down = createApi({ fetchImpl: fakeFetch({ 'GET /api/status': [0] }).fn });
  await assert.rejects(down.status(), { kind: 'offline' });
});

test('activity preserves server order, timestamps and the opaque cursor', async () => {
  const row = { id: 'inbox:1', at: 1765843200, kind: 'note_append', summary: 'Inbox.md', result: 'written', agent: 'Builder' };
  const { api, calls } = await signedIn({ 'GET /api/activity': [200, { entries: [row, { ...row, at: null }], next: '1.0.1' }] });
  const page = await api.activity('a+b&c');
  assert.equal(calls.at(-1).path, '/api/activity?limit=200&before=a%2Bb%26c');
  assert.deepEqual(page.entries.map((e) => e.at), [new Date(row.at * 1000), null]);
  assert.equal(page.next, '1.0.1');
});

test('activity distinguishes a missing endpoint, empty history and errors', async () => {
  const get = async (code, body) => (await signedIn({ 'GET /api/activity': [code, body] })).api.activity();
  assert.equal(await get(404, {}), null);
  assert.deepEqual(await get(200, { entries: [], next: null }), { entries: [], next: null });
  await assert.rejects(get(500, {}), (err) => err.status === 500);
  await assert.rejects(get(200, {}), /Invalid activity/);
});

test('a reauth-required 403 asks once, then retries the same request', async () => {
  let fresh = false;
  const sent = [];
  const fetchImpl = async (path, init) => {
    sent.push(`${init.method} ${path}`);
    const reply = (status, body) => ({ ok: status < 300, status, json: async () => body });
    if (path === '/api/auth/session') return reply(200, { csrf_token: 'tok' });
    if (path === '/api/auth/reauth') return (fresh = JSON.parse(init.body).token === 'good') ? reply(200, { ok: true }) : reply(403, { error: 'invalid token' });
    return fresh ? reply(200, { moved_bytes: 1, moved: 1, failed: 0, plan_id: 'p' }) : reply(403, { error: 're-authentication required' });
  };
  const purposes = [];
  const api = createApi({ fetchImpl, onReauth: async (purpose) => (purposes.push(purpose), await api.reauth('good').then(() => true)) });
  await api.session();
  assert.equal((await api.applyMaintenance('abcdef0123456789')).moved, 1);
  assert.deepEqual(sent.slice(1), ['POST /api/maintenance/apply', 'POST /api/auth/reauth', 'POST /api/maintenance/apply']);
  assert.deepEqual(purposes, ['apply plan abcdef012345']);

  fresh = false;
  const cancelled = createApi({ fetchImpl, onReauth: async () => false });
  await cancelled.session();
  await assert.rejects(cancelled.applyMaintenance('abcdef0123456789'), (e) => e.kind === 'reauth' && e.status === 403);
  await assert.rejects(api.reauth('bad'), (e) => e.kind === 'http' && e.status === 403);
});

test('triage: off is a 404, on posts with the CSRF header and returns plain advice', async () => {
  const off = await signedIn({});
  assert.equal(await off.api.triageEnabled(), false);
  const { api, calls } = await signedIn({ 'GET /api/triage': [200, { enabled: true }], 'POST /api/triage': [200, { advice: 'Check disk.', sent: {} }] });
  assert.equal(await api.triageEnabled(), true);
  assert.equal(await api.triage(), 'Check disk.');
  assert.equal(calls.at(-1).headers['x-csrf-token'], 'tok');
});

test('pool jobs use hub IDs, preserve placement and submit a single snapshot batch', async () => {
  const part = { id: 91, repo: 'app', recipe: 'web', worker: 'east', batch_id: 17, state: 'unknown', dispatch_error: 'Dispatch unconfirmed' };
  const batch = { id: 17, repo: 'app', state: 'partial', snapshot: 'abc', duplicate: true, parts: [{ ...part, id: 90, recipe: 'source', worker: 'west', state: 'succeeded', dispatch_error: null }, part] };
  const worker = { id: 'east', online: true, active: 0, cpu_free: null, ram_free_bytes: 1024, recipes: [{ repo: 'app', recipe: 'source', eligible: false, reason: 'Low memory' }] };
  const { api, calls } = await signedIn({
    'GET /api/jobs/options': [200, { worker: 'auto', workers: [worker], batch_recipes: ['source', 'web'] }],
    'POST /api/jobs': [200, { job: part }],
    'GET /api/jobs/91': [200, part],
    'POST /api/jobs/91/cancel': [200, { ...part, state: 'cancelled' }],
    'POST /api/jobs/batches': [200, batch],
    'GET /api/jobs/batches/17': [200, batch],
  });
  const options = await api.jobOptions();
  assert.deepEqual(options.workers, [{ id: 'east', online: true, active: 0, cpuFree: null, ramFree: 1024, recipes: worker.recipes }]);
  const single = await api.submitJob({ repo: 'app', recipe: 'web', idempotencyKey: 's', worker: 'east' });
  assert.deepEqual(JSON.parse(calls.at(-1).body), { repo: 'app', recipe: 'web', idempotency_key: 's', worker: 'east' });
  assert.deepEqual(await api.job(91), single.job);
  assert.equal((await api.cancelJob(91)).state, 'cancelled');
  const request = { repo: 'app', recipes: options.batchRecipes, idempotencyKey: 'b', worker: 'auto' };
  const result = await api.submitBatch(request);
  assert.deepEqual(JSON.parse(calls.at(-1).body), { repo: 'app', recipes: ['source', 'web'], idempotency_key: 'b' });
  assert.deepEqual(await api.jobBatch(17), result);
  assert.deepEqual([result.id, result.snapshot, result.state, result.duplicate], [17, 'abc', 'partial', true]);
  assert.deepEqual(result.parts.map((p) => [p.id, p.batchId, p.worker, p.state, p.dispatchError]), [[90, 17, 'west', 'succeeded', ''], [91, 17, 'east', 'unknown', 'Dispatch unconfirmed']]);
  await api.submitBatch({ ...request, worker: 'west', idempotencyKey: 'p' });
  assert.equal(JSON.parse(calls.at(-1).body).worker, 'west');
});

test('legacy history failure keeps the pool list available and clears on recovery', async () => {
  const partial = [];
  const api = createApi({
    fetchImpl: async () => Response.json([{ id: 1_000_000_000_001, state: 'running' }], {
      headers: partial.length ? {} : { 'x-superlab-legacy-history': 'unavailable' },
    }),
  });
  for (let i = 0; i < 2; i++) {
    const jobs = await api.listJobs({ onLegacyUnavailable: (v) => partial.push(v) });
    assert.equal(jobs[0].id, 1_000_000_000_001);
  }
  assert.deepEqual(partial, [true, false]);
});
