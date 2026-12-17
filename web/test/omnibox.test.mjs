import test from 'node:test';
import assert from 'node:assert/strict';
import { createStore, isPairingUrl, parseSearchTemplate, readInput, safeUrl, sanitize, searchUrl, LIMITS } from '../js/store.js';

const DDG = { engine: 'duckduckgo', degoog: '' };
const DEGOOG = { engine: 'degoog', degoog: 'https://search.example/search?q=%s' };
// Synthetic canary only.
const CANARY = 'CANARY-not-a-secret';

const memory = () => {
  const data = new Map();
  return { getItem: (k) => data.get(k) ?? null, setItem: (k, v) => data.set(k, v), data };
};
const kinds = (text, search = DDG) => readInput(text, search).actions.map((a) => a.kind);

test('plain words search DuckDuckGo HTML with the words as one encoded query', () => {
  for (const words of ['rust borrow checker', 'café crème 日本語 ñ', 'what’s c# & a=b?/x %20 +1', 'grafana', '8006', 'data: the new oil', 'what is localhost']) {
    const [action, ...rest] = readInput(`  ${words}  `, DDG).actions;
    assert.equal(rest.length, 0, words);
    assert.equal(action.kind, 'search', words);
    const url = new URL(action.url);
    assert.equal(url.origin + url.pathname, 'https://html.duckduckgo.com/html/');
    assert.deepEqual([...url.searchParams.keys()], ['q'], `${words}: nothing else rides along`);
    assert.equal(url.searchParams.get('q'), words);
  }
  assert.equal(new URL(readInput('a \t  b', DDG).actions[0].url).searchParams.get('q'), 'a b');
});

test('addresses open; only public bare hosts also offer a search', () => {
  const open = (text, url) => assert.deepEqual(readInput(text, DDG).actions, [{ kind: 'open', url }], text);
  open('localhost:3000', 'http://localhost:3000/');
  open('localhost', 'http://localhost/');
  open('192.168.1.5:8006', 'http://192.168.1.5:8006/');
  open('[::1]:8080', 'http://[::1]:8080/');
  open('grafana:3000', 'http://grafana:3000/');
  open('nas.lan/admin', 'https://nas.lan/admin');
  open('box.demo.ts.net/admin', 'https://box.demo.ts.net/admin');
  assert.deepEqual(kinds('public-events.net'), ['open', 'search']);
  open('https://example.com/a', 'https://example.com/a');
  assert.deepEqual(kinds('github.com/acme'), ['open', 'search']);
  assert.deepEqual(kinds('münchen.de'), ['open', 'search']);
  assert.deepEqual(kinds('node.js'), ['search', 'open'], 'a library name searches first');
  assert.deepEqual(kinds('package.json'), ['search', 'open']);
});

test('pairing links and credential URLs open as typed and are never searched', () => {
  const pair = `127.0.0.1:3773/pair#token=${CANARY}`;
  assert.deepEqual(readInput(pair, DDG).actions, [{ kind: 'open', url: `http://127.0.0.1:3773/pair#token=${CANARY}` }]);
  assert.deepEqual(kinds(`example.com/cb?access_token=${CANARY}`), ['open']);
});

test('pairing variants match like the desktop, lose their credential and never reach search or history', () => {
  const variants = [`127.0.0.1:3773/Pair#token=${CANARY}`, `http://127.0.0.1:3773//pair//#t=${CANARY}`, `http://127.0.0.1:3773/p%61ir?t=${CANARY}`, `t3.example.com/PAIR/?code=${CANARY}`, `https://u:${CANARY}@t3.example.com/pa%69r#x=${CANARY}`];
  for (const link of variants) {
    assert.equal(isPairingUrl(link), true, link);
    assert.ok(!safeUrl(link).includes(CANARY) && !safeUrl(link).includes('@'), link);
    assert.ok(!kinds(link).includes('search'), link);
    assert.deepEqual(readInput(`see ${link} now`, DDG).actions, [], link);
  }
  for (const other of ['http://127.0.0.1:3773/pair', 'http://127.0.0.1:3773/pairing#x', 'http://127.0.0.1:3773/a/pair#x']) assert.equal(isPairingUrl(other), false, other);
  const storage = memory();
  const store = createStore(storage);
  for (const link of variants) store.visit(link, link);
  store.openTab(variants[2]);
  const kept = JSON.stringify(sanitize({ spaces: [{ id: 'default', history: variants.map((url, at) => ({ url, title: url, at })) }] }));
  assert.ok(![...storage.data.values()].some((v) => v.includes(CANARY)) && !kept.includes(CANARY));
});

test('unsafe schemes, user names and secrets neither open nor search', () => {
  for (const text of ['javascript:alert(1)', 'JaVa\tScript:alert(1)', 'javascript: alert(1)', 'data:text/html,<b>x', 'file:///etc/hosts', 'ftp://files.example.com', 'view-source:https://example.com', 'about:blank', 'mailto:someone@example.com']) {
    const read = readInput(text, DDG);
    assert.deepEqual(read.actions, [], text);
    assert.match(read.blocked, /http and https/, text);
  }
  for (const text of [`https://user:${CANARY}@example.com`, 'user@example.com']) assert.match(readInput(text, DDG).blocked, /user name or password/, text);
  for (const text of [`password=${CANARY}`, `my token=${CANARY}`, `ghp_${'a1'.repeat(15)}`, 'Bearer abcdefghijklmnopqrstuvwxyz', `AKIA${'A1B2C3D4E5F6G7H8'}`, 'Q2FuYXJ5MTIzNDU2Nzg5MEFCQ0RFRkdISUpL', `see 127.0.0.1:3773/pair#token=${CANARY} now`]) {
    const read = readInput(text, DDG);
    assert.deepEqual(read.actions, [], text);
    assert.match(read.blocked, /password or key/, text);
  }
  assert.equal(kinds('e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855')[0], 'search', 'a lowercase hash is not a key');
});

test('words naming a private host are not sent to the search engine', () => {
  for (const text of ['error at 192.168.1.5:8006/api', 'nas.lan is down', 'grafana:3000 blank', 'fd00::1 [fd00::1]:80 route', '100.101.102.103 tailscale', 'box.demo.ts.net:443 is down', 'check BOX.demo.TS.NET.']) {
    const read = readInput(text, DDG);
    assert.deepEqual(read.actions, [], text);
    assert.equal(read.blocked, 'This names a private address, so it is not sent to DuckDuckGo.', text);
  }
});

test('DeGoog takes an https origin or a template with one %s', () => {
  assert.equal(parseSearchTemplate('https://search.example'), 'https://search.example/search?q=%s');
  assert.equal(parseSearchTemplate('https://user@search.example/'), null);
  assert.equal(parseSearchTemplate(`https://:${CANARY}@search.example/base`), null);
  assert.equal(parseSearchTemplate('search.example/degoog/'), 'https://search.example/degoog/search?q=%s');
  assert.equal(parseSearchTemplate(' https://search.example/find/%s?lang=en '), 'https://search.example/find/%s?lang=en');
  for (const bad of ['http://search.example', 'grafana:3000', 'https://%s.example/', 'https://search.example/?q=%s%s', 'https://search.example/#q=%s', 'https://search.example/?q=x', `https://user:${CANARY}@search.example/?q=%s`, `https://search.example/?q=%s&token=${CANARY}`, 'javascript:alert(1)//%s', '']) {
    assert.equal(parseSearchTemplate(bad), null, bad);
  }
  assert.equal(searchUrl(DEGOOG, ' a & b/c? '), 'https://search.example/search?q=a%20%26%20b%2Fc%3F');
  assert.match(readInput('rust traits', DEGOOG).blocked, /^$/);
  assert.equal(readInput('nas.lan is down', DEGOOG).blocked, 'This names a private address, so it is not sent to DeGoog.');
});

test('the engine is DuckDuckGo unless a valid DeGoog address is set and chosen', () => {
  const storage = memory();
  const store = createStore(storage);
  assert.deepEqual(store.state.search, DDG);
  assert.equal(store.setSearchEngine('degoog'), false, 'no DeGoog address yet');
  assert.equal(store.setDegoogTemplate('http://search.example'), false);
  assert.equal(store.setDegoogTemplate('https://search.example'), true);
  assert.equal(store.state.search.engine, 'duckduckgo', 'saving the address keeps the chosen engine');
  assert.equal(store.setSearchEngine('degoog'), true);
  assert.deepEqual(createStore(storage).state.search, DEGOOG, 'kept across loads');
  assert.equal(store.setDegoogTemplate(''), true);
  assert.deepEqual(store.state.search, DDG, 'removing the address falls back to DuckDuckGo');
  assert.deepEqual(sanitize({ search: { engine: 'degoog', degoog: 'http://search.example/?q=%s' } }).search, DDG);
  assert.deepEqual(sanitize({ search: { engine: 'bing', degoog: 'https://search.example' } }).search, { engine: 'duckduckgo', degoog: 'https://search.example/search?q=%s' });
});

test('adding a pin or bookmark that exists keeps it', () => {
  const store = createStore(memory());
  assert.equal(store.addBookmark('example.com/docs', 'Docs'), 'added');
  assert.equal(store.addBookmark('https://example.com/docs/', 'Again'), 'exists');
  assert.deepEqual(store.space().bookmarks.map((b) => [b.url, b.title]), [['https://example.com/docs', 'Docs']]);
  assert.equal(store.addPin('grafana.example.com', 'Grafana'), 'added');
  assert.equal(store.addPin('grafana.example.com', 'Grafana'), 'exists');
  assert.equal(store.isPinned('https://grafana.example.com/'), true);
  for (let i = 1; i < LIMITS.pins; i++) store.addPin(`s${i}.example.com`);
  assert.equal(store.addPin('one-more.example.com'), 'full');
  assert.equal(store.addPin('javascript:alert(1)'), 'invalid');
  assert.equal(store.space().pins.length, LIMITS.pins);
});
