import test from 'node:test';
import assert from 'node:assert/strict';
import { columns, normalizeHistory, nestedHosts, displayName, alertLabel, hostStateText, connectionLabel } from '../js/visuals.js';

test('a failed poll distinguishes hub reachability from this device going offline', () => {
  const ok = { online: true, updatedAt: new Date() };
  const failed = { ...ok, error: { kind: 'offline' } };
  assert.equal(connectionLabel(failed), 'Unreachable');
  assert.equal(connectionLabel({ ...failed, online: false }), 'Offline');
  assert.equal(connectionLabel({ ...ok, error: { kind: 'http' } }), 'Error');
  assert.equal(connectionLabel(ok), 'Live');
  assert.equal(connectionLabel(ok, ''), '');
});

test('history columns average covering samples and keep gaps null', () => {
  const samples = [
    { t: 0, cpu: 10 },
    { t: 60, cpu: 30 },
    { t: 240, cpu: null },
  ];
  assert.deepEqual(columns(samples, { from: 0, to: 300, n: 5, value: (x) => x.cpu }), [10, 30, null, null, null]);
  // A one-minute sample spans every column it overlaps.
  assert.deepEqual(columns([{ t: 0, cpu: 50 }], { from: 0, to: 120, n: 4, value: (x) => x.cpu }), [50, 50, null, null]);
  assert.deepEqual(columns([{ t: 0, cpu: 20 }, { t: 60, cpu: 40 }], { from: 0, to: 120, n: 1, value: (x) => x.cpu }), [30]);
  // A sample's own step overrides the default.
  assert.deepEqual(columns([{ t: 0, step: 30, cpu: 50 }], { from: 0, to: 120, n: 4, value: (x) => x.cpu }), [50, null, null, null]);
});

test('history wire format normalizes fractions to percent', () => {
  const h = normalizeHistory({ from: 0, to: 60, interval_secs: 30, hosts: [{ host: 'a', samples: [{ t: 0, cpu_busy_pct: 5, mem_used_frac: 0.5, storage_used_frac: null }] }] });
  assert.equal(h.interval, 30);
  assert.deepEqual(h.hosts.get('a')[0].mem, 50);
  assert.equal(h.hosts.get('a')[0].disk, null);
  assert.equal(normalizeHistory({ error: 'x' }), null);
});

test('a monitored host that is also a Proxmox guest is nested once', () => {
  const hosts = [{ id: 'hvx2', kind: 'proxmox' }, { id: 'ct726', kind: 'linux' }, { id: 'laptop', kind: 'linux' }, { id: 'gateway', kind: 'linux' }];
  const guests = [
    { id: 'hvx2/726', host: 'hvx2', vmid: 726, kind: 'ct', name: 'mirror', template: false },
    { id: 'hvx2/101', host: 'hvx2', vmid: 101, kind: 'vm', name: 'gateway', template: false },
  ];
  const nested = nestedHosts(hosts, guests);
  assert.deepEqual([...nested.keys()].sort(), ['ct726', 'gateway']);
  assert.equal(nested.get('ct726').id, 'hvx2/726');
  assert.equal(nestedHosts([{ id: 'vm726', kind: 'linux' }, ...hosts.slice(0, 1)], guests).size, 0);
});

test('names and alert labels', () => {
  assert.equal(displayName('hvx3'), 'HVX3');
  assert.equal(displayName('laptop'), 'Laptop');
  assert.deepEqual(alertLabel({ kind: 'disk', subject: 'hvx3:local-zfs', message: '96% used' }), { text: 'HVX3 local-zfs', extra: ' at', tail: ' 96%', host: 'hvx3', pool: 'local-zfs', icon: 'Alert' });
  assert.equal(alertLabel({ kind: 'disk', subject: 'ct900:/', message: '92% used' }).text, 'CT900 disk');
  assert.equal(displayName('macbook'), 'MacBook');
  assert.equal(alertLabel({ kind: 'host', subject: 'laptop', message: 'unreachable: timeout' }).text, 'Laptop unreachable');
  assert.deepEqual(alertLabel({ kind: 'stale', subject: 'hvx2', message: 'no fresh data for 400s' }), { text: 'HVX2 stale', host: 'hvx2', icon: 'Offline' });
  assert.equal(alertLabel({ kind: 'stale', subject: 'session:abc', message: 'no heartbeat for 900s' }).host, '');
});

test('host state text names the state and the age of the last good data', () => {
  const now = 10_000_000;
  assert.equal(hostStateText({ state: 'up', okAt: new Date(now) }, now), '');
  assert.equal(hostStateText({ state: 'stale', okAt: new Date(now - 720_000) }, now), 'Stale · 12m ago');
  assert.equal(hostStateText({ state: 'down', okAt: new Date(now - 10_000) }, now), 'Unreachable · just now');
  assert.equal(hostStateText({ state: 'down', okAt: null }, now), 'Unreachable');
  assert.equal(hostStateText({ state: 'unknown', okAt: null }, now), 'No data yet');
});
