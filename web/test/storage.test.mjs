import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeStatus, fullestPool } from '../js/api.js';
import { workloadModel } from '../js/flow.js';
import { diskPercent, diskCells } from '../js/dom.js';
import { alertLabel } from '../js/visuals.js';
import { storageModel, sortUnits, risks, hostOrder, kindName } from '../js/views/storage.js';

const NOW = 1_765_620_000;
const host = (id, kind = 'proxmox', extra = {}) => ({ id, kind, stale: false, ok_at: NOW, error: null, report: { collected_at: NOW }, ...extra });
const pool = (h, name, used, free, extra = {}) => ({ host: h, name, kind: 'dir', status: 'available', shared: false, stale: false, total_bytes: used + free, used_bytes: used, available_bytes: free, ...extra });

function model(raw) {
  return storageModel(normalizeStatus({ hosts: [host('hvx1'), host('hvx2')], guests: [], storage: [], alerts: [], ...raw }));
}

test('a shared pool is one unit, measured from a fresh available member', () => {
  const m = model({
    hosts: [host('hvx1', 'proxmox', { stale: true }), host('hvx2')],
    storage: [
      pool('hvx1', 'nas', 10, 90, { kind: 'nfs', shared: true, stale: true }),
      pool('hvx2', 'nas', 40, 60, { kind: 'nfs', shared: true }),
      pool('hvx1', 'local', 1, 9),
      pool('hvx2', 'local', 1, 9),
    ],
  });
  assert.equal(m.units.length, 3);
  const nas = m.units.find((u) => u.shared);
  assert.equal(nas.id, 'hvx2/nas');
  assert.equal(nas.free, 60);
  assert.equal(nas.stale, false);
  assert.deepEqual(nas.pools.map((p) => p.host), ['hvx1', 'hvx2']);
});

test('a shared pool down on one host is unavailable there and keeps its capacity', () => {
  const m = model({
    storage: [pool('hvx1', 'pbs', 20, 80, { shared: true, kind: 'pbs' }), pool('hvx2', 'pbs', 0, 0, { shared: true, kind: 'pbs', status: 'unavailable', total_bytes: null, used_bytes: null, available_bytes: null })],
  });
  const [u] = m.units;
  assert.equal(u.risk, 'unavailable');
  assert.deepEqual(u.downOn, ['hvx2']);
  assert.equal(u.fraction, 0.2);
  assert.equal(u.level, '');
  assert.equal(m.ready, 0);
  assert.equal(risks(m.units)[0].text, 'pbs unavailable on HVX2');
});

test('low space follows the server alerts, never a local threshold', () => {
  const m = model({
    storage: [pool('hvx1', 'full', 97, 3), pool('hvx1', 'busy', 88, 12), pool('hvx1', 'calm', 99, 1)],
    alerts: [
      { severity: 'critical', kind: 'disk', subject: 'hvx1:full', message: '97% used' },
      { severity: 'warn', kind: 'disk', subject: 'hvx1:busy', message: '88% used' },
    ],
  });
  const by = Object.fromEntries(m.units.map((u) => [u.name, u.risk]));
  assert.deepEqual(by, { full: 'critical', busy: 'warning', calm: 'ok' });
});

test('risk order: unavailable, critical, warning, unknown, stale, then fullest', () => {
  const m = model({
    hosts: [host('hvx1'), host('box', 'linux', { stale: true, ok_at: NOW - 600 })],
    storage: [
      pool('hvx1', 'a', 10, 90),
      pool('hvx1', 'b', 50, 50),
      pool('box', '/', 50, 50, { stale: true }),
      pool('hvx1', 'c', 0, 0, { status: 'unknown', total_bytes: null, used_bytes: null, available_bytes: null }),
      pool('hvx1', 'd', 90, 10),
      pool('hvx1', 'e', 0, 0, { status: 'unavailable', total_bytes: null, used_bytes: null, available_bytes: null }),
    ],
    alerts: [{ severity: 'warn', kind: 'disk', subject: 'hvx1:d', message: '90% used' }],
  });
  assert.deepEqual(sortUnits(m.units).map((u) => u.name), ['e', 'd', 'c', '/', 'b', 'a']);
  const stale = m.units.find((u) => u.name === '/');
  assert.equal(stale.okAt.getTime(), (NOW - 600) * 1000);
  assert.equal(m.attention, 4);
});

test('column sorts keep pools without data last', () => {
  const m = model({ storage: [pool('hvx1', 'big', 10, 900), pool('hvx1', 'none', 0, 0, { total_bytes: null, used_bytes: null, available_bytes: null }), pool('hvx1', 'small', 10, 5)] });
  assert.deepEqual(sortUnits(m.units, 'free').map((u) => u.name), ['small', 'big', 'none']);
  assert.deepEqual(sortUnits(m.units, 'used').map((u) => u.name), ['small', 'big', 'none']);
  assert.deepEqual(sortUnits(m.units, 'size').map((u) => u.name), ['big', 'small', 'none']);
});

test('pools on one host with byte-identical free space are marked as sharing it', () => {
  const m = model({ storage: [pool('hvx1', 'local', 41, 57), pool('hvx1', 'local-zfs', 270, 57, { kind: 'zfspool' }), pool('hvx2', 'local', 3, 57), pool('hvx1', 'tank', 1, 58)] });
  const same = Object.fromEntries(m.units.map((u) => [u.id, u.sameFree]));
  assert.deepEqual(same, { 'hvx1/local': ['local-zfs'], 'hvx1/local-zfs': ['local'], 'hvx2/local': [], 'hvx1/tank': [] });
});

test('stale pools collapse to one risk line per host', () => {
  const m = model({
    hosts: [host('mac', 'macos', { stale: true, ok_at: NOW - 7200 })],
    storage: [pool('mac', '/', 5, 5, { stale: true, kind: 'apfs' }), pool('mac', '/Volumes/x', 5, 5, { stale: true })],
  });
  const list = risks(m.units, NOW * 1000);
  assert.equal(list.length, 1);
  assert.equal(list[0].level, 'stale');
  assert.equal(list[0].text, 'Mac storage from 2h ago');
});

test('hosts follow Fleet order and art', () => {
  const st = normalizeStatus({ hosts: [host('nas', 'linux'), host('hvx2'), host('hvx1'), host('laptop', 'macos')], guests: [], storage: [], alerts: [] });
  const order = hostOrder(st);
  assert.deepEqual(order.map((o) => o.host.id), ['hvx1', 'hvx2', 'laptop', 'nas']);
  assert.deepEqual(order.map((o) => o.variant), [0, 1, 3, 1]);
});

test('type names', () => {
  assert.equal(kindName('lvmthin'), 'LVM-thin');
  assert.equal(kindName('fuseblk'), 'fuseblk');
  assert.equal(kindName('unknown'), 'Unknown type');
});

test('Linux shares stay visible and alert separately from the host disk', () => {
  const st = normalizeStatus({
    hosts: [host('box', 'linux'), host('other', 'linux')],
    storage: [
      pool('box', '/', 84, 16, { kind: 'ext4', total_bytes: 105 }),
      pool('box', '/mnt/share', 88, 12, { kind: 'cifs' }),
      pool('box', '/mnt/files', 9984, 16, { kind: 'fuse.sshfs' }),
      pool('other', '/mnt/share', 100, 0, { kind: 'NFS4' }),
    ],
    alerts: [
      { severity: 'warn', kind: 'disk', subject: 'box:/mnt/share', message: 'Network share 88% used' },
      { severity: 'critical', kind: 'disk', subject: 'box:/mnt/files', message: 'Network share <100% used' },
      { severity: 'critical', kind: 'disk', subject: 'other:/mnt/share', message: 'Network share 100% used' },
    ],
  });
  assert.equal(fullestPool(st.storage, 'box').available, 16);
  assert.equal(fullestPool(st.storage, 'other'), null);
  assert.deepEqual(workloadModel(st).totals.disk, { fraction: 0.84, pool: '/', host: 'box', name: 'Box' });
  const m = storageModel(st);
  assert.equal(m.units.filter((u) => u.network).length, 3);
  assert.ok(m.units.every((u) => !u.sameFree.length));
  assert.deepEqual(risks(m.units).map((r) => r.text), [
    'Other share /mnt/share at 100%', 'Box share /mnt/files at <100%', 'Box share /mnt/share at 88%',
  ]);
  const alert = alertLabel(st.alerts[1]);
  assert.deepEqual([alert.text, alert.tail, alert.pool], ['Box share /mnt/files', ' <100%', '/mnt/files']);
});

test('managed Proxmox pools, APFS and local FUSE remain eligible', () => {
  const st = normalizeStatus({
    hosts: [host('hvx1'), host('mac', 'macos'), host('box', 'linux')],
    storage: [
      pool('hvx1', 'nas', 95, 5, { kind: 'nfs', shared: true }),
      pool('mac', '/System/Volumes/Data', 999, 1, { kind: 'apfs' }),
      pool('box', '/local', 99, 1, { kind: 'fuse.local' }),
      pool('box', '/offline', 100, 0, { status: 'unavailable' }),
    ],
  });
  assert.deepEqual(st.hosts.map((h) => fullestPool(st.storage, h.id).fraction), [0.95, 0.999, 0.99]);
  assert.deepEqual([0, 0.84, 0.975, 0.9999, 1].map((f) => diskCells(f, 20)), [0, 17, 19, 19, 20]);
  assert.deepEqual([0.994, 0.995, 0.9999, 1].map(diskPercent), ['99', '<100', '<100', '100']);
});
