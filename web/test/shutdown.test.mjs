import test from 'node:test';
import assert from 'node:assert/strict';
import { createApi, normalizeStatus } from '../js/api.js';
import { powerTarget, shutdownProblem } from '../js/views/shutdown.js';

function fleet() {
  const status = normalizeStatus({
    hosts: ['alpha', 'beta'].map((id) => ({ id, kind: 'proxmox', transport: 'ssh', report: {} })),
    guests: ['alpha', 'beta'].map((host) => ({ id: host + '/123', host, vmid: 123, name: 'worker', kind: 'container', status: 'running' })),
  });
  const state = { status, updatedAt: new Date(), online: true };
  const [host] = status.hosts;
  const [guest] = status.guests;
  return { state, host, guest };
}

test('shutdown binds a running guest to the selected host, kind, VMID and identity across polls', () => {
  const { state, host, guest } = fleet();
  assert.equal(shutdownProblem(state, host), '');
  assert.ok(shutdownProblem(state, host, null, { blockers: [] }), 'a newly running guest invalidates a clear host preview');
  assert.equal(shutdownProblem(state, host, guest), '');
  assert.ok(shutdownProblem(state, host, state.status.guests[1]));
  for (const patch of [{ name: 'replacement' }, { kind: 'vm' }, { id: 'other' }, { vmid: 124 }, { stale: true }, { template: true }, { status: 'paused' }, { status: 'stopped' }]) {
    const next = fleet().state;
    Object.assign(next.status.guests[0], patch);
    assert.ok(shutdownProblem(next, host, guest), JSON.stringify(patch));
  }
  host.guests.push({ ...guest, kind: 'vm' });
  assert.ok(shutdownProblem(state, host, guest));
});

test('unavailable inventory and lost freshness invalidate both host and guest review', () => {
  const { state, host, guest } = fleet();
  for (const patch of [{ online: false }, { error: Error() }, { updatedAt: new Date(0) }, { status: null }]) {
    assert.ok(shutdownProblem({ ...state, ...patch }, host));
    assert.ok(shutdownProblem({ ...state, ...patch }, host, guest));
  }
  for (const patch of [{ kind: 'linux' }, { transport: 'local' }, { stale: true }, { state: 'down' }, { errors: [{ section: 'pve_resources' }] }]) {
    const next = fleet().state;
    Object.assign(next.status.hosts[0], patch);
    assert.ok(shutdownProblem(next, host));
    assert.ok(shutdownProblem(next, host, guest));
  }
});

const target = { id: 'alpha/123', host: 'alpha', vmid: 123, name: 'worker', kind: 'container', command: 'pct shutdown 123 --timeout 120 --forceStop 0' };
const machine = { id: 'alpha', host: 'alpha', vmid: null, name: 'node1', kind: 'machine', command: '/usr/bin/systemctl poweroff' };
const op = { id: 9, target: target.id, kind: target.kind, state: 'running', detail: '', started_at: 1700000000 };
const previewId = 'a'.repeat(64);
function preview(t = target) {
  return {
    target: t, identity: { hostname: 'node1', name: t.name, vmid: t.vmid, kind: t.kind, status: 'running' },
    guests: t === machine ? [] : [{ ...t, status: 'running' }], active_jobs: [], warnings: [], blockers: [],
    preview_id: previewId, confirm_text: t.id, expires_at: Math.floor(Date.now() / 1000) + 60,
  };
}

test('only the exact configured identity can open a shutdown preview', () => {
  const { host, guest } = fleet();
  const select = (...targets) => powerTarget({ targets }, host, guest);
  assert.equal(select(machine, target), target);
  assert.equal(powerTarget({ targets: [machine] }, host), machine);
  assert.equal(select(target, target), null);
  for (const patch of [{ id: 'beta/123' }, { host: 'beta' }, { kind: 'vm' }, { vmid: 124 }, { name: 'renamed' }]) {
    assert.equal(select({ ...target, ...patch }), null);
  }
  for (const patch of [{ kind: 'macos' }, { transport: 'local' }]) {
    const { state, host } = fleet();
    Object.assign(host, patch);
    assert.ok(shutdownProblem(state, host));
  }
});

function service(respond) {
  const calls = [];
  const api = createApi({
    onReauth: () => assert.fail('power must not trigger automatic reauthentication'),
    fetchImpl: async (path, init) => {
      if (path === '/api/auth/session') return Response.json({ csrf_token: 'fixture' });
      calls.push({ path, ...init });
      return respond(path, init);
    },
  });
  return { api, calls };
}

test('previews fail closed on missing impact, substituted identities and unsafe machine state', async () => {
  const inspect = (p, t = target) => service(() => Response.json(p)).api.previewShutdown(t);
  for (const patch of [
    { target: { ...target, kind: 'vm' } }, { identity: { ...preview().identity, name: 'other' } },
    { blockers: null }, { active_jobs: null }, { guests: [] }, { preview_id: null }, { confirm_text: '123' },
  ]) await assert.rejects(inspect({ ...preview(), ...patch }));
  const blocked = await inspect({ ...preview(), preview_id: null, identity: {}, guests: [], blockers: [{ code: 'locked', message: 'Locked' }] });
  assert.deepEqual(blocked.blockers, ['Locked']);
  assert.deepEqual((await inspect(preview(machine), machine)).blockers, []);
  assert.ok((await inspect({ ...preview(machine), guests: preview().guests }, machine)).blockers.length);
  assert.ok((await inspect({ ...preview(), active_jobs: [{ blocking: true }] })).blockers.length);
  await assert.rejects(inspect({ ...preview(machine), identity: { ...preview(machine).identity, hostname: 'other' } }, machine));
});

test('power uses CSRF, separates proof from confirmation and follows only the same operation', async () => {
  const { api, calls } = service((path) => Response.json({
    '/api/power/targets': { targets: [target], busy: false },
    '/api/power/preview': preview(),
    '/api/auth/reauth': { ok: true },
    '/api/power/execute': { operation: op },
    '/api/power/operations/9': { ...op, state: 'accepted' },
  }[path]));
  await api.session();
  const [selected] = (await api.powerTargets()).targets;
  const plan = await api.previewShutdown(selected);
  await api.reauth('synthetic');
  const result = await api.executeShutdown(plan, target.id);
  assert.equal((await api.powerOperation(target, result.id)).state, 'accepted');
  const posts = calls.filter((c) => c.method === 'POST');
  assert.deepEqual(posts.map((c) => JSON.parse(c.body)), [
    { target: 'alpha/123' }, { token: 'synthetic' }, { preview_id: previewId, target: 'alpha/123', confirm: 'alpha/123' },
  ]);
  assert.ok(posts.every((c) => c.headers['x-csrf-token'] === 'fixture' && c.redirect === 'error'));
  await assert.rejects(service(() => Response.json({})).api.reauth('synthetic'));
  await assert.rejects(service(() => Response.json({ ...op, target: 'beta/123' })).api.powerOperation(target, 9));
});

test('no execute replay after a challenge, disconnect or error, including conflicts with existing operations', async () => {
  const plan = { target, previewId };
  for (const status of [0, 400, 403, 404, 409, 500]) {
    const { api, calls } = service(() => {
      if (!status) throw new TypeError('network');
      return Response.json({ error: 're-authentication required' }, { status });
    });
    await assert.rejects(api.executeShutdown(plan, target.id), { status });
    assert.equal(calls.length, 1);
  }
  const { api, calls } = service(() => Response.json({ operation: { ...op, state: 'unknown' } }, { status: 409 }));
  assert.equal((await api.executeShutdown(plan, target.id)).state, 'unknown');
  assert.equal(calls.length, 1);
});

test('guest actions bind preview, execution and node readback to the same action and target', async () => {
  for (const action of ['start', 'shutdown', 'restart', 'force_stop']) {
    const p = { ...preview(), action };
    const initial = action === 'start' ? 'stopped' : 'running';
    p.identity.status = p.guests[0].status = initial;
    const observed = action === 'start' || action === 'restart' ? 'running' : 'stopped';
    const { api, calls } = service((path) => Response.json({
      '/api/power/preview': p,
      '/api/power/execute': { operation: { ...op, action } },
      '/api/power/operations/9': { ...op, action, state: 'accepted', guest_status: observed, finished_at: 1700000001 },
    }[path]));
    await api.session();
    const plan = await api.previewGuest(target, action);
    const running = await api.executeShutdown(plan, target.id);
    assert.equal(running.action, action);
    const result = await api.powerOperation(target, running.id);
    assert.equal(result.status, observed);
    assert.ok(result.finished);
    assert.deepEqual(calls.filter((c) => c.method === 'POST').map((c) => JSON.parse(c.body)), [
      { target: target.id, action }, { preview_id: previewId, target: target.id, confirm: target.id, action },
    ]);
    await assert.rejects(api.previewGuest(target, action === 'restart' ? 'force_stop' : 'restart'));
    p.identity.status = initial === 'stopped' ? 'running' : 'stopped';
    await assert.rejects(api.previewGuest(target, action));
  }
});

test('an interrupted legacy record covers its entire second, a precise result uses its actual timestamp', async () => {
  const read = (finished_us) => service(() => Response.json({
    ...op, state: 'unknown', finished_at: 100, finished_us,
  })).api.powerOperation(target, op.id);
  assert.equal((await read(null)).finishedUs, 100_999_999);
  assert.equal((await read(100_123_456)).finishedUs, 100_123_456);
});
