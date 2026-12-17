import { fullestPool } from '../api.js';
import { h, replace, bytes, duration, ago, frac, diskPercent, diskCells } from '../dom.js';
import { statusGate, facts, count } from './common.js';
import { guestPower, shutdownControl } from './shutdown.js';
import { icon, machine, pixelChart, setProbe, popup, drawer, columns, normalizeHistory, nestedHosts, displayName, kindLabel, alertLabel, axisLabels, isLaptop, guestState, hostStateText, connectionLabel } from '../visuals.js';

const RANGES = [
  { label: '1h', minutes: 60 },
  { label: '6h', minutes: 360 },
  { label: '24h', minutes: 1440 },
];
const MODES = { cpu: 'CPU activity', mem: 'Memory usage' };
const SERIES = 6;
const OFF_COLOR = 'var(--off)';
const TICKS = 6;
const HISTORY_TTL = 60_000;
const WARN_AT = 0.9;
const phone = matchMedia('(max-width:740px)');
/**
 * Reports seen by this tab, keyed by host: the chart where history is missing.
 * One sample per fresh report, at its collection time, covering one collector
 * interval; samples older than a day drop out.
 */
const session = new Map();

function record(status) {
  const step = status.intervalSecs ?? 60;
  for (const host of status.hosts) {
    const t = host.collectedAt ? host.collectedAt.getTime() / 1000 : null;
    if (host.state !== 'up' || t === null) continue;
    const list = session.get(host.id) ?? [];
    if (list.length && list[list.length - 1].t >= t) continue;
    list.push({ t, step, cpu: host.cpu?.busy == null ? null : host.cpu.busy * 100, mem: host.mem && Number.isFinite(frac(host.mem)) ? frac(host.mem) * 100 : null });
    session.set(host.id, list);
  }
  const cutoff = Date.now() / 1000 - 1440 * 60;
  for (const [id, list] of session) {
    while (list.length && list[0].t < cutoff) list.shift();
    if (!list.length) session.delete(id);
  }
}

export function mount(root, ctx) {
  let range = 1;
  let mode = 'cpu';
  let focus = null;
  let model = null;
  let wanted = null;
  const open = new Set();
  const history = new Map(); // minutes → { data, failed, at }
  let historyAbort = null;
  const views = new Map(); // host id → row view, kept across paints
  let readout = null; // { n, at } of the drawn charts
  let probeAt = null; // probe position while one shows
  let scrollTo = null;
  let alertsKey = null;
  let power = null;
  // A metrics repaint must keep the pending operation and force-stop gesture on the same guest.
  const guestControls = new Map();

  const liveTime = h('time');
  const live = h(
    'div',
    { class: 'live', role: 'status' },
    h('span', {}, h('i', { class: 'led' }), h('span', { class: 'live-word' }, 'Live')),
    h('b', {}, '·'),
    liveTime,
    h('button', { type: 'button', class: 'icon-btn', 'aria-label': 'Refresh', title: 'Refresh (r)', onclick: () => (ctx.poll(), loadHistory(true)) }, icon('Refresh', 15)),
  );
  const hostSummary = summary('Hosts online', 'hostcount');
  const guestSummary = summary('Guests running', 'guestcount');
  const alerts = h('div', { class: 'alerts', 'aria-label': 'Alerts' });
  const modeLabel = h('span', {}, MODES[mode]);
  const modeBtn = h('button', { type: 'button', id: 'mode', 'aria-label': 'Switch chart between CPU and memory', onclick: () => ((mode = mode === 'cpu' ? 'mem' : 'cpu'), replace(modeLabel, MODES[mode]), paint()) }, modeLabel, icon('Down', 17));
  const switches = RANGES.map((r, i) =>
    h('button', { type: 'button', 'aria-pressed': String(i === range), onclick: () => ((range = i), switches.forEach((b, k) => b.setAttribute('aria-pressed', String(k === i))), paint(), loadHistory()) }, r.label),
  );
  const rack = h('section', { class: 'rack', 'aria-label': 'Hosts' });
  const axis = h('div', { class: 'axis' });
  const header = h('div', { class: 'line labels', 'aria-hidden': 'true' }, h('span', {}, 'Host'), axis, h('span', { class: 'label' }, 'CPU'), h('span', { class: 'label' }, 'Memory'), h('span', { class: 'label' }, 'Disk'), h('span'));
  root.append(
    h(
      'div',
      { class: 'fleetv' },
      h('section', { class: 'hero' }, h('div', { class: 'title' }, h('h1', {}, 'Fleet'), live), hostSummary.el, guestSummary.el, alerts),
      h('div', { class: 'tools' }, h('h2', {}, modeBtn), h('div', { class: 'switch', role: 'group', 'aria-label': 'Time range' }, switches)),
      rack,
    ),
  );

  const tick = setInterval(() => paintLive(ctx.state), 5000);
  const relayout = () => paint();
  phone.addEventListener('change', relayout);
  loadHistory();
  if (['host', 'guest', 'pool'].some((k) => ctx.query?.has(k))) query(ctx.query);

  async function loadHistory(force = false) {
    const minutes = RANGES[range].minutes;
    const cached = history.get(minutes);
    if (!force && cached && Date.now() - cached.at < HISTORY_TTL) return;
    historyAbort?.abort();
    historyAbort = new AbortController();
    try {
      const res = await fetch(`/api/history?minutes=${minutes}`, { headers: { accept: 'application/json' }, credentials: 'same-origin', signal: historyAbort.signal });
      const data = res.ok ? normalizeHistory(await res.json().catch(() => null)) : null;
      history.set(minutes, { data, failed: !data, at: Date.now() });
    } catch (err) {
      if (err.name === 'AbortError') return;
      history.set(minutes, { data: cached?.data ?? null, failed: true, at: Date.now() });
    }
    paint();
  }

  function query(q) {
    document.querySelector('dialog.drawer[open]')?.close();
    wanted = { host: q.get('host'), guest: q.get('guest'), pool: q.get('pool') };
    paint();
  }

  /** Opens the host, guest or pool a link asked for once the status names it. */
  function reveal() {
    if (!wanted || !model) return;
    const { host, guest, pool } = wanted;
    wanted = null;
    focus = null;
    if (pool) {
      queueMicrotask(() => openPool(pool));
      return;
    }
    const nested = host && model.nested.get(host);
    scrollTo = true;
    if (nested) {
      open.add(`h:${nested.host}`).add(`g:${nested.id}`);
      focus = `g:${nested.id}`;
    } else if (host) {
      open.add(`h:${host}`);
      focus = `h:${host}`;
    }
    if (guest) {
      open.add(`g:${guest}`);
      focus = `g:${guest}`;
    }
  }

  function update(st) {
    if (st.status) record(st.status);
    paint(st);
    if (st.status && history.get(RANGES[range].minutes)?.at < Date.now() - HISTORY_TTL) loadHistory();
  }

  function paint(st = ctx.state) {
    paintLive(st);
    const gate = statusGate(st);
    if (gate) {
      model = null;
      alertsKey = null;
      replace(alerts);
      return replace(rack, gate);
    }
    model = buildModel(st.status);
    reveal();
    paintSummary(model);
    paintAlerts(st.status.alerts);
    paintRack(model, st.online && !st.error);
    // Only a toggle or a link scrolls; a poll leaves the scroll position alone.
    if (scrollTo && focus) rack.querySelector(`[data-key="${CSS.escape(focus)}"]`)?.scrollIntoView({ block: 'nearest' });
    scrollTo = null;
  }

  function paintLive(st) {
    power?.update();
    for (const controls of guestControls.values()) controls.update();
    live.classList.toggle('bad', !st.online || Boolean(st.error));
    setText(live.querySelector('.live-word'), connectionLabel(st));
    setText(liveTime, st.updatedAt ? since(st.updatedAt) : '');
    setAttr(liveTime, 'title', st.error?.message);
  }

  function paintSummary(m) {
    const online = m.machines.filter((x) => x.host.state === 'up').length;
    hostSummary.set(online, m.machines.length);
    const live = m.guests.filter((g) => !g.template);
    guestSummary.set(live.filter((g) => guestState(g, m.hosts.get(g.host)) === 'run').length, live.length);
  }

  function paintAlerts(list) {
    const key = JSON.stringify(list.map((a) => [a.level, a.kind, a.subject, a.message]));
    if (key === alertsKey) return;
    alertsKey = key;
    if (!list.length) return replace(alerts, h('p', { class: 'calm' }, icon('Shield', 17), 'No active alerts'));
    const sorted = [...list].sort((a, b) => (a.level === b.level ? 0 : a.level === 'critical' ? -1 : 1));
    const shown = sorted.length > 3 ? sorted.slice(0, 2) : sorted;
    replace(
      alerts,
      shown.map((a) => alertButton(a)),
      sorted.length > 3 ? h('button', { type: 'button', class: 'more', onclick: () => alertsDialog(sorted) }, icon('Alert', 18), h('span', {}, `${sorted.length - 2} more alerts`), icon('Arrow', 15)) : null,
    );
  }

  function alertButton(a, inDialog = false) {
    const l = alertLabel(a);
    return h(
      'button',
      { type: 'button', class: a.level, title: `${a.subject}: ${a.message}`, onclick: () => openAlert(a) },
      icon(l.icon, 18),
      h('span', {}, l.text, l.extra ? h('span', { class: 'extra' }, l.extra) : null, l.tail ?? '', inDialog ? h('small', {}, a.message) : null),
      icon('Arrow', 15),
    );
  }

  function alertsDialog(list) {
    let level = 'all';
    const body = h('div', { class: 'alert-list' });
    const filters = ['all', 'critical', 'warning'].map((lv) =>
      h('button', { type: 'button', 'aria-pressed': String(lv === level), onclick: () => ((level = lv), filters.forEach((b) => b.setAttribute('aria-pressed', String(b.textContent.toLowerCase() === lv))), fill()) }, lv[0].toUpperCase() + lv.slice(1)),
    );
    const fill = () => replace(body, list.filter((a) => level === 'all' || a.level === level).map((a) => alertButton(a, true)));
    fill();
    popup('Alerts', [h('div', { class: 'switch', role: 'group', 'aria-label': 'Severity' }, filters), body]);
  }

  // ---- drawers -----------------------------------------------------------

  /** The drawer that explains an alert, or the view that owns it. */
  function openAlert(a) {
    const l = alertLabel(a);
    if (a.kind === 'backup') return closeAll(), ctx.navigate('backups');
    if (a.kind === 'source') return closeAll(), ctx.navigate('agents');
    if (!model || !l.host || !model.hosts.has(l.host)) return popup('Alert', h('p', {}, `${a.subject}\n${a.message}`));
    const guest = model.nested.get(l.host);
    if (guest) return openGuest(guest);
    if (l.pool !== undefined) {
      const pool = ctx.state.status.storage.find((p) => p.host === l.host && p.name === l.pool);
      if (pool) return openPool(pool.id);
    }
    openHost(l.host);
  }

  const status = () => ctx.state.status;
  const rowOf = (hostId) => model?.byId.get(hostId) ?? null;
  const hostName = (id) => rowOf(id)?.name ?? displayName(id);
  const alertsFor = (hostId) => status().alerts.filter((a) => alertLabel(a).host === hostId);

  function openPool(id) {
    const p = status()?.storage.find((x) => x.id === id);
    if (!p) return;
    const host = model.hosts.get(p.host);
    const row = rowOf(p.host);
    const poolAlerts = status().alerts.filter((a) => (a.kind === 'disk' || a.kind === 'storage') && a.subject === `${p.host}:${p.name}`);
    const live = host ? host.guests.filter((g) => !g.template) : [];
    drawer(p.name, ['Fleet', [hostName(p.host), () => openHost(p.host)], 'Storage'], [
      identity(h('span', { class: 'sigil', style: { '--c': row?.color ?? OFF_COLOR } }, icon('Storage', 24)), p.name, host),
      usage(p, poolAlerts),
      h(
        'div',
        { class: 'attrs' },
        attr('Type', p.kind || '—'),
        attr('Status', p.status === 'available' ? 'Available' : p.status === 'unavailable' ? h('span', { class: 'warn' }, 'Unavailable') : 'Unknown'),
        p.shared ? attr('Shared', 'Yes, reported by every host that mounts it') : null,
        p.stale ? attr('Data', h('span', { class: 'warn' }, host?.okAt ? `Last known, ${ago(host.okAt)}` : 'Last known')) : null,
        attr('Host', linkBtn(`${hostName(p.host)} · ${kindLabel(host?.kind)}`, () => openHost(p.host))),
        host?.kind === 'proxmox' && live.length ? attr('Guests on host', linkTo(`${live.filter((g) => guestState(g, host) === 'run').length} of ${live.length} running`, `#/fleet?host=${encodeURIComponent(p.host)}`)) : null,
      ),
      notesBlock(p.name.startsWith('/') ? [p.host] : [p.name, p.host]),
      h('div', { class: 'follows' }, follow('Storage', 'View storage', storageHref(p.host)), follow('Workloads', `See workloads on ${hostName(p.host)}`, '#/jobs')),
    ]);
  }

  function openHost(id) {
    const host = model?.hosts.get(id);
    if (!host) return;
    const row = rowOf(id);
    const live = host.guests.filter((g) => !g.template);
    const pools = status().storage.filter((p) => p.host === id).sort((a, b) => (b.fraction ?? -1) - (a.fraction ?? -1));
    const cpu = host.cpu;
    const fresh = host.state === 'up';
    power = shutdownControl(ctx, host);
    const lastKnown = (v) => (fresh || v === '—' ? v : h('span', {}, v, h('small', { class: 'muted' }, ' last known')));
    drawer(hostName(id), ['Fleet', hostName(id)], [
      identity(h('span', { class: 'sigil art-sigil', style: { '--c': row?.color ?? OFF_COLOR } }, machine(row?.variant ?? 1)), hostName(id), host),
      alertsFor(id).length ? h('div', { class: 'alert-lines' }, alertsFor(id).map((a) => alertLine(a, () => openAlert(a)))) : null,
      !host.hasReport ? h('p', { class: 'muted note' }, host.okAt ? `Last seen ${ago(host.okAt)}. Current metrics are unavailable.` : 'No report collected yet.') : null,
      h(
        'div',
        { class: 'attrs' },
        attr('State', fresh ? h('span', { class: 'ok' }, h('i', { class: 'led' }), 'Online') : h('span', { class: 'warn' }, hostStateText(host))),
        attr('Kind', kindLabel(host.kind)),
        cpu?.busy != null ? attr('CPU', lastKnown(`${(cpu.busy * 100).toFixed(1)}%${cpu.cores ? ` · ${cpu.cores} cores` : ''}`)) : null,
        cpu?.iowait != null ? attr('I/O wait', lastKnown(`${(cpu.iowait * 100).toFixed(1)}%`)) : null,
        cpu?.steal != null ? attr('Steal', lastKnown(`${(cpu.steal * 100).toFixed(1)}%`)) : null,
        host.load ? attr('Load', lastKnown([host.load.one, host.load.five, host.load.fifteen].map((v) => (v === null ? '—' : v.toFixed(2))).join(' · '))) : null,
        host.mem ? attr('Memory', lastKnown(`${bytes(host.mem.used)} of ${bytes(host.mem.total)}`)) : null,
        host.uptime !== null ? attr('Uptime', lastKnown(duration(host.uptime))) : null,
        host.kind === 'proxmox' && host.hasReport ? attr('Guests', live.length ? linkTo(`${live.filter((g) => guestState(g, host) === 'run').length} of ${live.length} running`, `#/fleet?host=${encodeURIComponent(id)}`) : 'None') : null,
        host.error ? attr('Error', h('span', { class: 'warn wrap-any' }, host.error)) : null,
        attr('Power', power.el),
      ),
      pools.length ? [h('h3', {}, 'Storage'), h('div', { class: 'pool-list' }, pools.map((p) => poolButton(p)))] : null,
      notesBlock([id]),
      h(
        'div',
        { class: 'follows' },
        follow('Storage', 'View storage', storageHref(id)),
        host.kind === 'proxmox' ? follow('Backups', 'View backup coverage', '#/backups') : null,
        host.kind === 'proxmox' ? follow('Workloads', `See workloads on ${hostName(id)}`, '#/jobs') : null,
      ),
    ]);
  }

  function openGuest(g) {
    const host = model?.hosts.get(g.host);
    const stale = guestState(g, host) === 'stale';
    const monitoredId = [...model.nested].find(([, x]) => x.id === g.id)?.[0];
    const monitored = monitoredId ? model.hosts.get(monitoredId) : null;
    const basis = monitoredId && /^(ct|lxc|vm)-?\d+$/i.test(monitoredId) ? 'matched by ID' : 'matched by name';
    const monPools = monitored ? status().storage.filter((p) => p.host === monitoredId) : [];
    const monAlerts = monitored ? alertsFor(monitoredId) : [];
    const diskAlert = monAlerts.find((a) => a.kind === 'disk');
    const alertPool = diskAlert ? monPools.find((p) => `${p.host}:${p.name}` === diskAlert.subject) : null;
    const cap = (c) => (c.used !== null && c.total !== null ? `${bytes(c.used)} of ${bytes(c.total)}` : '—');
    const kindName = g.kind === 'ct' ? 'LXC' : g.kind === 'vm' ? 'VM' : 'Guest';
    power = shutdownControl(ctx, host, g);
    drawer(g.name, ['Fleet', [hostName(g.host), () => openHost(g.host)], `${kindName} ${g.vmid ?? ''}`.trim()], [
      identity(h('span', { class: 'sigil plain', style: { '--c': 'var(--accent)' } }, icon('Box', 30)), g.name, host),
      alertPool ? usage(alertPool, [diskAlert], 'Guest disk') : null,
      monAlerts.filter((a) => a !== diskAlert).length ? h('div', { class: 'alert-lines' }, monAlerts.filter((a) => a !== diskAlert).map((a) => alertLine(a))) : null,
      h(
        'div',
        { class: 'attrs' },
        attr('Status', power.status),
        attr('CPU', `${stale || g.cpu === null ? '—' : `${(g.cpu * 100).toFixed(1)}%`}${g.cpus ? ` · ${g.cpus} vCPUs` : ''}`),
        attr('Memory', stale ? '—' : cap(g.mem)),
        attr('Disk', g.kind === 'vm' && g.disk.used === null ? 'Not tracked for VMs' : stale ? '—' : cap(g.disk)),
        attr('Uptime', g.status === 'running' && !stale ? duration(g.uptime) : '—'),
        attr('Host', linkBtn(`${hostName(g.host)} · ${kindLabel(host?.kind)}`, () => openHost(g.host))),
        monitored ? attr('Monitored as', linkBtn(`${monitoredId}, ${basis}`, () => openHost(monitoredId))) : null,
        attr('Power', power.el),
      ),
      monitored && monPools.length ? [h('h3', {}, 'Storage'), h('div', { class: 'pool-list' }, monPools.map((p) => poolButton(p)))] : null,
      notesBlock([g.name]),
      h('div', { class: 'follows' }, follow('Backups', 'View backup coverage', '#/backups'), follow('Storage', 'View host storage', storageHref(g.host))),
    ]);
  }

  function identity(sigil, title, host) {
    const at = host?.collectedAt ?? host?.okAt;
    return h('div', { class: 'identity-detail' }, sigil, h('h2', {}, title), at ? h('time', { class: 'muted', title: at.toLocaleString() }, since(at)) : null);
  }

  function usage(p, poolAlerts, prefix = 'Pool') {
    if (p.network) prefix = 'Network share';
    const pctText = p.fraction === null ? null : `${diskPercent(p.fraction)}%`;
    const warn = poolAlerts.length > 0 || (p.fraction ?? 0) >= WARN_AT;
    const crit = poolAlerts.some((a) => a.level === 'critical');
    return h(
      'div',
      { class: 'pool-usage' },
      p.status === 'unavailable'
        ? h('div', { class: 'alert-line warning' }, icon('Alert', 18), `${prefix} unavailable`)
        : h('div', { class: ['alert-line', crit ? 'critical' : warn ? 'warning' : 'calm'] }, icon(warn ? 'Alert' : 'Storage', 18), pctText ? `${prefix} at ${pctText}` : `${prefix} usage unknown`),
      p.fraction !== null ? capacity(p.fraction, warn) : null,
      p.used !== null || p.available !== null
        ? h('div', { class: 'usage-text' }, h('span', {}, p.used !== null && p.total !== null ? `${bytes(p.used)} of ${bytes(p.total)} used` : p.used !== null ? `${bytes(p.used)} used` : ''), p.available !== null ? h('span', {}, `${bytes(p.available)} free`) : null)
        : null,
    );
  }

  function poolButton(p) {
    const warn = (p.fraction ?? 0) >= WARN_AT || p.status === 'unavailable';
    return h(
      'button',
      { type: 'button', class: ['pool-row', warn && 'warning'], onclick: () => openPool(p.id) },
      icon('Storage', 17),
      h('span', { class: 'pool-name' }, p.name, h('small', {}, p.network ? `Share · ${p.kind}` : p.kind || '')),
      p.fraction !== null ? capacity(p.fraction, warn, 25) : h('span', { class: 'muted' }, p.status === 'unavailable' ? 'Unavailable' : '—'),
      h('strong', {}, p.fraction === null ? '' : `${diskPercent(p.fraction)}%`),
      icon('Open', 15),
    );
  }

  /** Notes whose text mentions the first terms; a search result, not an asserted runbook. */
  function notesBlock(terms) {
    const list = h('div', { class: 'note-hits' }, h('p', { class: 'muted' }, 'Searching notes…'));
    const q = terms[0];
    (async () => {
      try {
        const found = new Map();
        for (const t of terms) {
          if (found.size >= 3) break;
          for (const n of await ctx.api.searchNotes(t)) if (!found.has(n.path)) found.set(n.path, n);
        }
        replace(
          list,
          found.size
            ? [...found.values()].slice(0, 3).map((n) => h('a', { class: 'note-hit', href: `#/notes?path=${encodeURIComponent(n.path)}` }, icon('Book', 18), h('span', {}, h('strong', {}, n.title), h('small', {}, n.path)), icon('Arrow', 15)))
            : h('p', { class: 'muted' }, `No notes mention ${terms.map((t) => `“${t}”`).join(' or ')}.`),
        );
      } catch (err) {
        replace(list, h('p', { class: 'muted' }, err.kind === 'missing' ? 'Notes are not configured.' : `Notes unavailable: ${err.message}`));
      }
    })();
    return [h('h3', {}, 'Notes mentioning ', h('span', { class: 'term' }, q)), list, h('a', { class: 'link-btn', href: `#/notes?q=${encodeURIComponent(q)}` }, 'Search all notes', icon('Arrow', 15))];
  }

  // ---- rack --------------------------------------------------------------

  /**
   * Updates the host rows in place. `connected`: the latest poll succeeded, so a fresh
   * host's reading is the current one.
   */
  function paintRack(m, connected) {
    const { n, rows } = phone.matches ? { n: 78, rows: 13 } : { n: 126, rows: 19 };
    const { minutes, label } = RANGES[range];
    const span = minutes * 60;
    const width = span / n;
    // Columns sit on fixed time buckets, so a poll redraws a chart only when its data changed.
    const to = Math.ceil(Date.now() / 1000 / width) * width;
    const from = to - span;
    const hist = history.get(minutes);
    const step = hist?.data?.interval ?? 60;
    const fmt = (d) => d.toTimeString().slice(0, 5);
    const labels = axisLabels(from, to, TICKS, fmt);
    if (labels.join() !== [...axis.children].map((x) => x.textContent).join()) replace(axis, labels.map((t, i) => h('span', { style: { left: `${(i / TICKS) * 100}%` } }, t)));

    const nodes = [header];
    const shown = new Set();
    for (const row of m.machines) {
      const id = row.host.id;
      shown.add(id);
      if (!views.has(id)) views.set(id, rowView(id));
      const v = views.get(id);
      const stored = hist?.data?.hosts.get(id) ?? [];
      const lastT = stored.length ? stored[stored.length - 1].t + step : -Infinity;
      const samples = [...stored, ...(session.get(id) ?? []).filter((x) => x.t >= lastT)];
      const values = columns(samples, { from, to, n, value: (x) => x[mode], step });
      const current = mode === 'cpu' ? row.cpu : row.mem;
      if (connected && row.host.state === 'up' && current !== null) values[n - 1] = current;
      v.update(row, values, { n, rows, label, gap: absence(row, values, samples, hist) });
      nodes.push(v.el);
      if (open.has(`h:${id}`)) nodes.push(v.panel(row));
    }
    for (const [id, v] of views) if (!shown.has(id)) (v.drop(), views.delete(id));
    reconcile(rack, nodes);
    for (const [id, controls] of guestControls) if (!rack.contains(controls.el)) guestControls.delete(id);
    readout = { n, at: (j) => fmt(new Date((from + width * (j + 0.5)) * 1000)) };
    if (probeAt !== null) move(probeAt);
  }

  /** Every chart's probe at fraction `f`, so rows read off the same moment. */
  function move(f) {
    probeAt = f;
    const j = Math.min(readout.n - 1, Math.max(0, Math.floor(f * readout.n)));
    for (const v of views.values()) setProbe(v.probe, f, `${readout.at(j)} · ${v.values[j] === null ? 'No data' : `${Math.round(v.values[j])}%`}`);
  }

  function hide() {
    probeAt = null;
    for (const v of views.values()) v.probe.hidden = true;
  }

  /** One host row: built once, then patched by `update`. */
  function rowView(id) {
    const key = `h:${id}`;
    const chart = pixelChart({ ticks: TICKS });
    const probe = h('div', { class: 'probe', hidden: true }, h('span'));
    const art = slot();
    const gap = slot();
    const cpu = slot();
    const mem = slot();
    const disk = slot();
    const name = document.createTextNode('');
    const role = h('span', { class: 'role' });
    const guests = h('span', { class: 'guests' });
    const identity = h('button', { type: 'button', class: 'identity', 'aria-controls': `guests-${id}`, onclick: () => toggle(key) }, art.node, h('span', {}, h('span', { class: 'name' }, name, h('i', { class: 'led' })), role, guests));
    let pos = 0.5;
    let n = 1;
    const plot = h(
      'div',
      {
        class: 'plot',
        tabindex: '0',
        role: 'img',
        onpointermove: (e) => {
          const a = plot.getBoundingClientRect();
          pos = Math.min(1, Math.max(0, (e.clientX - a.left) / a.width));
          move(pos);
        },
        onpointerleave: hide,
        onfocus: () => move(pos),
        onblur: hide,
        onkeydown: (e) => {
          if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
          e.preventDefault();
          pos = Math.min(1, Math.max(0, pos + (e.key === 'ArrowRight' ? 1 : -1) / n));
          move(pos);
        },
      },
      chart.el,
      gap.node,
      probe,
    );
    const inspect = h('button', { type: 'button', class: 'open', onclick: () => openHost(id) }, icon('Open', 18));
    const el = h('article', { class: 'line row', 'data-key': key }, identity, plot, cpu.node, mem.node, disk.node, inspect);
    const list = h('div', { class: 'guestlist', id: `guests-${id}` });
    let listKey = null;
    const v = {
      el,
      probe,
      values: [],
      update(row, values, o) {
        v.values = values;
        n = o.n;
        setAttr(el, 'class', ['line', 'row', row.offline && 'off', focus === key && 'selected'].filter(Boolean).join(' '));
        if (el.style.getPropertyValue('--c') !== row.color) el.style.setProperty('--c', row.color);
        put(art, row.variant, () => machine(row.variant));
        if (name.data !== row.name) name.data = row.name;
        setText(role, row.role);
        setText(guests, row.guestsText);
        guests.hidden = !row.guestsText;
        setAttr(identity, 'aria-expanded', String(open.has(key)));
        setAttr(identity, 'title', row.host.guests.length ? 'Show guests' : undefined);
        setAttr(plot, 'aria-label', chartLabel(row, values, o.label));
        chart.set(values, { rows: o.rows, tone: row.color });
        put(gap, JSON.stringify(o.gap), () => o.gap && h('div', { class: 'absence', style: o.gap.right ? { left: o.gap.left, right: o.gap.right } : { left: o.gap.left } }, o.gap.since ? icon('Offline', 16) : null, o.gap.text));
        put(cpu, `${row.cpu?.toFixed(1)}|${row.cores}`, () => h('div', { class: 'metric cpu', 'data-title': 'CPU' }, h('strong', {}, value(row.cpu, 1)), row.cores ? h('span', { class: 'cores' }, `${row.cores} cores`) : null));
        put(mem, `${row.mem?.toFixed(1)}`, () => meterCell(row.mem, 'Memory'));
        put(disk, `${row.disk}|${row.worst?.name}|${row.worst?.available}`, () => meterCell(row.disk, 'Disk', row.worst));
        setAttr(inspect, 'aria-label', `Inspect ${row.name}`);
        setAttr(inspect, 'title', `Inspect ${row.name}`);
      },
      /** The guest list, rebuilt only when what it shows changed. */
      panel(row) {
        const items = guestItems(row);
        const k = JSON.stringify([row.host.hasReport, row.host.kind, items]);
        if (k === listKey && list.isConnected) return list;
        listKey = k;
        const had = list.contains(document.activeElement) ? document.activeElement.dataset.key : null;
        const details = h('button', { type: 'button', class: 'host-details', onclick: () => openHost(id) }, 'Host details', icon('Arrow', 15));
        const empty = row.host.hasReport ? (row.host.kind === 'proxmox' ? 'No guests.' : 'Not a Proxmox host; no guests.') : 'Guests unknown until the host reports.';
        replace(list, details, items.length ? items.map(guestRow) : h('p', { class: 'muted' }, empty));
        if (had) list.querySelector(`[data-key="${CSS.escape(had)}"]`)?.focus({ preventScroll: true });
        return list;
      },
      drop: () => chart.drop(),
    };
    return v;
  }

  function toggle(key) {
    open.has(key) ? open.delete(key) : open.add(key);
    focus = key;
    scrollTo = true;
    paint();
  }

  /** What each guest row shows, as plain data, so an unchanged list is left alone. */
  function guestItems(row) {
    return row.host.guests
      .filter((g) => !g.template)
      .sort((a, b) => a.name.localeCompare(b.name) || a.vmid - b.vmid)
      .map((g) => {
        const key = `g:${g.id}`;
        const monitored = [...model.nested].find(([, x]) => x.id === g.id)?.[0];
        const stale = guestState(g, row.host) === 'stale';
        const live = (v) => (stale ? '—' : v);
        return {
          id: g.id,
          host: g.host,
          key,
          name: g.name,
          monitored: Boolean(monitored),
          led: stale ? 'stale' : g.status,
          status: stale ? `Last known ${g.status}` : g.status,
          stopped: stale || g.status !== 'running',
          selected: focus === key,
          expanded: open.has(key),
          kind: `${g.kind} ${g.vmid ?? ''}`,
          cpu: live(pctText(g.cpu)),
          mem: live(pctText(frac(g.mem))),
          disk: live(g.kind === 'vm' && g.disk.used === null ? 'n/a' : pctText(frac(g.disk), diskPercent)),
          up: stale ? 'stale' : g.status === 'running' ? duration(g.uptime) : g.status,
          facts: open.has(key) ? guestFacts(g, stale, monitored ? model.hosts.get(monitored) : null) : null,
        };
      });
  }

  function guestRow(x) {
    const current = () => model?.guests.find((g) => g.host === x.host && g.id === x.id);
    let controls;
    if (x.facts) {
      const key = JSON.stringify([x.host, x.id, x.kind, x.name]);
      controls = guestControls.get(key) ?? guestPower(ctx, model.hosts.get(x.host), current());
      guestControls.set(key, controls);
    }
    return [
      h(
        'button',
        { type: 'button', class: ['guest', x.selected && 'selected', x.stopped && 'stopped'], 'data-key': x.key, 'aria-expanded': String(x.expanded), onclick: () => toggle(x.key) },
        h('i', { class: ['led', `led-${x.led}`], title: x.status }),
        h('span', { class: 'gname' }, x.name, x.monitored ? h('small', {}, ' monitored host') : null),
        h('span', { class: 'gkind' }, x.kind),
        h('span', { 'data-title': 'CPU' }, x.cpu),
        h('span', { 'data-title': 'Mem' }, x.mem),
        h('span', { 'data-title': 'Disk' }, x.disk),
        h('span', { class: 'gup', title: x.led === 'stale' ? x.status : undefined }, controls?.status ?? x.up),
      ),
      controls ? h('div', { class: 'gfacts' },
        controls.el, facts(x.facts),
        h('button', { type: 'button', class: 'link-btn', onclick: () => current() && openGuest(current()) }, 'Guest details', icon('Arrow', 15)),
      ) : null,
    ];
  }

  return {
    update,
    query,
    unmount() {
      clearInterval(tick);
      phone.removeEventListener('change', relayout);
      historyAbort?.abort();
      for (const v of views.values()) v.drop();
      document.querySelector('dialog.drawer[open]')?.close();
    },
  };
}

const closeAll = () => document.querySelector('dialog.drawer[open], dialog.pop[open]')?.close();

function buildModel(status) {
  const nested = nestedHosts(status.hosts, status.guests);
  const hosts = new Map(status.hosts.map((x) => [x.id, x]));
  const order = (x) => (x.kind === 'proxmox' ? 0 : 1);
  let lit = 0;
  const machines = status.hosts
    .filter((x) => !nested.has(x.id))
    .sort((a, b) => order(a) - order(b) || a.id.localeCompare(b.id))
    .map((host, i) => {
      const offline = host.state !== 'up';
      const worst = offline ? null : fullestPool(status.storage, host.id);
      const live = host.guests.filter((g) => !g.template);
      const dark = host.state === 'down' || host.state === 'unknown';
      return {
        host,
        name: displayName(host.id),
        offline,
        color: dark ? OFF_COLOR : `var(--series-${(lit++ % SERIES) + 1})`,
        variant: host.kind === 'proxmox' ? i % 3 : isLaptop(host.id, host.kind) ? 3 : 1,
        // A narrow column wraps after the dot, keeping the age on one line.
        role: hostStateText(host).replace(' · ', '\u00a0· ') || kindLabel(host.kind),
        // Running counts only for a fresh report; otherwise the last known guest total.
        guestsText: host.kind !== 'proxmox' || !host.hasReport ? '' : offline ? `${live.length} guests` : `${live.filter((g) => g.status === 'running').length} / ${live.length} guests`,
        // Live readings only; the drawer shows the last known ones with their age.
        cpu: offline ? null : cpuPct(host),
        cores: host.cpu?.cores ?? null,
        mem: !offline && host.mem && Number.isFinite(frac(host.mem)) ? frac(host.mem) * 100 : null,
        disk: worst ? worst.fraction * 100 : null,
        worst,
      };
    });
  return { hosts, nested, machines, byId: new Map(machines.map((x) => [x.host.id, x])), guests: status.guests };
}

function summary(label, cls) {
  const on = h('span');
  const all = h('span');
  const stripes = h('div', { class: ['stripes', cls], 'aria-hidden': 'true' });
  const el = h('div', { class: 'summary' }, h('div', { class: 'stats' }, h('div', { class: 'num' }, on, h('b', {}, '/'), all), stripes), label);
  let shown = '';
  return {
    el,
    set(a, b) {
      if (shown === `${a}/${b}`) return;
      shown = `${a}/${b}`;
      replace(on, String(a));
      replace(all, String(b));
      const total = Math.min(b, 48);
      const lit = b ? Math.round((a / b) * total) : 0;
      replace(stripes, Array.from({ length: total }, (_, i) => h('em', { class: i < lit ? 'on' : undefined })));
    },
  };
}

/**
 * The note a chart shows where it has no data, or null. A host that stopped reporting gets
 * "Last seen" over the columns after its last sample; its history stays visible. A gap too
 * narrow for the note stays empty, and the row's role says since when.
 */
function absence(row, values, samples, hist) {
  const host = row.host;
  const n = values.length;
  if (row.offline) {
    const last = values.findLastIndex((v) => v !== null);
    const left = ((last + 1) / n) * 100;
    if (left > 55) return null;
    return { left: `${left.toFixed(2)}%`, text: host.okAt ? `Last seen ${ago(host.okAt)}` : 'No data collected yet', since: true };
  }
  if (samples.length < 2 && host.state === 'up' && hist) return { left: '0%', right: `${(100 / n + 1.5).toFixed(2)}%`, text: hist.failed ? 'History unavailable' : 'Collecting history' };
  return null;
}

/** A node whose content `put` swaps when its key changes; an empty slot is a comment. */
const slot = () => ({ node: document.createComment(''), key: undefined });

function put(sl, key, build) {
  if (sl.key === key) return;
  sl.key = key;
  const next = build() || document.createComment('');
  sl.node.replaceWith(next);
  sl.node = next;
}

/** Makes `parent`'s children `nodes`, moving only what is out of place. */
function reconcile(parent, nodes) {
  const keep = new Set(nodes);
  for (const c of [...parent.children]) if (!keep.has(c)) c.remove();
  nodes.forEach((node, i) => parent.children[i] !== node && parent.insertBefore(node, parent.children[i] ?? null));
}

function setText(el, text) {
  if (el.textContent !== text) el.textContent = text;
}

/** Sets or, for undefined, removes an attribute, touching the DOM only on a change. */
function setAttr(el, name, value) {
  if (value === undefined) el.removeAttribute(name);
  else if (el.getAttribute(name) !== value) el.setAttribute(name, value);
}

function meterCell(v, title, pool = null) {
  const on = pool ? diskCells(pool.fraction, 20) : v === null ? 0 : Math.round(v / 5);
  return h(
    'div',
    { class: ['metric', v !== null && v > WARN_AT * 100 && 'warning'], 'data-title': title, title: pool ? `${pool.name} · ${bytes(pool.available)} free` : undefined },
    h('strong', {}, pool ? [diskPercent(pool.fraction), h('small', {}, '%')] : value(v, 0)),
    v !== null ? h('div', { class: 'bar', role: 'meter', 'aria-label': title, 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': v }, Array.from({ length: 20 }, (_, i) => h('b', { class: i < on ? 'on' : undefined }))) : null,
  );
}

function capacity(fraction, warn, cells = 50) {
  const used = diskCells(fraction, cells);
  return h(
    'div',
    { class: ['capacity', warn && 'pressure'], role: 'meter', 'aria-label': 'Used', 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': fraction * 100 },
    Array.from({ length: cells }, (_, i) => h('i', { class: i < used ? 'used' : undefined })),
  );
}

const attr = (label, v) => h('div', { class: 'attr' }, h('span', { class: 'attr-k' }, label), h('span', { class: 'attr-v' }, v));
const linkBtn = (text, onclick) => h('button', { type: 'button', class: 'link-btn', onclick }, text, icon('Arrow', 15));
const linkTo = (text, href) => h('a', { class: 'link-btn', href }, text, icon('Arrow', 15));
const follow = (ic, text, href) => h('a', { class: 'follow', href }, icon(ic, 18), h('span', {}, text), icon('Open', 16));

function alertLine(a, onclick) {
  const l = alertLabel(a);
  const body = [icon(l.icon, 18), h('span', {}, l.text, l.extra ?? '', l.tail ?? '', l.text.includes(a.message) ? null : h('small', {}, a.message))];
  return onclick ? h('button', { type: 'button', class: ['alert-line', a.level], onclick }, body) : h('div', { class: ['alert-line', a.level] }, body);
}

function value(v, digits) {
  if (v === null) return '—';
  return [digits ? v.toFixed(digits) : String(Math.round(v)), h('small', {}, '%')];
}

function guestFacts(g, stale, monitored) {
  const cap = (c) => (c.used !== null && c.total !== null ? `${bytes(c.used)} / ${bytes(c.total)}` : '—');
  return [
    ['CPUs', count(g.cpus)],
    ['Memory', cap(g.mem)],
    ['Disk', g.kind === 'vm' && g.disk.used === null ? 'not tracked for VMs' : cap(g.disk)],
    ['Uptime', g.status === 'running' && !stale ? duration(g.uptime) : '—'],
    monitored ? ['Monitored as', monitored.id] : null,
    monitored ? ['Host CPU', pctText(monitored.cpu?.busy)] : null,
    monitored?.mem ? ['Host memory', cap(monitored.mem)] : null,
    monitored?.load ? ['Load', monitored.load.one?.toFixed(2) ?? '—'] : null,
    monitored && monitored.state !== 'up' ? ['Host state', monitored.error || monitored.state] : null,
  ].filter(Boolean);
}

function chartLabel(row, values, range) {
  const v = values.filter((x) => x !== null);
  if (!v.length) return `${row.name}, no history in the last ${range}`;
  const avg = v.reduce((a, b) => a + b, 0) / v.length;
  return `${row.name}, last ${range}: average ${Math.round(avg)}%, peak ${Math.round(Math.max(...v))}%. Arrow keys move the readout.`;
}

const cpuPct = (host) => (host.cpu?.busy == null ? null : host.cpu.busy * 100);
const pctText = (f, format = (v) => Math.round(v * 100)) => (Number.isFinite(f) ? `${format(f)}%` : '—');

const storageHref = (host) => `#/storage?host=${encodeURIComponent(host)}`;

function since(date) {
  const secs = Math.max(0, Math.round((Date.now() - date.getTime()) / 1000));
  return secs < 3 ? 'Just now' : secs < 60 ? `${secs}s ago` : ago(date);
}
