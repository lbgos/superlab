import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeUrl, shortUrl, safeUrl, isPairingUrl, sanitize, createStore, codeTarget, LIMITS, SPACE_ID, DEFAULT_SPACE } from '../js/store.js';
import { boundsOf, clipRect, createDesktop, followOf } from '../js/desktop.js';

const memory = (init = {}) => {
  const data = new Map(Object.entries(init));
  return { getItem: (k) => data.get(k) ?? null, setItem: (k, v) => data.set(k, v), data };
};

test('typed addresses read like the desktop address bar', () => {
  assert.equal(normalizeUrl('github.com/acme'), 'https://github.com/acme');
  assert.equal(normalizeUrl('192.168.1.5:8006'), 'http://192.168.1.5:8006/');
  assert.equal(normalizeUrl('127.0.0.1:18941/alpha'), 'http://127.0.0.1:18941/alpha');
  assert.equal(normalizeUrl('localhost:3000'), 'http://localhost:3000/');
  assert.equal(normalizeUrl('grafana:3000'), 'http://grafana:3000/');
  assert.equal(normalizeUrl('http://localhost:3000/d'), 'http://localhost:3000/d');
  for (const bad of ['javascript:alert(1)', 'data:text/html,x', 'file:///etc/passwd', 'https:example.com', 'grafana', '8006', '10.1', 'two words.com', 'https://user:pw@host.example', '']) assert.equal(normalizeUrl(bad), null, bad);
  assert.equal(shortUrl('https://www.github.com/acme/'), 'github.com/acme');
});

// Synthetic canaries only.
const CANARY = 'CANARY-not-a-secret';

test('kept URLs carry no pairing or credential parts, like the desktop sanitizer', () => {
  assert.equal(safeUrl(`http://127.0.0.1:3773/pair#token=${CANARY}`), 'http://127.0.0.1:3773/pair');
  assert.equal(safeUrl(`127.0.0.1:3773/pair?code=${CANARY}`), 'http://127.0.0.1:3773/pair');
  assert.equal(safeUrl(`https://user:${CANARY}@example.com/a?q=1&token=${CANARY}&x=2#frag`), 'https://example.com/a?q=1&x=2#frag');
  assert.equal(safeUrl(`https://app.example.com/cb#access_token=${CANARY}&state=1`), 'https://app.example.com/cb');
  assert.equal(safeUrl(`https://s3.example.com/f?X-Amz-Signature=${CANARY}`), 'https://s3.example.com/f');
  for (const plain of ['https://example.com/search?q=a+b', 'https://hub.example.com/#/fleet?host=a', 'http://127.0.0.1:3773/pair', 'https://example.com/pair/x?y=1']) assert.equal(safeUrl(plain), plain);
  assert.equal(isPairingUrl(`127.0.0.1:3773/pair/#token=${CANARY}`), true);
  assert.equal(isPairingUrl('http://127.0.0.1:3773/pair'), false);
});

test('unsafe entries saved earlier are cleaned on load; ordinary ones and preferences stay', () => {
  const pair = `http://127.0.0.1:3773/pair#token=${CANARY}`;
  const saved = {
    space: 'default',
    spaces: [
      {
        id: 'default',
        name: 'Home',
        tabs: [{ id: 'a', url: pair, title: `127.0.0.1:3773/pair#token=${CANARY}` }, { id: 'b', url: 'https://example.com/docs?page=2', title: 'Docs' }],
        history: [{ url: `https://example.com/cb?code=${CANARY}&state=1`, title: 'Callback', at: 5 }],
        pins: [{ id: 'p', url: `https://user:${CANARY}@grafana.example/`, title: 'Grafana' }],
        bookmarks: [{ id: 'k', url: 'https://example.com/a#section', title: `Saved ${pair}` }],
      },
    ],
    prefs: { showRecent: false, fold: true },
    code: { url: pair },
  };
  const storage = memory({ 'superlab.shell': JSON.stringify(saved) });
  const store = createStore(storage);
  const sp = store.space();
  assert.deepEqual(sp.tabs.map((t) => [t.url, t.title]), [['http://127.0.0.1:3773/pair', 'http://127.0.0.1:3773/pair'], ['https://example.com/docs?page=2', 'Docs']]);
  assert.equal(sp.history[0].url, 'https://example.com/cb?state=1');
  assert.equal(sp.pins[0].url, 'https://grafana.example/');
  assert.deepEqual([sp.bookmarks[0].url, sp.bookmarks[0].title], ['https://example.com/a#section', 'Saved http://127.0.0.1:3773/pair']);
  assert.equal(store.state.code.url, 'http://127.0.0.1:3773/');
  assert.deepEqual([store.state.prefs.showRecent, store.state.prefs.fold], [false, true]);
  assert.doesNotMatch(storage.data.get('superlab.shell'), new RegExp(CANARY), 'the stored copy is rewritten without the canary');

  const clean = storage.data.get('superlab.shell');
  createStore(storage);
  assert.equal(storage.data.get('superlab.shell'), clean, 'a clean copy is left alone');
});

test('new tabs, history, pins, bookmarks and the code address keep only safe URLs', () => {
  const storage = memory();
  const store = createStore(storage);
  store.openTab(`127.0.0.1:3773/pair#token=${CANARY}`);
  store.visit(`https://example.com/cb?code=${CANARY}`, `https://example.com/cb?code=${CANARY}`);
  store.togglePin(`https://app.example.com/#access_token=${CANARY}`, 'App');
  store.toggleBookmark(`https://example.com/x?sig=${CANARY}`, 'X');
  assert.equal(store.setCodeUrl(`http://127.0.0.1:3773/pair?token=${CANARY}`), true);
  assert.equal(store.state.code.url, 'http://127.0.0.1:3773/');
  store.rename('bookmarks', store.space().bookmarks[0].id, `see 127.0.0.1:3773/pair#token=${CANARY}`);
  assert.doesNotMatch(storage.data.get('superlab.shell'), new RegExp(CANARY));
  assert.equal(store.setCodeUrl('https://code.example/app'), true);
  assert.equal(store.state.code.url, 'https://code.example/app');
});

test('stored shell state is re-validated and keeps one space', () => {
  const s = sanitize({ spaces: [{ id: 'a', name: '  Lab ', scene: 99, tabs: [{ url: 'javascript:x' }, { url: 'example.com', title: '' }] }], space: 'missing', prefs: { showTabs: 'yes' } });
  assert.equal(s.spaces.length, 1);
  assert.equal(s.space, 'a');
  assert.equal(s.spaces[0].name, 'Lab');
  assert.equal(s.spaces[0].scene, 0);
  assert.deepEqual(s.spaces[0].tabs.map((t) => [t.url, t.title]), [['https://example.com/', 'example.com']]);
  assert.equal(s.prefs.showTabs, true);
  assert.equal(sanitize(null).spaces.length, 1);
});

test('space IDs are ones the desktop accepts, and the first space is the default one', () => {
  assert.equal(sanitize(null).spaces[0].id, DEFAULT_SPACE);
  const uuid = '0f8fad5b-d9cb-469f-a165-70867728950e';
  const s = sanitize({ spaces: [{ id: uuid, name: 'Home' }, { id: 'B2C3D4E5-F6A7-4B8C-9D0E-1F2A3B4C5D6E', name: 'Lab' }, { id: 'lab-2', name: 'Kept' }], space: uuid });
  assert.deepEqual(s.spaces.map((x) => x.id), [DEFAULT_SPACE, 'sb2c3d4e5f6a74b8c9d0e1f2a3b4c5d6', 'lab-2']);
  assert.equal(s.space, DEFAULT_SPACE, 'the current space follows its new ID');
  assert.equal(sanitize({ spaces: [{ id: 'x', name: 'A' }, { id: uuid, name: 'B' }], space: uuid }).space, 's0f8fad5bd9cb469fa16570867728950', 'a later space keeps a derived ID');
  const store = createStore(memory());
  for (let i = 0; i < 5; i++) assert.match(store.addSpace(`S${i}`, 0).id, SPACE_ID);
});

test('spaces keep their own tabs, pins and history', () => {
  const storage = memory();
  const store = createStore(storage);
  const home = store.space().id;
  store.openTab('example.com', 'Example');
  store.openTab('https://example.com', 'Again');
  assert.equal(store.space().tabs.length, 1, 'same URL reuses its tab');
  assert.equal(store.togglePin('grafana.example', 'Grafana'), true);
  const lab = store.addSpace('Lab', 2);
  assert.equal(store.space().id, lab.id);
  assert.equal(store.space().tabs.length, 0);
  assert.equal(store.space().pins.length, 0);
  store.switchSpace(home);
  assert.equal(store.space().history[0].title, 'Example', 'a reused tab keeps its name');
  assert.equal(store.isPinned('https://grafana.example/'), true);
  assert.equal(store.togglePin('grafana.example'), false, 'second toggle unpins');
  store.removeSpace(home);
  assert.equal(store.state.spaces.length, 1);
  store.removeSpace(lab.id);
  assert.equal(store.state.spaces.length, 1, 'the last space stays');
  assert.deepEqual(JSON.parse(storage.data.get('superlab.shell')).spaces.map((s) => s.name), ['Lab']);
});

test('pins stop at the sidebar limit', () => {
  const store = createStore(memory());
  for (let i = 0; i < LIMITS.pins; i++) assert.equal(store.togglePin(`s${i}.example`), true);
  assert.equal(store.togglePin('one-more.example'), false);
  assert.equal(store.space().pins.length, LIMITS.pins);
});

test('a store without working storage still works for the tab', () => {
  const store = createStore({ getItem: () => null, setItem: () => { throw new Error('quota'); } });
  store.setPref('showRecent', false);
  assert.equal(store.persistent, false);
  assert.equal(store.state.prefs.showRecent, false);
});

test('code deep links stay on the configured origin', () => {
  assert.equal(codeTarget('https://code.example', ''), 'https://code.example/');
  assert.equal(codeTarget('https://code.example/app', '/settings'), 'https://code.example/settings');
  assert.equal(codeTarget('https://code.example', '//evil.example/x'), null);
  assert.equal(codeTarget('https://code.example', 'https://evil.example'), null);
  assert.equal(codeTarget('', '/x'), null);
});

test('native bounds are whole CSS pixels and need an area', () => {
  assert.deepEqual(boundsOf({ left: 56.4, top: 64.6, width: 1383.2, height: 835.3 }), { x: 56, y: 65, width: 1384, height: 835 });
  assert.equal(boundsOf({ left: 0, top: 0, width: 0, height: 10 }), null);
  assert.equal(boundsOf(null), null);
});

test('the desktop bridge is optional and drops repeated present commands', async () => {
  assert.equal(createDesktop({}), null);
  const sent = [];
  let change;
  const win = {
    superlabDesktop: {
      getState: async () => ({ tabs: [{ id: 't1', spaceId: 's1', title: 'A', url: 'https://a.example' }, { id: 7 }], activeTabId: 't1', t3Origin: 'http://code.example' }),
      onChange: (fn) => (change = fn),
      dispatch: async (c) => sent.push(c),
    },
  };
  const d = createDesktop(win);
  assert.equal(d.ready, false, 'placeholder state until the desktop answers');
  await d.refresh();
  assert.equal(d.ready, true);
  assert.deepEqual(d.tabsIn('s1').map((t) => t.id), ['t1'], 'malformed tabs are dropped');
  const el = { getBoundingClientRect: () => ({ left: 56, top: 120, width: 800, height: 600 }) };
  d.present('browser', { tabId: 't1', el });
  d.present('browser', { tabId: 't1', el });
  d.present('lab');
  d.present('code', { el: { getBoundingClientRect: () => ({ left: 0, top: 0, width: 0, height: 0 }) } });
  assert.deepEqual(sent, [
    { type: 'present', mode: 'browser', tabId: 't1', bounds: { x: 56, y: 120, width: 800, height: 600 } },
    { type: 'present', mode: 'lab' },
  ]);
  change({ tabs: [], activeTabId: null, t3Origin: '' });
  assert.equal(d.state.tabs.length, 0);
});

test('bots presents carry a valid thread, and bounds stay inside the clip', async () => {
  const sent = [];
  const d = createDesktop({ superlabDesktop: { getState: async () => ({ mode: 'lab', tabs: [] }), dispatch: async (c) => sent.push(c) } });
  await d.refresh();
  const el = { getBoundingClientRect: () => ({ left: 240, top: 20, width: 600, height: 900 }) };
  const clip = { getBoundingClientRect: () => ({ left: 236, top: 64, width: 1204, height: 836 }) };
  d.present('bots', { thread: 't-main', el, clip });
  d.present('bots', { thread: 'bad thread', el });
  assert.deepEqual(sent, [
    { type: 'present', mode: 'bots', thread: 't-main', bounds: { x: 240, y: 64, width: 600, height: 836 } },
    { type: 'present', mode: 'bots', bounds: { x: 240, y: 20, width: 600, height: 900 } },
  ]);
  assert.deepEqual(clipRect({ left: 0, top: 0, width: 10, height: 10 }, { left: 20, top: 0, width: 5, height: 5 }), { left: 20, top: 0, width: 0, height: 5 });
});

test('the hub follows tabs and T3 the desktop shows on its own, never echoes of its own presents', () => {
  const tab = (id, spaceId = 'default') => ({ id, spaceId, title: '', url: 'https://a.example/' });
  const prev = { mode: 'code', tabs: [tab('t1')], activeTabId: 't1' };
  const opened = { mode: 'browser', tabs: [tab('t1'), tab('t2')], activeTabId: 't2' };
  assert.deepEqual(followOf(prev, opened, { mode: 'code' }, true), { view: 'browser', tab: tab('t2') }, 'a link from T3 opened t2');
  assert.equal(followOf(prev, opened, { mode: 'browser', tabId: 't2' }, true), null, 'the hub asked for t2 itself');
  assert.equal(followOf(prev, { ...prev, mode: 'browser' }, { mode: 'browser', tabId: 't9' }, true), null, 'an existing tab is a stale echo');
  const lab = { mode: 'lab', tabs: [], activeTabId: null };
  assert.deepEqual(followOf(lab, { ...lab, mode: 'code' }, { mode: 'lab' }, true), { view: 'code' }, 'a pairing link showed T3');
  assert.equal(followOf(lab, { ...lab, mode: 'code' }, { mode: 'lab' }, false), null, 'not while a present is unanswered');
});

test('after the desktop hides its views on its own, the same present is sent again', async () => {
  const sent = [];
  let change;
  const d = createDesktop({ superlabDesktop: { getState: async () => ({ mode: 'lab', tabs: [] }), onChange: (fn) => (change = fn), dispatch: async (c) => (sent.push(c), { ok: true }) } });
  await d.refresh();
  const el = { getBoundingClientRect: () => ({ left: 0, top: 64, width: 800, height: 600 }) };
  d.present('code', { el });
  await new Promise((r) => setImmediate(r));
  change({ mode: 'code', tabs: [] });
  d.present('code', { el });
  assert.equal(sent.length, 1, 'a repeat is dropped while the desktop agrees');
  change({ mode: 'lab', tabs: [] });
  d.present('code', { el });
  assert.equal(sent.length, 2, 'sign-out or a 401 hid it; presenting again reaches the desktop');
});
