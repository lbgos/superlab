import { guestPower } from './shutdown.js';
import { h, s, replace, ago, stamp, clock, bytes, diskPercent } from '../dom.js';
import { jobActive, JOB_LIST_LIMIT } from '../api.js';
import { workloadModel, mapLinks, bundle, pinOf, mapParams, jobsRoute, ofBytes, classifyGuest, forgeModel, unconfirmed, batchChoices, placementIssue, routeLinks, routeKey, activity, recipeLoad, findWorker, workerHref } from '../flow.js';
import { icon, popup, displayName, hostStateText, guestState, kindLabel } from '../visuals.js';
import { statusGate, facts } from './common.js';

// #/jobs is Workloads (guest groups stranded to hosts); view=queue, repo or job
// is Forge (repository → approved recipe → trusted worker, run form and jobs).

const REFRESH_MS = 5000;
const STALE_MS = 45_000;

/** Random key; reused while retrying the same submission so the server can spot duplicates. */
export function newKey() {
  const b = crypto.getRandomValues(new Uint8Array(16));
  return `web-${[...b].map((x) => x.toString(16).padStart(2, '0')).join('')}`;
}

export function mount(root, ctx) {
  let route = jobsRoute(ctx.query);
  // options: undefined while loading, null when Forge is not configured.
  const data = { options: undefined, jobs: [], error: '', errorKind: '', at: null };
  let timer = 0;
  let abort = null;

  const map = workloadsPanel(ctx, data);
  const forge = forgePanel(ctx, data, (force) => load(force));
  root.append(h('div', { class: 'jv' }, map.el, forge.el));

  function show() {
    map.el.hidden = route.panel !== 'map';
    forge.el.hidden = route.panel !== 'forge';
    map.route(route);
    forge.route(route);
  }

  async function load(force = false) {
    clearTimeout(timer);
    if (document.visibilityState !== 'visible') {
      timer = setTimeout(load, REFRESH_MS);
      return;
    }
    abort?.abort();
    abort = new AbortController();
    const { signal } = abort;
    try {
      const refreshOptions = force || !data.options || (route.panel === 'forge' && data.options.workers);
      let partial = false;
      const [opts, list] = await Promise.all([
        refreshOptions ? ctx.api.jobOptions({ signal }) : data.options,
        ctx.api.listJobs({ signal, onLegacyUnavailable: (value) => (partial = value) }),
      ]);
      data.legacyUnavailable = partial;
      data.options = opts === null || list === null ? null : opts;
      data.jobs = list ?? [];
      data.error = '';
      data.errorKind = '';
      data.at = new Date();
    } catch (err) {
      if (err.name === 'AbortError') return;
      data.error = err.kind === 'offline' ? 'Server unreachable.' : err.message;
      data.errorKind = err.kind ?? '';
    }
    map.jobs();
    forge.jobs();
    if (data.options !== null) timer = setTimeout(load, data.jobs.some(jobActive) && !data.error ? REFRESH_MS : REFRESH_MS * 3);
  }

  const tick = setInterval(() => (map.tick(), forge.tick()), 5000);
  show();
  load();

  return {
    query(q) {
      const prev = route.panel;
      route = jobsRoute(q);
      show();
      if (prev !== route.panel && route.panel === 'forge' && data.options?.workers) load();
    },
    update(st) {
      map.update(st);
      forge.update(st);
    },
    unmount() {
      clearTimeout(timer);
      clearInterval(tick);
      abort?.abort();
      map.destroy();
      forge.destroy();
    },
  };
}

// ---- shared parts ------------------------------------------------------------

function since(date) {
  const secs = Math.max(0, Math.round((Date.now() - date.getTime()) / 1000));
  return secs < 3 ? 'Just now' : secs < 60 ? `${secs}s ago` : ago(date);
}

const cap = (t) => (t ? t[0].toUpperCase() + t.slice(1) : t);
const enc = encodeURIComponent;
const rep = (n, f) => Array.from({ length: n }, (_, i) => f(i));

/** Live / Stale / Offline / Error with the age of the data, and a refresh button. */
function recency(label, onRefresh, read) {
  const word = h('span', { class: 'jv-word' });
  const time = h('time');
  const el = h(
    'div',
    { class: 'jv-live' },
    h('span', { class: 'jv-now' }, h('i', { class: 'jv-led' }), word),
    h('b', { 'aria-hidden': 'true' }, '·'),
    time,
    h('button', { type: 'button', class: 'jv-icon', title: label, 'aria-label': label, onclick: onRefresh }, icon('Refresh', 16)),
  );
  return {
    el,
    paint() {
      const r = read();
      word.textContent = r.text;
      el.dataset.tone = r.tone;
      time.textContent = r.at ? since(r.at) : '';
      if (r.at) time.setAttribute('datetime', r.at.toISOString());
      el.title = r.title ?? (r.at ? `Updated ${clock(r.at)}` : '');
    },
  };
}

function statusRecency(st) {
  if (!st.online || st.error?.kind === 'offline') return { text: 'Offline', tone: 'bad', at: st.updatedAt, title: 'Server unreachable. Showing the last status received.' };
  if (st.error) return { text: 'Error', tone: 'bad', at: st.updatedAt, title: `Status failed: ${st.error.message}` };
  if (!st.updatedAt) return { text: 'Connecting', tone: 'idle', at: null };
  if (Date.now() - st.updatedAt.getTime() > STALE_MS) return { text: 'Stale', tone: 'bad', at: st.updatedAt, title: 'Status has not refreshed recently.' };
  return { text: 'Live', tone: 'ok', at: st.updatedAt };
}

function jobsRecency(d, online) {
  if (d.options === null) return { text: 'Not configured', tone: 'idle', at: null };
  if (!online || d.errorKind === 'offline') return { text: 'Offline', tone: 'bad', at: d.at, title: 'Server unreachable. Showing the last jobs received.' };
  if (d.error) return { text: 'Error', tone: 'bad', at: d.at, title: `Jobs failed: ${d.error}` };
  if (!d.at) return { text: 'Loading', tone: 'idle', at: null };
  if (d.legacyUnavailable) return { text: 'Partial', tone: 'bad', at: d.at, title: 'Legacy job history unavailable.' };
  if (Date.now() - d.at.getTime() > STALE_MS) return { text: 'Stale', tone: 'bad', at: d.at, title: 'Jobs have not refreshed recently.' };
  return { text: 'Live', tone: 'ok', at: d.at };
}

const flowHead = (title, live) => h('header', { class: 'jv-head' }, h('h1', {}, title), lattice(), live);

/** Static isometric lattice behind the page title. */
function lattice() {
  const diamond = (x, y, n = 1) => `M${x} ${y - 21 * n}l${42 * n} ${21 * n} -${42 * n} ${21 * n} -${42 * n} -${21 * n}Z`;
  const tile = (i) => {
    const x = 90 + 98 * i;
    const y = i % 2 === 0 ? 47 : 22;
    return s(
      'g',
      { opacity: [0.18, 0.48, 0.95, 0.72, 0.28][i] },
      s('g', { class: 'ln', 'stroke-width': 0.8 }, rep(9, (k) => s('path', { d: diamond(x, y + 4.3 * k), opacity: (0.55 - 0.052 * k).toFixed(3) }))),
      s('g', { class: 'ln', 'stroke-width': 0.55, opacity: 0.33 }, rep(4, (k) => s('path', { d: diamond(x, y, 0.26 + 0.17 * k) }))),
      s('path', { class: i === 2 ? 'core gold' : 'core', d: diamond(x, y, 0.21), opacity: 0.85 }),
      s('path', { class: 'ln', d: `M${x - 42} ${y}v34m42-13v34m42-55v34`, opacity: 0.37, 'stroke-width': 0.65, 'stroke-dasharray': '1 2' }),
    );
  };
  return s(
    'svg',
    { class: 'jv-lattice', viewBox: '0 0 574 106', 'aria-hidden': 'true' },
    s('g', { class: 'ln', opacity: 0.3, 'stroke-width': 0.6, 'stroke-dasharray': '1 5' }, rep(20, (k) => s('path', { d: `M${k * 52 - 250} 0l224 112m-224 0L${k * 52 - 26} 0` }))),
    s('g', { class: 'ln', opacity: 0.22, 'stroke-width': 0.65 }, rep(7, (k) => s('path', { d: `M${k * 98 - 84} -6l196 98m0-98-196 98` }))),
    rep(5, tile),
    s('g', { class: 'dots' }, rep(22, (i) => s('circle', { cx: 70 + ((i * 61) % 420), cy: 6 + ((i * 17) % 85), r: i % 4 ? 0.55 : 1.1, opacity: 0.56 }))),
  );
}

/** Woven ring insignia in the element's --c. */
function ring(seed) {
  const turns = [19, 17, 21, 16, 18, 23, 17, 20, 15][seed % 9];
  const rx = (17.6 + 0.85 * Math.sin(seed)).toFixed(2);
  const ry = (13.1 + 0.8 * Math.cos(seed)).toFixed(2);
  return s(
    'svg',
    { class: 'jv-ring', viewBox: '0 0 44 44', 'aria-hidden': 'true' },
    s('g', {}, rep(turns, (k) => s('ellipse', { cx: 22, cy: 22, rx, ry, transform: `rotate(${((180 / turns) * k).toFixed(2)} 22 22)`, opacity: (0.52 + 0.31 * Math.cos((k * 180 * 0.05) / turns)).toFixed(3) }))),
    s('circle', { class: 'dash', cx: 22, cy: 22, r: 15.8 }),
  );
}

const SIGIL_HATCH = ['M0 0l8 8M-4 0l8 8M4 0l8 8', 'M0 3q2 -2 4 0t4 0M0 7q2 -2 4 0t4 0', 'M0 4l4-4 4 4-4 4z', 'M0 2h8M0 6h8', 'M4 0l4 8H0z'];
const SIGIL_ART = [
  'm19 14 11-6 11 6-11 6zM19 18l11 6 11-6m-22 4 11 6 11-6m-22 4 11 6 11-6',
  'm18 22 6-10h12l6 10-6 9H24zM24 12l6 10m6-10-6 10m-12 0h24m-18 9 6-9 6 9',
  'm30 8 12 7v13l-12 6-12-6V15zM18 15l12 7 12-7m-12 7v12m-6-15.5 12-7m-12 7v13',
  'M21.5 12h17q1.5 0 1.5 1.5v11q0 1.5-1.5 1.5h-17q-1.5 0-1.5-1.5v-11q0-1.5 1.5-1.5zM16 29h28',
  'M30 7 17 29h9l8-14M31 29h12L33 12m-7 12h14',
];
let sigilSeq = 0;

/** Textured machine insignia in the element's --c: 0-2 hosts, 3 laptop, 4 Forge worker. */
function sigil(art) {
  const id = `jv-cut${++sigilSeq}`;
  return s(
    'svg',
    { class: 'jv-sigil', viewBox: '0 0 60 42', 'aria-hidden': 'true' },
    s('defs', {}, s('pattern', { id, width: 8, height: 8, patternUnits: 'userSpaceOnUse' }, s('path', { class: 'hatch', d: SIGIL_HATCH[art] }))),
    s('rect', { class: 'tint', width: 60, height: 42, rx: 6 }),
    s('rect', { width: 60, height: 42, rx: 6, fill: `url(#${id})` }),
    s('rect', { class: 'edge', x: 0.5, y: 0.5, width: 59, height: 41, rx: 5.5 }),
    s('path', { class: 'knock', d: SIGIL_ART[art] }),
    s('path', { class: 'art', d: SIGIL_ART[art] }),
  );
}

const GLYPHS = {
  play: 'M8 5.5v13l10.5-6.5z',
  clock: 'M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0zM12 7v5l3 2',
  done: 'M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0zM8.5 12.5l2.4 2.4 4.6-5',
  fail: 'M11 4q1-1.8 2 0l9 15q.5 1.5-1.5 1.5h-17q-2 0-1.5-1.5zM12 9v5m0 3v.1',
  minus: 'M6 12h12',
  filter: 'M3 6h18M7 12h10M10 18h4',
};

function glyph(name, size = 16) {
  return s('svg', { class: 'jv-glyph', 'aria-hidden': 'true', width: size, height: size, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.75, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' }, s('path', { d: GLYPHS[name] }));
}

/** Summary cell: label, big value, hint; a link when `href` is set. */
function stat(label, value, hint, { href, tone, title } = {}) {
  return h(href ? 'a' : 'div', { class: ['jv-stat', tone], href, title }, h('span', { class: 'k' }, label), h('strong', {}, value), h('span', { class: 'hint' }, hint));
}

const pctOf = (f, digits = 0) => [(f * 100).toFixed(digits), h('small', {}, '%')];

function kindWord(x) {
  return x.laptop && x.kind !== 'macos' ? 'Laptop' : kindLabel(x.kind);
}

function mark(b, t, count) {
  const [cx] = b.at(t, 0);
  const [, cy] = b.at(t, (count - 1) / 2);
  return s('circle', { class: 'mark', cx: cx.toFixed(1), cy: cy.toFixed(1), r: 2.25 });
}

// ---- workloads -----------------------------------------------------------------

const MODES = [
  ['all', 'All'],
  ['run', 'Running'],
  ['stop', 'Stopped'],
  ['stale', 'Last known'],
];

function queueInfo(d) {
  if (d.options === null) return { text: 'Not configured' };
  if (!d.at) return { text: d.error ? 'Unavailable' : 'Loading…', warn: Boolean(d.error) };
  if (d.legacyUnavailable) return { text: 'History incomplete', warn: true };
  const n = (state) => d.jobs.filter((j) => j.state === state && !unconfirmed(j)).length;
  return { ok: true, running: n('running'), queued: n('queued'), warn: Boolean(d.error) };
}

/**
 * Real guests grouped by inferred workload class, stranded to the hosts they
 * run on. Hover previews a group or host; a click pins it in the URL and lists
 * its guests, each linking to the guest in Fleet.
 */
function workloadsPanel(ctx, data) {
  let route = jobsRoute(null);
  let model = null;
  let pin = { group: null, host: null };
  let hover = null;
  let lastStatus = null;
  let lastWorker = null;
  let frame = 0;

  const live = recency('Refresh workloads', () => ctx.poll(), () => statusRecency(ctx.state));
  const band = h('div', { class: 'jv-band' });
  const filters = h('div', { class: 'jv-filters' });
  const hostsNote = h('small');
  const heads = h('div', { class: 'jv-weave jv-maphead' }, h('h3', {}, 'Guest groups', h('small', {}, 'By name · running / total')), h('div'), h('h3', {}, 'Hosts', hostsNote));
  const groupsCol = h('div', { class: 'jv-groups' });
  const wire = h('div', { class: 'jv-wire' });
  const hostsCol = h('div', { class: 'jv-hosts' });
  const weave = h('div', { class: 'jv-weave jv-mapbody' }, groupsCol, wire, hostsCol);
  const body = h('div', { class: 'jv-body' });
  const el = h('section', { class: 'jv-panel', 'aria-label': 'Workloads' }, flowHead('Workloads', live.el), body);

  const keyOf = (t) => {
    const n = t?.closest?.('[data-w],[data-m]');
    return n ? { w: n.dataset.w ?? null, m: n.dataset.m ?? null } : null;
  };
  const setHover = (k) => {
    if (k?.w === hover?.w && k?.m === hover?.m) return;
    hover = k;
    highlight();
  };
  weave.addEventListener('mouseover', (e) => setHover(keyOf(e.target)));
  weave.addEventListener('mouseleave', () => setHover(null));
  weave.addEventListener('focusin', (e) => setHover(keyOf(e.target)));
  weave.addEventListener('focusout', () => setHover(null));
  weave.addEventListener('click', (e) => {
    const k = keyOf(e.target);
    if (!k || e.target.closest('button:disabled')) return;
    // Rows keep the host pin; cards replace both pins; strands pin both ends.
    if (k.w && k.m) open(k.w, k.m);
    else if (k.w) open(k.w, pin.host);
    else open(null, k.m);
  });
  weave.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && (pin.group || pin.host)) go({ group: '', host: '' });
  });

  const resize = new ResizeObserver(() => schedule());
  resize.observe(weave);
  function schedule() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(draw);
  }

  /** Navigates to Workloads with `patch` applied to the current pins and state. */
  function go(patch) {
    ctx.navigate('jobs', mapParams({ group: pin.group ?? '', host: pin.host ?? '', state: route.state, ...patch }));
  }

  /** Pins a group and/or host and lists their guests. */
  function open(group, host) {
    go({ group: group ?? '', host: host ?? '' });
    guestDialog(group, host);
  }

  function highlight() {
    if (!model) return;
    const g = pin.group ?? hover?.w ?? null;
    const m = pin.host ?? hover?.m ?? null;
    const any = Boolean(g || m);
    const bundles = [...wire.querySelectorAll('.bundle')];
    for (const b of bundles) b.classList.toggle('low', any && Boolean((g && b.dataset.w !== g) || (m && b.dataset.m !== m)));
    const lit = bundles.filter((b) => !b.classList.contains('low'));
    for (const r of groupsCol.querySelectorAll('[data-w]')) r.classList.toggle('low', r.dataset.w !== g && !lit.some((b) => b.dataset.w === r.dataset.w));
    for (const c of hostsCol.querySelectorAll('[data-m]')) {
      const guests = model.hosts.find((x) => x.id === c.dataset.m)?.n;
      c.classList.toggle('low', c.dataset.m !== m && (guests ? !lit.some((b) => b.dataset.m === c.dataset.m) : any));
    }
  }

  function applyPins() {
    for (const r of groupsCol.querySelectorAll('[data-w]')) {
      const w = model.workloads.find((x) => x.id === r.dataset.w);
      r.setAttribute('aria-pressed', String(pin.group === w.id));
      r.disabled = Boolean(pin.host) && !w.to.some((t) => t.host === pin.host);
    }
    for (const c of hostsCol.querySelectorAll('[data-m]')) c.setAttribute('aria-pressed', String(pin.host === c.dataset.m));
    highlight();
  }

  function draw() {
    if (!model || el.hidden || !weave.isConnected) return;
    const R = wire.getBoundingClientRect();
    if (!R.width || !R.height) return;
    const box = (n) => {
      const b = n.getBoundingClientRect();
      return { cy: b.top - R.top + b.height / 2, h: b.height };
    };
    const rows = {};
    const cards = {};
    for (const n of groupsCol.querySelectorAll('[data-w]')) rows[n.dataset.w] = box(n);
    for (const n of hostsCol.querySelectorAll('[data-m]')) cards[n.dataset.m] = box(n);
    const W = R.width;
    const wName = new Map(model.workloads.map((w) => [w.id, w.name]));
    const hName = new Map(model.hosts.map((x) => [x.id, x.name]));
    replace(
      wire,
      s(
        'svg',
        { viewBox: `0 0 ${W.toFixed(1)} ${R.height.toFixed(1)}`, 'aria-hidden': 'true' },
        mapLinks(model, { rows, cards, mode: route.state }).map((l) =>
          l.strands.length
            ? s(
                'g',
                { class: 'bundle', 'data-w': l.w, 'data-m': l.m, style: { '--c': `var(--jv-g-${l.w})` } },
                s('title', {}, `${wName.get(l.w)} on ${hName.get(l.m)}: ${l.run} of ${l.n} running${l.stale ? `, ${l.stale} last known` : ''}`),
                s('path', { class: 'hit', d: bundle(0, l.y0, W, l.y1, 1, { spread: 0 }).center }),
                l.strands.map((st) => {
                  const b = bundle(1, l.y0 + st.dy, W - 1, l.y1 + st.dy, st.count, st);
                  return s('g', { class: st.kind }, b.strands.map((d) => s('path', { d })), st.marker === null ? null : mark(b, st.marker, st.count));
                }),
                s('circle', { class: 'port', cx: 1, cy: l.y0.toFixed(1), r: 3 }),
                s('circle', { class: 'port', cx: (W - 1).toFixed(1), cy: l.y1.toFixed(1), r: 2.8 }),
              )
            : null,
        ),
      ),
    );
    highlight();
  }

  function rebuild() {
    const t = model.totals;
    hostsNote.textContent = [`${t.online} online`, t.stale ? `${t.stale} stale` : '', t.offline ? `${t.offline} offline` : ''].filter(Boolean).join(' · ');
    replace(groupsCol, model.workloads.length ? model.workloads.map(groupRow) : h('p', { class: 'jv-none' }, 'No guests reported.'));
    replace(hostsCol, model.hosts.map(hostCard));
    weave.style.setProperty('--jv-ng', String(Math.max(1, model.workloads.length)));
    weave.style.setProperty('--jv-nh', String(model.hosts.length));
    paintFilters();
    applyPins();
    schedule();
  }

  function groupRow(w) {
    return h(
      'button',
      {
        type: 'button',
        class: 'jv-node',
        'data-w': w.id,
        style: { '--c': `var(--jv-g-${w.id})` },
        'aria-pressed': 'false',
        'aria-label': `${w.name}: ${w.run} of ${w.n} running${w.stale ? `, ${w.stale} last known` : ''}. List guests`,
      },
      ring(w.seed),
      h('span', { class: 'jv-fill' }, h('strong', {}, w.name), h('small', {}, w.sample)),
      h('span', { class: 'jv-tally' }, String(w.run), h('em', {}, ` / ${w.n}`)),
    );
  }

  function hostCard(m) {
    const off = m.state !== 'up';
    const role = m.worker ? `Forge worker${m.workerName ? ` · ${m.workerName}` : ''}` : [kindWord(m), m.cores ? `${m.cores} cores` : ''].filter(Boolean).join(' · ');
    const seen = m.state === 'down' && m.okAt ? `Last seen ${ago(m.okAt)}` : m.status;
    const sub = off ? [seen, m.worker ? 'Forge worker' : ''].filter(Boolean).join(' · ') : role;
    const right = off
      ? h('span', { class: ['jv-off', m.state === 'stale' && 'warn'] }, m.state === 'stale' ? 'Stale' : m.state === 'down' ? 'Offline' : 'No data')
      : m.n
        ? h('span', { class: 'jv-tally' }, String(m.run), h('em', {}, ` / ${m.n}`, h('span', { class: 'jv-wide' }, ' running')))
        : h('span', { class: 'jv-off' }, 'No guests');
    const status = off ? m.status : `${m.run} of ${m.n} guests running`;
    return h(
      'button',
      { type: 'button', class: ['jv-host', off && 'off', !m.n && 'quiet'], 'data-m': m.id, style: { '--c': `var(--jv-m${m.hue})` }, 'aria-pressed': 'false', 'aria-label': `${m.name}, ${role}: ${status}. List guests` },
      h(
        'span',
        { class: 'jv-hostkey' },
        sigil(m.art),
        h('span', { class: 'jv-fill' }, h('strong', {}, h('span', { class: 'clip' }, m.name), h('i', { class: ['jv-led', m.state] })), h('small', { class: m.state === 'stale' ? 'warn' : null, title: m.error || null }, sub)),
        right,
        icon('Open', 14),
      ),
      off ? null : h('span', { class: 'jv-hoststats' }, metric('CPU', m.cpu, 1), metric('Memory', m.mem), metric('Disk', m.disk, 0, m.diskPool)),
    );
  }

  function paintFilters() {
    const counts = { all: model.total, run: model.running, stop: model.stopped, stale: model.stale };
    const g = pin.group && model.workloads.find((w) => w.id === pin.group);
    const m = pin.host && model.hosts.find((x) => x.id === pin.host);
    const chip = (text, label, onclick) => h('button', { type: 'button', class: 'jv-chip', title: label, 'aria-label': label, onclick }, text, icon('Close', 14));
    const focused = filters.contains(document.activeElement) ? document.activeElement.dataset.mode : null;
    replace(
      filters,
      h(
        'div',
        { class: 'jv-modes', role: 'group', 'aria-label': 'Guest state' },
        MODES.filter(([id]) => id !== 'stale' || model.stale || route.state === 'stale').map(([id, label]) =>
          h('button', { type: 'button', 'data-mode': id, 'aria-pressed': String(route.state === id), onclick: () => go({ state: id }) }, label, h('small', {}, String(counts[id]))),
        ),
      ),
      g ? chip(g.name, `Unpin ${g.name}`, () => go({ group: '' })) : null,
      m ? chip(m.name, `Unpin ${m.name}`, () => go({ host: '' })) : null,
      h(
        'span',
        { class: 'jv-keys', 'aria-hidden': 'true' },
        h('span', {}, h('i', { class: 'jv-thread' }), 'Running'),
        h('span', {}, h('i', { class: 'jv-thread stop' }), 'Stopped'),
        model.stale ? h('span', {}, h('i', { class: 'jv-thread stale' }), 'Last known') : null,
      ),
    );
    if (focused) filters.querySelector(`[data-mode="${focused}"]`)?.focus();
  }

  function paintBand() {
    if (!model?.hosts.length) return;
    const t = model.totals;
    const q = queueInfo(data);
    const disk = t.disk;
    replace(
      band,
      stat('Guests running', [String(model.running), h('b', {}, '/'), h('small', {}, String(model.total))], [`${model.stopped} stopped`, model.stale ? `${model.stale} last known` : ''].filter(Boolean).join(' · ')),
      stat('CPU', t.cpu === null ? '—' : pctOf(t.cpu, 1), t.cores ? `${t.cores} cores${t.load === null ? '' : ` · load ${t.load.toFixed(1)}`}` : 'No live readings'),
      stat('Memory', t.memTotal ? pctOf(t.memUsed / t.memTotal) : '—', t.memTotal ? ofBytes(t.memUsed, t.memTotal) : 'No live readings'),
      stat('Fullest disk', disk ? [diskPercent(disk.fraction), h('small', {}, '%')] : '—', disk ? [`${disk.pool} on ${disk.name}`, icon('Arrow', 14)] : 'No disk readings', { href: '#/storage', tone: disk && disk.fraction >= 0.9 ? 'warn' : null, title: 'Open Storage' }),
      stat(
        'Forge queue',
        q.ok ? [String(q.running + q.queued), h('small', {}, ' active')] : '—',
        q.ok ? [`${q.running} running · ${q.queued} queued${q.warn ? ' · last known' : ''}`, icon('Arrow', 14)] : q.text,
        { href: '#/jobs?view=queue', title: 'Open Forge', tone: q.warn ? 'warnhint' : null },
      ),
    );
  }

  function guestDialog(wid, mid) {
    const w = model.workloads.find((x) => x.id === wid) ?? null;
    const m = model.hosts.find((x) => x.id === mid) ?? null;
    if (!w && !m) return;
    const pool = w ? (m ? (w.to.find((t) => t.host === m.id)?.guests ?? []) : w.guests) : m.guests;
    const rows = pool.filter((g) => route.state === 'all' || g.state === route.state);
    const count = (state) => pool.filter((g) => g.state === state).length;
    const hostName = (id) => model.hosts.find((x) => x.id === id)?.name ?? id;
    const groupName = (g) => model.workloads.find((x) => x.guests.includes(g))?.name ?? '';
    const summary = [`${count('run')} of ${pool.length} running`, count('stale') ? `${count('stale')} last known` : '', m?.status ?? ''].filter(Boolean).join(' · ');
    const shownState = MODES.find(([id]) => id === route.state)[1].toLowerCase();
    const link = (params, text) => h('a', { href: `#/jobs?${new URLSearchParams(mapParams(params))}` }, text, icon('Arrow', 15));
    const targets = ctx.api.powerTargets().catch(() => null);
    const controls = rows.map((g) => guestPower(ctx, ctx.state.status.hosts.find((h) => h.id === g.host), g, targets));
    popup(
      [w?.name, m && (w ? `on ${m.name}` : m.name)].filter(Boolean).join(' '),
      h(
        'div',
        { class: 'jv-pop' },
        h('p', { class: 'jv-gsum' }, summary),
        rows.length ? h('div', { class: 'jv-glist' }, rows.map((g, i) => [guestRow(g, w ? hostName(g.host) : groupName(g), controls[i].status), controls[i].el])) : h('p', { class: 'jv-gsum' }, pool.length ? `None ${shownState}.` : 'No guests on this host.'),
        h(
          'div',
          { class: 'jv-links' },
          !rows.length && pool.length ? link({ group: w?.id, host: m?.id }, 'Show all states') : null,
          m ? h('a', { href: `#/fleet?host=${enc(m.id)}` }, `${m.name} in Fleet`, icon('Arrow', 15)) : null,
          m?.worker ? h('a', { href: '#/jobs?view=queue' }, 'Forge queue', icon('Arrow', 15)) : null,
          w && m ? link({ group: w.id, state: route.state }, `${w.name} on every host`) : null,
        ),
      ),
    );
  }

  return {
    el,
    route(r) {
      route = r;
      if (!model?.hosts.length) return;
      pin = pinOf(model, route);
      paintFilters();
      applyPins();
      schedule();
    },
    update(st) {
      live.paint();
      const gate = statusGate(st);
      if (gate) {
        model = null;
        lastStatus = null;
        replace(body, gate);
        return;
      }
      const worker = data.options?.worker ?? '';
      if (st.status !== lastStatus || worker !== lastWorker) {
        lastStatus = st.status;
        lastWorker = worker;
        const focused = weave.contains(document.activeElement) ? keyOf(document.activeElement) : null;
        model = workloadModel(st.status, { worker });
        pin = pinOf(model, route);
        if (!model.hosts.length) return replace(body, h('p', { class: 'jv-empty' }, 'No hosts reported yet.'));
        if (!body.contains(weave)) replace(body, band, filters, heads, weave);
        rebuild();
        if (focused) (focused.w ? groupsCol.querySelector(`[data-w="${CSS.escape(focused.w)}"]`) : hostsCol.querySelector(`[data-m="${CSS.escape(focused.m)}"]`))?.focus();
      }
      paintBand();
    },
    jobs() {
      if ((data.options?.worker ?? '') !== lastWorker && ctx.state.status) this.update(ctx.state);
      else paintBand();
    },
    tick: () => live.paint(),
    destroy() {
      resize.disconnect();
      cancelAnimationFrame(frame);
    },
  };
}

function metric(k, f, digits = 0, pool = '') {
  return h('span', { class: f !== null && f >= 0.9 ? 'warn' : null, title: pool ? `Fullest pool: ${pool}` : null }, h('small', {}, k), f === null ? '—' : `${pool ? diskPercent(f) : (f * 100).toFixed(digits)}%`);
}

function guestRow(g, aside, status) {
  return h(
    'a',
    { class: 'jv-grow', href: `#/fleet?host=${enc(g.host)}&guest=${enc(g.id)}`, style: { '--c': `var(--jv-g-${classifyGuest(g)})` } },
    h('strong', {}, h('i', { class: ['jv-bullet', g.state] }), h('span', { class: 'clip' }, g.name)),
    h('span', { class: 'dim' }, `${g.kind.toUpperCase()}${g.vmid === null ? '' : ` ${g.vmid}`}`),
    h('span', { class: 'muted clip jv-aside' }, aside),
    status,
    icon('Open', 14),
  );
}

// ---- forge -------------------------------------------------------------------

const JOB_STATES = {
  running: ['Running', 'ok', 'play'],
  queued: ['Queued', 'info', 'clock'],
  succeeded: ['Succeeded', 'sub', 'done'],
  partial: ['Partial failure', 'crit', 'fail'],
  failed: ['Failed', 'crit', 'fail'],
  cancelled: ['Cancelled', 'dim', 'minus'],
  unknown: ['Unknown', 'dim', 'minus'],
};

function jobState(j) {
  if (unconfirmed(j)) return h('span', { class: 'jv-state warn', title: j.dispatchError || null }, glyph('clock', 15), 'Unconfirmed');
  const [label, tone, g] = JOB_STATES[j.state] ?? JOB_STATES.unknown;
  const outcome = j.state === 'failed' ? j.error || (j.exitCode == null ? '' : `exit ${j.exitCode}`) : j.state === 'succeeded' && j.exitCode != null ? `exit ${j.exitCode}` : '';
  return h('span', { class: ['jv-state', tone], title: j.dispatchError || outcome || null }, glyph(g, 15), j.cancelRequested && jobActive(j) ? 'Cancelling' : label, j.attempts > 1 ? h('small', {}, ` · try ${j.attempts}`) : null);
}

const cancellable = (j) => jobActive(j) && !j.cancelRequested && j.id !== null;

/** What the trusted worker's card says about where it runs and whether it is up. */
function workerLines(at, status, name) {
  const g = at?.guest;
  const sub = g ? `${displayName(g.host)} · ${g.kind.toUpperCase()}${g.vmid === null ? '' : ` ${g.vmid}`}` : at?.monitored ? kindWord(at.monitored) : name === 'local' ? 'This server' : status ? 'Not in fleet status' : '';
  let warn = '';
  if (at?.monitored && at.monitored.state !== 'up') warn = hostStateText(at.monitored);
  else if (g && status) {
    const state = guestState(g, status.hosts.find((x) => x.id === g.host));
    warn = state === 'stale' ? `Last known ${g.status} · ${sub}` : state === 'stop' ? `${cap(g.status)} · ${sub}` : '';
  }
  return { title: g?.name ?? name, sub, warn };
}

/**
 * Approved routes drawn from repository through recipe to the worker, the run
 * form, and the jobs list split into active and finished.
 */
function forgePanel(ctx, data, reload) {
  let route = jobsRoute(null);
  let model = null;
  let shownJob = null;
  let formRepo = '';
  let frame = 0;

  const live = recency('Refresh jobs', () => reload(true), () => jobsRecency(data, ctx.state.online));
  const repoCount = h('small');
  const recipeCount = h('small');
  const workerHead = h('h3');
  const heads = h('div', { class: 'jv-routes jv-routeheads' }, h('h3', {}, 'Repositories', repoCount), h('div'), h('h3', {}, 'Approved recipes', recipeCount), h('div'), workerHead);
  const repoList = h('div', { class: 'jv-repos' });
  const left = h('div', { class: 'jv-lines' });
  const recipeList = h('div', { class: 'jv-recipes' });
  const right = h('div', { class: 'jv-lines last' });
  const workerBox = h('div', { class: 'jv-workerbox' });
  const routeMap = h('div', { class: 'jv-routes jv-routemap' }, repoList, left, recipeList, right, workerBox);
  let openBatch = null;
  const form = submitForm(ctx, paintWorker, (result) => {
    const parts = result.parts ?? [result.job];
    const ids = new Set(parts.map((j) => j.id));
    data.jobs = [...parts, ...data.jobs.filter((j) => !ids.has(j.id))];
    if (route.repo && route.repo !== (result.repo ?? result.job.repo)) ctx.navigate('jobs', { view: 'queue' });
    paint();
    if (result.parts) batchDetail(result.id, result);
    reload();
  });
  const count = h('small');
  const chipBox = h('span');
  const note = h('p', { class: 'jv-msg warn' });
  const msg = h('p', { class: 'jv-msg', role: 'status' });
  const table = h('div', { class: 'jv-jobs', role: 'table', 'aria-label': 'Jobs' });
  const jobsec = h(
    'div',
    { class: 'jv-jobsection' },
    h('section', { class: 'jv-run', 'aria-label': 'Run recipe' }, h('h2', {}, 'Run recipe'), form.el),
    h('section', { class: 'jv-recent', 'aria-label': 'Recent jobs' }, h('div', { class: 'jv-recenthead' }, h('h2', {}, 'Recent jobs', count), chipBox), note, msg, table),
  );
  const body = h('div', { class: 'jv-body' });
  const el = h('section', { class: 'jv-panel', 'aria-label': 'Forge' }, flowHead('Forge', live.el), body);

  const resize = new ResizeObserver(() => schedule());
  resize.observe(routeMap);
  function schedule() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(draw);
  }

  const say = (text, tone = '') => {
    msg.className = ['jv-msg', tone].filter(Boolean).join(' ');
    msg.textContent = text;
  };

  function paint() {
    live.paint();
    if (data.options === null) return replace(body, h('p', { class: 'jv-empty' }, 'Forge is not configured on this server.'));
    if (!data.at) {
      return replace(
        body,
        data.error
          ? h('div', { class: 'jv-empty' }, h('p', {}, `Forge unavailable: ${data.error}`), h('button', { type: 'button', class: 'jv-textbtn', onclick: () => reload(true) }, 'Retry'))
          : h('p', { class: 'jv-empty' }, 'Loading…'),
      );
    }
    if (!body.contains(routeMap)) replace(body, heads, routeMap, jobsec);
    const focusKey = body.contains(document.activeElement) ? document.activeElement.closest('[data-key]')?.dataset.key : null;
    model = forgeModel(data.jobs, data.options);
    form.setOptions(data.options, Boolean(data.error));
    // A repo link selects that repo in the form once; later picks stay the operator's.
    if (route.repo !== formRepo && form.setRepo(route.repo)) formRepo = route.repo;
    if (!route.repo) formRepo = '';
    paintRoutes();
    paintJobs();
    if (focusKey) body.querySelector(`[data-key="${CSS.escape(focusKey)}"]`)?.focus();
    revealJob();
  }

  function paintRoutes() {
    repoCount.textContent = String(model.repos.filter((r) => r.offered).length);
    recipeCount.textContent = String(model.approved);
    replace(repoList, model.repos.length ? model.repos.map(repoCard) : h('p', { class: 'jv-none' }, 'No repository is offered for web runs on this server.'));
    replace(recipeList, model.repos.flatMap((r) => r.recipes.map((c) => recipeRow(r, c))));
    routeMap.style.setProperty('--jv-nr', String(model.repos.length));
    routeMap.style.setProperty('--jv-nc', String(model.repos.reduce((n, r) => n + r.recipes.length, 0)));
    paintWorker();
  }

  function machineRow(w) {
    const href = workerHref(findWorker(ctx.state.status, w.id));
    const { repo, recipes } = form.selection();
    const issue = placementIssue([w], repo, recipes, w.id);
    const available = w.recipes.filter((r) => r.repo === repo && r.eligible).map((r) => r.recipe);
    const info = w.online ? available.join(' · ') || 'No eligible recipes' : 'Offline';
    return h(
      href ? 'a' : 'div',
      { class: ['jv-worker', 'jv-machine', !w.online && 'off'], href: href || null, 'data-key': `worker:${w.id}`, title: href ? `Open ${w.id} in Fleet` : null },
      h('span', { class: 'jv-hostkey' }, sigil(4),
        h('span', { class: 'jv-fill' },
          h('strong', {}, h('span', { class: 'clip' }, w.id), h('i', { class: 'jv-led', 'aria-label': w.online ? 'Online' : 'Offline' })),
          h('small', { title: info }, info)),
        w.online ? h('span', { class: 'jv-off' }, `${w.active ?? '—'} active`) : null,
        href ? icon('Arrow', 15) : null),
      w.online && issue ? h('small', { class: 'warn' }, issue) : null,
      w.online ? h('span', { class: 'jv-workcount' },
        h('span', {}, h('small', {}, 'CPU free'), w.cpuFree === null ? '—' : String(+w.cpuFree.toFixed(2))),
        h('span', {}, h('small', {}, 'RAM free'), bytes(w.ramFree))) : null,
    );
  }

  function paintWorker() {
    const { workers } = data.options;
    heads.classList.toggle('pool', !!workers);
    routeMap.classList.toggle('pool', !!workers);
    if (workers) {
      replace(workerHead, 'Workers', h('small', {}, `${workers.filter((w) => w.online).length} online`));
      replace(workerBox, workers.length ? workers.map(machineRow) : h('p', { class: 'jv-none' }, 'No workers configured.'));
      schedule();
      return;
    }
    workerHead.textContent = 'Trusted worker';
    const name = data.options?.worker ?? '';
    const at = findWorker(ctx.state.status, name);
    const href = workerHref(at);
    const w = workerLines(at, ctx.state.status, name);
    form.setWorker(w.title);
    replace(
      workerBox,
      h(
        href ? 'a' : 'div',
        { class: 'jv-worker', href: href || null, title: href ? `Open ${w.title} in Fleet` : null },
        h(
          'span',
          { class: 'jv-hostkey' },
          sigil(4),
          h('span', { class: 'jv-fill' }, h('strong', { class: 'clip' }, w.title || 'No worker named'), h('small', { class: w.warn ? 'warn' : null }, w.warn || w.sub)),
          href ? icon('Arrow', 15) : null,
        ),
        h('span', { class: 'jv-workcount' }, h('span', {}, h('i', { class: 'jv-bullet ok' }), `${model.running} running`), h('span', {}, h('i', { class: 'jv-bullet info' }), `${model.queued} queued`)),
      ),
    );
    schedule();
  }

  function repoCard(r) {
    const picked = route.repo === r.name;
    return h(
      'button',
      {
        type: 'button',
        class: ['jv-repo', picked && 'picked'],
        'data-key': `repo:${r.name}`,
        'data-repo': r.name,
        style: { '--c': `var(--jv-r${r.hue})` },
        'aria-pressed': String(picked),
        title: picked ? 'Show every repository' : `Show only ${r.name} jobs`,
        onclick: () => ctx.navigate('jobs', picked ? { view: 'queue' } : { repo: r.name }),
      },
      ring(r.hue + 2),
      h('span', { class: 'jv-fill' }, h('strong', { class: 'clip' }, r.name), h('small', {}, activity(r) || (r.offered ? 'Idle' : 'Not offered for web runs'))),
      picked ? icon('Close', 16) : glyph('filter', 15),
    );
  }

  function recipeRow(r, c) {
    const key = routeKey(r.name, c.name);
    return h(
      'button',
      {
        type: 'button',
        class: ['jv-recipe', c.running + c.queued && 'busy'],
        'data-key': `recipe:${key}`,
        'data-route': key,
        style: { '--c': `var(--jv-r${r.hue})` },
        disabled: !c.offered,
        title: c.offered ? `Use ${r.name} · ${c.name} in Run recipe` : `${r.name} · ${c.name} is not offered for web runs`,
        onclick: () => form.pick(r.name, c.name),
      },
      h('i', { class: 'jv-bullet' }),
      h('span', { class: 'jv-fill clip' }, c.name),
      h('small', { class: c.running ? 'ok' : null }, recipeLoad(c)),
    );
  }

  function draw() {
    if (!model || el.hidden || !routeMap.isConnected) return;
    const L = left.getBoundingClientRect();
    const Rb = right.getBoundingClientRect();
    if (!L.width || !L.height) return;
    const mid = (n, box) => {
      const b = n.getBoundingClientRect();
      return b.top - box.top + b.height / 2;
    };
    const repos = {};
    const recipes = {};
    for (const n of repoList.querySelectorAll('[data-repo]')) repos[n.dataset.repo] = mid(n, L);
    for (const n of recipeList.querySelectorAll('[data-route]')) recipes[n.dataset.route] = mid(n, L);
    const card = workerBox.firstElementChild;
    const off = L.top - Rb.top;
    const links = routeLinks(model, { repos, recipes, worker: card && Rb.width ? mid(card, Rb) : 0, filter: route.repo });
    const strands = (l, x0, y0, x1, y1, phase, worker) => {
      const b = bundle(x0, y0, x1, y1, l.count, { spread: l.spread, phase });
      return s(
        'g',
        { class: ['route', l.has ? 'live' : 'idle', l.dash && 'queued', l.low && 'low'], style: { '--c': `var(--jv-r${l.hue})` } },
        s('title', {}, `${l.repo} · ${l.recipe}${worker ? ` on ${worker}` : ''}: ${l.has ? (l.dash ? 'queued' : 'running') : 'idle'}`),
        b.strands.map((d) => s('path', { d })),
        l.marker === null ? null : mark(b, l.marker, l.count),
      );
    };
    const port = (l, x, y, r) => s('circle', { class: ['port', l.has ? 'live' : 'idle', l.low && 'low'], style: { '--c': `var(--jv-r${l.hue})` }, cx: x.toFixed(1), cy: y.toFixed(1), r });
    replace(
      left,
      s(
        'svg',
        { viewBox: `0 0 ${L.width.toFixed(1)} ${L.height.toFixed(1)}`, 'aria-hidden': 'true' },
        links.map((l) => [strands(l, 1, l.a, L.width - 1, l.b, l.phase), port(l, L.width - 1, l.b, l.has ? 2.7 : 1.45)]),
        model.repos
          .filter((r) => repos[r.name] !== undefined)
          .map((r) => s('circle', { class: ['port', 'live', route.repo && route.repo !== r.name && 'low'], style: { '--c': `var(--jv-r${r.hue})` }, cx: 1, cy: repos[r.name].toFixed(1), r: 3.1 })),
      ),
    );
    if (!Rb.width || !card) return replace(right);
    const destinations = data.options.workers
      ? data.options.workers.flatMap((machine, i) =>
          routeLinks(model, { repos, recipes, worker: mid(workerBox.children[i], Rb), filter: route.repo, machine }).map((l) => ({ ...l, worker: machine.id })))
      : links.map((l) => ({ ...l, worker: data.options.worker }));
    replace(
      right,
      s(
        'svg',
        { viewBox: `0 0 ${Rb.width.toFixed(1)} ${Rb.height.toFixed(1)}`, 'aria-hidden': 'true' },
        destinations.map((l) => [strands(l, 1, l.b + off, Rb.width - 1, l.d, l.phase + 0.08, l.worker), port(l, 1, l.b + off, l.has ? 2.7 : 1.45), port(l, Rb.width - 1, l.d, l.has ? 2.7 : 1.45)]),
      ),
    );
  }

  function paintJobs() {
    const rows = route.repo ? data.jobs.filter((j) => j.repo === route.repo) : data.jobs;
    const active = rows.filter(jobActive);
    const done = rows.filter((j) => !jobActive(j));
    count.textContent = String(rows.length);
    replace(chipBox, route.repo ? h('a', { class: 'jv-chip', href: '#/jobs?view=queue', title: 'Show every repository', 'aria-label': `Stop filtering by ${route.repo}` }, route.repo, icon('Close', 14)) : null);
    note.textContent = data.error ? `Showing jobs from ${clock(data.at)}. Latest refresh failed: ${data.error}` : data.legacyUnavailable ? 'Legacy job history unavailable. Showing pool jobs.' : '';
    const group = (label, n) => h('div', { class: 'jv-jobgroup', role: 'row' }, h('span', { role: 'cell' }, label, h('small', {}, String(n))));
    const none = (text) => h('div', { class: 'jv-jobnone', role: 'row' }, h('span', { role: 'cell' }, text));
    table.classList.toggle('pool', Boolean(data.options.workers));
    replace(
      table,
      h('div', { class: 'jv-jobrow jv-thead', role: 'row' }, ['Job', 'Recipe', 'State', 'Source', 'Updated', '', ...(data.options.workers ? ['Worker'] : [])].map((t) => h('span', { role: 'columnheader' }, t))),
      group(active.some(unconfirmed) ? 'Active or unconfirmed' : 'Active', active.length),
      active.length ? active.map(jobRow) : none(`Nothing queued or running${route.repo ? ` for ${route.repo}` : ''}.`),
      group('Recent', done.length),
      done.length ? done.map(jobRow) : none(route.repo ? `No finished ${route.repo} jobs in the latest ${JOB_LIST_LIMIT}.` : 'No finished jobs yet.'),
    );
  }

  function jobRow(j) {
    return h(
      'div',
      { class: ['jv-jobrow', jobActive(j) ? 'active' : 'done', route.job !== null && route.job === j.id && 'selected'], role: 'row', 'data-job': String(j.id) },
      h(
        'span',
        { role: 'cell', class: 'jv-jobid' },
        h('button', { type: 'button', 'data-key': `job:${j.id}`, title: `Job #${j.id} details`, 'aria-label': `Job #${j.id} details`, onclick: () => detail(j) }, `#${j.id ?? '?'}`),
        h('a', { class: 'clip', href: `#/jobs?repo=${enc(j.repo)}`, title: `Show only ${j.repo} jobs` }, j.repo),
      ),
      h('span', { role: 'cell', class: 'jv-recipeid' },
        h('span', { class: 'clip', title: j.snapshot ? `${j.recipe} · Snapshot ${j.snapshot.slice(0, 12)}` : j.recipe }, j.recipe),
        j.batchId !== null ? h('button', { type: 'button', 'data-key': `batch:${j.id}`, onclick: () => batchDetail(j.batchId) }, `Batch #${j.batchId}`) : null),
      h('span', { role: 'cell' }, jobState(j)),
      h('span', { role: 'cell', class: 'muted' }, j.origin ? j.origin.toUpperCase() : '—'),
      h('span', { role: 'cell', class: 'muted', title: `Created ${stamp(j.created)} · updated ${stamp(j.updated)}` }, clock(j.updated)),
      h('span', { role: 'cell', class: 'jv-act' }, cancellable(j) ? h('button', { type: 'button', class: 'jv-cancel', 'data-key': `cancel:${j.id}`, 'aria-label': `Cancel job #${j.id}`, onclick: () => confirmCancel(j) }, 'Cancel') : null),
      data.options.workers ? h('span', { role: 'cell', class: 'clip jv-assigned', title: j.worker }, j.worker || '—') : null,
    );
  }

  function batchDetail(id, initial) {
    const content = h('div');
    const error = h('p', { class: 'jv-msg crit', role: 'status' });
    const dlg = popup(`Batch #${id}`, h('div', { class: 'jv-pop' }, content, error), { onClose: () => {
      if (openBatch === refresh) openBatch = null;
    } });
    let previous;
    function render(batch) {
      const key = JSON.stringify(batch);
      if (previous === key) return;
      previous = key;
      const focus = content.contains(document.activeElement) && document.activeElement.dataset.part;
      replace(content,
        facts([['Repository', batch.repo], ['State', jobState(batch)], ['Snapshot', h('span', { class: 'mono', title: batch.snapshot }, batch.snapshot.slice(0, 12) || '—')]]),
        batch.parts.map((j) => h('div', { class: 'jv-part' },
          h('button', { type: 'button', 'data-part': j.id, onclick: () => detail(j) }, `#${j.id}`, h('small', {}, j.recipe)),
          h('span', { class: 'muted' }, j.worker || 'Unassigned'), jobState(j),
          j.dispatchError || j.error ? h('p', { class: 'jv-error' }, j.dispatchError || j.error) : null)),
        unconfirmed(batch) ? h('p', { class: 'warn' }, 'Check the individual jobs before queueing again.') : null,
      );
      if (focus) content.querySelector(`[data-part="${focus}"]`)?.focus();
    }
    let loading = false;
    async function refresh() {
      if (!dlg.open || loading) return;
      loading = true;
      try {
        const batch = await ctx.api.jobBatch(id);
        if (!dlg.open) return;
        error.textContent = '';
        render(batch);
      } catch (err) {
        error.textContent = `Batch status unavailable. ${err.message}`;
      } finally {
        loading = false;
      }
    }
    openBatch = refresh;
    if (initial) render(initial);
    else {
      content.textContent = 'Loading…';
      refresh();
    }
  }

  /** Opens the job a `job=` link names, once per link. */
  async function revealJob() {
    if (route.job === null) return void (shownJob = null);
    if (shownJob === route.job || el.hidden) return;
    shownJob = route.job;
    const id = route.job;
    let j = data.jobs.find((x) => x.id === id);
    if (!j) {
      try {
        j = await ctx.api.job(id);
        if (route.job !== id || el.hidden || !el.isConnected) return;
      } catch (err) {
        if (route.job === id) say(`Job #${id} unavailable. ${err.message}`, 'warn');
        return;
      }
    }
    table.querySelector(`[data-job="${j.id}"]`)?.scrollIntoView({ block: 'nearest' });
    if (!document.querySelector('dialog[open]')) detail(j);
  }

  function detail(j) {
    const offered = Boolean(data.options?.repos.some((r) => r.name === j.repo && r.recipes.includes(j.recipe)));
    const dlg = popup(`Job #${j.id} · ${j.repo}`, [
      h(
        'div',
        { class: 'jv-pop' },
        facts([
          ['Recipe', j.recipe],
          j.worker ? ['Worker', j.worker] : null,
          ['State', jobState(j)],
          ['Source', j.origin ? j.origin.toUpperCase() : '—'],
          ['Attempts', String(j.attempts ?? '—')],
          j.exitCode === null ? null : ['Exit code', String(j.exitCode)],
          j.snapshot ? ['Snapshot', h('span', { class: 'mono', title: j.snapshot }, j.snapshot.slice(0, 12))] : null,
          ['Created', stamp(j.created)],
          ['Updated', stamp(j.updated)],
        ]),
        j.dispatchError ? h('p', { class: 'jv-error' }, j.dispatchError) : null,
        j.error && j.error !== j.dispatchError ? h('p', { class: 'jv-error' }, j.error) : null,
        h(
          'div',
          { class: 'jv-links' },
          j.batchId !== null ? h('button', { type: 'button', onclick: () => batchDetail(j.batchId) }, `Batch #${j.batchId}`) : null,
          offered ? h('button', { type: 'button', onclick: () => (dlg.close(), form.pick(j.repo, j.recipe)) }, 'Use in Run recipe') : null,
          route.repo !== j.repo ? h('a', { href: `#/jobs?repo=${enc(j.repo)}` }, `${j.repo} jobs`, icon('Arrow', 15)) : null,
          cancellable(j) ? h('button', { type: 'button', class: 'crit', onclick: () => confirmCancel(j) }, 'Cancel job') : null,
        ),
      ),
    ]);
  }

  function confirmCancel(j) {
    const dlg = popup(
      `Cancel job #${j.id}?`,
      h(
        'div',
        { class: 'jv-pop' },
        h('p', {}, unconfirmed(j) ? `${j.repo} · ${j.recipe} has no confirmed status. Ask the worker to cancel it?` : `${j.repo} · ${j.recipe} is ${j.state}. ${j.state === 'running' ? 'Forge asks the worker to stop it.' : 'It leaves the queue without running.'}`),
        h('div', { class: 'jv-actions' }, h('button', { type: 'button', class: 'jv-btn', onclick: () => dlg.close() }, 'Keep job'), h('button', { type: 'button', class: 'jv-btn danger', onclick: () => (dlg.close(), cancel(j)) }, 'Cancel job')),
      ),
    );
  }

  async function cancel(j) {
    say(`Cancelling #${j.id}…`);
    try {
      const next = await ctx.api.cancelJob(j.id);
      if (next.id !== j.id || unconfirmed(next)) throw new Error('Worker status unavailable.');
      data.jobs = data.jobs.map((x) => (x.id === next.id ? next : x));
      if (next.state === 'cancelled') say(`Job #${j.id} cancelled.`, 'ok');
      else if (next.cancelRequested && jobActive(next)) say(`Asked the worker to stop job #${j.id}.`);
      else say(`Cancellation unconfirmed. Job #${j.id} is ${next.state}.`, 'warn');
      paint();
    } catch (err) {
      say(`Cancellation unconfirmed for job #${j.id}. ${err.message}`, 'crit');
    }
    reload();
  }

  return {
    el,
    route(r) {
      const prev = route;
      route = r;
      if (r.job !== prev.job) shownJob = null;
      if (data.at || data.options === null || data.error) paint();
      else live.paint();
    },
    update() {
      live.paint();
      if (model && body.contains(routeMap) && !el.hidden) paintWorker();
    },
    jobs() {
      paint();
      openBatch?.();
    },
    tick: () => live.paint(),
    destroy() {
      resize.disconnect();
      cancelAnimationFrame(frame);
    },
  };
}

// Keep retries stable across view changes within this signed-in session.
const pending = new Map();
export const forget = () => pending.clear();

export async function submitRun(api, request) {
  const signature = JSON.stringify(request);
  const idempotencyKey = pending.get(signature) ?? newKey();
  pending.set(signature, idempotencyKey);
  const { repo, recipes, worker } = request;
  const batch = recipes.length > 1;
  const result = batch
    ? await api.submitBatch({ repo, recipes, worker, idempotencyKey })
    : await api.submitJob({ repo, recipe: recipes[0], worker, idempotencyKey });
  const run = batch ? result : result.job;
  if (run.id === null || (batch && (run.parts.length !== recipes.length || run.parts.some((p) => p.id === null)))) {
    throw new Error('Submission status unavailable.');
  }
  if (!unconfirmed(run) && pending.get(signature) === idempotencyKey) pending.delete(signature);
  return result;
}

function submitForm(ctx, onChange, onSubmitted) {
  const repo = h('select', { name: 'repo', required: true });
  const recipe = h('select', { name: 'recipe', required: true });
  const choices = h('div', { class: 'jv-choices', role: 'group', 'aria-label': 'Recipes on one snapshot' });
  const worker = h('select', { name: 'worker' });
  const placement = h('label', {}, 'Worker', worker);
  const action = h('span');
  const button = h('button', { type: 'submit', class: 'jv-primary' }, glyph('play', 15), action);
  const msg = h('p', { class: 'jv-msg', role: 'status' });
  const note = h('p', { class: 'jv-note' });
  const el = h('form', { class: 'jv-form', onsubmit: submit },
    h('label', {}, 'Repository', repo), h('label', {}, 'Recipe', recipe), choices, placement, button, msg, note);
  let opts = { repos: [] };
  let optsKey = '';
  let legacyWorker = '';
  let busy = false;
  let stale = false;
  // Recipe names are tokens. The slash distinguishes the batch option.
  const batch = () => recipe.value === '/batch';
  const selection = () => ({
    repo: repo.value,
    recipes: batch() ? [...choices.querySelectorAll('input:checked')].map((x) => x.value) : recipe.value ? [recipe.value] : [],
    worker: worker.value,
  });

  function fillRecipes() {
    const r = opts.repos.find((x) => x.name === repo.value);
    const names = batchChoices(r, opts.batchRecipes);
    const prev = recipe.value;
    const selected = selection().recipes;
    replace(recipe,
      names.length >= 2 ? h('option', { value: '/batch' }, names.length === 2 ? names.join(' + ') : 'Multiple recipes…') : null,
      r?.recipes.map((n) => h('option', { value: n, selected: n === prev }, n)));
    replace(choices, names.map((name, i) =>
      h('label', {}, h('input', { type: 'checkbox', value: name, checked: names.length === 2 || (prev === '/batch' ? selected.includes(name) : i < 2) }), name)));
  }

  function paint() {
    const { recipes, worker: pinned } = selection();
    const pool = opts.workers;
    placement.hidden = !pool;
    choices.hidden = !batch() || choices.childElementCount <= 2;
    for (const box of choices.querySelectorAll('input')) box.disabled = busy || (!box.checked && recipes.length >= 8);
    if (pool) {
      const machines = pool.map((w) => {
        const issue = placementIssue(pool, repo.value, recipes, w.id);
        return h('option', { value: w.id, disabled: !!issue }, issue ? `${w.id} · ${issue}` : w.id);
      });
      if (pinned && !pool.some((w) => w.id === pinned)) machines.push(h('option', { value: pinned, disabled: true }, `${pinned} · unavailable`));
      replace(worker, h('option', { value: '' }, 'Automatic'), machines);
      worker.value = pinned;
    } else replace(worker);
    const issue = !repo.value ? 'No repository is offered for web runs on this server.'
      : batch() && (recipes.length < 2 || recipes.length > 8) ? 'Choose 2–8 recipes.'
      : pool && stale ? 'Refresh jobs to check worker availability.'
      : placementIssue(pool, repo.value, recipes, pinned);
    button.disabled = busy || !recipes.length || !!issue;
    repo.disabled = recipe.disabled = worker.disabled = busy || !repo.value;
    action.textContent = batch() ? recipes.length < 2 ? 'Queue batch' : `Queue ${recipes.length} jobs` : 'Queue job';
    note.classList.toggle('warn', Boolean(issue));
    if (issue) note.textContent = issue;
    else if (pool) note.textContent = batch()
      ? `One snapshot of ${repo.value}. ${pinned ? `All jobs run on ${pinned}.` : 'Forge picks a worker for each recipe.'}`
      : pinned ? `Run on ${pinned} from a snapshot of ${repo.value}.` : `Forge picks an eligible worker for ${recipe.value}.`;
    else replace(note, 'Forge runs ', h('strong', {}, recipe.value), ' on a snapshot of ', h('strong', {}, repo.value), legacyWorker ? [' on ', h('strong', {}, legacyWorker)] : null, '.');
  }

  function changed() {
    msg.textContent = '';
    paint();
    onChange();
  }
  repo.addEventListener('change', () => (fillRecipes(), changed()));
  recipe.addEventListener('change', changed);
  choices.addEventListener('change', changed);
  worker.addEventListener('change', changed);

  async function submit(e) {
    e.preventDefault();
    if (button.disabled) return;
    const request = selection();
    busy = true;
    paint();
    msg.className = 'jv-msg';
    msg.textContent = 'Queueing…';
    let result;
    try {
      result = await submitRun(ctx.api, request);
      const run = result.job ?? result;
      const label = `${result.parts ? 'Batch' : 'Job'} #${run.id}`;
      if (unconfirmed(run)) {
        msg.className = 'jv-msg warn';
        msg.textContent = `${label} · Unconfirmed. Retry to check the same submission.`;
      } else {
        msg.className = ['partial', 'failed'].includes(run.state) ? 'jv-msg crit' : 'jv-msg ok';
        msg.textContent = `${result.duplicate ? 'Already submitted · ' : ''}${label} · ${JOB_STATES[run.state][0]}`;
      }
    } catch (err) {
      msg.className = 'jv-msg crit';
      msg.textContent = err.kind === 'offline' || !err.status || err.status >= 500
        ? 'Submission unconfirmed. Check recent jobs. A retry uses the same key.' : err.message;
      return;
    } finally {
      busy = false;
      paint();
    }
    if (el.isConnected) onSubmitted(result);
  }

  function setRepo(name) {
    if (busy || !opts.repos.some((r) => r.name === name)) return false;
    if (repo.value === name) return true;
    repo.value = name;
    fillRecipes();
    changed();
    return true;
  }

  return {
    el, setRepo, selection,
    pick(name, recipeName) {
      if (!setRepo(name) || ![...recipe.options].some((o) => o.value === recipeName)) return;
      recipe.value = recipeName;
      changed();
      recipe.focus();
    },
    setWorker(name) {
      if (name === legacyWorker) return;
      legacyWorker = name;
      paint();
    },
    setOptions(o, failed) {
      opts = o;
      stale = failed;
      const k = JSON.stringify([o.repos, o.batchRecipes]);
      if (k !== optsKey) {
        optsKey = k;
        const prev = repo.value;
        replace(repo, o.repos.map((r) => h('option', { value: r.name, selected: r.name === prev }, r.name)));
        fillRecipes();
      }
      el.classList.toggle('pool', !!o.workers);
      paint();
    },
  };
}
