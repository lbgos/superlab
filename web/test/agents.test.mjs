import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeTraffic, normalizeQuotas } from '../js/api.js';
import { providerMark, ranking, remainder, dayRows, outcomeParts, processed, valueOf, bucketsOf, coverText, xTicks, pctText, compact, scale } from '../js/views/agents.js';
import { usdText, costCoverage, quotaSummary, quotaProviders, quotaView, quotaLevel, lowestPct, leftText, windowAmounts, amountText, whenText, unsettled, refreshText } from '../js/views/agents.js';

const DAY = 86400;
const FROM = 1765584000 - 6 * 3600; // 2025-12-12 18:00 UTC
const tokens = (input, output, cache_read, cache_write, reasoning = 0) => ({ input, output, cache_read, cache_write, reasoning });
const series = (model, requests, failures, k = 10) => ({
  model,
  requests,
  failures,
  input: requests.map((r) => r * k),
  output: requests.map((r) => r * 2),
  cache_read: requests.map((r) => r * 100),
  cache_write: requests.map(() => 1),
  reasoning: requests.map(() => 0),
});

/** Four 6-hour buckets across two UTC days; every count adds up to the totals. */
function wire() {
  return {
    newest_at: FROM + 19 * 3600,
    periods: [
      {
        key: '7d',
        from: FROM,
        step_secs: 6 * 3600,
        buckets: 4,
        oldest_at: FROM + 7 * 3600,
        requests: 60,
        ok: 52,
        failures: 5,
        no_response: 2,
        tokens: tokens(600, 120, 6000, 12, 30),
        models: 4,
        providers: 2,
        latency: { ttfb_p50_ms: 1420, ttfb_p95_ms: null, duration_p50_ms: 9000, duration_p95_ms: 31000 },
        statuses: [{ status: 429, count: 3 }],
        top_models: [
          { name: 'opus', requests: 40, failures: 1, no_response: 2, tokens: tokens(400, 80, 4000, 8), ttfb_p50_ms: 1300, peer: 'claude', peers: 1 },
          { name: 'sol', requests: 15, failures: 4, no_response: 0, tokens: tokens(150, 30, 1500, 3), ttfb_p50_ms: null, peer: 'codex', peers: 2 },
        ],
        top_providers: [],
        series: [series('opus', [0, 10, 10, 20], [0, 0, 1, 0]), series('sol', [0, 5, 5, 5], [0, 2, 2, 0]), series(null, [0, 0, 5, 0], [0, 0, 0, 0])],
      },
      { key: 'bad', from: 0, step_secs: 0, buckets: 4 },
    ],
  };
}

const period = () => normalizeTraffic(wire()).periods[0];

test('traffic normalizes the wire shape and drops broken periods', () => {
  const t = normalizeTraffic(wire());
  assert.equal(t.periods.length, 1);
  const p = t.periods[0];
  assert.equal(t.newest.getTime(), (FROM + 19 * 3600) * 1000);
  assert.deepEqual([p.step, p.n, p.noResponse, p.tokens.cacheRead, p.latency.ttfb95], [21600, 4, 2, 6000, null]);
  assert.deepEqual([p.topModels[1].peer, p.topModels[1].peers, p.topModels[0].noResponse], ['codex', 2, 2]);
  assert.deepEqual(p.series[2].cacheRead, [0, 0, 500, 0]);
  // Hostile input never throws or grows past its bucket count.
  const odd = normalizeTraffic({ periods: [{ key: 'x', step_secs: 60, buckets: 2, series: [{ requests: ['-4', 'x', 9] }] }] });
  assert.deepEqual(odd.periods[0].series[0].requests, [0, 0]);
});

test('provider glyphs follow the reported provider, including a model’s top peer', () => {
  const [opus, sol] = period().topModels;
  assert.deepEqual(providerMark(opus, 'model'), { glyph: 'claude', label: 'Provider: claude' });
  assert.deepEqual(providerMark(sol, 'model'), { glyph: 'openai', label: 'Top provider: codex (2 providers)' });
  const group = { name: 'OpenCode-Go', peer: 'codex' };
  assert.equal(providerMark(group, 'provider').glyph, 'opencode');
  assert.equal(providerMark(group, 'model').glyph, 'openai');
  assert.equal(providerMark({ name: 'mistral-api' }, 'provider').glyph, 'mistral');
});

test('grouped or unknown traffic gets a neutral icon even for familiar model names', () => {
  assert.deepEqual(providerMark(null, 'model'), { glyph: 'layers', label: 'Other models' });
  assert.deepEqual(providerMark(null, 'provider'), { glyph: 'layers', label: 'Other providers' });
  assert.deepEqual(providerMark(undefined, 'model'), { glyph: 'layers', label: 'Unknown provider' });
  for (const peer of ['', 'other', 'codex-proxy', 'claude/openai', 'constructor']) {
    assert.equal(providerMark({ name: 'claude', peer }, 'model').glyph, 'layers');
  }
});

test('ranking orders models by the metric and keeps the rest last', () => {
  const p = period();
  const byTokens = ranking(p, 'tokens');
  assert.deepEqual(byTokens.map((r) => r.model), ['opus', 'sol', null]);
  assert.equal(byTokens[0].value, sum(bucketsOf('tokens', p.series[0])));
  const byErrors = ranking(p, 'errors');
  assert.deepEqual(byErrors.map((r) => [r.model, r.value, r.index]), [['sol', 4, 1], ['opus', 1, 0], [null, 0, 2]]);
  assert.equal(byErrors[0].share, 4 / 5);
  // The rest row only appears when it has requests.
  const quiet = { ...p, series: p.series.map((x) => (x.model === null ? { ...x, requests: [0, 0, 0, 0] } : x)) };
  assert.ok(ranking(quiet, 'requests').every((r) => r.model !== null));
});

test('remainder and processed tokens add up', () => {
  const p = period();
  const rest = remainder(p, p.topModels);
  assert.deepEqual([rest.requests, rest.failures, rest.noResponse, rest.tokens.input], [5, 0, 0, 50]);
  assert.equal(processed(p.tokens), 600 + 6000 + 12 + 120);
  assert.equal(valueOf('tokens', p), processed(p.tokens));
  assert.equal(valueOf('errors', p.topModels[1]), 4);
});

test('day rows sum buckets per UTC day, newest first, from the first request', () => {
  const p = period();
  // The first day holds only the empty 18:00 bucket, so the table starts at the second.
  const rows = dayRows(p, null, FROM + 20 * 3600);
  assert.deepEqual(rows.map((r) => [r.t, r.requests, r.failures, r.partial]), [[FROM + 6 * 3600, 60, 5, 'so far']]);
  assert.equal(rows[0].tokens.cacheRead, 6000);
  const early = dayRows({ ...p, series: [series('opus', [3, 0, 0, 1], [0, 0, 0, 0])].map((x) => normalizeTraffic({ periods: [{ ...wire().periods[0], series: [x] }] }).periods[0].series[0]) }, null, FROM + 20 * 3600);
  assert.deepEqual(early.map((r) => [r.requests, r.partial]), [[1, 'so far'], [3, 'from 18:00']]);
  assert.equal(dayRows(p, 'sol')[0].requests, 15);
  assert.deepEqual(dayRows({ ...p, series: [] }), []);
});

test('outcome parts cover every request exactly once', () => {
  const p = period();
  const parts = outcomeParts(p);
  assert.deepEqual(parts.map((x) => [x.label, x.count]), [['OK', 52], ['429 Rate limited', 3], ['Other failures', 2], ['No response', 2], ['Other status', 1]]);
  assert.equal(sum(parts.map((x) => x.count)), p.requests);
  const g = outcomeParts(p.topModels[1]);
  assert.deepEqual(g.map((x) => [x.label, x.count]), [['Failed', 4], ['No response', 0], ['Answered', 11]]);
});

test('cover text names the logged range and freshness', () => {
  const p = period();
  const now = (FROM + 20 * 3600) * 1000;
  assert.match(coverText(p, new Date(now - 40_000), now), /^Requests CLIProxy logged, Dec 13 to Dec 13\. .* Last request logged 40s ago\.$/);
  assert.match(coverText({ ...p, requests: 0 }, null, now), /^CLIProxy logged no requests in the last 7 days\.$/);
});

test('axis ticks sit on UTC day boundaries', () => {
  const week = { from: 1765584000 - 6 * 3600, step: 21600, n: 28 };
  const t = xTicks(week);
  assert.ok(t.length >= 3 && t.length <= 5);
  for (const { j } of t) assert.equal((week.from + j * week.step) % DAY, 0);
  assert.deepEqual(xTicks({ from: 1765584000, step: 3600, n: 24 }).map((x) => x.text), ['00:00', '06:00', '12:00', '18:00']);
});

test('numbers read like the mock and never round small shares to zero', () => {
  assert.deepEqual([pctText(0.0004), pctText(0.006), pctText(0), pctText(1), pctText(0.99995), pctText(null)], ['<0.1%', '0.6%', '0%', '100%', '>99.9%', '—']);
  assert.deepEqual([compact(6.1e9), compact(646.6e6), compact(446e3), compact(9512)], ['6.10B', '646.6M', '446k', '9,512']);
  assert.deepEqual(scale(170e6), { max: 180e6, step: 60e6 });
  assert.deepEqual(scale(4), { max: 4, step: 2 });
  assert.deepEqual(scale(0), { max: 1, step: 1 });
});

function sum(a) {
  return a.reduce((x, y) => x + y, 0);
}

// ---- cost -----------------------------------------------------------------

test('an estimate keeps unpriced traffic apart from priced traffic that cost nothing', () => {
  const w = wire();
  const p0 = w.periods[0];
  p0.cost = { estimated_usd: 12.5, priced_requests: 45 };
  p0.top_models[0].cost = { estimated_usd: 0, priced_requests: 40 };
  p0.top_models[1].cost = { estimated_usd: null, priced_requests: 0 };
  const p = normalizeTraffic(w).periods[0];
  assert.deepEqual(p.cost, { usd: 12.5, priced: 45 });
  assert.deepEqual(p.topModels[0].cost, { usd: 0, priced: 40 });
  assert.deepEqual(p.topModels[1].cost, { usd: null, priced: 0 });
  assert.deepEqual([usdText(0), usdText(null), usdText(0.004), usdText(1402.251)], ['$0.00', '—', '<$0.01', '$1,402.25']);
  assert.deepEqual(costCoverage(p.cost, p.requests), { partial: true, share: 0.75, text: '45 of 60 requests priced' });
  assert.equal(costCoverage(p.topModels[0].cost, 40).partial, false);
  assert.deepEqual(costCoverage(p.topModels[1].cost, 15), { partial: false, share: 0, text: 'none of 15 requests has a list price' });
});

test('a missing, malformed or overcounted estimate never becomes a number', () => {
  const cost = (c, requests = 10) => {
    const w = wire();
    Object.assign(w.periods[0], { requests, cost: c });
    return normalizeTraffic(w).periods[0].cost;
  };
  for (const bad of [undefined, null, 'x', { estimated_usd: '3', priced_requests: 2 }, { estimated_usd: -1, priced_requests: 2 }, { estimated_usd: 3, priced_requests: 0 }, { estimated_usd: NaN, priced_requests: 2 }]) {
    assert.deepEqual(cost(bad), { usd: null, priced: 0 }, JSON.stringify(bad));
  }
  assert.deepEqual(cost({ estimated_usd: 3, priced_requests: 99 }), { usd: 3, priced: 10 });
});

test('the remainder row carries the estimate the listed groups leave over', () => {
  const w = wire();
  w.periods[0].cost = { estimated_usd: 12.5, priced_requests: 45 };
  w.periods[0].top_models[0].cost = { estimated_usd: 10, priced_requests: 40 };
  const p = normalizeTraffic(w).periods[0];
  assert.deepEqual(remainder(p, p.topModels).cost, { usd: 2.5, priced: 5 });
  p.cost = { usd: 10, priced: 40 };
  assert.deepEqual(remainder(p, p.topModels).cost, { usd: null, priced: 0 });
});

// ---- quotas ---------------------------------------------------------------

const NOW = 1797200000;
const quotaWire = () => ({
  updated_at: NOW - 30,
  stale: false,
  can_refresh_all: true,
  accounts: [
    { id: 'a', provider: 'Claude', label: 'studio', plan: 'Team', status: 'ok', updated_at: NOW - 30, resets_remaining: 1, extra_usage: { enabled: false }, windows: [{ label: '5-hour limit', remaining_pct: 96, resets_at: NOW + 4 * 3600 }, { label: '7-day limit', remaining_pct: 8, resets_at: NOW + 17 * 3600 }], can_refresh: true, can_reset: true },
    { id: 'b', provider: 'codex', label: 'bench', plan: 'Plus', status: 'error', error: '401 token expired', windows: [], can_refresh: true, can_reset: false },
    { id: 'c', provider: 'plugin-x', label: 'sandbox', status: 'ok', credits: 0, model_count: 63, windows: [{ label: 'API', remaining: 7.2, limit: 10, unit: 'USD', resets_at: NOW + 18 * 86400 }, { label: 'Tokens', limit: 5000 }], can_refresh: false, can_reset: false },
    { id: 'd', provider: 'codex', label: 'archive', status: 'paused', windows: [{ label: 'Weekly limit', remaining_pct: 140 }], can_refresh: true },
    { label: 'no id', provider: 'codex', status: 'ok', windows: [] },
  ],
});
const quotas = () => normalizeQuotas(quotaWire());

test('quotas keep what the publisher sent and nothing it did not', () => {
  const q = quotas();
  assert.deepEqual([q.accounts.length, q.stale, q.canRefreshAll, q.updatedAt.getTime()], [4, false, true, (NOW - 30) * 1000]);
  const [a, b, c, d] = q.accounts;
  assert.deepEqual([a.provider, a.plan, a.resetsRemaining, a.credits, a.renewalAt, a.modelCount], ['claude', 'Team', 1, null, null, null]);
  assert.deepEqual(a.extraUsage, { enabled: false, spent: null, limit: null, unit: '' });
  assert.equal('canReset' in a, false);
  assert.deepEqual([b.status, b.error, b.extraUsage], ['error', '401 token expired', null]);
  assert.deepEqual([c.credits, c.modelCount, c.canRefresh], [0, 63, false]);
  assert.deepEqual([c.windows[0].pct, c.windows[1].pct], [72, null]);
  assert.deepEqual([windowAmounts(c.windows[0]), windowAmounts(c.windows[1]), windowAmounts(a.windows[0])], ['7.2 of 10 USD', '5,000 limit', '']);
  assert.deepEqual([d.status, d.windows[0].pct], ['stale', 100]);
});

test('quota header counts, provider filters and levels', () => {
  const q = quotas();
  assert.deepEqual(quotaSummary(q.accounts), { total: 4, loaded: 2, attention: 2, low: 1 });
  assert.deepEqual(quotaProviders(q.accounts).map((g) => [g.id, g.label, g.count, g.glyph]), [['claude', 'Claude', 1, 'claude'], ['codex', 'Codex', 2, 'openai'], ['plugin-x', 'plugin-x', 1, 'layers']]);
  assert.deepEqual([lowestPct(q.accounts[0]), lowestPct(q.accounts[1])], [8, null]);
  assert.deepEqual([0, 10, 10.1, 25, 26, null].map(quotaLevel), ['crit', 'crit', 'warn', 'warn', 'ok', '']);
  assert.deepEqual([0, 0.04, 0.96, 9.94, 67.4, 99.7, 100].map(leftText), ['0%', '<0.1%', '1%', '9.9%', '67%', '99%', '100%']);
});

test('quota search, provider filter and sort', () => {
  const { accounts } = quotas();
  const ids = (o) => quotaView(accounts, o).map((a) => a.id);
  assert.deepEqual(ids({}), ['b', 'd', 'a', 'c']);
  assert.deepEqual(ids({ sort: 'left' }), ['a', 'c', 'd', 'b']);
  assert.deepEqual(ids({ sort: 'reset' }), ['a', 'c', 'd', 'b']);
  assert.deepEqual(ids({ sort: 'provider' }), ['a', 'd', 'b', 'c']);
  assert.deepEqual(ids({ sort: 'name' }), ['d', 'b', 'c', 'a']);
  assert.deepEqual(ids({ provider: 'codex' }), ['b', 'd']);
  assert.deepEqual(ids({ query: 'TEAM' }), ['a']);
  assert.deepEqual(ids({ query: 'codex plus' }), ['b']);
  assert.deepEqual(ids({ query: 'weekly' }), ['d']);
  assert.deepEqual(ids({ query: 'nothing' }), []);
  assert.deepEqual(accounts.map((a) => a.id), ['a', 'b', 'c', 'd']);
});

test('a refresh counts as finished only when the server shows a new reading', () => {
  const before = quotas();
  const after = (edit) => {
    const w = quotaWire();
    edit(w.accounts);
    return normalizeQuotas(w);
  };
  const seen = new Set();
  const pending = new Set(['a']);
  assert.deepEqual([...unsettled(before, before, pending, seen)], ['a']);
  assert.deepEqual([...unsettled(before, after((x) => (x[0].status = 'loading')), pending, seen)], ['a']);
  assert.deepEqual([...seen], ['a']);
  assert.deepEqual([...unsettled(before, before, pending, seen)], []);
  assert.deepEqual([...unsettled(before, after((x) => (x[0].updated_at = NOW)), pending, new Set())], []);
  assert.deepEqual([...unsettled(before, after((x) => (x[0].status = 'error')), pending, new Set())], []);
  assert.deepEqual([...unsettled(before, after((x) => x.shift()), pending, new Set())], []);
  assert.deepEqual([...unsettled(before, after((x) => (x[1].updated_at = NOW)), new Set(['a', 'b']), new Set())], ['a']);
});

test('a refresh line says what was requested and what was observed', () => {
  assert.equal(refreshText({ phase: 'sending', total: 1, fresh: 0, label: 'Codex fedcba' }), 'Requesting a refresh for Codex fedcba…');
  assert.equal(refreshText({ phase: 'waiting', total: 1, fresh: 0, label: 'Codex fedcba' }), 'Refresh requested for Codex fedcba. Waiting for its new reading.');
  assert.equal(refreshText({ phase: 'waiting', total: 7, fresh: 2 }), 'Refresh requested for 7 accounts. 2 of 7 new readings so far.');
  assert.equal(refreshText({ phase: 'done', total: 1, fresh: 1, label: 'Codex fedcba' }), 'New reading for Codex fedcba.');
  assert.equal(refreshText({ phase: 'done', total: 7, fresh: 7 }), 'New readings for all 7 accounts.');
  assert.match(refreshText({ phase: 'done', total: 1, fresh: 0, label: 'Codex fedcba' }), /^Refresh was requested for Codex fedcba, but no new reading has arrived\. The publisher skips/);
  assert.match(refreshText({ phase: 'done', total: 7, fresh: 6 }), /^Refresh was requested for 7 accounts, but only 6 of 7 new readings arrived\./);
  assert.equal(refreshText({ phase: 'done', total: 0, fresh: 0 }), 'Refresh requested.');
});

test('a snapshot that was never read has no time and no accounts', () => {
  const q = normalizeQuotas({ accounts: [], stale: true, error: 'Quota snapshot unavailable', can_refresh_all: false });
  assert.deepEqual([q.accounts.length, q.updatedAt, q.stale, q.error, q.canRefreshAll], [0, null, true, 'Quota snapshot unavailable', false]);
});

test('times read as an exact moment and a distance', () => {
  const now = NOW * 1000;
  const when = (secs) => whenText(new Date(now + secs * 1000), now, 'UTC').replaceAll('\u00a0', ' ');
  assert.equal(when(4 * 3600 + 120), 'Dec 14, 02:15 · in 4h 2m');
  assert.equal(when(-90), 'Dec 13, 22:11 · 1m ago');
  assert.equal(when(20), 'Dec 13, 22:13 · now');
  assert.equal(when(5 * 86400 + 23 * 3600), 'Dec 19, 21:13 · in 6d');
  assert.match(when(40 * 86400), /2027.* · in 40d$/);
  assert.deepEqual([12, 12.5, 0.256, 1250, 0.004, null].map(amountText), ['12', '12.5', '0.26', '1,250', '0.004', '—']);
});
