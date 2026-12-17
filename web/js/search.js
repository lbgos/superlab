// Global search palette. Local hits come from the status the app already
// holds; jobs and recipes load once per open; notes and supplied sources are
// queried per keystroke with debounce and abort. Everything lives in memory
// for one open palette and is dropped on close.

import { h, s, replace, ago, stamp, pct, diskPercent, duration } from './dom.js';
import { workloadModel, unconfirmed } from './flow.js';
import { nestedHosts, hostStateText, alertLabel, displayName, guestState } from './visuals.js';

const NOTE_MIN = 2;
const DEBOUNCE_MS = 140;
const GROUP_LIMIT = 5;
const FILTERED_LIMIT = 60;
const TOTAL_LIMIT = 50;

const PATHS = {
  view: 'M9 5l7 7-7 7',
  alert: 'M11 4q1-1.8 2 0l9 15q.5 1.5-1.5 1.5h-17q-2 0-1.5-1.5zM12 9v5m0 3v.1',
  host: 'M4 4h16v6H4zM4 14h16v6H4zM8 7h.01M8 17h.01M14 7h2m-2 10h2',
  guest: 'M12 3l8 4.5v9L12 21l-8-4.5v-9zM4 7.5l8 4.5 8-4.5M12 12v9',
  workload: 'M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z',
  storage: 'M4 6a8 3 0 1 0 16 0 8 3 0 1 0-16 0v12c0 4 16 4 16 0V6M4 12c0 4 16 4 16 0',
  job: 'M3 7h5m-5 5h5m-5 5h5M13 5l8 7-8 7z',
  repo: 'M6 4v10m0 0a3 3 0 1 0 0 6 3 3 0 0 0 0-6zm12-6a3 3 0 1 0 0-6 3 3 0 0 0 0 6zm0 0c0 5-6 4-12 7',
  agent: 'M5 8h14q2 0 2 2v7q0 2-2 2H5q-2 0-2-2v-7q0-2 2-2zM12 8V4m-1 0h2m-5 8v3m8-3v3',
  session: 'M3 12h4l3-7 4 14 3-7h4',
  backup: 'M3 4v6h6M3 10a9 9 0 1 1 1 7m8-10v6l4 2',
  note: 'M5 3h14v13l-5 5H5zM14 21v-5h5M9 8h6m-6 4h4',
  tab: 'M3 6h18v14H3zM3 10h18M8 6v4',
  bookmark: 'M6 3h12v18l-6-4-6 4z',
  pin: 'M12 17v5M9 10.8a2 2 0 0 1-1.1 1.8l-1.8.9A2 2 0 0 0 5 15.2V17h14v-1.8a2 2 0 0 0-1.1-1.8l-1.8-.9a2 2 0 0 1-1.1-1.8V6h1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4h1z',
  space: 'M12 3l9 5-9 5-9-5zM3 13l9 5 9-5',
  bot: 'M12 2v3M5 5h14a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-7l-5 4v-4H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zM9 10.5v1.5M15 10.5v1.5',
  code: 'M8 7l-5 5 5 5M16 7l5 5-5 5M14 4l-4 16',
  setting: 'M4 6h9m4 0h3M4 12h3m4 0h9M4 18h11m4 0h1M15 4v4M9 10v4M17 16v4',
  search: 'M17.5 10.5a7 7 0 1 1-14 0 7 7 0 1 1 14 0zM16 16l5 5',
  close: 'M5 5l14 14M5 19 19 5',
};

/**
 * Kinds in display order for the empty palette. `alias` are the `alias:`
 * filter prefixes; `boost` nudges ties between kinds.
 */
const KINDS = {
  alert: { label: 'Alerts', alias: ['al', 'alert', 'alerts'], boost: 6 },
  view: { label: 'Go to', alias: ['go', 'view', 'page'], boost: 5, limit: 12 },
  host: { label: 'Hosts', alias: ['h', 'host', 'hosts'], boost: 5 },
  guest: { label: 'Guests', alias: ['g', 'guest', 'guests', 'vm', 'ct', 'lxc'], boost: 5 },
  workload: { label: 'Workloads', alias: ['w', 'workload', 'workloads', 'group'], boost: 3 },
  storage: { label: 'Storage', alias: ['s', 'pool', 'storage'], boost: 2 },
  job: { label: 'Forge jobs', alias: ['j', 'job', 'jobs', 'forge'], boost: 2 },
  repo: { label: 'Recipes', alias: ['r', 'repo', 'recipe', 'recipes'], boost: 2 },
  agent: { label: 'Agent processes', alias: ['a', 'agent', 'agents', 'proc'], boost: 1 },
  session: { label: 'Sessions', alias: ['session', 'sessions', 'beat'], boost: 1 },
  backup: { label: 'Backups', alias: ['b', 'backup', 'backups'], boost: 2 },
  note: { label: 'Notes', alias: ['n', 'note', 'notes'], boost: 2 },
  tab: { label: 'Tabs', alias: ['t', 'tab', 'tabs'], boost: 3 },
  pin: { label: 'Pinned', alias: ['pin', 'pins', 'pinned'], boost: 3 },
  bookmark: { label: 'Bookmarks', alias: ['bm', 'bookmark', 'bookmarks'], boost: 2 },
  space: { label: 'Spaces', alias: ['space', 'spaces'], boost: 2 },
  bot: { label: 'Bots', alias: ['bot', 'bots'], boost: 2 },
  code: { label: 'Code', alias: ['code'], boost: 2 },
  setting: { label: 'Settings', alias: ['set', 'setting', 'settings'], boost: 2 },
};
const ORDER = Object.keys(KINDS);
const kindLabel = (k) => KINDS[k]?.label ?? (k ? k[0].toUpperCase() + k.slice(1) : 'Other');
const kindRank = (k) => (ORDER.includes(k) ? ORDER.indexOf(k) : ORDER.length);

// ---- text ----------------------------------------------------------------

const fold = (v) =>
  String(v ?? '')
    .normalize('NFKD')
    .replace(/[̀-ͯ]/g, '')
    .toLowerCase();
const alnum = (c) => /[a-z0-9]/.test(c);
const digit = (c) => c >= '0' && c <= '9';
/** Start of a word: after a separator, or where letters meet digits ("ct101"). */
const boundary = (t, i) => i === 0 || !alnum(t[i - 1]) || (alnum(t[i]) && digit(t[i]) !== digit(t[i - 1]));

/** In-order letters of `q` in `t`, preferring word starts. Positions and score, or null. */
function fuzzy(q, t) {
  const at = [];
  let from = 0;
  for (const c of q) {
    let i = t.indexOf(c, from);
    if (i < 0) return null;
    for (let j = i; j >= 0 && j < t.length; j = t.indexOf(c, j + 1)) {
      if (boundary(t, j)) {
        if (j - i < 6) i = j;
        break;
      }
    }
    at.push(i);
    from = i + 1;
  }
  let gaps = 0;
  let starts = 0;
  for (let k = 0; k < at.length; k++) {
    if (k) gaps += at[k] - at[k - 1] - 1;
    if (boundary(t, at[k])) starts++;
  }
  const score = 26 + starts * 4 - gaps * 1.5 - at[0] * 0.4;
  return score > 10 ? { at, score: Math.min(score, 40) } : null;
}

function textScore(q, t, loose) {
  if (!t) return 0;
  const i = t.indexOf(q);
  if (i === 0) return t.length === q.length ? 100 : 84;
  if (i > 0) {
    for (let j = i; j !== -1; j = t.indexOf(q, j + 1)) if (boundary(t, j)) return 66;
    return q.length > 1 ? 44 : 0;
  }
  return loose && q.length > 2 ? (fuzzy(q, t)?.score ?? 0) : 0;
}

/**
 * Splits an `alias:` kind prefix off the query. Unknown prefixes stay text,
 * so "hvx1:local" still searches for itself.
 */
export function parseQuery(raw, kinds = ORDER) {
  const text = String(raw ?? '').trim();
  const m = /^([a-z]+):\s*(.*)$/i.exec(text);
  if (m) {
    const word = m[1].toLowerCase();
    const kind = Object.entries(KINDS).find(([k, d]) => d.alias.includes(word) && (kinds.includes(k) || k === word))?.[0] ?? (kinds.includes(word) ? word : null);
    if (kind) return { kind, text: m[2], tokens: tokens(m[2]) };
  }
  return { kind: null, text, tokens: tokens(text) };
}
const tokens = (t) => [...new Set(fold(t).split(/\s+/).filter(Boolean))].slice(0, 8);

// ---- index ---------------------------------------------------------------

/**
 * One searchable row. `route` is [viewId, params] for an in-app deep link;
 * `go` is a supplied callback. `terms` are ids and aliases that match as
 * strongly as the label.
 */
function item(kind, id, f) {
  const it = { key: `${kind}:${id}`, kind, label: '', detail: '', sub: '', tag: '', terms: [], words: '', route: null, go: null, tone: '', boost: 0, suggest: 0, base: 0, ...f };
  it.terms = [...new Set(it.terms.filter((x) => x !== null && x !== undefined && x !== '').map(fold))];
  it.f = { label: fold(it.label), tag: fold(it.tag), detail: fold(it.detail), sub: fold(it.sub), words: fold(it.words) };
  return it;
}

const titleCase = (s) => (s ? s[0].toUpperCase() + s.slice(1) : s);
const HOST_KIND = { proxmox: 'Proxmox', macos: 'macOS' };
const join = (...parts) => parts.filter(Boolean).join(' · ');
const guestTag = (g) => (g.vmid === null ? '' : `${g.kind === 'ct' ? 'CT' : g.kind === 'vm' ? 'VM' : g.kind.toUpperCase()} ${g.vmid}`);

/**
 * Searchable rows from the normalized status, jobs, recipes, views and
 * supplied extras. Duplicates collapse: a host that is also a guest appears
 * once as the guest, shared pools once, processes once per name.
 */
export function buildIndex({ status = null, views = [], extras = [], jobs = null, options = null, now = Date.now() } = {}) {
  const out = new Map();
  const add = (it) => {
    if (!out.has(it.key)) out.set(it.key, it);
  };

  for (const v of views) {
    if (!v?.id || !v.label) continue;
    add(item('view', v.id, { label: v.label, detail: v.detail ?? '', terms: [v.id, ...(v.terms ?? [])], route: v.go ? null : [v.id, v.params ?? {}], go: v.go ?? null, suggest: 1 }));
  }

  if (status) {
    const nested = nestedHosts(status.hosts, status.guests);
    const alias = new Map([...nested].map(([hostId, g]) => [g.id, hostId]));
    const hostById = new Map(status.hosts.map((x) => [x.id, x]));

    for (const x of status.hosts) {
      if (nested.has(x.id)) continue;
      const live = x.guests.filter((g) => !g.template);
      const run = live.filter((g) => guestState(g, x) === 'run').length;
      const stale = live.filter((g) => guestState(g, x) === 'stale').length;
      // Running counts only from fresh reports; a stale host keeps its last known total.
      const guests = !live.length ? '' : stale === live.length ? `${live.length} guest${live.length === 1 ? '' : 's'}` : join(`${run}/${live.length} guests running`, stale ? `${stale} stale` : '');
      const role = HOST_KIND[x.kind] ?? (titleCase(x.kind) || 'Host');
      add(
        item('host', x.id, {
          label: displayName(x.id),
          detail: join(hostStateText(x, now) || role, guests, x.state === 'up' && Number.isFinite(x.cpu?.busy) ? `CPU ${pct(x.cpu.busy)}` : ''),
          terms: [x.id, x.transport],
          words: `${x.kind} ${x.state === 'up' ? 'online' : x.state === 'down' ? 'offline down' : x.state}`,
          route: ['fleet', { host: x.id }],
          tone: x.state === 'down' ? 'crit' : x.state === 'up' ? '' : 'warn',
        }),
      );
    }

    for (const g of status.guests) {
      const host = alias.get(g.id);
      add(
        item('guest', g.id, {
          label: g.name,
          tag: guestTag(g),
          detail: join(displayName(g.host), guestState(g, hostById.get(g.host)) === 'stale' ? 'stale' : g.status, g.template ? 'template' : '', host && host !== g.name ? `host ${host}` : ''),
          terms: [g.id, g.vmid === null ? '' : String(g.vmid), g.vmid === null ? '' : `${g.kind}${g.vmid}`, g.kind === 'ct' && g.vmid !== null ? `lxc${g.vmid}` : '', host],
          words: `${g.kind} ${g.host}`,
          route: ['fleet', { host: g.host, guest: g.id }],
          boost: g.template ? -8 : g.status === 'running' ? 1 : 0,
        }),
      );
    }

    for (const w of workloadModel(status, { worker: options?.worker ?? '' }).workloads) {
      add(
        item('workload', w.id, {
          label: w.name,
          detail: join(`${w.n} guest${w.n === 1 ? '' : 's'}`, w.sub, w.to.length ? `on ${w.to.map((t) => displayName(t.host)).join(', ')}` : ''),
          terms: [w.id],
          route: ['jobs', { group: w.id }],
        }),
      );
    }

    const shared = new Map();
    for (const p of status.storage) {
      if (p.shared) {
        const k = `${p.kind}/${p.name}`;
        if (!shared.has(k)) shared.set(k, []);
        shared.get(k).push(p);
        continue;
      }
      add(storageItem(p.id, p, [p.host]));
    }
    for (const [k, ps] of shared) add(storageItem(`shared/${k}`, ps.find((p) => !p.stale && p.status === 'available') ?? ps[0], ps.map((p) => p.host)));

    const procs = new Map();
    for (const a of status.agents.data ?? []) {
      if (!a.name) continue;
      if (!procs.has(a.name)) procs.set(a.name, []);
      procs.get(a.name).push(a);
    }
    for (const [name, ps] of procs) {
      const pids = ps.map((a) => a.pid).filter((p) => p !== null);
      add(
        item('agent', name, {
          label: name,
          detail: ps.length > 1 ? `${ps.length} processes` : join(ps[0].state, ps[0].age !== null ? `up ${duration(ps[0].age)}` : ''),
          tag: pids.length === 1 ? `pid ${pids[0]}` : '',
          terms: [name, ...pids.map(String)],
          route: ['agents', { proc: name }],
        }),
      );
    }

    for (const b of status.heartbeats) {
      if (!b.id) continue;
      add(
        item('session', `${b.kind}/${b.id}`, {
          label: b.id,
          detail: join(b.kind, b.state, b.model, b.at ? ago(b.at, now) : ''),
          terms: [b.id, b.model],
          words: b.kind,
          route: ['agents', { session: `${b.kind}/${b.id}` }],
        }),
      );
    }

    for (const b of status.backups.hosts) {
      if (!b.host) continue;
      const outside = b.outsideNativeJobs?.length ?? 0;
      add(
        item('backup', `host/${b.host}`, {
          label: `${displayName(b.host)} backups`,
          detail: join(b.failing ? 'failing' : b.lastSuccess ? `last ok ${ago(b.lastSuccess, now)}` : 'no success seen', outside ? `${outside} guest${outside === 1 ? '' : 's'} outside jobs` : '', b.stale ? 'stale' : ''),
          terms: [b.host],
          words: 'vzdump backup',
          route: ['backups', { host: b.host }],
          tone: b.failing ? 'crit' : outside ? 'warn' : '',
        }),
      );
    }
    for (const b of status.backups.heartbeats) {
      if (!b.id) continue;
      add(item('backup', `beat/${b.id}`, { label: b.id, detail: join('backup report', b.state, b.at ? ago(b.at, now) : ''), terms: [b.id], words: `backup ${b.kind}`, route: ['backups', { reporter: b.id }] }));
    }

    for (const a of status.alerts) {
      const l = alertLabel(a);
      const route = alertRoute(a, l.host, hostById);
      add(
        item('alert', `${a.kind}/${a.subject}/${a.message}`, {
          label: l.text,
          detail: a.message,
          terms: [a.subject, l.host],
          words: `${a.kind} ${a.level}`,
          route,
          tone: a.level === 'critical' ? 'crit' : 'warn',
          boost: a.level === 'critical' ? 4 : 0,
          suggest: a.level === 'critical' ? 3 : 2,
        }),
      );
    }
  }

  for (const j of jobs ?? []) {
    if (j.id === null) continue;
    const state = unconfirmed(j) ? 'unconfirmed' : j.state;
    const outcome = state === 'failed' ? j.error || (j.exitCode !== null ? `exit ${j.exitCode}` : '') : '';
    add(
      item('job', j.id, {
        label: `${j.repo} / ${j.recipe}`,
        tag: `#${j.id}`,
        detail: join(j.cancelRequested && (state === 'queued' || state === 'running') ? 'cancelling' : state, outcome, j.updated ? stamp(j.updated) : ''),
        terms: [String(j.id), `#${j.id}`, j.repo, j.recipe, j.snapshot.slice(0, 12)],
        words: `${state} ${j.origin}`,
        route: ['jobs', { view: 'queue', job: String(j.id) }],
        tone: state === 'failed' ? 'crit' : state === 'unconfirmed' ? 'warn' : '',
        suggest: j.state === 'running' || j.state === 'queued' ? 1 : 0,
      }),
    );
  }

  for (const r of options?.repos ?? []) {
    add(item('repo', r.name, { label: r.name, detail: r.recipes.join(' · '), terms: [r.name, ...r.recipes], route: ['jobs', { repo: r.name }] }));
  }

  for (const e of extras) {
    const x = normalizeExtra(e);
    if (x) add(x);
  }
  return [...out.values()];
}

/** Exact row for an alert: the pool, backup host or reporter, or the fleet host. */
function alertRoute(a, host, hostById) {
  if ((a.kind === 'disk' || a.kind === 'storage') && a.subject.includes(':')) return ['storage', { pool: a.subject.replace(':', '/') }];
  if (a.kind === 'disk' || a.kind === 'storage') return ['storage', {}];
  if (a.kind === 'backup') return ['backups', /vzdump|outside native/i.test(a.message) ? { host: a.subject } : { reporter: a.subject }];
  return ['fleet', hostById.has(host) ? { host } : {}];
}

function storageItem(id, p, hosts) {
  const state = p.status === 'unavailable' ? 'unavailable' : p.stale ? 'stale' : p.fraction !== null ? `${diskPercent(p.fraction)}% used` : '';
  return item('storage', id, {
    label: p.name,
    detail: join(p.shared ? `shared on ${hosts.map(displayName).join(', ')}` : displayName(p.host), p.network ? 'Network share' : '', state, p.kind),
    terms: [p.name, `${p.host}/${p.name}`],
    words: p.kind,
    route: ['storage', { pool: p.id }],
    tone: p.status === 'unavailable' ? 'crit' : p.fraction >= 0.9 ? 'warn' : '',
  });
}

/** Supplied `{id, label, detail, kind, go}` rows; optional `terms`, `tag`, `sub`, `suggest`. */
function normalizeExtra(e, base = 0) {
  if (!e || e.id === undefined || e.id === null || !e.label || typeof e.go !== 'function') return null;
  let kind = fold(e.kind || 'link').replace(/[^a-z0-9-]/g, '') || 'link';
  if (!KINDS[kind] && KINDS[kind.replace(/s$/, '')]) kind = kind.replace(/s$/, '');
  return item(kind, e.id, {
    label: String(e.label),
    detail: String(e.detail ?? ''),
    tag: String(e.tag ?? ''),
    sub: String(e.sub ?? ''),
    terms: [String(e.id), ...(Array.isArray(e.terms) ? e.terms.map(String) : [])],
    go: e.go,
    suggest: e.suggest ? 1 : 0,
    tone: e.tone === 'crit' || e.tone === 'warn' ? e.tone : '',
    base,
  });
}

// ---- ranking -------------------------------------------------------------

function tokenScore(t, it) {
  let best = Math.max(textScore(t, it.f.label, true), textScore(t, it.f.tag, true) * 0.95);
  for (const term of it.terms) if (best < 100) best = Math.max(best, textScore(t, term, true) * 0.95);
  if (best < 66) best = Math.max(best, textScore(t, it.f.detail, false) * 0.5, textScore(t, it.f.sub, false) * 0.45, textScore(t, it.f.words, false) * 0.42);
  return best;
}

/** Relevance of one row for the query tokens; 0 means no match. Remote rows keep their server rank. */
export function scoreItem(it, toks) {
  if (!toks.length) return 0;
  let sum = 0;
  for (const t of toks) {
    const s = tokenScore(t, it);
    if (!s && !it.base) return 0;
    sum += s;
  }
  const phrase = toks.join(' ');
  let score = sum / toks.length;
  if (it.f.label === phrase || it.f.tag === phrase) score += 30;
  else if (it.f.label.startsWith(phrase)) score += 10;
  if (it.terms.includes(phrase)) score += 24;
  score = Math.max(score, it.base);
  return score ? score + (KINDS[it.kind]?.boost ?? 1) + it.boost : 0;
}

/**
 * Ranked, grouped rows. With no tokens: suggestions, or every row of the
 * filtered kind. `counts` is per kind before the kind filter, for the chips.
 */
export function rankItems(items, { tokens: toks = [], kind = null, groupLimit = GROUP_LIMIT } = {}) {
  let scored;
  if (toks.length) scored = items.map((it) => ({ it, score: scoreItem(it, toks) })).filter((x) => x.score > 0);
  else scored = items.filter((it) => kind || it.suggest > 0).map((it) => ({ it, score: it.suggest * 10 + it.boost }));
  const counts = {};
  for (const { it } of scored) counts[it.kind] = (counts[it.kind] ?? 0) + 1;
  if (kind) scored = scored.filter((x) => x.it.kind === kind);
  const byLabel = (a, b) => b.score - a.score || a.it.label.localeCompare(b.it.label, undefined, { numeric: true });
  const map = new Map();
  for (const x of scored.sort(byLabel)) {
    if (!map.has(x.it.kind)) map.set(x.it.kind, []);
    map.get(x.it.kind).push(x);
  }
  const groups = [...map].map(([k, xs]) => ({ kind: k, label: kindLabel(k), total: xs.length, top: xs[0].score, rows: xs.map((x) => x.it) }));
  if (toks.length) groups.sort((a, b) => b.top - a.top || kindRank(a.kind) - kindRank(b.kind));
  else groups.sort((a, b) => kindRank(a.kind) - kindRank(b.kind));
  const limit = kind ? FILTERED_LIMIT : groups.length <= 2 ? groupLimit * 2 : groupLimit;
  let left = kind ? FILTERED_LIMIT : TOTAL_LIMIT;
  for (const g of groups) {
    g.rows = g.rows.slice(0, Math.min(kind ? limit : Math.max(limit, KINDS[g.kind]?.limit ?? 0), left));
    left -= g.rows.length;
  }
  return { groups: groups.filter((g) => g.rows.length), counts, total: scored.length };
}

/**
 * Highlight ranges [start, end) in `text` for the tokens: every substring
 * hit (single letters only at word starts), else with `loose` the fuzzy
 * letters. Merged and sorted.
 */
export function matchRanges(text, toks, loose = false) {
  const src = String(text ?? '');
  let folded = '';
  const map = [];
  for (let i = 0; i < src.length; ) {
    const ch = String.fromCodePoint(src.codePointAt(i));
    for (const c of fold(ch)) {
      folded += c;
      map.push(i);
    }
    i += ch.length;
  }
  map.push(src.length);
  const raw = [];
  for (const t of toks) {
    const i = folded.indexOf(t);
    if (i >= 0) {
      for (let j = i; j !== -1; j = folded.indexOf(t, j + t.length)) if (t.length > 1 || boundary(folded, j)) raw.push([j, j + t.length]);
    } else if (loose && t.length > 2) {
      for (const p of fuzzy(t, folded)?.at ?? []) raw.push([p, p + 1]);
    }
  }
  raw.sort((a, b) => a[0] - b[0]);
  const out = [];
  for (const [a, b] of raw) {
    const r = [map[a], map[b] ?? src.length];
    const last = out[out.length - 1];
    if (last && r[0] <= last[1]) last[1] = Math.max(last[1], r[1]);
    else out.push(r);
  }
  return out;
}

// ---- palette -------------------------------------------------------------

let open = null;

/** Closes the palette and drops its query, results and loaded data. Call on logout. */
export function closeSearch() {
  open?.close();
}

/**
 * Opens the palette, or focuses the open one.
 * @param {object} o
 * @param {object} o.state app state; `state.status` is the normalized /api/status
 * @param {object} o.api the app api client
 * @param {(id: string, params?: object) => void} o.navigate
 * @param {{id: string, label: string, params?: object, go?: Function}[]} [o.views]
 * @param {object[] | (() => object[])} [o.extras] `{id, label, detail, kind, go}` rows, read on every keystroke
 * @param {{id: string, label: string, search: (q: string, o: {signal: AbortSignal}) => Promise<object[]>}[]} [o.sources]
 *   async rows in the extras shape, queried like notes
 */
export function openSearch({ state, api, navigate, views = [], extras = [], sources = [] } = {}) {
  if (open) {
    open.focus();
    return open;
  }
  const back = document.activeElement;
  const input = h('input', {
    type: 'text',
    class: 'px-input',
    placeholder: 'Search hosts, guests, jobs, notes…',
    'aria-label': 'Search',
    autocomplete: 'off',
    autocapitalize: 'off',
    spellcheck: 'false',
    enterkeyhint: 'go',
    role: 'combobox',
    'aria-expanded': 'true',
    'aria-controls': 'px-list',
    'aria-autocomplete': 'list',
  });
  const closeBtn = h('button', { type: 'button', class: 'px-close', 'aria-label': 'Close search', title: 'Close (Esc)' }, glyph('close', 18));
  const chips = h('div', { class: 'px-kinds', role: 'group', 'aria-label': 'Filter by kind' });
  const list = h('div', { class: 'px-list', id: 'px-list', role: 'listbox', 'aria-label': 'Results' });
  const note = h('p', { class: 'px-status' });
  const live = h('p', { class: 'px-sr', role: 'status', 'aria-live': 'polite' });
  const dialog = h('dialog', { class: 'palette', 'aria-label': 'Search' }, h('div', { class: 'px-field' }, glyph('search', 18), input, closeBtn), chips, list, note, live);

  const ctl = { jobs: null, options: null, forge: 'loading', forgeError: '' };
  const remote = new Map(); // query → { rows, errors } for this open only
  let lastRemote = null;
  let chip = null;
  let shown = [];
  let activeKey = null;
  let indexed = { items: [] };
  let extraIndex = { items: [] };
  let lastQuery = null;
  let timer = 0;
  let abort = null;
  let pending = '';
  const loadAbort = new AbortController();
  const extraList = () => {
    try {
      return (typeof extras === 'function' ? extras() : extras) ?? [];
    } catch {
      return [];
    }
  };

  /** Status, jobs and recipes rebuild only when they change; extras are cheap and read every time. */
  function index() {
    if (!('status' in indexed) || indexed.status !== state.status || indexed.jobs !== ctl.jobs || indexed.options !== ctl.options) {
      indexed = { status: state.status, jobs: ctl.jobs, options: ctl.options, items: buildIndex({ status: state.status, views, jobs: ctl.jobs, options: ctl.options }) };
    }
    const ex = extraList();
    if (extraIndex.extras !== ex) {
      const own = new Set(indexed.items.map((x) => x.key));
      extraIndex = { extras: ex, items: buildIndex({ extras: ex }).filter((x) => !own.has(x.key)) };
    }
    return extraIndex.items.length ? [...indexed.items, ...extraIndex.items] : indexed.items;
  }
  const setChip = (k) => {
    chip = k;
    lastQuery = null;
    paint();
    input.focus();
  };

  const parse = () => parseQuery(input.value, [...new Set([...ORDER, ...index().map((x) => x.kind)])]);

  /** Remote rows for this query; while it loads, the previous query's rows count only where they match locally. */
  function rowsFor(q) {
    const r = remote.get(q.text.trim());
    if (r) return [...index(), ...r.rows];
    return lastRemote ? [...index(), ...lastRemote.rows.map((x) => ({ ...x, base: 0 }))] : index();
  }

  function paint() {
    if (!open) return;
    if (!api.authenticated && !state.status) return close();
    const q = parse();
    const kind = q.kind ?? chip;
    const fresh = lastQuery !== input.value;
    lastQuery = input.value;
    const { groups, counts, total } = rankItems(rowsFor(q), { tokens: q.tokens, kind });
    shown = groups.flatMap((g) => g.rows);
    if (fresh || !shown.some((x) => x.key === activeKey)) activeKey = shown[0]?.key ?? null;
    paintChips(counts, kind, q.kind !== null);
    replace(list, groups.length ? groups.map((g) => group(g, q.tokens, kind)) : h('p', { class: 'px-empty' }, emptyText(q, kind)));
    list.scrollTop = fresh ? 0 : list.scrollTop;
    syncActive();
    paintStatus(q, kind);
    live.textContent = q.tokens.length || kind ? `${total} result${total === 1 ? '' : 's'}` : '';
  }

  function emptyText(q, kind) {
    if (!q.tokens.length) return kind ? `No ${kindLabel(kind).toLowerCase()}.` : 'Type to search.';
    if (pending) return 'Searching…';
    return `No matches for “${q.text}”${kind ? ` in ${kindLabel(kind).toLowerCase()}` : ''}.`;
  }

  function paintChips(counts, kind, typed) {
    const kinds = Object.keys(counts).sort((a, b) => kindRank(a) - kindRank(b));
    if (kind && !kinds.includes(kind)) kinds.unshift(kind);
    const all = Object.values(counts).reduce((a, b) => a + b, 0);
    const btn = (k, label, n) =>
      h(
        'button',
        { type: 'button', 'aria-pressed': String(kind === k), disabled: typed && kind !== k, onclick: () => setChip(chip === k ? null : k) },
        label,
        n ? h('span', { class: 'n' }, String(n)) : null,
      );
    replace(chips, kinds.length > 1 || kind ? [btn(null, 'All', kind ? 0 : all), kinds.map((k) => btn(k, kindLabel(k), counts[k] ?? 0))] : null);
    chips.hidden = !chips.firstChild;
    const on = kind && chips.querySelector('[aria-pressed="true"]');
    if (on) chips.scrollLeft = on.offsetLeft - chips.offsetLeft - (chips.clientWidth - on.offsetWidth) / 2;
  }

  function group(g, toks, kind) {
    const id = `px-g-${g.kind}`;
    const more = !kind && g.total > g.rows.length ? h('button', { type: 'button', class: 'px-more', tabindex: '-1', onclick: () => setChip(g.kind) }, `All ${g.total}`) : null;
    return h(
      'div',
      { role: 'group', 'aria-labelledby': id, class: 'px-group' },
      h('div', { class: 'px-head' }, h('span', { id }, g.label), more),
      g.rows.map((it) => row(it, toks)),
    );
  }

  function row(it, toks) {
    const id = `px-o-${shown.indexOf(it)}`;
    return h(
      'div',
      {
        role: 'option',
        id,
        class: ['px-opt', it.tone, it.sub && 'two'],
        'data-key': it.key,
        'aria-selected': 'false',
        onmousedown: (e) => e.preventDefault(),
        onclick: () => choose(it),
        onpointermove: () => {
          if (activeKey !== it.key) {
            activeKey = it.key;
            syncActive(false);
          }
        },
      },
      glyph(PATHS[it.kind] ? it.kind : 'view', 17),
      h('span', { class: 'px-label' }, marked(it.label, toks, true)),
      h('span', { class: 'px-detail' }, marked(it.detail, toks)),
      it.tag ? h('span', { class: 'px-tag' }, marked(it.tag, toks, true)) : null,
      it.sub ? h('span', { class: 'px-sub' }, marked(it.sub, toks)) : null,
    );
  }

  function syncActive(scroll = true) {
    let el = null;
    for (const o of list.querySelectorAll('[role=option]')) {
      const on = o.dataset.key === activeKey;
      o.setAttribute('aria-selected', String(on));
      if (on) el = o;
    }
    if (el) input.setAttribute('aria-activedescendant', el.id);
    else input.removeAttribute('aria-activedescendant');
    if (el && scroll) el.scrollIntoView({ block: 'nearest' });
  }

  function paintStatus(q, kind) {
    const parts = [];
    if (!state.status) parts.push(['Fleet status not loaded yet.', 'bad']);
    else if (state.error) parts.push([`Fleet data may be stale: ${state.error.message}`, 'bad']);
    const forgeKind = !kind || kind === 'job' || kind === 'repo';
    if (forgeKind && ctl.forge === 'partial' && (q.tokens.length || kind)) parts.push(['Legacy job history unavailable.', 'bad']);
    if (forgeKind && ctl.forge === 'error' && (q.tokens.length || kind)) parts.push([`Forge jobs unavailable: ${ctl.forgeError}`, 'bad']);
    if ((kind === 'job' || kind === 'repo') && ctl.forge === 'off') parts.push(['Jobs are not configured.', '']);
    if ((kind === 'job' || kind === 'repo') && ctl.forge === 'loading') parts.push(['Loading Forge jobs…', '']);
    const r = remote.get(q.text.trim());
    if (pending && pending === q.text.trim()) parts.push([`Searching ${sources.length ? 'notes and sources' : 'notes'}…`, '']);
    for (const e of r?.errors ?? []) parts.push([e, 'bad']);
    replace(note, parts.map(([t, c], i) => [i ? ' · ' : '', h('span', { class: c || undefined }, t)]));
    note.hidden = !parts.length;
  }

  /** ±1 wraps around; page steps stop at the ends. */
  function move(delta) {
    const n = shown.length;
    if (!n) return;
    const i = Math.max(0, shown.findIndex((x) => x.key === activeKey));
    const next = activeKey === null ? 0 : Math.abs(delta) === 1 ? (i + delta + n) % n : Math.max(0, Math.min(n - 1, i + delta));
    activeKey = shown[next].key;
    syncActive();
  }

  function choose(it) {
    close();
    if (it.go) it.go();
    else if (it.route) navigate(it.route[0], it.route[1]);
  }

  function schedule() {
    clearTimeout(timer);
    abort?.abort();
    abort = null;
    const q = parse().text.trim();
    pending = '';
    if (fold(q).length < NOTE_MIN || remote.has(q)) return;
    pending = q;
    timer = setTimeout(() => fetchRemote(q), DEBOUNCE_MS);
  }

  async function fetchRemote(q) {
    abort = new AbortController();
    const { signal } = abort;
    const errors = [];
    const rows = [];
    const notes = api
      .searchNotes(q, { signal })
      .then((hits) => {
        hits.slice(0, 12).forEach((n, i) =>
          rows.push(item('note', n.path, { label: n.title, detail: n.path, sub: n.snippet, terms: [n.path], route: ['notes', { path: n.path }], base: 48 - i * 2 })),
        );
      })
      .catch((err) => {
        if (err.name === 'AbortError') throw err;
        if (err.kind === 'auth') return close();
        errors.push(`Notes unavailable: ${err.kind === 'offline' ? 'server unreachable' : err.message}`);
      });
    const extra = sources.map((src) =>
      Promise.resolve()
        .then(() => src.search(q, { signal }))
        .then((list) => (list ?? []).slice(0, 12).forEach((e, i) => {
          const x = normalizeExtra(e, 46 - i * 2);
          if (x) rows.push(x);
        }))
        .catch((err) => {
          if (err?.name === 'AbortError') throw err;
          errors.push(`${src.label || src.id} unavailable: ${err?.message ?? 'failed'}`);
        }),
    );
    try {
      await Promise.all([notes, ...extra]);
    } catch (err) {
      if (err?.name === 'AbortError') return;
    }
    if (signal.aborted || !open) return;
    const seen = new Set();
    lastRemote = { rows: rows.filter((x) => !seen.has(x.key) && seen.add(x.key)), errors };
    remote.set(q, lastRemote);
    if (pending === q) pending = '';
    paint();
  }

  async function loadForge() {
    const signal = loadAbort.signal;
    try {
      if (!api.jobOptions || !api.listJobs) throw Object.assign(new Error('not available'), { kind: 'missing' });
      let partial = false;
      const [options, jobs] = await Promise.all([api.jobOptions({ signal }), api.listJobs({ signal, onLegacyUnavailable: (value) => (partial = value) })]);
      if (!open) return;
      ctl.options = options;
      ctl.jobs = jobs ?? [];
      ctl.forge = options === null || jobs === null ? 'off' : partial ? 'partial' : 'ok';
    } catch (err) {
      if (err?.name === 'AbortError' || !open) return;
      if (err.kind === 'auth') return close();
      ctl.forge = err.kind === 'missing' ? 'off' : 'error';
      ctl.forgeError = err.kind === 'offline' ? 'server unreachable' : err.message;
    }
    paint();
  }

  function close() {
    if (dialog.open) dialog.close();
    cleanup();
  }

  function cleanup() {
    if (open !== handle) return;
    open = null;
    clearTimeout(timer);
    clearInterval(watch);
    abort?.abort();
    loadAbort.abort();
    remote.clear();
    lastRemote = null;
    ctl.jobs = ctl.options = null;
    indexed = { items: [] };
    extraIndex = { items: [] };
    shown = [];
    input.value = '';
    dialog.remove();
    if (back instanceof HTMLElement && back.isConnected) back.focus();
  }

  input.addEventListener('input', () => {
    schedule();
    paint();
  });
  dialog.addEventListener('keydown', (e) => {
    e.stopPropagation();
    const k = e.key;
    const ctrl = e.ctrlKey || e.metaKey;
    if (k === 'ArrowDown' || (ctrl && (k === 'n' || k === 'j'))) move(1);
    else if (k === 'ArrowUp' || (ctrl && k === 'p')) move(-1);
    else if (k === 'PageDown') move(8);
    else if (k === 'PageUp') move(-8);
    else if (k === 'Escape' || (ctrl && k.toLowerCase() === 'k')) close();
    else if (k === 'Enter' && e.target === input) {
      const it = shown.find((x) => x.key === activeKey);
      if (it) choose(it);
    } else if (k === 'Backspace' && e.target === input && !input.value && chip) setChip(null);
    else return;
    e.preventDefault();
  });
  closeBtn.addEventListener('click', close);
  dialog.addEventListener('click', (e) => {
    if (e.target === dialog) close();
  });
  dialog.addEventListener('close', cleanup);

  const handle = { close, focus: () => input.focus(), dialog };
  open = handle;
  // Status refreshes while the palette is open; repaint keeps the selection.
  let seenStatus = state.status;
  const watch = setInterval(() => {
    if (state.status !== seenStatus) {
      seenStatus = state.status;
      paint();
    }
  }, 2000);
  document.body.append(dialog);
  dialog.showModal();
  input.focus();
  paint();
  loadForge();
  return handle;
}

function glyph(name, size) {
  return s(
    'svg',
    { 'aria-hidden': 'true', width: size, height: size, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.7, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' },
    s('path', { d: PATHS[name] }),
  );
}

function marked(text, toks, loose = false) {
  if (!text) return '';
  const ranges = toks.length ? matchRanges(text, toks, loose) : [];
  const out = [];
  let at = 0;
  for (const [a, b] of ranges) {
    if (a > at) out.push(text.slice(at, a));
    out.push(h('mark', {}, text.slice(a, b)));
    at = b;
  }
  if (at < text.length) out.push(text.slice(at));
  return out;
}
