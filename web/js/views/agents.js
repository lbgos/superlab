// AI. Usage: CLIProxy traffic from the llmlog table, aggregated on the server and read from
// /api/cliproxy (no request rows). Quotas: provider accounts from /api/quotas. Running: agent
// processes, sessions and GPUs from /api/status.

import { h, s, replace, dot, empty, ago, stamp, bytes, duration } from '../dom.js';
import { icon } from '../visuals.js';
import { statusGate, sourceNote, tag } from './common.js';
import { linkTarget } from '../target.js';

const REFRESH_MS = 30_000;
export const PERIODS = [
  ['24h', '24h'],
  ['7d', '7 days'],
  ['30d', '30 days'],
  ['90d', '90 days'],
];
const METRICS = [
  ['tokens', 'Tokens'],
  ['requests', 'Requests'],
  ['errors', 'Errors'],
];
const UNIT = { tokens: 'tokens', requests: 'requests', errors: 'failed' };
const SHARE_OF = { tokens: 'tokens', requests: 'requests', errors: 'failures' };
const BOARDS = [
  ['model', 'Model'],
  ['provider', 'Provider'],
  ['day', 'Day'],
];
const QUOTA_SORTS = [
  ['attention', 'Needs attention'],
  ['left', 'Least left'],
  ['reset', 'Next reset'],
  ['provider', 'Provider'],
  ['name', 'Name'],
];
// Reads at about 4, 8, 17 and 22 s after a refresh is accepted: the server re-reads the publisher
// at about 3 s and 15 s.
const FOLLOW_UP_MS = [4000, 4000, 9000, 5000];
const PROC_STATE = { R: 'running', S: 'sleeping', D: 'disk wait', T: 'stopped', t: 'traced', Z: 'zombie', I: 'idle' };
const LIVE = /^(ok|running|active|busy|idle|ready|up)$/i;
const STATUS_TEXT = {
  400: 'Bad request', 401: 'Unauthorized', 402: 'Payment required', 403: 'Forbidden', 404: 'Not found', 408: 'Timeout',
  409: 'Conflict', 413: 'Too large', 422: 'Unprocessable', 429: 'Rate limited', 499: 'Client closed', 500: 'Server error',
  502: 'Bad gateway', 503: 'Unavailable', 504: 'Gateway timeout', 529: 'Overloaded',
};
// Chart frame: left gutter for the y labels, bottom band for the x labels.
const GUTTER = 44;
const BAND = 26;

export function mount(root, ctx) {
  let tab = tabOf(ctx.query);
  let period = '7d';
  let metric = 'tokens';
  let board = 'model';
  let selected = null;
  let traffic = null; // cached source from api.cliproxy()
  let trafficState = 'loading'; // loading | ready | missing | failed
  let trafficError = '';
  let loadedAt = 0;
  let abort = null;
  let chart = null; // { p, plot, width, lines, x, probe }
  let quota = null; // last api.quotas() result
  let quotaState = 'loading'; // loading | ready | missing | failed
  let quotaError = '';
  let quotaAt = 0;
  let quotaLoad = null;
  let provider = '';
  let search = '';
  let sort = 'attention';
  let refreshing = null; // the request in flight: { id (null for all), label, total, accepted }
  let pending = new Set(); // account ids whose new reading has not been seen yet
  let order = []; // account ids as last listed; rows hold their place while a refresh runs
  let refreshNote = null; // [tone, text]
  const gone = new AbortController();
  const link = linkTarget(['proc', 'session']);
  link.query(ctx.query);

  const resize = typeof ResizeObserver === 'function' ? new ResizeObserver(() => drawChart()) : null;
  const seg = (label, items, current, pick) => {
    const btns = items.map(([id, text]) =>
      h('button', { type: 'button', 'aria-pressed': String(id === current()), onclick: () => (pick(id), btns.forEach((b, i) => b.setAttribute('aria-pressed', String(items[i][0] === current())))) }, text),
    );
    return h('div', { class: 'switch', role: 'group', 'aria-label': label }, btns);
  };
  const runCount = h('span', { class: 'n' });
  const tabUsage = h('a', { href: '#/agents' }, 'Usage');
  const tabQuota = h('a', { href: '#/agents?tab=quotas' }, 'Quotas');
  const tabRun = h('a', { href: '#/agents?tab=running' }, 'Running', runCount);
  const usageTools = [
    seg('Period', PERIODS, () => period, (k) => ((period = k), paintUsage())),
    seg('Metric', METRICS, () => metric, (k) => ((metric = k), paintUsage())),
  ];
  const runTools = h('div', { class: 'ag-actions' });
  const advice = h('div', { class: 'ag-advice' });
  const usageEl = h('div', { class: 'ag-usage' });
  const runEl = h('div', { class: 'ag-run' });
  const runWrap = h('div', {}, advice, runEl);
  const refreshAll = h('button', { type: 'button', class: 'control q-all', 'aria-label': 'Refresh all quotas', onclick: () => refresh(null) }, icon('Refresh', 15), h('span', {}, 'Refresh all'));
  const quotaHead = h('div', { class: 'q-head' });
  const quotaNote = h('div', { class: 'q-notes' });
  const providerSwitch = h('div', { class: 'switch q-prov', role: 'group', 'aria-label': 'Provider' });
  const searchBox = h('input', { type: 'search', class: 'q-search', placeholder: 'Search accounts', title: 'Search by name, plan or provider', 'aria-label': 'Search quota accounts by name, plan or provider', autocomplete: 'off', spellcheck: 'false', oninput: (e) => ((search = e.target.value), paintQuotaList()) });
  const sortSelect = h('select', { class: 'q-sort', 'aria-label': 'Sort accounts', onchange: (e) => ((sort = e.target.value), (order = []), paintQuotaList()) }, QUOTA_SORTS.map(([k, text]) => h('option', { value: k }, `Sort: ${text}`)));
  const quotaTools = h('div', { class: 'q-tools' }, providerSwitch, h('span', { class: 'gap' }), searchBox, sortSelect);
  const quotaList = h('div', { class: 'q-list' });
  const quotaEl = h('div', { class: 'ag-quota' }, quotaHead, quotaNote, quotaTools, quotaList);
  root.append(
    h(
      'div',
      { class: 'agv' },
      h('div', { class: 'ag-bar' }, h('div', { class: 'switch local', role: 'group', 'aria-label': 'AI' }, tabUsage, tabQuota, tabRun), h('span', { class: 'gap' }), usageTools, runTools, refreshAll),
      usageEl,
      quotaEl,
      runWrap,
    ),
  );
  ctx.api.triageEnabled().then((on) => on && replace(runTools, triageButton(ctx.api, advice)), () => {});
  showTab();
  paintUsage();
  paintQuotas();
  load(true);

  function showTab() {
    for (const [el, id] of [[tabUsage, 'usage'], [tabQuota, 'quotas'], [tabRun, 'running']]) {
      if (id === tab) el.setAttribute('aria-current', 'page');
      else el.removeAttribute('aria-current');
    }
    for (const el of usageTools) el.hidden = tab !== 'usage';
    runTools.hidden = tab !== 'running';
    refreshAll.hidden = tab !== 'quotas';
    usageEl.hidden = tab !== 'usage';
    quotaEl.hidden = tab !== 'quotas';
    runWrap.hidden = tab !== 'running';
    if (tab === 'quotas') loadQuotas();
  }

  async function load(force = false) {
    if (abort || (!force && Date.now() - loadedAt < REFRESH_MS)) return;
    abort = new AbortController();
    const signal = abort.signal;
    try {
      const got = await ctx.api.cliproxy({ signal });
      traffic = got;
      trafficState = got === null ? 'missing' : 'ready';
    } catch (err) {
      if (signal.aborted) return;
      trafficState = 'failed';
      trafficError = err.kind === 'offline' ? 'server unreachable' : err.message;
    } finally {
      if (abort?.signal === signal) abort = null;
    }
    loadedAt = Date.now();
    paintUsage();
  }

  function update(st) {
    const st0 = st.status;
    runCount.textContent = st0 ? String((st0.agents.data?.length ?? 0) + st0.heartbeats.length) : '';
    paintRunning(st);
    if (st0) load();
    if (st0 && tab === 'quotas') loadQuotas();
  }

  // ---- usage

  function paintUsage() {
    chart = null;
    resize?.disconnect();
    if (trafficState === 'loading') return replace(usageEl, empty('Loading CLIProxy traffic…'));
    if (trafficState === 'missing') return replace(usageEl, h('p', { class: 'ag-note' }, 'CLIProxy traffic needs the usage source (usage or usage_ssh in the status config).'));
    if (trafficState === 'failed' && !traffic) return replace(usageEl, h('p', { class: 'ag-note crit' }, `CLIProxy traffic unavailable: ${trafficError}.`));
    const note = trafficNote(traffic, trafficState === 'failed' ? trafficError : '');
    const p = traffic.data?.periods.find((x) => x.key === period);
    if (!p) return replace(usageEl, note ?? h('p', { class: 'ag-note' }, 'Collecting CLIProxy traffic…'));
    if (selected && !p.series.some((x) => x.model === selected)) selected = null;
    const group = selected ? p.topModels.find((g) => g.name === selected) ?? null : null;
    replace(
      usageEl,
      note,
      h('div', { class: 'ag-hero' }, h('div', {}, headline(p, group), rankList(p)), trend(p)),
      metric === 'tokens' ? tokenTotals(group ?? p, !group) : requestTotals(group ?? p, !group),
      metric === 'tokens' ? tokenMix((group ?? p).tokens) : outcomeMix(group ?? p),
      h('div', { class: 'ag-tools' }, h('h2', {}, 'Breakdown', selected && board === 'day' ? h('small', {}, selected) : null), seg('Breakdown', BOARDS, () => board, (k) => ((board = k), paintUsage()))),
      board === 'day' ? dayTable(p) : groupTable(p, board),
    );
    drawChart();
    if (chart) resize?.observe(chart.plot);
  }

  function headline(p, g) {
    const x = g ?? p;
    const rate = x.requests ? x.failures / x.requests : null;
    const failed = h('span', { class: rate >= 0.01 ? 'warn' : '' }, `${pctText(rate)} failed`);
    const lost = x.noResponse ? `, ${full(x.noResponse)} without response` : '';
    const sub =
      metric === 'tokens'
        ? [`${full(x.requests)} requests, `, failed, lost]
        : metric === 'requests'
          ? [failed, `, ${compact(processed(x.tokens))} tokens`, lost]
          : [`${pctText(rate)} of ${full(x.requests)} requests`, lost];
    const value = metric === 'tokens' ? compact(processed(x.tokens)) : full(valueOf(metric, x));
    return h(
      'div',
      { class: 'ag-headline' },
      h('div', { class: 'ag-total' }, value, h('small', {}, UNIT[metric])),
      h('p', { class: 'ag-sub' }, g ? `${g.name}: ` : null, sub),
      costBlock(x),
      h('p', { class: 'ag-note ag-cover' }, coverText(p, traffic.data.newest)),
    );
  }

  function rankList(p) {
    const rows = ranking(p, metric);
    if (!rows.length) return empty(`No requests ${windowText(p)}.`);
    const named = p.series.filter((x) => x.model !== null).length;
    return h(
      'div',
      { class: 'rank', role: 'group', 'aria-label': `Models by ${SHARE_OF[metric]}` },
      rows.map((r) => {
        const more = Math.max(0, p.modelCount - named);
        const label = r.model ?? (more ? `${more} more model${more === 1 ? '' : 's'}` : 'Other models');
        const rate = r.requests ? r.failures / r.requests : null;
        const detail =
          metric === 'tokens'
            ? `${pctText(r.share)} of tokens, ${full(r.requests)} requests`
            : metric === 'requests'
              ? `${pctText(r.share)} of requests, ${pctText(rate)} failed`
              : `${pctText(r.share)} of failures, ${pctText(rate)} of its requests`;
        return h(
          'button',
          {
            type: 'button',
            disabled: r.model === null,
            'aria-pressed': r.model === null ? undefined : String(r.model === selected),
            title: r.model === null ? 'Every model outside the five most requested' : r.model === selected ? 'Show all models' : `Show ${r.model} only`,
            onclick: () => ((selected = selected === r.model ? null : r.model), paintUsage()),
          },
          providerIcon(modelMark(p, r.model), seriesColor(r.index, r.model === null)),
          h('span', { class: 'n' }, label),
          h('span', { class: 'v' }, metric === 'tokens' ? compact(r.value) : full(r.value)),
          h('span', { class: 'd' }, detail),
        );
      }),
    );
  }

  function trend(p) {
    const plot = h('div', { class: 'trend-plot', tabindex: 0, role: 'img' });
    chart = { p, plot, width: 0 };
    plot.addEventListener('pointermove', (e) => {
      if (!chart?.x) return;
      const r = plot.getBoundingClientRect();
      const f = (e.clientX - r.left - GUTTER) / Math.max(1, r.width - GUTTER);
      probe(Math.round(Math.min(1, Math.max(0, f)) * (p.n - 1)));
    });
    plot.addEventListener('pointerleave', () => probe(null));
    plot.addEventListener('blur', () => probe(null));
    plot.addEventListener('keydown', (e) => {
      const j = chart?.probe ?? p.n - 1;
      const next = { ArrowLeft: j - 1, ArrowRight: j + 1, Home: 0, End: p.n - 1 }[e.key];
      if (next === undefined) return e.key === 'Escape' && probe(null);
      e.preventDefault();
      probe(Math.min(p.n - 1, Math.max(0, next)));
    });
    const name = METRICS.find(([k]) => k === metric)[1];
    return h('div', { class: 'trend' }, h('div', { class: 'trend-head' }, `${metric === 'errors' ? 'Failed requests' : name} per ${stepName(p.step)}`, h('span', {}, 'UTC')), plot);
  }

  /** Draws the chart at the plot's current width, so labels keep their size on every screen. */
  function drawChart() {
    if (!chart || !chart.plot.isConnected) return;
    const W = Math.round(chart.plot.clientWidth);
    if (!W || W === chart.width) return;
    const { p, plot } = chart;
    chart.width = W;
    const H = Math.max(200, Math.min(420, Math.round(W * 0.55)));
    const lines = p.series.map((x, i) => ({ model: x.model, mark: modelMark(p, x.model), color: seriesColor(i, x.model === null), values: bucketsOf(metric, x), i }));
    const shown = selected ? lines.filter((l) => l.model === selected) : lines;
    const peak = Math.max(0, ...shown.flatMap((l) => l.values));
    const { max, step } = scale(peak);
    const x = (j) => GUTTER + ((W - GUTTER) * j) / Math.max(1, p.n - 1);
    const y = (v) => (H - BAND) * (1 - v / max) + 4;
    const fmt = metric === 'tokens' ? compact : full;
    const grid = [];
    for (let v = 0; v <= max + step / 2; v += step) grid.push(v);
    const order = [...shown].sort((a, b) => Math.max(...b.values) - Math.max(...a.values));
    const pts = (l, from, to) => l.values.slice(from, to).map((v, k) => `${k ? 'L' : 'M'}${x(from + k).toFixed(1)} ${y(v).toFixed(1)}`).join('');
    const last = p.n - 1;
    const guide = h('i', { class: 'trend-guide', hidden: true });
    const readout = h('div', { class: 'trend-probe', hidden: true });
    chart.lines = lines;
    chart.x = x;
    chart.guide = guide;
    chart.readout = readout;
    chart.probe = null;
    plot.setAttribute('aria-label', `${p.n} ${stepName(p.step)} buckets, ${windowText(p)}; peak ${fmt(peak)}. The last bucket is still filling. Arrow keys read each bucket.`);
    replace(
      plot,
      s(
        'svg',
        { viewBox: `0 0 ${W} ${H}`, width: W, height: H, 'aria-hidden': 'true' },
        s('defs', {}, lines.map((l) => s('pattern', { id: `ag-px${l.i}`, width: 4, height: 4, patternUnits: 'userSpaceOnUse' }, s('rect', { width: 2.4, height: 2.4, rx: 0.5, style: { fill: `color-mix(in srgb, ${l.color} 36%, var(--bg))` } })))),
        grid.map((v) => [s('path', { class: ['gridline', v === 0 && 'base'], d: `M${GUTTER} ${y(v).toFixed(1)}H${W}` }), s('text', { x: GUTTER - 10, y: y(v) + 4, 'text-anchor': 'end' }, fmt(v).replace(/\.0+(?=[kMBT]$)/, ''))]),
        order.filter((l) => l.model !== null).map((l) => s('path', { d: `${pts(l, 0, p.n)}L${x(last)} ${y(0)}L${x(0)} ${y(0)}Z`, fill: `url(#ag-px${l.i})` })),
        order.map((l) => [
          s('path', { class: 'ln', d: pts(l, 0, last), style: { stroke: l.color } }),
          last > 0 ? s('path', { class: 'ln now', d: pts(l, last - 1, p.n), style: { stroke: l.color } }) : null,
        ]),
        xTicks(p).map(({ j, text }) => {
          const at = x(j);
          return s('text', { x: at, y: H - 4, 'text-anchor': at < GUTTER + 24 ? 'start' : at > W - 24 ? 'end' : 'middle' }, text);
        }),
      ),
      guide,
      readout,
    );
  }

  function probe(j) {
    if (!chart?.x) return;
    const { p, lines, x, guide, readout, width } = chart;
    chart.probe = j;
    guide.hidden = readout.hidden = j === null;
    if (j === null) return;
    const fmt = metric === 'tokens' ? compact : full;
    const rows = lines.filter((l) => !selected || l.model === selected).map((l) => ({ ...l, v: l.values[j] ?? 0 })).sort((a, b) => b.v - a.v);
    guide.style.setProperty('left', `${x(j).toFixed(1)}px`);
    readout.style.setProperty('left', `${Math.min(width - 220, Math.max(0, x(j) - 110)).toFixed(0)}px`);
    replace(
      readout,
      h('b', {}, bucketLabel(p, j), j === p.n - 1 ? h('small', {}, 'so far') : null),
      rows.map((l) => h('span', {}, providerIcon(l.mark, l.color), h('em', {}, l.model ?? 'Other models'), fmt(l.v))),
      selected ? null : h('span', { class: 'sum' }, h('em', {}, 'All models'), fmt(sum(rows.map((r) => r.v)))),
    );
  }

  function tokenTotals(x, whole) {
    const t = x.tokens;
    const input = t.input + t.cacheRead + t.cacheWrite;
    const ttfb = whole ? x.latency.ttfb50 : x.ttfb50;
    return totalsRow([
      ['Processed tokens', compact(processed(t)), '', 'input, cache and output'],
      ['Cached input', compact(t.cacheRead), '', input ? `${pctText(t.cacheRead / input)} of input read from cache` : 'no input'],
      ['Uncached input', compact(t.input), '', `${compact(t.cacheWrite)} written to cache`],
      ['Output', compact(t.output), '', t.reasoning ? `${compact(t.reasoning)} reasoning` : 'no reasoning reported'],
      ['First token', secs(ttfb), ttfb === null ? '' : 's', whole && x.latency.ttfb95 !== null ? `median, p95 ${secs(x.latency.ttfb95)} s` : 'median of successful requests'],
    ]);
  }

  function requestTotals(x, whole) {
    const rate = (n) => (x.requests ? pctText(n / x.requests) : '—');
    const l = whole ? x.latency : null;
    return totalsRow([
      ['Requests', full(x.requests), '', whole ? `${full(x.modelCount)} models, ${full(x.providerCount)} providers` : `via ${peerText(x)}`],
      whole ? ['Succeeded', full(x.ok), '', `${rate(x.ok)} answered 2xx`] : null,
      ['Failed', full(x.failures), '', whole && x.statuses[0] ? `${rate(x.failures)}, most often ${codeLabel(x.statuses[0].code)}` : `${rate(x.failures)} of requests`],
      ['No response', full(x.noResponse), '', `${rate(x.noResponse)}, no status recorded`],
      whole ? ['Duration', secs(l.dur50), l.dur50 === null ? '' : 's', l.dur95 === null ? 'median of successful requests' : `median, p95 ${secs(l.dur95)} s`] : ['First token', secs(x.ttfb50), x.ttfb50 === null ? '' : 's', 'median of successful requests'],
    ]);
  }

  function groupTable(p, kind) {
    const list = kind === 'model' ? p.topModels : p.topProviders;
    if (!list.length) return empty(`No requests ${windowText(p)}.`);
    const total = valueOf(metric, p);
    const more = (kind === 'model' ? p.modelCount : p.providerCount) - list.length;
    const rest = remainder(p, list);
    const color = (name) => {
      const i = p.series.findIndex((x) => x.model === name);
      return kind === 'model' && i >= 0 ? seriesColor(i) : undefined;
    };
    const row = (g, label) =>
      h(
        'div',
        { class: ['t-row', kind === 'model' && g.name === selected && 'selected'] },
        h('span', { class: 't-name', title: label ? undefined : g.name }, providerIcon(providerMark(label ? null : g, kind), color(g.name)), h('span', {}, label ?? g.name)),
        h('span', { class: ['dim hide-s', kind === 'provider' && 'r'], title: kind === 'model' && g.peers > 1 ? `${g.peers} providers; most requests went to ${g.peer}` : undefined }, label ? '—' : kind === 'model' ? peerText(g) : full(g.peers)),
        num('Requests', full(g.requests)),
        failedCell(g),
        num('Input', compact(g.tokens.input), 'hide-s'),
        num('Cached', compact(g.tokens.cacheRead), 'hide-s'),
        num('Output', compact(g.tokens.output)),
        shareCell(total ? valueOf(metric, g) / total : null, color(g.name) ?? 'var(--faint)'),
        num('First token', g.ttfb50 === null ? '—' : `${secs(g.ttfb50)} s`, 'hide-s'),
        costCell(g),
      );
    return h(
      'div',
      { class: 't bd' },
      head([kind === 'model' ? 'Model' : 'Provider', kind === 'model' ? 'Provider|s' : '>Models|s', '>Requests', '>Failed', '>Input|s', '>Cached|s', '>Output', 'Share', '>First token|s', '>Est. cost']),
      list.map((g) => row(g)),
      more > 0 && rest.requests > 0 ? row(rest, `${more} more ${kind === 'model' ? 'model' : 'provider'}${more === 1 ? '' : 's'}`) : null,
    );
  }

  function dayTable(p) {
    const rows = dayRows(p, selected);
    if (!rows.length) return empty(`No requests ${windowText(p)}.`);
    const total = sum(rows.map((r) => valueOf(metric, r)));
    const hourly = p.key === '24h';
    return h(
      'div',
      { class: 't bd-day' },
      head([hourly ? 'Hour (UTC)' : 'Day (UTC)', '>Requests', '>Failed', '>Input|s', '>Cached|s', '>Output', 'Share']),
      rows.map((r) =>
        h(
          'div',
          { class: 't-row' },
          h('span', { class: 't-name' }, h('span', {}, hourly ? hourLabel(r.t) : dayLabel(r.t)), r.partial ? h('small', {}, r.partial) : null),
          num('Requests', full(r.requests)),
          failedCell(r),
          num('Input', compact(r.tokens.input), 'hide-s'),
          num('Cached', compact(r.tokens.cacheRead), 'hide-s'),
          num('Output', compact(r.tokens.output)),
          shareCell(total ? valueOf(metric, r) / total : null),
        ),
      ),
    );
  }

  // ---- quotas

  /** Reads /api/quotas, at most once per refresh interval unless forced. Concurrent callers share one request. */
  function loadQuotas(force = false) {
    if (quotaLoad) return quotaLoad;
    if (!force && Date.now() - quotaAt < REFRESH_MS) return Promise.resolve();
    quotaLoad = (async () => {
      try {
        const got = await ctx.api.quotas({ signal: gone.signal });
        quota = got;
        quotaState = got === null ? 'missing' : 'ready';
        quotaError = '';
      } catch (err) {
        if (gone.signal.aborted) return;
        quotaState = 'failed';
        quotaError = err.kind === 'offline' ? 'server unreachable' : err.message;
      } finally {
        quotaLoad = null;
      }
      quotaAt = Date.now();
      paintQuotas();
    })();
    return quotaLoad;
  }

  /**
   * Asks for a refresh of one account, or of all without an id, then re-reads the accounts a few
   * times. A request the server accepted and a new reading are reported separately: the publisher
   * answers no request and skips an account it read in the last minute.
   */
  async function refresh(id) {
    if (refreshing || !quota) return;
    const before = quota;
    const seen = new Set();
    pending = new Set(before.accounts.filter((a) => (id === null ? a.canRefresh : a.id === id)).map((a) => a.id));
    refreshing = { id, label: id === null ? null : before.accounts.find((a) => a.id === id)?.label ?? id, total: pending.size, accepted: false };
    refreshNote = null;
    paintQuotas();
    const said = (phase) => refreshText({ phase, total: refreshing.total, fresh: refreshing.total - pending.size, label: refreshing.label });
    try {
      await ctx.api.refreshQuotas(id, { signal: gone.signal });
    } catch (err) {
      if (gone.signal.aborted) return;
      refreshing = null;
      pending = new Set();
      refreshNote = ['crit', `Refresh not requested: ${err.kind === 'offline' ? 'server unreachable' : err.message}.`];
      paintQuotas();
      return loadQuotas(true);
    }
    refreshing.accepted = true;
    paintQuotas();
    for (const wait of FOLLOW_UP_MS) {
      if (!pending.size) break;
      await new Promise((r) => setTimeout(r, wait));
      if (gone.signal.aborted) return;
      await loadQuotas(true);
      if (gone.signal.aborted) return;
      if (quotaState === 'ready') pending = unsettled(before, quota, pending, seen);
      paintQuotas();
    }
    refreshNote = [pending.size ? 'warn' : '', said('done')];
    refreshing = null;
    pending = new Set();
    paintQuotas();
  }

  function paintQuotas() {
    const all = refreshing?.id === null;
    refreshAll.disabled = Boolean(refreshing) || !quota?.canRefreshAll;
    refreshAll.classList.toggle('busy', all);
    refreshAll.lastChild.textContent = !all ? 'Refresh all' : refreshing.accepted ? 'Requested…' : 'Requesting…';
    refreshAll.title = refreshing ? 'A refresh is in progress' : !quota || quota.canRefreshAll ? 'Refresh all quotas' : 'Refresh is not available right now. An account can be refreshed once a minute.';
    const notes = [];
    if (quotaState === 'failed' && quota) notes.push(['warn', `Showing quotas loaded earlier; latest read failed: ${quotaError}.`]);
    if (quota?.error) notes.push([quota.updatedAt ? 'warn' : 'crit', `Quota source: ${quota.error}.`]);
    if (refreshing) notes.push(['', refreshText({ phase: refreshing.accepted ? 'waiting' : 'sending', total: refreshing.total, fresh: refreshing.total - pending.size, label: refreshing.label })]);
    if (refreshNote) notes.push(refreshNote);
    replace(quotaNote, notes.map(([tone, text]) => h('p', { class: ['ag-note', tone], role: tone === 'crit' ? 'alert' : undefined }, text)));
    if (!quota) {
      quotaTools.hidden = true;
      replace(quotaHead);
      const text = quotaState === 'loading' ? 'Loading quotas…' : quotaState === 'missing' ? 'Quotas need a quota source on the server. None is configured.' : `Quotas unavailable: ${quotaError}.`;
      return replace(quotaList, h('p', { class: ['ag-note', quotaState === 'failed' && 'crit'] }, text));
    }
    const sum = quotaSummary(quota.accounts);
    const now = Date.now();
    // One stale account marks the whole answer stale; its row already says so. The header only
    // calls the list stale when no row explains it or the source itself failed.
    const old = quota.stale && (Boolean(quota.error) || !quota.accounts.some((a) => a.status === 'stale'));
    replace(
      quotaHead,
      quota.accounts.length
        ? h(
            'p',
            { class: 'q-sum' },
            h('span', {}, h('b', {}, full(sum.total)), sum.total === 1 ? ' account' : ' accounts'),
            h('span', {}, h('b', {}, full(sum.loaded)), ' loaded'),
            sum.attention ? h('span', { class: 'warn' }, h('b', {}, full(sum.attention)), sum.attention === 1 ? ' needs attention' : ' need attention') : null,
            sum.low ? h('span', { class: 'crit', title: `A limit with ${LOW_PCT}% or less left` }, h('b', {}, full(sum.low)), ' low') : null,
          )
        : null,
      quota.updatedAt ? h('p', { class: ['q-when', old && 'warn'] }, `${old ? 'Stale · updated' : 'Updated'} ${whenText(quota.updatedAt, now)}`) : null,
    );
    quotaTools.hidden = !quota.accounts.length;
    if (!quota.accounts.length) return replace(quotaList, empty(quota.updatedAt ? 'No quota accounts reported.' : 'No quota reading yet. The first one arrives with the next collection.'));
    const groups = quotaProviders(quota.accounts);
    if (provider && !groups.some((g) => g.id === provider)) provider = '';
    const focused = providerSwitch.contains(document.activeElement);
    replace(
      providerSwitch,
      h('button', { type: 'button', 'aria-pressed': String(provider === ''), onclick: () => ((provider = ''), paintQuotas()) }, 'All', h('span', { class: 'n' }, full(sum.total))),
      groups.map((g) => {
        const mark = providerIcon({ glyph: g.glyph, label: g.label }, 'currentColor');
        mark.setAttribute('aria-hidden', 'true');
        return h('button', { type: 'button', 'aria-pressed': String(provider === g.id), onclick: () => ((provider = provider === g.id ? '' : g.id), paintQuotas()) }, mark, g.label, h('span', { class: 'n' }, full(g.count)));
      }),
    );
    if (focused) providerSwitch.querySelector('[aria-pressed="true"]')?.focus();
    sortSelect.value = sort;
    paintQuotaList();
  }

  function paintQuotaList() {
    if (!quota?.accounts.length) return;
    const rows = quotaView(quota.accounts, { provider, query: search, sort });
    const place = (a) => (order.indexOf(a.id) + 1 || Infinity);
    if (refreshing && order.length) rows.sort((a, b) => place(a) - place(b));
    else order = rows.map((a) => a.id);
    const now = Date.now();
    replace(quotaList, rows.length ? rows.map((a) => quotaRow(a, now)) : empty(search.trim() ? `No account matches “${search.trim()}”.` : 'No accounts for this provider.'));
  }

  function quotaRow(a, now) {
    const mine = pending.has(a.id);
    const loading = a.status === 'loading' || mine;
    const state = loading ? 'unknown' : a.status === 'ok' ? 'up' : a.status === 'error' ? 'down' : 'stale';
    const updated = a.updatedAt ? `updated ${whenText(a.updatedAt, now)}` : 'never updated';
    const facts = [
      a.renewalAt ? `${a.renewalAt.getTime() > now ? 'Renews' : 'Renewal was due'} ${whenText(a.renewalAt, now)}` : null,
      [a.credits === null ? null : `Credits ${amountText(a.credits)}`, a.resetsRemaining === null ? null : `${amountText(a.resetsRemaining)} reset${a.resetsRemaining === 1 ? '' : 's'} remaining`].filter(Boolean).join(' · ') || null,
      ...a.manualResets.map((r) => [r.label || 'Reset', r.expiresAt ? `${r.expiresAt.getTime() > now ? 'expires' : 'expired'} ${whenText(r.expiresAt, now)}` : null].filter(Boolean).join(' ')),
      a.extraUsage ? extraText(a.extraUsage) : null,
    ].filter(Boolean);
    const mark = providerMark({ name: a.provider }, 'provider');
    // The hub's labels start with the provider name; it is only repeated when a label does not.
    const meta = [a.label.startsWith(providerLabel(a.provider)) ? null : providerLabel(a.provider), a.modelCount === null ? null : `${full(a.modelCount)} models`].filter(Boolean).join(' · ');
    return h(
      'article',
      { class: ['q-row', `q-${loading ? 'loading' : a.status}`], 'data-id': a.id, 'aria-busy': loading ? 'true' : undefined },
      h(
        'div',
        { class: 'q-id' },
        h('div', { class: 'q-name' }, providerIcon(mark), h('b', { title: a.label }, a.label), dot(state, mine ? 'refresh requested' : a.status)),
        a.plan || meta ? h('p', { class: 'q-meta' }, a.plan ? h('span', { class: 'q-plan' }, a.plan) : null, meta) : null,
        facts.map((f) => h('p', { class: 'q-fact' }, f)),
      ),
      h(
        'div',
        { class: 'q-body' },
        loading && !a.windows.length ? h('p', { class: 'q-state' }, mine ? 'Refresh requested…' : 'Loading…') : null,
        !loading && a.status === 'error' ? h('p', { class: 'q-state crit' }, a.error || 'Quota could not be loaded.', h('small', {}, ` Last reading ${updated}.`)) : null,
        !loading && a.status === 'stale' ? h('p', { class: 'q-state warn' }, `Stale · ${updated}.`, a.error ? ` ${a.error}` : null) : null,
        a.windows.map((w) => windowRow(w, now)),
        !a.windows.length && a.status === 'ok' && !loading ? h('p', { class: 'q-state' }, 'No limits reported.') : null,
      ),
      h(
        'button',
        {
          type: 'button',
          class: ['icon-btn q-refresh', loading && 'busy'],
          disabled: Boolean(refreshing) || !a.canRefresh,
          'aria-label': `Refresh ${a.label}`,
          title: mine ? `Refresh requested · ${updated}` : a.canRefresh ? `Refresh · ${updated}` : `Refresh is not available right now · ${updated}`,
          onclick: () => refresh(a.id),
        },
        icon('Refresh', 15),
      ),
    );
  }

  // ---- running

  function paintRunning(st) {
    const gate = statusGate(st);
    if (gate) return replace(runEl, gate);
    const { agents, heartbeats, gpus, alerts } = st.status;
    const silent = new Set(alerts.filter((a) => a.kind === 'stale').map((a) => a.subject));
    const procs = agents.data ?? [];
    const quiet = heartbeats.filter((b) => silent.has(`${b.kind}:${b.id}`)).length;
    const rss = sum(procs.map((p) => p.rssBytes ?? 0));
    link.paint(runEl, () =>
      replace(
        runEl,
        h('h2', { class: 'pg-h' }, 'Sessions and inference', heartbeats.length ? h('small', {}, `${heartbeats.length - quiet} live${quiet ? `, ${quiet} silent` : ''}`) : null),
        heartbeats.length ? beatTable(heartbeats, silent) : empty('No heartbeats.'),
        h('h2', { class: 'pg-h' }, 'Processes', procs.length ? h('small', {}, `${procs.length} on this host, ${bytes(rss)} resident`) : null),
        sourceNote(agents, 'Agents'),
        agents.data === null ? null : procs.length ? procTable(procs) : empty('No agent processes running.'),
        h('h2', { class: 'pg-h' }, 'GPUs', gpus.data?.length ? h('small', {}, String(gpus.data.length)) : null),
        sourceNote(gpus, 'GPUs'),
        gpus.data === null ? null : gpus.data.length ? gpuTable(gpus.data) : empty('No GPUs found.'),
      ),
    );
  }

  return {
    update,
    query(q) {
      link.query(q);
      tab = tabOf(q);
      showTab();
      update(ctx.state);
    },
    unmount() {
      resize?.disconnect();
      abort?.abort();
      gone.abort();
    },
  };
}

/** Running for `?tab=running` and for links to a process or session; Quotas for `?tab=quotas`. */
const tabOf = (q) => (q?.get('tab') === 'running' || q?.get('proc') || q?.get('session') ? 'running' : q?.get('tab') === 'quotas' ? 'quotas' : 'usage');

// ---- tables -------------------------------------------------------------

/** Column titles: a leading `>` aligns right, a trailing `|s` hides the column on narrow widths. */
const head = (cols) =>
  h(
    'div',
    { class: 't-row t-head' },
    cols.map((c) => {
      const [text, narrow] = c.split('|');
      return h('span', { class: [text.startsWith('>') && 'r', narrow && 'hide-s'] }, text.replace(/^>/, ''));
    }),
  );
const num = (label, text, cls = '') => h('span', { class: ['r', cls], 'data-l': label }, text);
const cell = (label, ...kids) => h('span', { 'data-l': label }, ...kids);
const ticks = (f, c) => h('span', { class: 'ticks', style: c ? { '--c': c } : undefined }, h('i', { style: { '--v': `${(Math.max(0, Math.min(1, f || 0)) * 100).toFixed(1)}%` } }));
const level = (f) => (f >= 0.95 ? 'crit' : f >= 0.85 ? 'warn' : '');

function failedCell(x) {
  const rate = x.requests ? x.failures / x.requests : null;
  return h('span', { class: ['r', rate > 0.02 ? 'warn' : 'dim'], 'data-l': 'Failed', title: `${full(x.failures)} failed, ${full(x.noResponse)} without response` }, pctText(rate));
}

/** Estimate, with the priced share under it when some requests had no list price. */
function costCell(g) {
  const c = costCoverage(g.cost, g.requests);
  return h('span', { class: ['r cost', g.cost.usd === null && 'dim'], 'data-l': 'Est. cost', title: c.text }, usdText(g.cost.usd), c.partial ? h('small', { class: 'warn' }, `${pctText(c.share)} priced`) : null);
}

function costBlock(x) {
  if (!x.requests) return null;
  const c = costCoverage(x.cost, x.requests);
  return h(
    'div',
    { class: 'ag-cost' },
    h('span', { class: 'k' }, 'Est. API cost'),
    h('b', { class: x.cost.usd === null ? 'dim' : '' }, usdText(x.cost.usd)),
    h('p', { class: c.partial ? 'warn' : '' }, x.cost.usd === null ? `Unavailable · ${c.text}` : c.partial ? `Partial · ${c.text}` : c.text),
    x.cost.usd === null ? null : h('p', { class: 'dim' }, 'List prices exclude subscriptions and discounts.'),
  );
}

function windowRow(w, now) {
  const level = quotaLevel(w.pct);
  const amounts = windowAmounts(w);
  const reset = w.resetsAt ? `${w.resetsAt.getTime() > now ? 'Resets' : 'Reset was due'} ${whenText(w.resetsAt, now)}` : '';
  return h(
    'div',
    { class: ['q-win', level] },
    h('span', { class: 'q-label', title: w.label }, w.label || 'Limit'),
    h('span', { class: 'ticks', role: 'meter', 'aria-label': `${w.label} remaining`, 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': w.pct === null ? undefined : Math.round(w.pct) }, h('i', { style: { '--v': `${(w.pct ?? 0).toFixed(1)}%` } })),
    h('b', { class: 'q-pct' }, w.pct === null ? '—' : `${leftText(w.pct)} left`),
    h('span', { class: 'q-detail' }, amounts ? h('span', { class: 'q-amt' }, amounts) : null, reset ? h('span', { title: w.resetsAt.toISOString() }, reset) : null),
  );
}

function extraText(x) {
  const unit = x.unit ? ` ${x.unit}` : '';
  const use = x.spent !== null && x.limit !== null ? `${amountText(x.spent)} of ${amountText(x.limit)}${unit} spent` : x.spent !== null ? `${amountText(x.spent)}${unit} spent` : x.limit !== null ? `${amountText(x.limit)}${unit} limit` : '';
  return `Extra usage ${x.enabled ? 'on' : 'off'}${use ? ` · ${use}` : ''}`;
}

function shareCell(f, color) {
  return h('span', { class: 'metric2 share', 'data-l': 'Share' }, h('b', {}, pctText(f)), ticks(f, color));
}

function beatTable(beats, silent) {
  const quiet = (b) => silent.has(`${b.kind}:${b.id}`);
  return h(
    'div',
    { class: 't run-s' },
    head(['Source', 'State', 'Model', 'Metrics', '>Last heartbeat']),
    [...beats]
      .sort((a, b) => quiet(a) - quiet(b) || a.kind.localeCompare(b.kind) || a.id.localeCompare(b.id))
      .map((b) => {
        const off = quiet(b);
        return h(
          'div',
          { class: ['t-row', off && 'stale'], 'data-target': `session:${b.kind}/${b.id}` },
          h('span', { class: 't-name' }, dot(off ? 'stale' : LIVE.test(b.state) ? 'up' : 'degraded', off ? 'silent' : b.state), h('span', {}, b.id), tag(b.kind)),
          cell('State', off ? h('span', { class: 'warn' }, 'silent') : b.state),
          cell('Model', h('span', { class: 'dim' }, b.model || '—')),
          h('span', { class: 'kv wide' }, b.metrics.map(([k, v]) => h('span', {}, k, h('b', {}, String(Math.round(v * 10) / 10))))),
          h('span', { class: ['r', off ? 'warn' : 'dim'], 'data-l': 'Heartbeat', title: stamp(b.at) }, b.at ? since(b.at) : '—'),
        );
      }),
  );
}

function procTable(procs) {
  const max = Math.max(1, ...procs.map((p) => p.rssBytes ?? 0));
  return h(
    'div',
    { class: 't run-p' },
    head(['Process', '>PID', 'State', '>CPU time', 'Memory', '>Age']),
    [...procs]
      .sort((a, b) => (b.rssBytes ?? 0) - (a.rssBytes ?? 0) || a.name.localeCompare(b.name))
      .map((p) => {
        const state = PROC_STATE[p.state] ?? (p.state || '—');
        const bad = p.state === 'D' || p.state === 'Z';
        return h(
          'div',
          { class: 't-row', 'data-target': `proc:${p.name}` },
          h('span', { class: 't-name' }, dot(p.state === 'R' ? 'up' : bad ? 'degraded' : 'unknown', state), h('span', {}, p.name)),
          num('PID', p.pid ?? '—', 'dim'),
          cell('State', h('span', { class: bad ? 'warn' : 'dim' }, state)),
          num('CPU time', cpuTime(p.cpuSecs)),
          h('span', { class: 'metric2 wide', title: 'Resident memory' }, h('b', { class: 'mem' }, bytes(p.rssBytes)), ticks((p.rssBytes ?? 0) / max)),
          num('Age', duration(p.age), 'dim'),
        );
      }),
  );
}

function gpuTable(gpus) {
  const meter = (f) => h('span', { class: ['metric2', level(f)] }, h('b', {}, f === null ? '—' : `${Math.round(f * 100)}%`), ticks(f, level(f) ? `var(--${level(f)})` : undefined));
  return h(
    'div',
    { class: 't run-g' },
    head(['GPU', 'Utilisation', 'Memory', '>Temp', '>Power']),
    gpus.map((g) => {
      const m = g.mem.total ? (g.mem.used ?? 0) / g.mem.total : null;
      return h(
        'div',
        { class: 't-row' },
        h('span', { class: 't-name', title: g.id }, h('span', {}, g.name || g.id)),
        cell('Utilisation', meter(g.util)),
        h('span', { 'data-l': 'Memory', title: g.mem.total ? `${bytes(g.mem.used)} of ${bytes(g.mem.total)}` : undefined }, meter(m)),
        num('Temp', g.temp === null ? '—' : `${Math.round(g.temp)} °C`),
        num('Power', g.power === null ? '—' : `${Math.round(g.power)} W`, 'dim'),
      );
    }),
  );
}

function triageButton(api, out) {
  const btn = h('button', { type: 'button', class: 'control', title: 'Sends anonymous alert counts to the configured model', onclick: ask }, 'Triage advice');
  async function ask() {
    btn.disabled = true;
    replace(out, h('p', { class: 'ag-note' }, 'Asking…'));
    try {
      replace(out, h('h2', { class: 'pg-h' }, 'Triage advice'), h('p', { class: 'advice' }, await api.triage()), h('p', { class: 'ag-note' }, 'Sent alert counts only. Advice, not a diagnosis.'));
    } catch (err) {
      replace(out, h('p', { class: 'ag-note crit' }, `Advice unavailable: ${err.message}`));
    } finally {
      btn.disabled = false;
    }
  }
  return btn;
}

// ---- usage pieces -------------------------------------------------------

function totalsRow(items) {
  return h(
    'div',
    { class: 'totals' },
    items.filter(Boolean).map(([k, v, unit, sub]) => h('div', {}, h('span', { class: 'tot-k' }, k), h('span', { class: 'tot-v' }, v, unit ? h('small', {}, unit) : null), h('span', { class: 'tot-s' }, sub))),
  );
}

function mix(title, parts, fmt) {
  const shown = parts.filter((x) => x.count > 0);
  return h(
    'div',
    { class: 'comp' },
    h('h3', {}, title),
    h('div', { class: 'comp-bar', role: 'img', 'aria-label': shown.map((x) => `${x.label} ${fmt(x.count)}`).join(', ') }, shown.map((x) => h('i', { style: { '--c': x.color, flex: `${x.count} 1 0` }, title: `${x.label}: ${fmt(x.count)}` }))),
    h('div', { class: 'comp-key' }, parts.map((x) => h('span', {}, h('span', { class: 'sw', style: { '--c': x.color } }), x.label, h('b', {}, fmt(x.count))))),
  );
}

const tokenMix = (t) =>
  mix(
    'Tokens by type',
    [
      { label: 'Cache read', count: t.cacheRead, color: 'color-mix(in srgb, var(--text) 20%, var(--bg))' },
      { label: 'Cache write', count: t.cacheWrite, color: 'color-mix(in srgb, var(--text) 62%, var(--bg))' },
      { label: 'Input', count: t.input, color: 'color-mix(in srgb, var(--text) 38%, var(--bg))' },
      { label: 'Output', count: t.output, color: 'var(--text)' },
    ],
    compact,
  );

const outcomeMix = (x) => mix('Requests by outcome', outcomeParts(x), full);

function trafficNote(t, fetchError) {
  if (fetchError) return h('p', { class: 'ag-note warn' }, `Showing traffic loaded earlier; refresh failed: ${fetchError}.`);
  if (!t.stale) return null;
  if (!t.data) return h('p', { class: 'ag-note crit' }, t.error ? `CLIProxy traffic unavailable: ${t.error}` : 'CLIProxy traffic not collected yet.');
  const age = t.okAt ? `from ${ago(t.okAt)}` : 'of unknown age';
  return h('p', { class: 'ag-note warn' }, t.error ? `Showing traffic ${age}; latest collection failed: ${t.error}` : `Showing traffic ${age}.`);
}

/** What the headline counts and how fresh the log is. */
export function coverText(p, newest, now = Date.now()) {
  const last = newest ? ` Last request logged ${since(newest, now)}.` : '';
  if (!p.requests) return `CLIProxy logged no requests ${windowText(p)}.${last}`;
  const start = Math.max(p.from * 1000, p.oldest?.getTime() ?? 0);
  const range = p.key === '24h' ? windowText(p) : `${utcDay(start)} to ${utcDay(Math.min(now, (p.from + p.n * p.step) * 1000 - 1))}`;
  return `Requests CLIProxy logged, ${range}. Keys with request logging off are not counted.${last}`;
}

const windowText = (p) => `in the last ${PERIODS.find(([k]) => k === p.key)?.[1].replace(/^24h$/, '24 hours') ?? p.key}`;
const utcDay = (ms) => new Date(ms).toLocaleDateString([], { month: 'short', day: 'numeric', timeZone: 'UTC' });
const stepName = (step) => (step === 3600 ? 'hour' : step === 86400 ? 'day' : step % 3600 === 0 ? `${step / 3600} hours` : `${Math.round(step / 60)} minutes`);
const codeLabel = (code) => `${code}${STATUS_TEXT[code] ? ` ${STATUS_TEXT[code]}` : ''}`;

// Simple Icons (CC0-1.0), https://github.com/simple-icons/simple-icons/tree/16.41.0/icons
// OpenAI from 14.15.0. All paths use a 24 × 24 viewBox.
const GLYPHS = {
  claude: 'm4.7144 15.9555 4.7174-2.6471.079-.2307-.079-.1275h-.2307l-.7893-.0486-2.6956-.0729-2.3375-.0971-2.2646-.1214-.5707-.1215-.5343-.7042.0546-.3522.4797-.3218.686.0608 1.5179.1032 2.2767.1578 1.6514.0972 2.4468.255h.3886l.0546-.1579-.1336-.0971-.1032-.0972L6.973 9.8356l-2.55-1.6879-1.3356-.9714-.7225-.4918-.3643-.4614-.1578-1.0078.6557-.7225.8803.0607.2246.0607.8925.686 1.9064 1.4754 2.4893 1.8336.3643.3035.1457-.1032.0182-.0728-.164-.2733-1.3539-2.4467-1.445-2.4893-.6435-1.032-.17-.6194c-.0607-.255-.1032-.4674-.1032-.7285L6.287.1335 6.6997 0l.9957.1336.419.3642.6192 1.4147 1.0018 2.2282 1.5543 3.0296.4553.8985.2429.8318.091.255h.1579v-.1457l.1275-1.706.2368-2.0947.2307-2.6957.0789-.7589.3764-.9107.7468-.4918.5828.2793.4797.686-.0668.4433-.2853 1.8517-.5586 2.9021-.3643 1.9429h.2125l.2429-.2429.9835-1.3053 1.6514-2.0643.7286-.8196.85-.9046.5464-.4311h1.0321l.759 1.1293-.34 1.1657-1.0625 1.3478-.8804 1.1414-1.2628 1.7-.7893 1.36.0729.1093.1882-.0183 2.8535-.607 1.5421-.2794 1.8396-.3157.8318.3886.091.3946-.3278.8075-1.967.4857-2.3072.4614-3.4364.8136-.0425.0304.0486.0607 1.5482.1457.6618.0364h1.621l3.0175.2247.7892.522.4736.6376-.079.4857-1.2142.6193-1.6393-.3886-3.825-.9107-1.3113-.3279h-.1822v.1093l1.0929 1.0686 2.0035 1.8092 2.5075 2.3314.1275.5768-.3218.4554-.34-.0486-2.2039-1.6575-.85-.7468-1.9246-1.621h-.1275v.17l.4432.6496 2.3436 3.5214.1214 1.0807-.17.3521-.6071.2125-.6679-.1214-1.3721-1.9246L14.38 17.959l-1.1414-1.9428-.1397.079-.674 7.2552-.3156.3703-.7286.2793-.6071-.4614-.3218-.7468.3218-1.4753.3886-1.9246.3157-1.53.2853-1.9004.17-.6314-.0121-.0425-.1397.0182-1.4328 1.9672-2.1796 2.9446-1.7243 1.8456-.4128.164-.7164-.3704.0667-.6618.4008-.5889 2.386-3.0357 1.4389-1.882.929-1.0868-.0062-.1579h-.0546l-6.3385 4.1164-1.1293.1457-.4857-.4554.0608-.7467.2307-.2429 1.9064-1.3114Z',
  openai: 'M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z',
  opencode: 'M22 24H2V0h20zM17 4.8H7v14.4h10z',
  mistral: 'M17.143 3.429v3.428h-3.429v3.429h-3.428V6.857H6.857V3.43H3.43v13.714H0v3.428h10.286v-3.428H6.857v-3.429h3.429v3.429h3.429v-3.429h3.428v3.429h-3.428v3.428H24v-3.428h-3.43V3.429z',
  gemini: 'M11.04 19.32Q12 21.51 12 24q0-2.49.93-4.68.96-2.19 2.58-3.81t3.81-2.55Q21.51 12 24 12q-2.49 0-4.68-.93a12.3 12.3 0 0 1-3.81-2.58 12.3 12.3 0 0 1-2.58-3.81Q12 2.49 12 0q0 2.49-.96 4.68-.93 2.19-2.55 3.81a12.3 12.3 0 0 1-3.81 2.58Q2.49 12 0 12q2.49 0 4.68.96 2.19.93 3.81 2.55t2.55 3.81',
  layers: 'M12 1 0 7l12 6 12-6zm-9.6 9.8L0 12l12 6 12-6-2.4-1.2L12 15.6zm0 5L0 17l12 6 12-6-2.4-1.2L12 20.6z',
};

const PROVIDERS = new Map([
  ['claude', 'claude'], ['claude-code', 'claude'],
  ['codex', 'openai'], ['openai', 'openai'],
  ['opencode', 'opencode'], ['opencode-go', 'opencode'],
  ['mistral', 'mistral'], ['mistral-api', 'mistral'],
  ['gemini', 'gemini'], ['gemini-cli', 'gemini'],
]);
const PROVIDER_NAMES = { claude: 'Claude', 'claude-code': 'Claude Code', codex: 'Codex', openai: 'OpenAI', opencode: 'OpenCode', 'opencode-go': 'OpenCode Go', mistral: 'Mistral', 'mistral-api': 'Mistral API', gemini: 'Gemini', 'gemini-cli': 'Gemini CLI' };

/** Display name of a quota provider id; ids this client does not know show as sent. */
export const providerLabel = (id) => PROVIDER_NAMES[id] ?? (id || 'Unknown');

// A model's peer is its busiest provider. A provider's peer is a model.
export function providerMark(group, kind) {
  if (group === null) return { glyph: 'layers', label: kind === 'model' ? 'Other models' : 'Other providers' };
  const name = (kind === 'provider' ? group?.name : group?.peer)?.trim();
  if (!name) return { glyph: 'layers', label: 'Unknown provider' };
  const label = kind === 'model' && group.peers > 1 ? `Top provider: ${name} (${group.peers} providers)` : `Provider: ${name}`;
  return { glyph: PROVIDERS.get(name.toLowerCase()) ?? 'layers', label };
}

function modelMark(p, model) {
  return providerMark(model === null ? null : p.topModels.find((g) => g.name === model), 'model');
}

function providerIcon({ glyph, label }, color = 'var(--sub)') {
  return s(
    'svg',
    { class: 'ag-provider', viewBox: '0 0 24 24', role: 'img', 'aria-label': label, style: { fill: color } },
    s('title', {}, label),
    s('path', { d: GLYPHS[glyph] }),
    glyph === 'opencode' ? s('rect', { x: 7, y: 10, width: 10, height: 9.2, opacity: 0.4 }) : null,
  );
}

const peerText = (g) => (g.peer ? `${g.peer}${g.peers > 1 ? ` +${g.peers - 1}` : ''}` : '—');

function since(date, now = Date.now()) {
  const secs = Math.max(0, Math.round((now - date.getTime()) / 1000));
  return secs < 3 ? 'just now' : secs < 60 ? `${secs}s ago` : ago(date, now);
}

/** Up to five labelled buckets on round UTC boundaries: 6 hours apart for hourly data, days otherwise. */
export function xTicks(p) {
  const unit = p.step < 86400 && p.n * p.step <= 2 * 86400 ? 6 * 3600 : 86400;
  const marks = [];
  for (let j = 0; j < p.n; j++) if ((p.from + j * p.step) % unit === 0) marks.push(j);
  const every = Math.max(1, Math.ceil(marks.length / 5));
  return marks
    .filter((_, i) => i % every === 0)
    .map((j) => {
      const d = new Date((p.from + j * p.step) * 1000);
      return { j, text: unit < 86400 ? `${String(d.getUTCHours()).padStart(2, '0')}:00` : utcDay(d.getTime()) };
    });
}

function bucketLabel(p, j) {
  const t = p.from + j * p.step;
  if (p.step >= 86400) return dayLabel(t);
  const d = new Date(t * 1000);
  const hh = (x) => `${String(x.getUTCHours()).padStart(2, '0')}:00`;
  return `${p.step > 3600 ? `${utcDay(t * 1000)} ` : ''}${hh(d)}–${hh(new Date((t + p.step) * 1000))}`;
}

const hourLabel = (t) => `${String(new Date(t * 1000).getUTCHours()).padStart(2, '0')}:00`;
const dayLabel = (t) => new Date(t * 1000).toLocaleDateString([], { weekday: 'short', month: 'short', day: 'numeric', timeZone: 'UTC' });

// ---- quota helpers (tested) ---------------------------------------------

/** A limit at or under LOW_PCT left is low; at or under WARN_PCT it is running down. */
export const LOW_PCT = 10;
export const WARN_PCT = 25;
const STATUS_RANK = { error: 0, stale: 1, loading: 2, ok: 2 };

export const quotaLevel = (pct) => (pct === null ? '' : pct <= LOW_PCT ? 'crit' : pct <= WARN_PCT ? 'warn' : 'ok');

/** The smallest remaining share over an account's limits, or null when none reports one. */
export function lowestPct(a) {
  const known = a.windows.map((w) => w.pct).filter((v) => v !== null);
  return known.length ? Math.min(...known) : null;
}

function nextReset(a) {
  const times = a.windows.map((w) => w.resetsAt?.getTime()).filter(Number.isFinite);
  return times.length ? Math.min(...times) : null;
}

/** Counts for the header. Attention is an account that failed or went stale; low is a limit nearly used up. */
export function quotaSummary(accounts) {
  return {
    total: accounts.length,
    loaded: accounts.filter((a) => a.status === 'ok').length,
    attention: accounts.filter((a) => a.status === 'error' || a.status === 'stale').length,
    low: accounts.filter((a) => (lowestPct(a) ?? 100) <= LOW_PCT).length,
  };
}

/** Provider filters with account counts, by display name. */
export function quotaProviders(accounts) {
  const counts = new Map();
  for (const a of accounts) counts.set(a.provider, (counts.get(a.provider) ?? 0) + 1);
  return [...counts]
    .map(([id, count]) => ({ id, label: providerLabel(id), count, glyph: PROVIDERS.get(id) ?? 'layers' }))
    .sort((a, b) => a.label.localeCompare(b.label));
}

/** Every word of the query must appear in the account's name, plan, provider, status or limit names. */
export function quotaMatches(a, query) {
  const hay = [a.label, a.plan, a.provider, providerLabel(a.provider), a.status, ...a.windows.map((w) => w.label)].join('\n').toLowerCase();
  return query.toLowerCase().split(/\s+/).filter(Boolean).every((word) => hay.includes(word));
}

/** Accounts for one provider filter, search and sort. Unknown values sort last. */
export function quotaView(accounts, { provider = '', query = '', sort = 'attention' } = {}) {
  const last = (v) => v ?? Infinity;
  const name = (a, b) => a.label.localeCompare(b.label) || a.id.localeCompare(b.id);
  const left = (a, b) => last(lowestPct(a)) - last(lowestPct(b));
  const by = {
    attention: (a, b) => STATUS_RANK[a.status] - STATUS_RANK[b.status] || left(a, b) || name(a, b),
    left: (a, b) => left(a, b) || name(a, b),
    reset: (a, b) => last(nextReset(a)) - last(nextReset(b)) || name(a, b),
    provider: (a, b) => providerLabel(a.provider).localeCompare(providerLabel(b.provider)) || name(a, b),
    name,
  };
  return accounts.filter((a) => (!provider || a.provider === provider) && quotaMatches(a, query)).sort(by[sort] ?? by.attention);
}

/**
 * The ids from `pending` whose refresh has not visibly finished: still loading, or unchanged since
 * the request and never seen loading. Ids seen loading are added to `seen`.
 */
export function unsettled(before, after, pending, seen) {
  const at = (a) => a.updatedAt?.getTime() ?? 0;
  const was = new Map(before.accounts.map((a) => [a.id, a]));
  const now = new Map(after.accounts.map((a) => [a.id, a]));
  return new Set(
    [...pending].filter((id) => {
      const a = now.get(id);
      const b = was.get(id);
      if (!a) return false;
      if (a.status === 'loading') return seen.add(id), true;
      return !seen.has(id) && Boolean(b) && b.status === a.status && at(b) === at(a);
    }),
  );
}

/**
 * One line on a refresh: what was asked for and, apart from that, how many new readings have been
 * seen. `label` names a single account; without it the refresh was for `total` accounts.
 */
export function refreshText({ phase, total, fresh, label = null }) {
  const what = label ?? `${total} account${total === 1 ? '' : 's'}`;
  if (phase === 'sending') return `Requesting a refresh for ${what}…`;
  const count = `${fresh} of ${total} new reading${total === 1 ? '' : 's'}`;
  if (phase === 'waiting') return label ? `Refresh requested for ${label}. Waiting for its new reading.` : `Refresh requested for ${what}. ${count} so far.`;
  if (!total) return 'Refresh requested.';
  if (fresh === total) return label ? `New reading for ${label}.` : `New readings for all ${total} accounts.`;
  return `Refresh was requested for ${what}, but ${label ? 'no new reading has arrived' : `only ${count} arrived`}. The publisher skips an account it read in the last minute.`;
}

/** 12, 12.5, 0.25, 1,250: at most two decimals, none when whole. */
export function amountText(n) {
  if (n === null || !Number.isFinite(n)) return '—';
  return n.toLocaleString('en-US', { maximumFractionDigits: Math.abs(n) > 0 && Math.abs(n) < 0.01 ? 4 : 2 });
}

/** Remaining share: whole percent, one decimal under ten, and never a rounded-up zero. */
export function leftText(pct) {
  if (pct === 0 || pct === 100) return `${pct}%`;
  if (pct < 0.1) return '<0.1%';
  return `${pct < 10 ? Math.round(pct * 10) / 10 : Math.min(99, Math.round(pct))}%`;
}

/** Absolute amounts of a limit, only from what the publisher sent. */
export function windowAmounts(w) {
  const unit = w.unit ? ` ${w.unit}` : '';
  if (w.remaining !== null && w.limit !== null) return `${amountText(w.remaining)} of ${amountText(w.limit)}${unit}`;
  if (w.remaining !== null) return `${amountText(w.remaining)}${unit} left`;
  if (w.limit !== null) return `${amountText(w.limit)}${unit} limit`;
  return '';
}

/** "Dec 14, 04:19 · in 4h": the exact local time, the year when it is not this one, and the distance (whole days from two days out). */
export function whenText(date, now = Date.now(), timeZone = undefined) {
  const year = (d) => new Intl.DateTimeFormat('en-US', { year: 'numeric', timeZone }).format(d);
  const exact = date.toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23', year: year(date) === year(new Date(now)) ? undefined : 'numeric', timeZone });
  const secs = Math.abs(now - date.getTime()) / 1000;
  const span = secs >= 2 * 86400 ? `${Math.round(secs / 86400)}d` : duration(secs);
  // The distance never wraps apart from its "in" or "ago".
  return `${exact} · ${(secs < 45 ? 'now' : date.getTime() > now ? `in ${span}` : `${span} ago`).replaceAll(' ', '\u00a0')}`;
}

// ---- cost helpers (tested) ----------------------------------------------

/** $1,402.25, $0.00 for priced traffic that cost nothing, <$0.01, and — when nothing was priced. */
export function usdText(usd) {
  if (usd === null || !Number.isFinite(usd)) return '—';
  if (usd > 0 && usd < 0.01) return '<$0.01';
  return `$${usd.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

/** How much of the traffic an estimate covers. `partial` means the amount leaves requests out. */
export function costCoverage(cost, requests) {
  if (cost.usd === null) return { partial: false, share: requests ? 0 : null, text: requests ? `none of ${full(requests)} requests has a list price` : 'no requests' };
  return { partial: cost.priced < requests, share: requests ? cost.priced / requests : null, text: `${full(cost.priced)} of ${full(requests)} requests priced` };
}

// ---- pure helpers (tested) ----------------------------------------------

const sum = (a) => a.reduce((x, y) => x + y, 0);
const ZERO = () => ({ input: 0, output: 0, cacheRead: 0, cacheWrite: 0, reasoning: 0 });

/** Input, cache reads, cache writes and output. Output already holds the reasoning tokens. */
export const processed = (t) => t.input + t.cacheRead + t.cacheWrite + t.output;

/** The metric on a period, a model or provider group, or a breakdown row. */
export const valueOf = (metric, x) => (metric === 'tokens' ? processed(x.tokens) : metric === 'requests' ? x.requests : x.failures);

/** The metric per bucket of one series. */
export function bucketsOf(metric, x) {
  if (metric === 'requests') return x.requests;
  if (metric === 'errors') return x.failures;
  return x.input.map((v, j) => v + x.cacheRead[j] + x.cacheWrite[j] + x.output[j]);
}

/**
 * Rank list rows: one per series (top models, then the rest), sorted by the metric with the
 * rest last. `index` keeps the series color.
 */
export function ranking(p, metric) {
  const total = valueOf(metric, p);
  const rows = p.series.map((x, index) => {
    const value = sum(bucketsOf(metric, x));
    return { model: x.model, index, value, requests: sum(x.requests), failures: sum(x.failures), share: total ? value / total : null };
  });
  return rows
    .filter((r) => r.model !== null)
    .sort((a, b) => b.value - a.value || a.index - b.index)
    .concat(rows.filter((r) => r.model === null && r.requests > 0));
}

/** Additive counts of everything outside the listed groups. */
export function remainder(p, groups) {
  const left = (f) => Math.max(0, f(p) - sum(groups.map(f)));
  const priced = left((x) => x.cost.priced);
  return {
    name: '',
    // A group without priced requests adds nothing to the period estimate, so it subtracts nothing.
    cost: priced > 0 && p.cost.usd !== null ? { usd: left((x) => x.cost.usd ?? 0), priced } : { usd: null, priced: 0 },
    requests: left((x) => x.requests),
    failures: left((x) => x.failures),
    noResponse: left((x) => x.noResponse),
    tokens: Object.fromEntries(Object.keys(p.tokens).map((k) => [k, left((x) => x.tokens[k])])),
    ttfb50: null,
    peer: '',
    peers: 0,
  };
}

/**
 * Breakdown rows, newest first: hours for 24 h, UTC days otherwise, from the first row with
 * requests. With a model, only its series counts. `partial` marks a day the window or the clock
 * cuts short.
 */
export function dayRows(p, model = null, now = Date.now() / 1000) {
  const series = model === null ? p.series : p.series.filter((x) => x.model === model);
  const daily = p.key !== '24h';
  const rows = new Map();
  for (let j = 0; j < p.n; j++) {
    const t = p.from + j * p.step;
    const key = daily ? Math.floor(t / 86400) * 86400 : t;
    const r = rows.get(key) ?? { t: key, requests: 0, failures: 0, noResponse: 0, tokens: ZERO(), partial: '' };
    for (const x of series) {
      r.requests += x.requests[j];
      r.failures += x.failures[j];
      r.tokens.input += x.input[j];
      r.tokens.cacheRead += x.cacheRead[j];
      r.tokens.cacheWrite += x.cacheWrite[j];
      r.tokens.output += x.output[j];
      r.tokens.reasoning += x.reasoning[j];
    }
    rows.set(key, r);
  }
  const out = [...rows.values()];
  const first = out.findIndex((r) => r.requests > 0);
  if (first < 0) return [];
  for (const r of out) {
    const end = r.t + (daily ? 86400 : p.step);
    if (daily && r.t < p.from) r.partial = `from ${String(new Date(p.from * 1000).getUTCHours()).padStart(2, '0')}:00`;
    else if (end > now) r.partial = 'so far';
  }
  return out.slice(first).reverse();
}

/**
 * Outcome segments. A period has 2xx counts and failure codes; a model group has only failures
 * and no-response counts, so the rest of its requests show as answered.
 */
export function outcomeParts(x) {
  const whole = x.ok !== undefined;
  const parts = whole ? [{ label: 'OK', count: x.ok, color: 'var(--ok)' }] : [];
  let coded = 0;
  for (const c of x.statuses ?? []) {
    coded += c.count;
    const color = c.code === 429 ? 'var(--warn)' : c.code >= 500 ? 'var(--crit)' : 'color-mix(in srgb, var(--crit) 55%, var(--bg))';
    parts.push({ label: codeLabel(c.code), count: c.count, color });
  }
  if (x.failures > coded) parts.push({ label: coded ? 'Other failures' : 'Failed', count: x.failures - coded, color: 'color-mix(in srgb, var(--crit) 40%, var(--bg))' });
  parts.push({ label: 'No response', count: x.noResponse, color: 'var(--faint)' });
  const rest = x.requests - (x.ok ?? 0) - x.failures - x.noResponse;
  if (rest > 0) parts.push(whole ? { label: 'Other status', count: rest, color: 'var(--line-2)' } : { label: 'Answered', count: rest, color: 'var(--ok)' });
  return parts.filter((p) => p.count > 0 || p.label === 'No response');
}

/** Axis maximum and step for a peak: about three whole steps of a round number, never below 1. */
export function scale(peak) {
  if (!(peak > 0)) return { max: 1, step: 1 };
  const raw = peak / 3;
  const p = 10 ** Math.floor(Math.log10(raw));
  const step = Math.max(1, [1, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].map((f) => f * p).find((x) => x >= raw && Number.isInteger(x)));
  return { max: Math.ceil(peak / step) * step, step };
}

export const seriesColor = (i, rest = false) => (rest ? 'var(--faint)' : `var(--series-${(i % 6) + 1})`);

/** 6.10B, 646.6M, 446k, 9,512. */
export function compact(n) {
  if (!Number.isFinite(n)) return '—';
  const a = Math.abs(n);
  if (a >= 1e12) return `${(n / 1e12).toFixed(2)}T`;
  if (a >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
  if (a >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (a >= 1e4) return `${Math.round(n / 1e3)}k`;
  return full(n);
}

export const full = (n) => (Number.isFinite(n) ? Math.round(n).toLocaleString('en-US') : '—');

/** One decimal; shares too small or too close to whole to round honestly say so. */
export function pctText(f) {
  if (f === null || f === undefined || !Number.isFinite(f)) return '—';
  const v = f * 100;
  if (v === 0 || v === 100) return `${v}%`;
  if (v < 0.1) return '<0.1%';
  if (v > 99.9 && v < 100) return '>99.9%';
  return `${v.toFixed(1)}%`;
}

/** Milliseconds as seconds: 1.42, 12.3, 140. */
export function secs(ms) {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return '—';
  const v = ms / 1000;
  return v < 10 ? v.toFixed(2) : v < 100 ? v.toFixed(1) : String(Math.round(v));
}

/** CPU seconds as 41m 12s or 29s. */
export function cpuTime(v) {
  if (v === null || !Number.isFinite(v)) return '—';
  const t = Math.round(v);
  const hr = Math.floor(t / 3600);
  const m = Math.floor((t % 3600) / 60);
  const sec = String(t % 60).padStart(2, '0');
  return hr ? `${hr}h ${String(m).padStart(2, '0')}m` : m ? `${m}m ${sec}s` : `${t}s`;
}
