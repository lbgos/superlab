// Pure models and geometry for the Jobs view: the Workloads map (guest groups
// stranded to the hosts they run on) and the Forge route map (repository →
// approved recipe → trusted worker). No DOM; colors live in jobs.css.

import { fullestPool, jobActive } from './api.js';
import { guestState, isLaptop, nestedHosts, displayName, hostStateText } from './visuals.js';

// ---- routes ----------------------------------------------------------------

const STATES = new Set(['run', 'stop', 'stale']);

/**
 * `#/jobs` is Workloads; `view=queue`, `repo` or `job` select Forge.
 * Workloads pins: `group` (workload id), `host` (fleet host id), `state`.
 */
export function jobsRoute(q) {
  const get = (k) => q?.get(k)?.trim() ?? '';
  const job = /^\d{1,15}$/.test(get('job')) ? Number(get('job')) : null;
  const repo = get('repo');
  return {
    panel: get('view') === 'queue' || repo || job !== null ? 'forge' : 'map',
    repo,
    job,
    group: get('group').toLowerCase(),
    host: get('host'),
    state: STATES.has(get('state')) ? get('state') : 'all',
  };
}

/** Hash params for a Workloads view; empty pins and the default state drop out. */
export function mapParams({ group, host, state }) {
  const p = {};
  if (group) p.group = group;
  if (host) p.host = host;
  if (state && state !== 'all') p.state = state;
  return p;
}

// ---- workload classes -------------------------------------------------------

/**
 * Workload classes, first match wins. Keys of three letters or fewer match a
 * whole name token (trailing digits ignored); longer keys match the start of a
 * token or of the name with separators removed. Exact groups only match whole
 * tokens, including numbered instances.
 */
export const WORKLOADS = [
  { id: 'media', name: 'Media', keys: ['plex', 'jellyfin', 'emby', 'sonarr', 'radarr', 'lidarr', 'readarr', 'prowlarr', 'bazarr', 'jackett', 'overseerr', 'jellyseerr', 'tautulli', 'qbit', 'transmission', 'deluge', 'sabnzbd', 'nzbget', 'torrent', 'immich', 'photoprism', 'navidrome', 'audiobookshelf', 'tdarr', 'media', 'music', 'video', 'photo', 'kavita', 'komga', 'calibre', 'arr'] },
  { id: 'home', name: 'Home', keys: ['homeassistant', 'hass', 'ha', 'homebridge', 'zigbee', 'z2m', 'mqtt', 'mosquitto', 'frigate', 'nvr', 'camera', 'cam', 'esphome', 'nodered', 'scrypted', 'iot', 'home', 'wyoming', 'voice'] },
  { id: 'net', name: 'Network', keys: ['dns', 'pihole', 'adguard', 'unbound', 'bind', 'proxy', 'nginx', 'traefik', 'caddy', 'haproxy', 'vpn', 'wireguard', 'wg', 'tailscale', 'headscale', 'netbird', 'gateway', 'gw', 'router', 'opnsense', 'pfsense', 'firewall', 'fw', 'cloudflared', 'tunnel', 'dhcp', 'ingress', 'lb'] },
  { id: 'stor', name: 'Storage', keys: ['nas', 'truenas', 'omv', 'samba', 'smb', 'nfs', 'backup', 'pbs', 'restic', 'borg', 'minio', 'syncthing', 'nextcloud', 'seafile', 'storage', 'files', 'ceph', 'zfs'] },
  { id: 'obs', name: 'Observability', keys: ['grafana', 'prometheus', 'loki', 'influx', 'telegraf', 'uptime', 'kuma', 'netdata', 'zabbix', 'monitor', 'alert', 'graylog', 'elastic', 'kibana', 'log', 'logs', 'metrics', 'victoria', 'gotify', 'ntfy', 'status'] },
  { id: 'data', name: 'Data', keys: ['postgres', 'pg', 'mysql', 'mariadb', 'redis', 'valkey', 'mongo', 'db', 'sql', 'clickhouse', 'rabbitmq', 'kafka', 'nats', 'etcd', 'qdrant', 'database'] },
  { id: 'agents', name: 'Agents', keys: ['agent', 'agents', 'claude', 'codex', 'bot', 'bots', 'orchestr', 'notes', 'mcp'] },
  { id: 'build', name: 'Build', keys: ['ci', 'runner', 'build', 'builder', 'gitea', 'gitlab', 'forgejo', 'git', 'jenkins', 'drone', 'woodpecker', 'registry', 'cache', 'dev', 'devbox', 'forge', 'artifact'] },
  { id: 'comp', name: 'Compute', keys: ['gpu', 'cuda', 'ollama', 'vllm', 'llama', 'llm', 'model', 'inference', 'comfy', 'stable', 'sd', 'train', 'worker', 'compute', 'ml', 'ai', 'jupyter', 'whisper'] },
  { id: 'mail', name: 'Mail', exact: true, keys: ['mail', 'mailer', 'smtp', 'imap', 'postfix', 'dovecot', 'mailcow'] },
  { id: 'docs', name: 'Docs', exact: true, keys: ['docs', 'wiki', 'mkdocs', 'bookstack', 'dokuwiki'] },
];
export const OTHER = { id: 'other', name: 'Unclassified', keys: [] };

/** Workload class id for one guest; OTHER when nothing in its name matches. */
export function classifyGuest(guest) {
  const name = String(guest?.name ?? '').toLowerCase();
  const compact = name.replace(/[^a-z0-9]/g, '');
  const tokens = name.split(/[^a-z0-9]+/).filter(Boolean).flatMap((t) => [t, t.replace(/\d+$/, '')]);
  const hit = (k, exact) => (exact || k.length <= 3 ? tokens.includes(k) : compact.startsWith(k) || tokens.some((t) => t.startsWith(k)));
  return WORKLOADS.find((w) => w.keys.some((k) => hit(k, w.exact)))?.id ?? OTHER.id;
}

const byName = (a, b) => a.name.localeCompare(b.name, undefined, { numeric: true });

/** Guest counts by state: n, run, stop and stale (last known only). */
function tally(gs) {
  const c = (s) => gs.filter((g) => g.state === s).length;
  return { n: gs.length, run: c('run'), stop: c('stop'), stale: c('stale') };
}


// ---- workers ---------------------------------------------------------------

/**
 * Where the Forge worker named by `/api/jobs/options` runs. It is a fleet host
 * id, a guest name, or `ct<vmid>`/`vm<vmid>`.
 * @returns {{id: string, host: string, guest: object|null, monitored: object|null}|null}
 *   `host`: the top-level fleet host it runs on ('' when unknown).
 */
export function findWorker(status, worker) {
  if (!worker) return null;
  const w = worker.toLowerCase();
  const hosts = status?.hosts ?? [];
  const guests = (status?.guests ?? []).filter((g) => !g.template);
  const monitored = hosts.find((x) => x.id.toLowerCase() === w) ?? null;
  if (monitored) {
    const guest = nestedHosts(hosts, guests).get(monitored.id) ?? null;
    return { id: monitored.id, host: guest ? guest.host : monitored.id, guest, monitored };
  }
  const m = /^(ct|lxc|vm)-?(\d+)$/.exec(w);
  const found = guests.filter((g) => (m ? g.vmid === Number(m[2]) && g.kind === (m[1] === 'vm' ? 'vm' : 'ct') : g.name.toLowerCase() === w));
  if (found.length === 1) return { id: worker, host: found[0].host, guest: found[0], monitored: null };
  return { id: worker, host: '', guest: null, monitored: null };
}

/** Fleet deep link for a worker, or '' when Fleet does not know it. */
export function workerHref(at) {
  if (at?.guest) return `#/fleet?host=${encodeURIComponent(at.guest.host)}&guest=${encodeURIComponent(at.guest.id)}`;
  if (at?.monitored) return `#/fleet?host=${encodeURIComponent(at.monitored.id)}`;
  return '';
}

// ---- workload model ---------------------------------------------------------

/**
 * Real guests by workload class, with the hosts they run on in Fleet order:
 * Proxmox hosts first, then by id. Hosts that are themselves a Proxmox guest
 * appear as that guest. Readings count only for hosts whose report is fresh;
 * guests of a stale or offline host are 'stale' (last known state).
 * @param {{hosts: object[], guests: object[], storage?: object[]}} status normalized /api/status
 * @param {{worker?: string}} opts Forge worker from /api/jobs/options
 */
export function workloadModel(status, { worker = '' } = {}) {
  const all = status?.hosts ?? [];
  const byId = new Map(all.map((x) => [x.id, x]));
  const nested = nestedHosts(all, status?.guests ?? []);
  const guests = (status?.guests ?? [])
    .filter((g) => !g.template)
    .map((g) => ({ ...g, state: guestState(g, byId.get(g.host)) }))
    .sort(byName);
  const at = findWorker(status, worker);

  const kindRank = (x) => (x.kind === 'proxmox' ? 0 : 1);
  const top = all.filter((x) => !nested.has(x.id)).sort((a, b) => kindRank(a) - kindRank(b) || a.id.localeCompare(b.id));
  const orphans = [...new Set(guests.map((g) => g.host))].filter((id) => !byId.has(id)).sort().map((id) => ({ id, kind: '', state: 'unknown' }));

  const hosts = [...top, ...orphans].map((x, i) => {
    const mine = guests.filter((g) => g.host === x.id);
    const up = x.state === 'up';
    const worst = up ? fullestPool(status.storage, x.id) : null;
    const isWorker = Boolean(at?.host) && at.host === x.id;
    return {
      id: x.id,
      name: displayName(x.id),
      kind: x.kind ?? '',
      state: x.state ?? 'unknown',
      okAt: x.okAt ?? null,
      error: x.error ?? '',
      status: hostStateText({ state: x.state ?? 'unknown', okAt: x.okAt ?? null }),
      // Same palette slot as Fleet: offline and never-seen hosts go grey.
      hue: x.state === 'down' || x.state === 'unknown' || !byId.has(x.id) ? 'off' : String(i % 6),
      art: isLaptop(x.id, x.kind) ? 3 : i % 3,
      cores: x.cpu?.cores ?? null,
      cpu: up && Number.isFinite(x.cpu?.busy) ? x.cpu.busy : null,
      memUsed: up && Number.isFinite(x.mem?.used) ? x.mem.used : null,
      memTotal: up && x.mem?.total > 0 ? x.mem.total : null,
      mem: up && x.mem?.total > 0 && Number.isFinite(x.mem.used) ? x.mem.used / x.mem.total : null,
      load: up && Number.isFinite(x.load?.one) ? x.load.one : null,
      disk: worst ? worst.fraction : null,
      diskPool: worst ? worst.name : '',
      laptop: isLaptop(x.id, x.kind),
      worker: isWorker,
      workerName: isWorker ? (at.guest?.name ?? '') : '',
      guests: mine,
      ...tally(mine),
    };
  });

  const order = hosts.map((x) => x.id);
  const classes = new Map();
  for (const g of guests) {
    const id = classifyGuest(g);
    if (!classes.has(id)) classes.set(id, []);
    classes.get(id).push(g);
  }
  const workloads = [...WORKLOADS, OTHER]
    .map((w, seed) => ({ w, seed }))
    .filter(({ w }) => classes.has(w.id))
    .map(({ w, seed }) => {
      const gs = classes.get(w.id);
      const to = order
        .map((host) => {
          const on = gs.filter((g) => g.host === host);
          return { host, guests: on, ...tally(on) };
        })
        .filter((t) => t.n);
      const sample = groupSample(w.id, gs);
      return { id: w.id, name: w.name, seed, sample, guests: gs, to, ...tally(gs) };
    });

  // Aliases so a pin by a nested host id or any case lands on its map host.
  const alias = new Map(hosts.map((x) => [x.id.toLowerCase(), x.id]));
  for (const [id, g] of nested) alias.set(id.toLowerCase(), g.host);

  const t = tally(guests);
  return { workloads, hosts, alias, worker: at, totals: totals(hosts), total: t.n, running: t.run, stopped: t.stop, stale: t.stale };
}

function groupSample(id, guests) {
  if (id === OTHER.id && guests.length > 2) {
    const cts = guests.filter((g) => g.kind === 'ct').length;
    const vms = guests.filter((g) => g.kind === 'vm').length;
    if (cts + vms === guests.length) {
      return [[cts, 'CT'], [vms, 'VM']].filter(([n]) => n).map(([n, label]) => `${n} ${label}${n === 1 ? '' : 's'}`).join(' · ');
    }
  }
  return guests.slice(0, 2).map((g) => g.name).join(', ') + (guests.length > 2 ? ` +${guests.length - 2}` : '');
}

/** Band totals over the map's hosts; only fresh hosts contribute readings. */
function totals(hosts) {
  const up = hosts.filter((x) => x.state === 'up');
  const weighted = up.filter((x) => x.cpu !== null && x.cores);
  const sum = (xs, f) => xs.reduce((a, x) => a + f(x), 0);
  const mem = up.filter((x) => x.memUsed !== null && x.memTotal !== null);
  const loads = up.filter((x) => x.load !== null);
  const worst = up.filter((x) => x.disk !== null).sort((a, b) => b.disk - a.disk)[0];
  return {
    online: up.length,
    stale: hosts.filter((x) => x.state === 'stale').length,
    offline: hosts.filter((x) => x.state !== 'up' && x.state !== 'stale').length,
    cores: sum(up, (x) => x.cores ?? 0),
    cpu: weighted.length ? sum(weighted, (x) => x.cpu * x.cores) / sum(weighted, (x) => x.cores) : null,
    load: loads.length ? sum(loads, (x) => x.load) : null,
    memUsed: mem.length ? sum(mem, (x) => x.memUsed) : null,
    memTotal: mem.length ? sum(mem, (x) => x.memTotal) : null,
    disk: worst ? { fraction: worst.disk, pool: worst.diskPool, host: worst.id, name: worst.name } : null,
  };
}

/** Pins from the route that exist in the model: a workload id and a map host id. */
export function pinOf(model, route) {
  const group = model.workloads.find((w) => w.id === route.group)?.id ?? null;
  const host = route.host ? (model.alias.get(route.host.toLowerCase()) ?? null) : null;
  return { group, host };
}

/** "86.4 of 125 GiB": both in the unit of the total. */
export function ofBytes(used, total) {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
  let k = 0;
  while (total / 1024 ** k >= 1024 && k < units.length - 1) k++;
  const f = (n) => (n >= 100 || k === 0 ? String(Math.round(n)) : n.toFixed(1));
  return `${f(used / 1024 ** k)} of ${f(total / 1024 ** k)} ${units[k]}`;
}

// ---- geometry ----------------------------------------------------------------

const PI = Math.PI;

/**
 * One bundle of `count` hairlines from (x0, y0) to (x1, y1), twisting once as
 * it travels. `at(t, i)` gives strand i at t ∈ [0, 1].
 */
export function bundle(x0, y0, x1, y1, count, { spread = 13, phase = 0.12, steps = 40 } = {}) {
  const D = x1 - x0;
  const d = y1 - y0;
  const at = (t, i) => {
    const f = i / (count - 1 || 1) - 0.5;
    const env = Math.sin(t * PI) ** 0.67;
    const y = y0 + d * (3 - 2 * t) * t * t + spread * env * Math.sin(2 * PI * (t + phase)) * f + Math.sin((t * 2 + phase) * PI) * env * 0.54;
    return [x0 + D * t, y];
  };
  const path = (i) => {
    let p = '';
    for (let j = 0; j <= steps; j++) {
      const [x, y] = at(j / steps, i);
      p += `${j ? 'L' : 'M'}${x.toFixed(1)} ${y.toFixed(1)}`;
    }
    return p;
  };
  return { strands: Array.from({ length: count }, (_, i) => path(i)), center: path((count - 1) / 2), at };
}

/**
 * Workload → host links for measured rows and cards (wire pixels). Each link
 * carries one bundle per guest state the filter shows: running (solid, thicker
 * with more guests), stopped (dashed) and stale (dotted, last known).
 * @param {{rows: Record<string, {cy: number, h: number}>, cards: Record<string, {cy: number, h: number}>, mode?: string}} geo
 */
export function mapLinks(model, { rows, cards, mode = 'all' }) {
  const slots = new Map();
  for (const m of model.hosts) if (cards[m.id]) slots.set(m.id, { idx: 0, n: model.workloads.filter((w) => w.to.some((t) => t.host === m.id)).length });
  const shows = (k) => mode === 'all' || mode === k;
  const out = [];
  model.workloads.forEach((w, wi) => {
    const row = rows[w.id];
    if (!row) return;
    const targets = w.to.filter((t) => slots.has(t.host));
    const rowGap = Math.min(11, (row.h * 0.7) / Math.max(1, targets.length - 1));
    targets.forEach((t, k) => {
      const card = cards[t.host];
      const slot = slots.get(t.host);
      const cardGap = Math.min(21, (card.h * 0.66) / Math.max(1, slot.n - 1));
      const y0 = row.cy + (k - (targets.length - 1) / 2) * rowGap;
      const y1 = card.cy + (slot.idx++ - (slot.n - 1) / 2) * cardGap;
      const strands = [];
      let dy = 0;
      if (t.run && shows('run')) {
        strands.push({ kind: 'run', dy, count: Math.min(14, 3 + 3 * t.run), spread: Math.min(30, 9 + 3.4 * t.run), phase: 0.1 + 0.07 * (wi % 4), marker: 0.28 + (((wi + 1) * 0.19) % 0.52) });
        dy += 4;
      }
      if (t.stop && shows('stop')) {
        strands.push({ kind: 'stop', dy, count: Math.min(10, 2 * t.stop), spread: Math.min(20, 6 + 1.8 * t.stop), phase: 0.38, marker: null });
        dy += 4;
      }
      if (t.stale && shows('stale')) strands.push({ kind: 'stale', dy, count: Math.min(10, 2 * t.stale), spread: Math.min(20, 6 + 1.8 * t.stale), phase: 0.62, marker: null });
      out.push({ w: w.id, m: t.host, y0, y1, n: t.n, run: t.run, stop: t.stop, stale: t.stale, strands });
    });
  });
  return out;
}

// ---- forge ------------------------------------------------------------------

/** An accepted reservation is distinct from a worker's receipt. */
export function unconfirmed(run) {
  return Boolean(run.dispatchError) || run.state === 'unknown' || (Array.isArray(run.parts) && (run.parts.length < 2 || run.parts.some(unconfirmed)));
}

export function batchChoices(repo, allowed = []) {
  return [...new Set(allowed)].filter((name) => repo?.recipes.includes(name));
}

/** An explicit worker must run every part. Automatic placement can split them. */
export function placementIssue(workers, repo, recipes, worker = '') {
  if (!workers) return '';
  const machine = workers.find((w) => w.id === worker);
  if (worker && !machine) return `${worker} is unavailable`;
  if (machine && !machine.online) return 'Offline';
  const capability = (w, name) => w.recipes.find((r) => r.repo === repo && r.recipe === name);
  for (const name of recipes) {
    if (machine) {
      const route = capability(machine, name);
      if (!route?.eligible) return `${name} · ${route?.reason || 'Unsupported'}`;
    } else if (!workers.some((w) => w.online && capability(w, name)?.eligible)) {
      return `No available worker for ${name}`;
    }
  }
  return '';
}

/** "2 running · 1 queued", or "" when idle. */
export function activity({ running, queued }) {
  return [running && `${running} running`, queued && `${queued} queued`].filter(Boolean).join(' · ');
}

/** Recipe row label: "1 run · 2 queued" when both, else as activity(). */
export const recipeLoad = (c) => (c.running && c.queued ? `${c.running} run · ${c.queued} queued` : activity(c));

const sum = (xs, k) => xs.reduce((n, x) => n + x[k], 0);

/**
 * Repositories and recipes the server offers for web runs, plus any route that
 * has active jobs without being offered (submitted elsewhere). Jobs split into
 * active (queued, running) and finished, newest first as listed.
 * @param {{repo: string, recipe: string, state: string}[]} jobs
 * @param {{repos: {name: string, recipes: string[]}[]}|null|undefined} options
 */
export function forgeModel(jobs, options) {
  const repos = new Map();
  const ensure = (repo, recipe, offered) => {
    if (!repos.has(repo)) repos.set(repo, { name: repo, offered, recipes: new Map() });
    const r = repos.get(repo);
    if (!r.recipes.has(recipe)) r.recipes.set(recipe, { name: recipe, offered, running: 0, queued: 0 });
    return r.recipes.get(recipe);
  };
  for (const r of options?.repos ?? []) for (const recipe of r.recipes) ensure(r.name, recipe, true);
  for (const j of jobs) if (jobActive(j) && !unconfirmed(j)) ensure(j.repo, j.recipe, false)[j.state]++;
  const list = [...repos.values()]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((r, i) => {
      const recipes = [...r.recipes.values()];
      return { name: r.name, offered: r.offered, hue: i % 8, recipes, running: sum(recipes, 'running'), queued: sum(recipes, 'queued') };
    });
  return {
    repos: list,
    approved: list.reduce((n, r) => n + r.recipes.filter((c) => c.offered).length, 0),
    running: sum(list, 'running'),
    queued: sum(list, 'queued'),
    active: jobs.filter(jobActive),
    finished: jobs.filter((j) => !jobActive(j)),
  };
}

/** Repo and recipe names are [A-Za-z0-9._-] tokens, so '/' cannot collide. */
export const routeKey = (repo, recipe) => `${repo}/${recipe}`;

/**
 * Repo → recipe → worker segments for measured centres. Idle routes draw one
 * faint strand; queued ones a dashed bundle; running ones a full bundle.
 * @param {{repos: Record<string, number>, recipes: Record<string, number>, worker: number, filter?: string, machine?: object}} geo
 */
export function routeLinks(forge, { repos, recipes, worker, filter = '', machine }) {
  let all = forge.repos.flatMap((r, i) => r.recipes.map((c) => ({ r, c, i })));
  if (machine) {
    const active = forge.active.filter((j) => j.worker === machine.id && !unconfirmed(j));
    all = all.flatMap(({ r, c, i }) => {
      const jobs = active.filter((j) => j.repo === r.name && j.recipe === c.name);
      if (!jobs.length && placementIssue([machine], r.name, [c.name])) return [];
      const running = jobs.filter((j) => j.state === 'running').length;
      return [{ r, c: { ...c, running, queued: jobs.length - running }, i }];
    });
  }
  const gap = Math.min(8, 64 / Math.max(1, all.length - 1));
  return all.map(({ r, c, i }, idx) => {
    const has = c.running + c.queued;
    return {
      repo: r.name,
      recipe: c.name,
      hue: r.hue,
      a: repos[r.name],
      b: recipes[routeKey(r.name, c.name)],
      d: worker + (idx - (all.length - 1) / 2) * gap,
      has,
      count: has ? (c.running ? 10 : 4) : 1,
      dash: !c.running && has > 0,
      spread: has ? (c.running ? 20 : 13) : 0,
      phase: 0.18 + 0.06 * i,
      low: Boolean(filter && filter !== r.name),
      marker: has ? Math.min(0.8, 0.32 + 0.15 * i) : null,
    };
  });
}
