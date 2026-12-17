import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { normalizeStatus, normalizeJob, normalizeJobOptions } from '../js/api.js';
import { buildIndex, rankItems, parseQuery, matchRanges } from '../js/search.js';
import { linkTarget } from '../js/target.js';

const now = Date.parse('2026-12-13T12:00:00Z');
const base = JSON.parse(readFileSync(new URL('./fixtures/status.json', import.meta.url)));

function status(edit = () => {}) {
  const raw = structuredClone(base);
  raw.hosts = [
    { id: 'hvx1', kind: 'proxmox', report: { collected_at: now / 1000, cpu: { busy_pct: 12 } }, ok_at: now / 1000 },
    { id: 'hvx2', kind: 'proxmox', error: 'unreachable', ok_at: now / 1000 - 3600 },
    { id: 'ct720', kind: 'linux', report: { collected_at: now / 1000 } },
  ];
  raw.guests = [
    { id: 'hvx1/lxc/101', host: 'hvx1', vmid: 101, name: 'plex', kind: 'container', status: 'running' },
    { id: 'hvx1/qemu/200', host: 'hvx1', vmid: 200, name: 'homeassistant', kind: 'vm', status: 'stopped' },
    { id: 'hvx1/lxc/720', host: 'hvx1', vmid: 720, name: 'forge-worker', kind: 'container', status: 'running' },
  ];
  raw.storage = [
    { host: 'hvx1', name: 'local-zfs', kind: 'zfspool', used_bytes: 90, available_bytes: 10, status: 'available' },
    { host: 'hvx1', name: 'nas', kind: 'nfs', shared: true, used_bytes: 1, available_bytes: 1, status: 'available' },
    { host: 'hvx2', name: 'nas', kind: 'nfs', shared: true, used_bytes: 1, available_bytes: 1, status: 'available' },
  ];
  raw.agents = { data: [{ pid: 11, name: 'claude' }, { pid: 12, name: 'claude' }, { pid: 13, name: 'codex' }] };
  raw.alerts = [{ severity: 'critical', kind: 'host', subject: 'hvx2', message: 'unreachable: timeout' }];
  edit(raw);
  return normalizeStatus(raw);
}

const views = [
  { id: 'fleet', label: 'Fleet' },
  { id: 'jobs', label: 'Jobs' },
  { id: 'notes', label: 'Notes' },
  { id: 'activity', label: 'Activity' },
];
const jobs = [normalizeJob({ id: 42, repo: 'superlab', recipe: 'test', state: 'failed', exit_code: 1 })];
const options = normalizeJobOptions({ repos: [{ name: 'superlab', recipes: ['test', 'clippy'] }], worker: 'ct720' });
const index = () => buildIndex({ status: status(), views, jobs, options, extras: [{ id: 't1', kind: 'tabs', label: 'Grafana', detail: 'grafana.lan', go: () => {} }], now });
const search = (q, items = index()) => {
  const p = parseQuery(q, [...new Set(items.map((x) => x.kind))]);
  return rankItems(items, { tokens: p.tokens, kind: p.kind });
};
const keys = (r) => r.groups.flatMap((g) => g.rows.map((x) => x.key));

test('index links real destinations and collapses duplicates', () => {
  const items = index();
  const by = (k) => items.find((x) => x.key === k);
  assert.deepEqual(by('guest:hvx1/lxc/101').route, ['fleet', { host: 'hvx1', guest: 'hvx1/lxc/101' }]);
  assert.equal(by('guest:hvx1/lxc/101').tag, 'CT 101');
  assert.deepEqual(by('host:hvx1').route, ['fleet', { host: 'hvx1' }]);
  assert.deepEqual(by('job:42').route, ['jobs', { view: 'queue', job: '42' }]);
  assert.deepEqual(by('repo:superlab').route, ['jobs', { repo: 'superlab' }]);
  assert.deepEqual(by('workload:media').route, ['jobs', { group: 'media' }]);
  assert.equal(by('alert:host/hvx2/unreachable: timeout').tone, 'crit');
  assert.equal(by('tab:t1').kind, 'tab');
  // ct720 is the monitored host inside guest 720: one row, found by either id.
  assert.equal(by('host:ct720'), undefined);
  assert.deepEqual(keys(search('ct720')).slice(0, 1), ['guest:hvx1/lxc/720']);
  // Shared pools once, processes once per name.
  assert.equal(items.filter((x) => x.kind === 'storage' && x.label === 'nas').length, 1);
  assert.equal(items.find((x) => x.key === 'agent:claude').detail, '2 processes');
  assert.equal(new Set(items.map((x) => x.key)).size, items.length);
});

test('ids, tags and names rank their row first', () => {
  assert.equal(keys(search('101'))[0], 'guest:hvx1/lxc/101');
  assert.equal(keys(search('ct 101'))[0], 'guest:hvx1/lxc/101');
  assert.equal(keys(search('#42'))[0], 'job:42');
  assert.equal(keys(search('hvx1'))[0], 'host:hvx1');
  assert.equal(keys(search('plex'))[0], 'guest:hvx1/lxc/101');
  assert.equal(keys(search('clippy'))[0], 'repo:superlab');
});

test('fuzzy and multi-token queries need every token', () => {
  assert.ok(keys(search('hmass')).includes('guest:hvx1/qemu/200'));
  assert.ok(keys(search('home stopped')).includes('guest:hvx1/qemu/200'));
  assert.ok(!keys(search('plex stopped')).includes('guest:hvx1/lxc/101'));
  assert.deepEqual(keys(search('zzzz')), []);
});

test('kind prefixes filter and unknown prefixes stay text', () => {
  assert.deepEqual(parseQuery('g: plex'), { kind: 'guest', text: 'plex', tokens: ['plex'] });
  assert.equal(parseQuery('hvx1:local').kind, null);
  assert.equal(parseQuery('pin: grafana').kind, 'pin');
  const [pin] = buildIndex({ extras: [{ id: 'p1', kind: 'pin', label: 'Grafana', detail: 'grafana.lan', go: () => {} }] });
  assert.equal(pin.key, 'pin:p1', 'pinned pages keep their own kind');
  const r = search('job: superlab');
  assert.deepEqual(r.groups.map((g) => g.kind), ['job']);
  assert.equal(r.counts.repo, 1);
});

test('empty query suggests alerts and views', () => {
  const r = rankItems(index(), {});
  assert.deepEqual(r.groups.map((g) => g.kind).slice(0, 2), ['alert', 'view']);
  assert.ok(!keys(r).some((k) => k.startsWith('guest:')));
  assert.equal(rankItems(index(), { kind: 'guest' }).groups[0].rows.length, 3);
});

test('remote rows keep server order without a local match', () => {
  const [note] = buildIndex({ extras: [{ id: 'a.md', label: 'Disk plan', detail: 'ops/a.md', kind: 'note', go: () => {} }] });
  assert.deepEqual(keys(search('raid', [{ ...note, base: 48 }])), ['note:a.md']);
  assert.deepEqual(keys(search('raid', [note])), []);
});

test('highlight ranges follow the matched text', () => {
  assert.deepEqual(matchRanges('Home Assistant', ['assist']), [[5, 11]]);
  assert.deepEqual(matchRanges('homeassistant', ['hmas'], true), [[0, 1], [2, 3], [4, 6]]);
  assert.deepEqual(matchRanges('Café', ['cafe']), [[0, 4]]);
  assert.deepEqual(matchRanges('plex', ['x']), []);
  assert.deepEqual(matchRanges('plex on plex', ['plex']), [[0, 4], [8, 12]]);
});

test('hits link to their exact row', () => {
  const items = buildIndex({ views, status: status((raw) => raw.alerts.push({ severity: 'critical', kind: 'storage', subject: 'hvx1:local-zfs', message: 'unavailable' })), now });
  const route = (k) => items.find((x) => x.key === k).route;
  assert.deepEqual(route('storage:hvx1/local-zfs'), ['storage', { pool: 'hvx1/local-zfs' }]);
  assert.deepEqual(route('storage:shared/nfs/nas'), ['storage', { pool: 'hvx1/nas' }]);
  assert.deepEqual(route('agent:claude'), ['agents', { proc: 'claude' }]);
  assert.deepEqual(route('session:inference/llm-1'), ['agents', { session: 'inference/llm-1' }]);
  assert.deepEqual(route('backup:host/pve-a'), ['backups', { host: 'pve-a' }]);
  assert.deepEqual(route('backup:beat/notes-offsite'), ['backups', { reporter: 'notes-offsite' }]);
  assert.deepEqual(route('view:activity'), ['activity', {}]);
  assert.deepEqual(route('alert:storage/hvx1:local-zfs/unavailable'), ['storage', { pool: 'hvx1/local-zfs' }]);
});

test('stale parents make guests stale and host counts last known', () => {
  const items = buildIndex({
    status: status((raw) => {
      raw.hosts.push({ id: 'mbp', kind: 'macos', report: { collected_at: now / 1000 } });
      raw.guests.push({ id: 'hvx2/lxc/300', host: 'hvx2', vmid: 300, name: 'dns', kind: 'container', status: 'running' });
      raw.guests.push({ id: 'hvx1/lxc/130', host: 'hvx1', vmid: 130, name: 'old', kind: 'container', status: 'running', stale: true });
    }),
    now,
  });
  const detail = (k) => items.find((x) => x.key === k).detail;
  assert.match(detail('guest:hvx2/lxc/300'), /^HVX2 · stale/);
  assert.match(detail('host:hvx2'), /^Unreachable · 1h ago · 1 guest$/);
  assert.match(detail('host:hvx1'), / · 2\/4 guests running · 1 stale · /);
  assert.match(detail('host:mbp'), /^macOS/);
});

test('a link target scrolls and focuses once, then only keeps its mark', () => {
  globalThis.CSS = { escape: (x) => x };
  globalThis.document = { activeElement: null };
  const row = (target) => {
    const cls = new Set();
    return {
      dataset: { target },
      moves: 0,
      classList: { add: (c) => cls.add(c), remove: (c) => cls.delete(c), contains: (c) => cls.has(c) },
      setAttribute() {},
      removeAttribute() {},
      scrollIntoView() {
        this.moves++;
      },
      focus() {
        this.moves++;
        document.activeElement = this;
      },
    };
  };
  let rows = [];
  const root = {
    contains: (el) => rows.includes(el),
    querySelectorAll: (sel) => rows.filter((r) => (sel === '.link-hit' ? r.classList.contains('link-hit') : sel.includes(`"${r.dataset.target}"`))),
  };
  const draw = (...targets) => () => (rows = targets.map(row));
  const link = linkTarget(['host', 'reporter']);
  link.query(new URLSearchParams('reporter=notes'));
  assert.equal(link.paint(root, draw('host:notes', 'reporter:notes')), '');
  const [, hit] = rows;
  assert.equal(hit.moves, 2);
  assert.equal(document.activeElement, hit);
  // A poll redraw while focus sits on the row moves focus to the new row without scrolling.
  link.paint(root, draw('reporter:notes'));
  assert.equal(rows[0].moves, 1);
  assert.ok(rows[0].classList.contains('link-hit'));
  // Focus elsewhere: later redraws mark the row and leave the page alone.
  document.activeElement = null;
  link.paint(root, draw('reporter:notes'));
  assert.equal(rows[0].moves, 0);
  assert.ok(rows[0].classList.contains('link-hit'));
  // A row that is gone reports once; no target clears the mark.
  link.query(new URLSearchParams('host=gone'));
  assert.equal(link.paint(root, draw('reporter:notes')), 'missing');
  assert.equal(link.paint(root, () => {}), '');
  link.query(new URLSearchParams());
  link.paint(root, () => {});
  assert.ok(!rows[0].classList.contains('link-hit'));
});
