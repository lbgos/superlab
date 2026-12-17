import test from 'node:test';
import assert from 'node:assert/strict';
import { submitRun, forget } from '../js/views/jobs.js';
import { unconfirmed, batchChoices, placementIssue, jobsRoute, mapParams, forgeModel, routeLinks, routeKey, recipeLoad, findWorker, workerHref } from '../js/flow.js';

const route = (qs) => jobsRoute(new URLSearchParams(qs));

test('deep links pick the panel and its pins', () => {
  assert.deepEqual(route(''), { panel: 'map', repo: '', job: null, group: '', host: '', state: 'all' });
  assert.equal(route('view=queue').panel, 'forge');
  assert.deepEqual([route('repo=superlab').panel, route('repo=superlab').repo], ['forge', 'superlab']);
  assert.deepEqual([route('view=queue&job=128').panel, route('view=queue&job=128').job], ['forge', 128]);
  assert.equal(route('job=128').panel, 'forge', 'a job link alone opens Forge');
  assert.equal(route('job=12x').job, null);
  assert.equal(route('job=1000000000123').job, 1_000_000_000_123);
  assert.deepEqual(route('group=Media&host=hvx1&state=stop'), { panel: 'map', repo: '', job: null, group: 'media', host: 'hvx1', state: 'stop' });
  assert.equal(route('state=bogus').state, 'all');
});

test('workload params drop empty pins and the default state', () => {
  assert.deepEqual(mapParams({ group: 'media', host: '', state: 'all' }), { group: 'media' });
  assert.deepEqual(mapParams({ group: '', host: 'hvx1', state: 'stale' }), { host: 'hvx1', state: 'stale' });
});

const job = (id, repo, recipe, state) => ({ id, repo, recipe, state });

test('one offered repository and recipe make a complete route', () => {
  const f = forgeModel([], { repos: [{ name: 'superlab', recipes: ['check'] }], worker: 'builder' });
  assert.deepEqual(f.repos.map((r) => [r.name, r.offered, r.recipes.map((c) => c.name)]), [['superlab', true, ['check']]]);
  assert.equal(f.approved, 1);
  const [l] = routeLinks(f, { repos: { superlab: 40 }, recipes: { [routeKey('superlab', 'check')]: 50 }, worker: 60 });
  assert.deepEqual([l.a, l.b, l.d, l.has, l.count, l.marker], [40, 50, 60, 0, 1, null], 'an idle route is one faint strand');
});

test('forge splits active from finished and keeps routes for jobs submitted elsewhere', () => {
  const jobs = [job(4, 'cli-only', 'lint', 'queued'), job(3, 'superlab', 'check', 'running'), job(2, 'superlab', 'check', 'queued'), job(1, 'superlab', 'check', 'succeeded'), job(0, 'superlab', 'check', 'cancelled')];
  const f = forgeModel(jobs, { repos: [{ name: 'superlab', recipes: ['check', 'build'] }], worker: 'builder' });
  assert.deepEqual(f.active.map((j) => j.id), [4, 3, 2]);
  assert.deepEqual(f.finished.map((j) => j.id), [1, 0]);
  assert.deepEqual([f.running, f.queued, f.approved], [1, 2, 2]);
  assert.deepEqual(f.repos.map((r) => [r.name, r.offered, r.running, r.queued]), [['cli-only', false, 0, 1], ['superlab', true, 1, 1]]);
  const check = f.repos[1].recipes[0];
  assert.equal(recipeLoad(check), '1 run · 1 queued');
  const links = routeLinks(f, { repos: { 'cli-only': 10, superlab: 50 }, recipes: {}, worker: 40, filter: 'superlab' });
  assert.deepEqual(links.map((l) => [l.recipe, l.count, l.dash, l.low]), [['lint', 4, true, true], ['check', 10, false, false], ['build', 1, false, false]]);
});

const status = {
  hosts: [
    { id: 'hvx3', kind: 'proxmox', state: 'up' },
    { id: 'ct301', kind: 'linux', state: 'up' },
    { id: 'nas', kind: 'linux', state: 'down' },
  ],
  guests: [
    { id: 'hvx3/301', host: 'hvx3', name: 'builder', kind: 'ct', vmid: 301, template: false },
    { id: 'hvx3/302', host: 'hvx3', name: 'runner', kind: 'vm', vmid: 302, template: false },
  ],
};

test('the worker links to the real host or guest in Fleet', () => {
  const href = (name) => workerHref(findWorker(status, name));
  assert.equal(href('ct301'), '#/fleet?host=hvx3&guest=hvx3%2F301', 'a monitored guest opens on its Proxmox host');
  assert.equal(href('runner'), '#/fleet?host=hvx3&guest=hvx3%2F302', 'a guest name');
  assert.equal(href('vm302'), '#/fleet?host=hvx3&guest=hvx3%2F302');
  assert.equal(href('NAS'), '#/fleet?host=nas');
  assert.equal(href('elsewhere'), '');
  assert.equal(findWorker(status, ''), null);
});

const pool = ['source', 'web'].map((id) => ({
  id, online: true, recipes: ['source', 'web'].map((recipe) => ({ repo: 'app', recipe, eligible: recipe === id, reason: 'Low memory' })),
}));

test('batch choices are distinct and approved on the selected repository, automatic placement may split them', () => {
  const choices = batchChoices({ recipes: ['source', 'web', 'deploy'] }, ['source', 'other', 'web', 'source']);
  assert.deepEqual(choices, ['source', 'web']);
  assert.equal(placementIssue(pool, 'app', choices), '');
  assert.match(placementIssue(pool, 'app', choices, 'source'), /web.*Low memory/);
  assert.match(placementIssue(pool, 'app', choices, 'gone'), /unavailable/);
  assert.match(placementIssue(pool, 'other', choices), /source/);
  assert.match(placementIssue([pool[0], { ...pool[1], online: false }], 'app', choices), /web/);
  assert.match(placementIssue([], 'app', choices), /source/);
});

test('worker strands show only eligible routes and actual active assignments', () => {
  const f = forgeModel([{ ...job(1, 'app', 'source', 'running'), worker: 'source' }, { ...job(2, 'app', 'web', 'queued'), worker: 'web' }],
    { repos: [{ name: 'app', recipes: ['source', 'web'] }] });
  const routes = (machine) => routeLinks(f, { repos: { app: 20 }, recipes: {}, worker: 30, machine }).map((l) => [l.recipe, l.has, l.dash]);
  assert.deepEqual(routes(pool[0]), [['source', 1, false]]);
  assert.deepEqual(routes(pool[1]), [['web', 1, true]]);
  assert.deepEqual(routes({ ...pool[0], id: 'spare' }), [['source', 0, false]]);
  assert.deepEqual(routes({ ...pool[0], id: 'down', online: false }), []);
});

test('Forge retries reuse the same key until all workers confirm delivery', async () => {
  for (const recipes of [['validate'], ['validate', 'validate-web']]) {
    const keys = [];
    const send = async ({ idempotencyKey }) => {
      keys.push(idempotencyKey);
      const parts = recipes.map((name, i) => job(1_000_000_000_000 + i, 'app', name, 'queued'));
      if (keys.length === 1) parts.at(-1).dispatchError = 'delivery unconfirmed';
      if (keys.length === 2) parts.at(-1).state = 'unknown';
      return parts.length === 1 ? { job: parts[0] } : { id: parts[0].id, state: 'queued', parts };
    };
    const run = () => submitRun({ submitJob: send, submitBatch: send }, { repo: 'app', recipes, worker: '' });
    const first = await run();
    assert.equal(unconfirmed(first.job ?? first), true);
    await run();
    await run();
    await run();
    assert.deepEqual(keys.slice(0, 3), [keys[0], keys[0], keys[0]]);
    assert.notEqual(keys[2], keys[3]);
    forget();
  }
});
