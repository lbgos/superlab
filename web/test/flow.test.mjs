import test from 'node:test';
import assert from 'node:assert/strict';
import { classifyGuest, workloadModel, mapLinks, bundle, pinOf, ofBytes } from '../js/flow.js';

test('guests classify by name tokens, with a fallback class', () => {
  const cls = (name) => classifyGuest({ name });
  assert.equal(cls('jellyfin'), 'media');
  assert.equal(cls('home-assistant'), 'home');
  assert.equal(cls('node-red'), 'home');
  assert.equal(cls('pihole-2'), 'net');
  assert.equal(cls('ci-runner3'), 'build');
  assert.equal(cls('ollama-gpu'), 'comp');
  assert.equal(cls('uptime-kuma'), 'obs');
  assert.equal(cls('blog'), 'other', 'short keys match whole tokens only');
  assert.equal(cls('blogs'), 'other', 'long keys match the start of a token');
  assert.equal(cls(''), 'other');
});

test('Mail and Docs match whole numbered tokens after existing roles', () => {
  for (const [name, id] of [
    ['edge-MAILER02', 'mail'], ['smtp', 'mail'], ['docs1', 'docs'], ['lab_wiki', 'docs'],
    ['docs-builder', 'build'], ['mail-pg2', 'data'], ['mailroom', 'other'], ['docstore', 'other'],
    ['relay1', 'other'], ['graph', 'other'], ['vector2', 'other'],
  ]) assert.equal(classifyGuest({ name }), id, name);
});

const g = (id, host, name, status, more = {}) => ({ id, host, name, status, kind: 'ct', vmid: 1, template: false, stale: false, mem: {}, disk: {}, ...more });
const status = {
  hosts: [
    { id: 'b', kind: 'proxmox', state: 'up', cpu: { busy: 0.5, cores: 8 }, mem: { used: 1, total: 4 }, load: { one: 1.25 } },
    { id: 'a', kind: 'proxmox', state: 'up' },
    { id: 'd', kind: 'proxmox', state: 'stale', okAt: new Date(1000), cpu: { busy: 0.9, cores: 4 } },
    { id: 'idle', kind: 'linux', state: 'up' },
    { id: 'work-laptop', kind: 'linux', state: 'down' },
    { id: 'ct7', kind: 'linux', state: 'up' },
  ],
  guests: [
    g('a/1', 'a', 'plex', 'running'),
    g('a/7', 'a', 'forge', 'running', { vmid: 7 }),
    g('b/2', 'b', 'sonarr', 'stopped'),
    g('b/3', 'b', 'grafana', 'running'),
    g('d/5', 'd', 'ntfy', 'running', { stale: true }),
    g('c/4', 'c', 'mystery', 'running'),
    { ...g('a/9', 'a', 'tmpl', 'stopped'), template: true },
  ],
  storage: [{ host: 'b', name: 'tank', fraction: 0.9 }, { host: 'b', name: 'rpool', fraction: 0.2 }, { host: 'd', name: 'old', fraction: 0.95, stale: true }],
};

test('workload model counts only fresh guests as running or stopped', () => {
  const m = workloadModel(status);
  assert.deepEqual([m.total, m.running, m.stopped, m.stale], [6, 3, 1, 2]);
  assert.deepEqual(m.workloads.map((w) => [w.id, w.n, w.run, w.stop, w.stale]), [['media', 2, 1, 1, 0], ['obs', 2, 1, 0, 1], ['build', 1, 1, 0, 0], ['other', 1, 0, 0, 1]]);
  assert.equal(m.workloads[0].sample, 'plex, sonarr');
  assert.deepEqual(m.workloads[0].to.map((t) => [t.host, t.n, t.run]), [['a', 1, 1], ['b', 1, 0]]);
  const d = m.hosts.find((x) => x.id === 'd');
  assert.deepEqual([d.run, d.stale, d.cpu, d.disk], [0, 1, null, null], 'a stale host shows no live readings');
  assert.equal(m.hosts.find((x) => x.id === 'b').disk, 0.9);
});

test('workload hosts follow Fleet order, nesting and palette', () => {
  const m = workloadModel(status);
  assert.deepEqual(m.hosts.map((x) => x.id), ['a', 'b', 'd', 'idle', 'work-laptop', 'c'], 'Proxmox first; nested ct7 is its guest; unknown host c comes from its guest');
  assert.deepEqual(m.hosts.map((x) => x.hue), ['0', '1', '2', '3', 'off', 'off'], 'offline and unreported hosts are grey');
  assert.equal(m.hosts.find((x) => x.id === 'work-laptop').art, 3);
  assert.deepEqual(m.hosts.map((x) => x.name).slice(0, 2), ['A', 'B']);
});

test('unclassified guests retain the other pin and show only verified guest kinds', () => {
  const guests = [
    g('a/1', 'a', 'alpha', 'running'), g('a/2', 'a', 'beta', 'stopped', { kind: 'vm' }),
    g('b/3', 'b', 'gamma', 'running'), g('b/4', 'b', 'mail', 'running'),
    g('a/5', 'a', 'delta', 'stopped', { template: true }),
  ];
  const model = workloadModel({ hosts: status.hosts, guests });
  assert.deepEqual(pinOf(model, { group: 'other', host: 'a' }), { group: 'other', host: 'a' });
  const other = model.workloads.find((w) => w.id === 'other');
  assert.deepEqual([other.sample, other.run, other.n], ['2 CTs · 1 VM', 2, 3]);
  assert.deepEqual(other.to.map((t) => [t.host, t.n]), [['a', 2], ['b', 1]]);
  guests[1].kind = 'guest';
  assert.equal(workloadModel({ hosts: status.hosts, guests }).workloads.at(-1).sample, 'alpha, beta +1');
});

test('summary totals match the cards they sum', () => {
  const m = workloadModel(status);
  const t = m.totals;
  assert.deepEqual([t.online, t.stale, t.offline], [3, 1, 2]);
  assert.deepEqual([t.cores, t.cpu, t.load, t.memUsed, t.memTotal], [8, 0.5, 1.25, 1, 4], 'only fresh hosts contribute readings');
  assert.deepEqual(t.disk, { fraction: 0.9, pool: 'tank', host: 'b', name: 'B' }, 'stale pools are left out');
  assert.equal(m.hosts.reduce((n, x) => n + x.n, 0), m.total, 'every guest sits on exactly one host');
  assert.equal(m.workloads.reduce((n, w) => n + w.n, 0), m.total, 'and in exactly one group');
});

test('the Forge worker is tagged where it runs', () => {
  const tagged = (worker) => workloadModel(status, { worker }).hosts.filter((x) => x.worker).map((x) => [x.id, x.workerName]);
  assert.deepEqual(tagged('CT7'), [['a', 'forge']], 'a nested worker is tagged on its Proxmox host');
  assert.deepEqual(tagged('idle'), [['idle', '']]);
  assert.deepEqual(tagged('sonarr'), [['b', 'sonarr']], 'a worker named after a guest');
  assert.deepEqual(tagged('elsewhere'), []);
});

test('pins resolve case-insensitively and through nested hosts', () => {
  const m = workloadModel(status);
  assert.deepEqual(pinOf(m, { group: 'obs', host: 'CT7' }), { group: 'obs', host: 'a' });
  assert.deepEqual(pinOf(m, { group: 'nope', host: 'B' }), { group: null, host: 'b' });
  assert.deepEqual(pinOf(m, { group: '', host: 'gone' }), { group: null, host: null });
});

test('map links draw one bundle per shown state and share host slots', () => {
  const m = workloadModel(status);
  const rows = Object.fromEntries(m.workloads.map((w, i) => [w.id, { cy: 30 + i * 60, h: 48 }]));
  const cards = Object.fromEntries(m.hosts.map((x, i) => [x.id, { cy: 60 + i * 130, h: 120 }]));
  const kinds = (links, w, host) => links.find((l) => l.w === w && l.m === host).strands.map((st) => [st.kind, st.count]);
  const all = mapLinks(m, { rows, cards });
  assert.equal(all.length, 6);
  assert.deepEqual(kinds(all, 'media', 'a'), [['run', 6]]);
  assert.deepEqual(kinds(all, 'media', 'b'), [['stop', 2]]);
  assert.deepEqual(kinds(all, 'obs', 'd'), [['stale', 2]]);
  const atA = all.filter((l) => l.m === 'a').map((l) => l.y1);
  assert.deepEqual(atA, [60 - 10.5, 60 + 10.5], 'two groups meet host a in two slots around its centre');
  assert.deepEqual(kinds(mapLinks(m, { rows, cards, mode: 'run' }), 'media', 'b'), [], 'the Running filter hides stopped strands');
  assert.deepEqual(kinds(mapLinks(m, { rows, cards, mode: 'stale' }), 'obs', 'b'), []);
});

test('bundles run end to end with one path per strand', () => {
  const b = bundle(0, 0, 100, 50, 5, { spread: 20 });
  assert.equal(b.strands.length, 5);
  for (const d of b.strands) {
    assert.ok(d.startsWith('M0.0 0.0'));
    assert.ok(d.endsWith('L100.0 50.0'));
    assert.equal((d.match(/L/g) ?? []).length, 40);
  }
});

test('memory reads in the unit of the total', () => {
  const GiB = 1024 ** 3;
  assert.equal(ofBytes(86.4 * GiB, 125 * GiB), '86.4 of 125 GiB');
  assert.equal(ofBytes(512 * 1024 ** 2, 2 * GiB), '0.5 of 2.0 GiB');
});
