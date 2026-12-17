import { h, replace, empty, bytes, ago, diskPercent, diskCells } from '../dom.js';
import { statusGate } from './common.js';
import { linkTarget } from '../target.js';
import { icon, machine, drawer, nestedHosts, displayName, kindLabel, isLaptop, hostStateText, connectionLabel } from '../visuals.js';

// Severity comes from the server's disk and storage alerts, so the bars follow
// the configured thresholds. A shared pool counts once, whichever hosts report it.

const RANK = { unavailable: 0, critical: 1, warning: 2, unknown: 3, stale: 4, ok: 5 };
const SERIES = 6;
const STRIPE = ['ok', 'warning', 'critical', 'stale', 'unknown', 'unavailable'];
const CELLS = 40;
const KINDS = {
  zfspool: 'ZFS pool',
  zfs: 'ZFS',
  dir: 'Directory',
  lvm: 'LVM',
  lvmthin: 'LVM-thin',
  nfs: 'NFS',
  cifs: 'SMB/CIFS',
  pbs: 'Proxmox Backup Server',
  cephfs: 'CephFS',
  rbd: 'Ceph RBD',
  iscsi: 'iSCSI',
  iscsidirect: 'iSCSI',
  glusterfs: 'GlusterFS',
  btrfs: 'Btrfs',
  apfs: 'APFS',
  ext4: 'ext4',
  xfs: 'XFS',
};
const SORTS = {
  risk: { label: 'Risk', cmp: (a, b) => a.rank - b.rank || (b.fraction ?? -1) - (a.fraction ?? -1) || byName(a, b) },
  name: { label: 'Pool', cmp: (a, b) => byName(a, b) },
  used: { label: 'Utilization', cmp: (a, b) => nullsLast(a.fraction, b.fraction, (x, y) => y - x) || byName(a, b) },
  free: { label: 'Free', cmp: (a, b) => nullsLast(a.free, b.free, (x, y) => x - y) || byName(a, b) },
  size: { label: 'Size', cmp: (a, b) => nullsLast(a.size, b.size, (x, y) => y - x) || byName(a, b) },
};

const byName = (a, b) => a.name.localeCompare(b.name) || a.host.localeCompare(b.host);
const nullsLast = (x, y, f) => (x === null && y === null ? 0 : x === null ? 1 : y === null ? -1 : f(x, y));

export const kindName = (kind) => KINDS[kind] ?? (kind && kind !== 'unknown' ? kind : 'Unknown type');

/**
 * One unit per physical pool: a host's own pools, plus each shared pool once
 * (keyed by type and name) with every host that reports it as a member.
 */
export function storageModel(status) {
  const hostById = new Map(status.hosts.map((x) => [x.id, x]));
  const alerts = new Map();
  for (const a of status.alerts) {
    if (a.kind !== 'disk' && a.kind !== 'storage') continue;
    const list = alerts.get(a.subject) ?? [];
    list.push(a);
    alerts.set(a.subject, list);
  }
  const groups = new Map();
  for (const p of status.storage) {
    const key = p.shared ? `shared/${p.kind}/${p.name}` : p.id;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(p);
  }
  const units = [...groups].map(([key, pools]) => unit(key, pools, hostById, alerts));
  for (const u of units) {
    if (u.shared || u.network || u.free === null || u.free === 0) continue;
    u.sameFree = units.filter((o) => o !== u && !o.shared && !o.network && o.host === u.host && o.free === u.free).map((o) => o.name);
  }
  return {
    units,
    hostById,
    ready: units.filter((u) => u.state === 'available' && !u.stale).length,
    attention: units.filter((u) => u.rank < RANK.ok).length,
  };
}

function unit(key, pools, hostById, alerts) {
  const fresh = pools.filter((p) => !p.stale);
  const rep = fresh.find((p) => p.status === 'available' && p.fraction !== null) ?? fresh.find((p) => p.status === 'available') ?? fresh[0] ?? pools[0];
  const own = pools.flatMap((p) => alerts.get(`${p.host}:${p.name}`) ?? []);
  const down = pools.filter((p) => p.status === 'unavailable');
  const disk = own.filter((a) => a.kind === 'disk');
  const level = disk.some((a) => a.level === 'critical') ? 'critical' : disk.length ? 'warning' : '';
  const stale = !fresh.length;
  const state = down.length ? 'unavailable' : rep.status;
  const risk = down.length ? 'unavailable' : level || (rep.status === 'unknown' ? 'unknown' : stale ? 'stale' : 'ok');
  const host = hostById.get(rep.host);
  return {
    key,
    id: rep.id,
    name: rep.name,
    kind: rep.kind,
    host: rep.host,
    shared: pools[0].shared,
    network: rep.network,
    pools,
    downOn: down.map((p) => p.host),
    state,
    risk,
    rank: RANK[risk],
    level,
    stale,
    okAt: stale ? (host?.okAt ?? null) : null,
    alerts: own,
    used: rep.used,
    free: rep.available,
    size: rep.total,
    fraction: rep.fraction,
    sameFree: [],
  };
}

/** Hosts in Fleet order with their art: Proxmox first, guests monitored as hosts last. */
export function hostOrder(status) {
  const nested = nestedHosts(status.hosts, status.guests);
  const order = (x) => (nested.has(x.id) ? 2 : x.kind === 'proxmox' ? 0 : 1);
  let lit = 0;
  let racked = 0;
  return status.hosts
    .slice()
    .sort((a, b) => order(a) - order(b) || a.id.localeCompare(b.id))
    .map((host) => {
      const dark = host.state === 'down' || host.state === 'unknown';
      const guest = nested.get(host.id) ?? null;
      const i = guest ? -1 : racked++;
      return {
        host,
        guest,
        color: dark ? 'var(--off)' : `var(--series-${(lit++ % SERIES) + 1})`,
        variant: guest ? null : host.kind === 'proxmox' ? i % 3 : isLaptop(host.id, host.kind) ? 3 : 1,
      };
    });
}

export function sortUnits(units, by = 'risk') {
  return units.slice().sort(SORTS[by]?.cmp ?? SORTS.risk.cmp);
}

const unitLabel = (u) => (u.shared ? u.name : `${displayName(u.host)} ${u.network ? 'share ' : ''}${u.name}`);
const pctText = (f) => (f === null ? '—' : `${diskPercent(f)}%`);
const exact = (n) => (n === null ? '—' : `${Math.round(n).toLocaleString('en-US')} bytes`);

/** Short reasons a unit needs attention, most urgent first; stale pools collapse to one line per host. */
export function risks(units, now = Date.now()) {
  const out = [];
  const staleHosts = new Map();
  for (const u of sortUnits(units.filter((x) => x.rank < RANK.ok))) {
    if (u.risk === 'stale') {
      if (!staleHosts.has(u.host)) staleHosts.set(u.host, u);
      continue;
    }
    const text =
      u.risk === 'unavailable'
        ? u.shared && u.downOn.length < u.pools.length
          ? `${u.name} unavailable on ${u.downOn.map(displayName).join(', ')}`
          : `${unitLabel(u)} unavailable`
        : u.risk === 'unknown'
          ? `${unitLabel(u)} status unknown`
          : `${unitLabel(u)} at ${pctText(u.fraction)}`;
    out.push({ level: u.risk === 'critical' || u.risk === 'unavailable' ? 'critical' : 'warning', text, extra: u.free !== null && u.level ? `${bytes(u.free)} free` : '', unit: u });
  }
  for (const [host, u] of staleHosts) {
    out.push({ level: 'stale', text: `${displayName(host)} storage ${u.okAt ? `from ${ago(u.okAt, now)}` : 'not collected yet'}`, extra: '', host });
  }
  return out;
}

export function mount(root, ctx) {
  let view = 'hosts';
  let filter = 'all';
  let sort = 'risk';
  let model = null;
  const link = linkTarget(['pool', 'host']);
  query(ctx.query);

  const liveWord = h('span', { class: 'st-live-word' }, 'Live');
  const liveTime = h('time');
  const live = h(
    'div',
    { class: 'st-live', role: 'status' },
    h('span', {}, h('i', { class: 'led' }), liveWord),
    h('b', {}, '·'),
    liveTime,
    h('button', { type: 'button', class: 'icon-btn', 'aria-label': 'Refresh', title: 'Refresh (r)', onclick: () => ctx.poll() }, icon('Refresh', 15)),
  );
  const readyNum = h('div', { class: 'st-num' });
  const readyBar = h('div', { class: 'st-stripes', 'aria-hidden': 'true' });
  const riskList = h('div', { class: 'st-risks', 'aria-label': 'Storage risks' });
  const hero = h(
    'section',
    { class: 'st-hero' },
    h('div', { class: 'st-title' }, h('h1', {}, 'Storage'), live),
    h('div', { class: 'st-ready' }, h('div', { class: 'st-ready-top' }, readyNum, readyBar), h('span', {}, 'Pools available')),
    riskList,
  );
  const viewSwitch = switchGroup('Layout', [['hosts', 'By host'], ['list', 'All pools']], () => view, (v) => ((view = v), paint()));
  const filterSwitch = switchGroup('Filter', [['all', 'All'], ['attention', 'Attention']], () => filter, (v) => ((filter = v), paint()));
  const sortSelect = h(
    'select',
    { class: 'st-sort', 'aria-label': 'Sort pools', onchange: (e) => ((sort = e.target.value), paint()) },
    Object.entries(SORTS).map(([k, s]) => h('option', { value: k, selected: k === sort }, `Sort: ${s.label}`)),
  );
  const count = h('span', { class: 'st-count' });
  const tools = h('div', { class: 'st-tools' }, h('h2', {}, 'Pools', count), h('div', { class: 'st-controls' }, sortSelect, filterSwitch.el, viewSwitch.el));
  const table = h('div', { class: 'st-table', role: 'table', 'aria-label': 'Storage pools' });
  root.append(h('div', { class: 'stv' }, hero, tools, table));

  const tick = setInterval(() => paintLive(ctx.state), 5000);

  function query(q) {
    link.query(q);
    if (link.key) filter = 'all';
  }

  function paint(st = ctx.state) {
    paintLive(st);
    const gate = statusGate(st);
    if (gate) {
      model = null;
      replace(readyNum);
      replace(readyBar);
      replace(riskList);
      return replace(table, gate);
    }
    model = storageModel(st.status);
    paintHero(model);
    filterSwitch.sync();
    viewSwitch.sync();
    sortSelect.value = sort;
    filterSwitch.el.querySelector('[data-value="attention"]').textContent = model.attention ? `Attention ${model.attention}` : 'Attention';
    replace(count, String(model.units.length));
    link.paint(table, () => paintTable(model, st.status));
  }

  function paintLive(st) {
    const bad = !st.online || Boolean(st.error);
    live.classList.toggle('bad', bad);
    liveWord.textContent = connectionLabel(st);
    liveTime.textContent = st.updatedAt ? since(st.updatedAt) : '';
  }

  function paintHero(m) {
    replace(readyNum, String(m.ready), h('b', {}, '/'), h('span', {}, String(m.units.length)));
    const shown = m.units.slice().sort((a, b) => STRIPE.indexOf(a.risk) - STRIPE.indexOf(b.risk)).slice(0, 60);
    readyBar.classList.toggle('dense', shown.length > 24);
    replace(readyBar, shown.map((u) => h('em', { class: `s-${u.risk}` })));
    const list = risks(m.units);
    if (!list.length) return replace(riskList, h('p', { class: 'st-calm' }, icon('Shield', 17), m.units.length ? 'No storage risks reported' : 'No storage reported'));
    const shownRisks = list.length > 3 ? list.slice(0, 2) : list;
    replace(
      riskList,
      shownRisks.map((r) =>
        h(
          'button',
          { type: 'button', class: r.level, title: r.unit ? `${r.unit.host}:${r.unit.name}` : r.host, onclick: () => (r.unit ? inspect(r.unit) : reveal(`host:${r.host}`)) },
          icon(r.level === 'stale' ? 'Offline' : 'Alert', 17),
          h('span', {}, r.text, r.extra ? h('small', {}, r.extra) : null),
          icon('Arrow', 15),
        ),
      ),
      list.length > 3
        ? h('button', { type: 'button', class: 'more', onclick: () => ((filter = 'attention'), (view = 'list'), paint()) }, icon('Alert', 17), h('span', {}, `${list.length - 2} more need attention`), icon('Arrow', 15))
        : null,
    );
  }

  function reveal(key) {
    const el = table.querySelector(`[data-target="${CSS.escape(key)}"]`);
    if (!el) return;
    el.scrollIntoView({ block: 'start' });
    el.focus?.({ preventScroll: true });
  }

  function paintTable(m, status) {
    const pick = (u) => filter === 'all' || u.rank < RANK.ok;
    const head = h(
      'div',
      { class: 'st-row st-head', role: 'row' },
      [['name', 'Pool'], ['used', 'Utilization'], [null, 'Used'], ['free', 'Free'], ['size', 'Size']].map(([k, label]) =>
        k
          ? h(
              'span',
              { role: 'columnheader', 'aria-sort': sort === k ? (k === 'name' || k === 'free' ? 'ascending' : 'descending') : undefined },
              h('button', { type: 'button', class: ['st-sorter', sort === k && 'on'], onclick: () => ((sort = sort === k ? 'risk' : k), paint()), title: sort === k ? 'Back to risk order' : `Sort by ${label.toLowerCase()}` }, label, sort === k ? icon('Down', 14) : null),
            )
          : h('span', { role: 'columnheader' }, label),
      ),
      h('span', { 'aria-hidden': 'true' }),
    );
    if (!m.units.length && !status.hosts.length) return replace(table, empty('No storage reported.'));
    if (view === 'list') {
      const list = sortUnits(m.units.filter(pick), sort);
      return replace(table, head, list.length ? h('div', { class: 'st-group', role: 'rowgroup' }, list.map((u) => row(u, true))) : calmEmpty());
    }
    const shared = sortUnits(m.units.filter((u) => u.shared && pick(u)), sort);
    const network = sortUnits(m.units.filter((u) => u.network && pick(u)), sort);
    const local = m.units.filter((u) => !u.shared && !u.network);
    const sections = hostOrder(status)
      .map((o) => ({ ...o, units: sortUnits(local.filter((u) => u.host === o.host.id && pick(u)), sort), all: local.filter((u) => u.host === o.host.id) }))
      .filter((b) => b.units.length || (filter === 'all' && !b.all.length && b.host.state !== 'up'))
      .map((b) => ({ units: b.units, el: group(hostBand(b), b.units, b.all.length ? null : b.host.hasReport ? 'No storage reported by this host.' : hostStateText(b.host) || 'No report collected yet.') }));
    if (shared.length) sections.push({ units: shared, el: group(sharedBand(shared), shared) });
    if (network.length) sections.push({ units: network, el: group(sharedBand(network), network) });
    // Risk order puts the band holding the most urgent pool first; the sort is stable, so ties keep Fleet order.
    const worst = (x) => Math.min(RANK.ok, ...x.units.map((u) => u.rank));
    if (sort === 'risk') sections.sort((a, b) => worst(a) - worst(b));
    replace(table, head, sections.length ? sections.map((x) => x.el) : calmEmpty());
  }

  const calmEmpty = () => h('p', { class: 'st-empty' }, filter === 'attention' ? 'No pool needs attention.' : 'No storage reported.');

  function group(band, units, note = null) {
    return h('div', { class: 'st-group', role: 'rowgroup' }, band, units.map((u) => row(u, false)), note ? h('p', { class: 'st-note' }, note) : null);
  }

  function hostBand(b) {
    const host = b.host;
    const state = hostStateText(host);
    const art = b.guest
      ? h('span', { class: 'st-art st-art-icon' }, icon('Box', 26))
      : h('span', { class: 'st-art' }, machine(b.variant));
    const sub = [
      b.guest ? `Guest on ${displayName(b.guest.host)}` : kindLabel(host.kind),
      b.all.length ? `${b.all.length} pool${b.all.length === 1 ? '' : 's'}` : null,
    ].filter(Boolean);
    return h(
      'div',
      { class: ['st-band', host.state !== 'up' && 'off'], role: 'row', 'data-target': `host:${host.id}`, style: { '--c': b.color } },
      art,
      h(
        'span',
        { class: 'st-band-text', role: 'rowheader' },
        h('strong', {}, displayName(host.id), h('i', { class: ['led', host.state !== 'up' && (host.state === 'stale' ? 'led-stale' : 'led-unknown')] })),
        h('small', {}, sub.join(' · '), state ? h('span', { class: host.state === 'down' ? 'crit' : 'warn' }, ` · ${state}`) : null),
      ),
      h('a', { class: 'st-host-link', href: `#/fleet?host=${encodeURIComponent(host.id)}`, title: `Open ${displayName(host.id)} in Fleet` }, 'Fleet', icon('Arrow', 14)),
    );
  }

  function sharedBand(units) {
    const network = units[0].network;
    const hosts = new Set(units.flatMap((u) => u.pools.map((p) => p.host)));
    return h(
      'div',
      { class: 'st-band', role: 'row', style: { '--c': 'var(--accent)' } },
      h('span', { class: 'st-art st-art-icon' }, icon('Storage', 26)),
      h(
        'span',
        { class: 'st-band-text', role: 'rowheader' },
        h('strong', {}, network ? 'Network shares' : 'Shared storage'),
        h('small', {}, network ? `${units.length} mount${units.length === 1 ? '' : 's'}` : `${units.length} pool${units.length === 1 ? '' : 's'} · mounted by ${hosts.size} host${hosts.size === 1 ? '' : 's'} · each counted once`),
      ),
    );
  }

  function row(u, withHost) {
    const sub = [];
    if (u.network) sub.push(h('span', {}, `Share on ${displayName(u.host)}`));
    else if (withHost && !u.shared) sub.push(h('span', {}, displayName(u.host)));
    sub.push(h('span', {}, kindName(u.kind)));
    if (u.state === 'unavailable') sub.push(h('span', { class: 'crit' }, u.shared && u.downOn.length < u.pools.length ? `Unavailable on ${u.downOn.map(displayName).join(', ')}` : 'Unavailable'));
    else if (u.state === 'unknown') sub.push(h('span', { class: 'warn' }, 'Status unknown'));
    if (u.stale) sub.push(h('span', { class: 'warn', title: u.okAt ? `Last good data ${u.okAt.toLocaleString()}` : '' }, u.okAt ? `Last known · ${ago(u.okAt)}` : 'Last known'));
    if (u.sameFree.length) sub.push(h('span', { title: 'Free space is identical to the byte, so these pools draw on the same space' }, `Same free space as ${u.sameFree.join(', ')}`));
    const tone = u.level === 'critical' ? 'crit' : u.level === 'warning' ? 'warn' : '';
    return h(
      'div',
      { class: ['st-row', `r-${u.risk}`, u.stale && 'is-stale'], role: 'row', tabindex: 0, 'data-target': u.shared ? undefined : `pool:${u.id}`, 'aria-label': `${unitLabel(u)}, ${riskWord(u)}`, onclick: () => inspect(u), onkeydown: (e) => (e.key === 'Enter' || e.key === ' ') && (e.preventDefault(), inspect(u)) },
      h(
        'span',
        { class: 'st-name', role: 'cell' },
        h('i', { class: ['st-dot', `d-${u.risk}`], title: riskWord(u) }),
        h(
          'span',
          { class: 'st-name-text' },
          h('strong', { title: u.name }, u.name),
          h('small', {}, sub),
          u.shared ? h('span', { class: 'st-members' }, u.pools.map((p) => h('span', { class: ['st-member', p.status === 'unavailable' ? 'crit' : p.stale ? 'warn' : ''], 'data-target': `pool:${p.id}`, title: `${displayName(p.host)}: ${p.status}${p.stale ? ', last known' : ''}` }, displayName(p.host)))) : null,
        ),
      ),
      h('span', { class: ['st-util', tone], role: 'cell', 'data-label': 'Utilization' }, h('strong', {}, pctText(u.fraction)), bar(u, tone)),
      h('span', { class: 'st-n', role: 'cell', 'data-label': 'Used', title: exact(u.used) }, bytes(u.used)),
      h('span', { class: ['st-n', 'st-free', tone], role: 'cell', 'data-label': 'Free', title: exact(u.free) }, bytes(u.free)),
      h('span', { class: 'st-n st-dim', role: 'cell', 'data-label': 'Size', title: exact(u.size) }, bytes(u.size)),
      h('span', { class: 'st-chev', 'aria-hidden': 'true' }, icon('Open', 15)),
    );
  }

  function inspect(u) {
    const host = model?.hostById.get(u.host);
    const tone = u.risk === 'unavailable' || u.level === 'critical' ? 'critical' : u.level === 'warning' || u.risk === 'unknown' ? 'warning' : 'calm';
    const label = u.network ? 'Network share' : 'Pool';
    const headline =
      u.state === 'unavailable'
        ? u.shared && u.downOn.length < u.pools.length
          ? `Unavailable on ${u.downOn.map(displayName).join(', ')}`
          : `${label} unavailable`
        : u.fraction === null
          ? u.state === 'unknown'
            ? 'Status unknown'
            : 'Usage not reported'
          : `${label} at ${pctText(u.fraction)}`;
    const usage = h(
      'div',
      { class: 'pool-usage' },
      h('div', { class: ['alert-line', tone] }, icon(tone === 'calm' ? 'Storage' : 'Alert', 18), h('span', {}, headline)),
      u.fraction !== null ? bar(u, u.level === 'critical' ? 'crit' : u.level ? 'warn' : '', 'st-bar-lg') : null,
      u.used !== null || u.free !== null ? h('div', { class: 'usage-text' }, h('span', {}, u.used !== null && u.size !== null ? `${bytes(u.used)} of ${bytes(u.size)} used` : u.used !== null ? `${bytes(u.used)} used` : ''), u.free !== null ? h('span', {}, `${bytes(u.free)} free`) : null) : null,
    );
    const notes = [];
    if (u.kind === 'apfs') notes.push('Used counts every volume and snapshot in the APFS container.');
    if (u.kind === 'zfspool' || u.kind === 'zfs') notes.push('Used includes snapshots.');
    if (u.sameFree.length) notes.push(`Free space matches ${u.sameFree.join(', ')} to the byte, so the free figures are one pool of space and do not add up.`);
    if (u.shared) notes.push('Shared storage reports the same capacity on every host that mounts it; it is counted once here.');
    if (u.size !== null && u.used !== null && u.free !== null && u.size > u.used + u.free) notes.push(`Size is ${bytes(u.size - u.used - u.free)} more than used plus free: space the filesystem holds back, such as root-reserved blocks. Utilization is used ÷ (used + free), the same basis as the alerts.`);
    drawer(u.name, ['Storage', u.shared ? 'Shared' : [displayName(u.host), () => ctx.navigate('fleet', { host: u.host })], u.name], [
      h('div', { class: 'identity-detail' }, h('span', { class: 'sigil', style: { '--c': tone === 'critical' ? 'var(--crit)' : tone === 'warning' ? 'var(--warn)' : 'var(--accent)' } }, icon('Storage', 24)), h('h2', {}, u.name)),
      usage,
      h(
        'div',
        { class: 'attrs' },
        attr('Type', kindName(u.kind)),
        attr('Status', u.state === 'available' ? 'Available' : h('span', { class: 'warn' }, u.state === 'unavailable' ? 'Unavailable' : 'Unknown')),
        u.stale ? attr('Data', h('span', { class: 'warn' }, u.okAt ? `Last known, ${ago(u.okAt)}` : 'Last known')) : null,
        attr('Used', h('span', { class: 'st-exact' }, exact(u.used))),
        attr('Free', h('span', { class: 'st-exact' }, exact(u.free))),
        attr('Size', h('span', { class: 'st-exact' }, exact(u.size))),
        u.shared
          ? attr('Mounted on', h('span', { class: 'st-mounts' }, u.pools.map((p) => h('a', { class: 'link-btn', href: `#/fleet?host=${encodeURIComponent(p.host)}` }, displayName(p.host), p.status === 'unavailable' ? h('small', { class: 'crit' }, ' unavailable') : p.stale ? h('small', { class: 'warn' }, ' last known') : null, icon('Arrow', 14)))))
          : attr(u.network ? 'Mounted on' : 'Host', h('a', { class: 'link-btn', href: `#/fleet?host=${encodeURIComponent(u.host)}` }, `${displayName(u.host)} · ${kindLabel(host?.kind)}`, icon('Arrow', 15))),
      ),
      notes.length ? h('ul', { class: 'st-notes' }, notes.map((n) => h('li', {}, n))) : null,
    ]);
  }

  return {
    update: (st) => paint(st),
    query: (q) => (query(q), paint()),
    unmount() {
      clearInterval(tick);
      document.querySelector('dialog.drawer[open]')?.close();
    },
  };
}

function riskWord(u) {
  if (u.risk === 'unavailable') return 'unavailable';
  if (u.risk === 'critical') return `critical, ${pctText(u.fraction)} used`;
  if (u.risk === 'warning') return `low space, ${pctText(u.fraction)} used`;
  if (u.risk === 'unknown') return 'status unknown';
  if (u.risk === 'stale') return 'last known data';
  return `${pctText(u.fraction)} used`;
}

/** Segmented utilization: used cells take the severity tone; stale data dims; no data shows an empty track. */
function bar(u, tone, cls = '') {
  const used = u.fraction === null ? 0 : diskCells(u.fraction, CELLS);
  return h(
    'span',
    {
      class: ['st-bar', cls, tone, u.stale && 'stale', u.fraction === null && 'none'],
      role: 'meter',
      'aria-label': `${u.name} used`,
      'aria-valuemin': 0,
      'aria-valuemax': 100,
      'aria-valuenow': u.fraction === null ? undefined : u.fraction * 100,
    },
    Array.from({ length: CELLS }, (_, i) => h('i', { class: i < used ? 'on' : undefined })),
  );
}

function switchGroup(label, options, get, set) {
  const buttons = options.map(([value, text]) => h('button', { type: 'button', 'data-value': value, onclick: () => set(value) }, text));
  return {
    el: h('div', { class: 'switch', role: 'group', 'aria-label': label }, buttons),
    sync: () => buttons.forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.value === get()))),
  };
}

const attr = (label, v) => h('div', { class: 'attr' }, h('span', { class: 'attr-k' }, label), h('span', { class: 'attr-v' }, v));

function since(date) {
  const secs = Math.max(0, Math.round((Date.now() - date.getTime()) / 1000));
  return secs < 3 ? 'Just now' : secs < 60 ? `${secs}s ago` : ago(date);
}
