import test from 'node:test';
import assert from 'node:assert/strict';
import {
  normalizeBots,
  safeOrigin,
  matchBots,
  rosterOrder,
  listTime,
  searchBots,
  forget,
  loadBots,
  chatHref,
  normalizeConversation,
  loadConversation,
  authorLabel,
  conversationRows,
  mount,
} from '../js/views/bots.js';
import { h } from '../js/dom.js';
import { createDesktop } from '../js/desktop.js';

const snapshot = {
  ui: 'https://bots.example',
  bots: [
    { id: 't-main', name: 'Main', description: 'Runs the house', model: 'claude-opus-5-5', unread: true, main: true, tokensToday: 1200, dailyTokenCap: 20000000, createdAt: '2026-11-01T10:00:00.000Z', grants: [{ environment: 'Studio', access: 'read' }], pendingRequests: 1 },
    { id: 't-watch', name: 'Watcher', model: 'deepseek-v4.1-flash', stopped: true, resumesAt: 'not a date', pendingRequests: 0 },
    { id: '', name: 'No id' },
    { id: 't-x', name: '' },
  ],
  readiness: [{ id: 'sandbox', label: 'Sandbox', state: 'ok', detail: 'Bots run in bubblewrap.' }, { label: 'no id' }],
  environments: [{ id: 'env-1', label: 'Studio', linkAccess: 'read', writes: false }],
};

function stubFetch(t, respond) {
  const calls = [];
  const original = globalThis.fetch;
  globalThis.fetch = async (url, init) => (calls.push({ url, init }), respond(url, init));
  t.after(() => (globalThis.fetch = original));
  return calls;
}

const json = (status, body) => ({ status, ok: status >= 200 && status < 300, json: async () => body });

test('snapshot keeps only bots with an id and a name', () => {
  const s = normalizeBots(snapshot);
  assert.equal(s.ui, 'https://bots.example');
  assert.deepEqual(s.bots.map((b) => b.id), ['t-main', 't-watch']);
  const [main, watch] = s.bots;
  assert.equal(main.createdAt.toISOString(), '2026-11-01T10:00:00.000Z');
  assert.deepEqual(main.grants, [{ environment: 'Studio', access: 'read' }]);
  assert.equal(main.unread && main.main, true);
  assert.equal(watch.resumesAt, null);
  assert.equal(watch.description, null);
  assert.deepEqual(s.readiness.map((c) => c.id), ['sandbox']);
  assert.equal(s.environments.length, 1);

  const partial = normalizeBots({ bots: [] });
  assert.equal(partial.readiness, null);
  assert.equal(partial.environments, null);
  assert.equal(partial.ui, null);
});

test('only https origins, or http on loopback, become links', () => {
  assert.equal(safeOrigin('https://bots.example/path?q'), 'https://bots.example');
  assert.equal(safeOrigin('http://127.0.0.1:3774'), 'http://127.0.0.1:3774');
  for (const bad of ['http://10.0.0.5:3774', 'javascript:alert(1)', 'https://u:p@bots.example', '', null, 42]) assert.equal(safeOrigin(bad), null, String(bad));
  assert.equal(chatHref('https://bots.example', 'a b/c'), 'https://bots.example/bots?thread=a%20b%2Fc');
});

test('matches rank name prefixes before other fields', () => {
  const bots = normalizeBots({
    bots: [
      { id: '1', name: 'Housekeeper', description: 'cleans' },
      { id: '2', name: 'Main', description: 'Runs the house' },
      { id: '3', name: 'House', model: 'm' },
      { id: '4', name: 'Other', model: 'house-model' },
    ],
  }).bots;
  assert.deepEqual(matchBots(bots, ' HOUSE ').map((b) => b.id), ['3', '1', '2', '4']);
  assert.deepEqual(matchBots(bots, '   '), []);
});

test('the roster puts the main bot first, then the latest activity', () => {
  const bots = normalizeBots({
    bots: [
      { id: 'old', name: 'Old', notifiedAt: '2026-12-01T10:00:00.000Z' },
      { id: 'main', name: 'Main', main: true, notifiedAt: '2026-11-01T10:00:00.000Z' },
      { id: 'new', name: 'New', notifiedAt: '2026-12-12T10:00:00.000Z' },
      { id: 'never', name: 'Never' },
    ],
  }).bots;
  assert.deepEqual(rosterOrder(bots).map((b) => b.id), ['main', 'new', 'old', 'never']);

  const now = new Date(2026, 11, 13, 15, 0);
  assert.match(listTime(new Date(2026, 11, 13, 9, 5), now), /^09:05\b/);
  assert.equal(listTime(new Date(2026, 11, 12, 23, 0), now), 'Yesterday');
  assert.equal(listTime(null, now), '');
});

test('loadBots maps missing config, failures and offline', async (t) => {
  let reply = json(404, { error: 'no such endpoint' });
  stubFetch(t, () => reply);
  assert.equal(await loadBots(), null);
  reply = json(502, { error: 'bots unavailable' });
  await assert.rejects(loadBots(), (err) => err.kind === 'http' && err.status === 502 && err.message === 'bots unavailable');
  reply = Promise.reject(new TypeError('fetch failed'));
  await assert.rejects(loadBots(), (err) => err.kind === 'offline');
});

test('search returns real bots that navigate to their chat, and reuses a fresh snapshot', async (t) => {
  const calls = stubFetch(t, () => json(200, snapshot));
  const went = [];
  const navigate = (...args) => went.push(args);
  assert.deepEqual(await searchBots('  ', { navigate }), []);
  assert.equal(calls.length, 0);

  const hits = await searchBots('wat', { navigate });
  assert.deepEqual(hits.map(({ id, label, detail, kind }) => ({ id, label, detail, kind })), [{ id: 't-watch', label: 'Watcher', detail: 'deepseek-v4.1-flash', kind: 'bot' }]);
  hits[0].go();
  assert.deepEqual(went, [['bots', { bot: 't-watch' }]]);
  assert.equal(calls[0].url, '/api/bots');
  assert.equal(calls[0].init.credentials, 'same-origin');

  assert.equal((await searchBots('main', { navigate }))[0].detail, 'Runs the house');
  assert.equal(calls.length, 1);
});

test('ending a session drops cached bots and ignores outstanding roster responses', async (t) => {
  forget();
  t.after(forget);
  const pending = Promise.withResolvers();
  let reply = pending.promise;
  stubFetch(t, () => reply);
  const old = searchBots('main');
  forget();
  reply = json(200, { bots: [{ id: 'next', name: 'New owner' }] });
  assert.equal((await searchBots('new'))[0].id, 'next');
  pending.resolve(json(200, snapshot));
  assert.deepEqual(await old, []);
  assert.deepEqual(await searchBots('main'), []);
  forget();
  reply = json(404, {});
  assert.deepEqual(await searchBots('new'), []);
});

// ---- conversation ----------------------------------------------------------------

test('conversation messages keep only known senders and plain fields', () => {
  const c = normalizeConversation({
    bot: 't-main',
    earlier: true,
    messages: [
      { from: 'owner', via: 'telegram', text: 'hi', at: '2026-12-12T10:00:00.000Z', attachments: [{ url: 'x' }] },
      { from: 'root', via: 'carrier-pigeon', text: 42, at: 'soon', streaming: 'yes' },
    ],
  });
  assert.equal(c.earlier, true);
  assert.deepEqual(c.messages[0], { from: 'owner', via: 'telegram', sender: null, text: 'hi', at: new Date('2026-12-12T10:00:00.000Z'), streaming: false });
  assert.deepEqual(c.messages[1], { from: 'unknown', via: null, sender: null, text: null, at: null, streaming: false });
});

test('loadConversation asks for the one selected bot and maps failures to a kind', async (t) => {
  let reply = json(200, { bot: 'a b/c', earlier: false, messages: [] });
  const calls = stubFetch(t, () => reply);
  assert.equal((await loadConversation('a b/c')).bot, 'a b/c');
  assert.equal(calls[0].url, '/api/bots/conversation?bot=a%20b%2Fc');
  assert.equal(calls[0].init.credentials, 'same-origin');
  assert.equal(calls[0].init.cache, 'no-store');
  assert.equal(calls[0].init.method, undefined);

  const kinds = [
    [json(404, { error: 'no such bot' }), 'gone'],
    [json(502, { error: 'conversation format changed' }), 'drift'],
    [json(502, { error: 'conversation unavailable' }), 'http'],
    [json(401, { error: 'unauthorized' }), 'auth'],
    [json(200, { bot: 'someone-else', messages: [] }), 'drift'],
    [Promise.reject(new TypeError('fetch failed')), 'offline'],
  ];
  for (const [r, kind] of kinds) {
    reply = r;
    await assert.rejects(loadConversation('a b/c'), (err) => err.kind === kind, kind);
  }
});

test('only the owner reads as You; agents, services and schedules never do', () => {
  const label = (m) => authorLabel({ via: null, sender: null, ...m }, 'Main');
  assert.equal(label({ from: 'owner' }), 'You');
  assert.equal(label({ from: 'owner', via: 'telegram' }), 'You · Telegram');
  assert.equal(label({ from: 'bot' }), 'Main');
  assert.equal(label({ from: 'agent', sender: 'Watcher' }), 'Watcher (bot)');
  for (const from of ['agent', 'linked', 'scheduled', 'service', 'unknown']) {
    assert.doesNotMatch(label({ from }), /\bYou\b/, from);
    assert.doesNotMatch(label({ from, via: 'telegram' }), /\bYou\b/, from);
  }
  assert.equal(label({ from: 'service', via: 'mcp' }), 'Sent over MCP');
});

// A DOM just big enough for dom.js and the view: elements, text, attributes, listeners and focus.
class FakeNode {
  constructor() {
    this.childNodes = [];
  }
  append(...nodes) {
    this.childNodes.push(...nodes);
  }
  replaceChildren(...nodes) {
    this.childNodes = [...nodes];
  }
  get textContent() {
    return this.childNodes.map((n) => n.textContent).join('');
  }
  set textContent(v) {
    this.childNodes = [new FakeText(String(v))];
  }
}
class FakeText extends FakeNode {
  constructor(data) {
    super();
    this.data = data;
  }
  get textContent() {
    return this.data;
  }
}
class FakeElement extends FakeNode {
  constructor(tag) {
    super();
    this.tagName = tag.toUpperCase();
    this.attributes = new Map();
    this.listeners = new Map();
    this.style = { setProperty() {} };
    this.hidden = false;
  }
  setAttribute(k, v) {
    this.attributes.set(k, String(v));
  }
  getAttribute(k) {
    return this.attributes.get(k) ?? null;
  }
  removeAttribute(k) {
    this.attributes.delete(k);
  }
  addEventListener(type, fn) {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), fn]);
  }
  fire(type, init = {}) {
    const e = { type, target: this, preventDefault() {}, stopPropagation() {}, ...init };
    for (const fn of this.listeners.get(type) ?? []) fn(e);
    return e;
  }
  click() {
    this.fire('click');
  }
  focus() {
    document.activeElement = this;
  }
  get childElementCount() {
    return this.childNodes.filter((n) => n instanceof FakeElement).length;
  }
  getBoundingClientRect() {
    return { left: 10, top: 20, width: 300, height: 400 };
  }
}

function fakeDom(t) {
  const listening = new Set();
  const on = (type, fn) => listening.add(`${type}:${fn.name}`);
  const off = (type, fn) => listening.delete(`${type}:${fn.name}`);
  const saved = Object.fromEntries(['document', 'Node', 'addEventListener', 'removeEventListener', 'requestAnimationFrame', 'cancelAnimationFrame'].map((k) => [k, globalThis[k]]));
  Object.assign(globalThis, {
    Node: FakeNode,
    document: {
      visibilityState: 'visible',
      activeElement: null,
      createElement: (tag) => new FakeElement(tag),
      createElementNS: (_, tag) => new FakeElement(tag),
      createTextNode: (data) => new FakeText(data),
      addEventListener: on,
      removeEventListener: off,
    },
    addEventListener: on,
    removeEventListener: off,
    requestAnimationFrame: () => 1,
    cancelAnimationFrame() {},
  });
  t.after(() => Object.assign(globalThis, saved));
  return listening;
}

function* walk(node) {
  yield node;
  for (const child of node.childNodes) yield* walk(child);
}
const all = (root, pick) => [...walk(root)].filter((n) => n instanceof FakeElement && pick(n));
const byClass = (root, cls) => all(root, (n) => (n.getAttribute('class') ?? '').split(' ').includes(cls));
const one = (root, cls) => byClass(root, cls)[0];
const button = (root, label) => all(root, (n) => (n.tagName === 'BUTTON' || n.tagName === 'A') && n.textContent.trim() === label)[0];
/** Text a person sees: nothing inside a hidden element. */
const visible = (node) => (node instanceof FakeElement && node.hidden ? '' : node instanceof FakeText ? node.data : node.childNodes.map(visible).join(''));
const settle = async () => {
  for (let i = 0; i < 6; i++) await new Promise((r) => setImmediate(r));
};

test('conversation rows keep markup as text, say who wrote each message and mark time gaps', (t) => {
  fakeDom(t);
  const conversation = normalizeConversation({
    bot: 't-main',
    earlier: true,
    messages: [
      { from: 'owner', text: '<img src=x onerror=alert(1)>', at: '2026-12-12T10:00:00.000Z' },
      { from: 'owner', via: 'telegram', text: 'From my phone', at: '2026-12-12T10:01:00.000Z' },
      { from: 'bot', text: 'Working on **it** [docs](https://docs.example) [here](#/settings) [x](javascript:alert(1))', streaming: true },
      { from: 'agent', sender: 'Watcher', text: 'Report', at: '2026-12-12T11:00:00.000Z' },
      { from: 'bot', text: null },
    ],
  });
  const opened = [];
  const open = (label) => h('button', { type: 'button', onclick: () => opened.push(label) }, label);
  const box = new FakeElement('div');
  box.append(...conversationRows(conversation, 'Main', open, new Date('2026-12-12T12:00:00.000Z')));

  assert.match(byClass(box, 'chat-note')[0].textContent, /Earlier messages are in the bots app/);
  assert.equal(byClass(box, 'chat-sep').length, 2, 'a label at the start and after the hour gap');
  const msgs = byClass(box, 'msg');
  assert.deepEqual(msgs.map((m) => m.getAttribute('class')), ['msg msg-owner', 'msg msg-owner', 'msg msg-bot', 'msg msg-other', 'msg msg-bot']);
  assert.deepEqual(byClass(box, 'msg-from').map((n) => n.textContent), ['You', 'You · Telegram', 'Main', 'Watcher (bot)', 'Main']);
  assert.deepEqual(byClass(box, 'msg-from').map((n) => n.getAttribute('class').includes('sr')), [true, true, true, false, true], 'only other senders get a visible caption');

  const first = one(msgs[0], 'msg-text');
  assert.equal(first.tagName, 'P');
  assert.deepEqual(first.childNodes.map((n) => n instanceof FakeText), [true], 'the owner’s text is one text node');
  assert.equal(all(msgs[0], (n) => n.tagName === 'TIME')[0].getAttribute('datetime'), '2026-12-12T10:00:00.000Z');

  const md = one(msgs[2], 'msg-md');
  assert.equal(all(md, (n) => n.tagName === 'STRONG')[0].textContent, 'it');
  assert.deepEqual(all(md, (n) => n.tagName === 'A').map((a) => [a.getAttribute('href'), a.getAttribute('rel')]), [['https://docs.example', 'noopener noreferrer']], 'only external links stay links');
  assert.equal(one(msgs[2], 'msg-live').textContent, 'Writing…');
  assert.equal(all(box, (n) => n.tagName === 'IMG').length, 0);

  assert.match(one(msgs[4], 'msg-missing').textContent, /Not shown here/);
  button(msgs[4], 'Open chat').click();
  assert.deepEqual(opened, ['Open chat']);

  const bare = new FakeElement('div');
  bare.append(...conversationRows(conversation, 'Main', null));
  assert.equal(all(bare, (n) => n.tagName === 'BUTTON' || n.tagName === 'A').filter((n) => n.textContent === 'Open chat').length, 0, 'no way to the full chat, no control');
});

/** The shell's part: one desktop bridge, and sync presents whatever the mounted view asks for. */
async function desktopShell(t, getBotsSession) {
  forget();
  t.after(forget);
  const sent = [];
  const desk = { mode: 'lab', tabs: [], botsOrigin: 'https://bots.example', bots: null };
  const desktop = createDesktop({
    superlabDesktop: { getBotsSession, getState: async () => ({ ...desk }), dispatch: async (cmd) => (sent.push(cmd), { ok: true }) },
  });
  let view = null;
  const api = { authenticated: true };
  desktop.subscribe(() => {
    view?.desktop?.();
    shell.sync();
  });
  const shell = {
    desktop,
    expired() {},
    sync() {
      const target = view?.native?.();
      if (target) desktop.present(target.mode, target);
      else desktop.present('lab');
    },
  };
  await settle();
  return {
    sent,
    shell,
    api,
    /** Changes what the desktop reports, as its onChange would. */
    async set(patch) {
      Object.assign(desk, patch);
      await desktop.refresh();
      await settle();
    },
    mount(root, query) {
      view = mount(root, { query, shell, api, navigate() {} });
      shell.sync();
      return view;
    },
    /** Like a route change: the view unmounts, then the shell presents what comes next. */
    leave() {
      view.unmount();
      view = null;
      shell.sync();
    },
  };
}

test('unpaired, unknown and legacy desktops open the requested built-in chat and allow deliberate pairing', async (t) => {
  fakeDom(t);
  const calls = stubFetch(t, (url) => json(200, url === '/api/bots' ? snapshot : { bot: 't-watch', messages: [{ from: 'bot', text: 'Watching' }] }));
  for (const check of [undefined, async () => false, async () => null, async () => ({ authenticated: true }), async () => { throw new Error('offline'); }]) {
    const desk = await desktopShell(t, check);
    const root = new FakeElement('main');
    const view = desk.mount(root, new URLSearchParams('bot=t-watch'));
    assert.equal(calls.at(-1).url, '/api/bots');
    await settle();
    assert.match(visible(root), /Watching/);
    assert.equal(view.native(), null);
    assert.equal(desk.sent.some((c) => c.mode === 'bots'), false);
    button(root, 'Bots app').click();
    await settle();
    assert.equal(desk.sent.at(-1).mode, 'bots');
    view.commands().find((c) => c.id === 'bots-builtin').go();
    button(root, 'Reply to Watcher').click();
    await settle();
    assert.deepEqual(desk.sent.filter((c) => c.thread).map((c) => c.thread), ['t-watch']);
    desk.leave();
  }
  assert.ok(calls.every((c) => (c.init.method ?? 'GET') === 'GET'));
});

test('a delayed session result respects roster interaction and unmount', async (t) => {
  fakeDom(t);
  stubFetch(t, (url) => json(200, url === '/api/bots' ? snapshot : { bot: 't-main', messages: [] }));
  const pending = [];
  const desk = await desktopShell(t, () => new Promise((resolve) => pending.push(resolve)));
  desk.mount(new FakeElement('main'), new URLSearchParams());
  desk.leave();
  const root = new FakeElement('main');
  desk.mount(root, new URLSearchParams());
  one(root, 'bots-chat-ui').fire('keydown');
  pending.forEach((resolve) => resolve(true));
  await settle();
  assert.equal(desk.sent.some((c) => c.mode === 'bots'), false);
  desk.leave();
});

test('session loss restores the selected chat and a deliberate built-in choice survives remount', async (t) => {
  fakeDom(t);
  stubFetch(t, (url) => json(200, url === '/api/bots' ? snapshot : { bot: 't-watch', messages: [{ from: 'bot', text: 'Watching' }] }));
  let paired = true;
  const desk = await desktopShell(t, async () => paired);
  const root = new FakeElement('main');
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const view = desk.mount(root, new URLSearchParams('thread=t-watch'));
  await settle();
  assert.equal(desk.sent.at(-1).mode, 'bots');
  assert.deepEqual(desk.sent.filter((c) => c.thread).map((c) => c.thread), ['t-watch']);
  paired = false;
  t.mock.timers.tick(15000);
  await settle();
  assert.equal(desk.sent.at(-1).mode, 'lab');
  assert.match(visible(root), /Watching/);
  paired = true;
  button(root, 'Bots app').click();
  await settle();
  view.commands().find((c) => c.id === 'bots-builtin').go();
  desk.leave();
  desk.mount(new FakeElement('main'), new URLSearchParams('bot=t-watch'));
  await settle();
  assert.equal(desk.sent.at(-1).mode, 'lab');
  desk.leave();
});

test('in the desktop the bots app fills the view and opens a picked bot once', async (t) => {
  const listening = fakeDom(t);
  const pending = new Map();
  const calls = stubFetch(t, (url, init) => (url === '/api/bots' ? json(200, snapshot) : new Promise((resolve) => pending.set(url, { resolve, init }))));
  const desk = await desktopShell(t, async () => true);
  const presents = () => desk.sent.filter((c) => c.type === 'present');

  const root = new FakeElement('main');
  const view = desk.mount(root, new URLSearchParams());
  await settle();
  assert.deepEqual(presents().at(-1), { type: 'present', mode: 'bots', bounds: { x: 10, y: 20, width: 300, height: 400 } }, 'the app stays on its own thread');
  assert.deepEqual(calls.map((c) => c.url), ['/api/bots'], 'the roster starts while the session check is pending');
  assert.doesNotMatch(visible(root), /Search bots|Reply|Tokens/);

  view.query(new URLSearchParams('bot=t-watch'));
  desk.shell.sync();
  await settle();
  assert.deepEqual(presents().slice(-2), [
    { type: 'present', mode: 'bots', thread: 't-watch', bounds: { x: 10, y: 20, width: 300, height: 400 } },
    { type: 'present', mode: 'bots', bounds: { x: 10, y: 20, width: 300, height: 400 } },
  ], 'the thread goes once, so later presents do not reload it');
  desk.shell.sync();
  assert.equal(presents().filter((c) => c.thread).length, 1);

  view.commands().find((c) => c.id === 'bots-reload').go();
  assert.deepEqual(desk.sent.at(-1), { type: 'reload', tabId: 'bots' });
  view.commands().find((c) => c.id === 'bots-builtin').go();
  await settle();
  assert.deepEqual(presents().at(-1), { type: 'present', mode: 'lab' });
  assert.deepEqual(calls.slice(-2).map((c) => c.url), ['/api/bots', '/api/bots/conversation?bot=t-watch']);
  assert.match(visible(root), /Watcher/);
  pending.get('/api/bots/conversation?bot=t-watch').resolve(json(200, { bot: 't-watch', messages: [{ from: 'bot', text: 'Watching' }] }));
  await settle();
  assert.match(visible(root), /Watching/);

  button(root, 'Reply to Watcher').click();
  await settle();
  assert.deepEqual(presents().slice(-2).map((c) => c.thread), ['t-watch', undefined]);
  assert.equal(presents().at(-1).mode, 'bots');

  await desk.set({ bots: { loading: false, failed: 'ERR_CONNECTION_REFUSED' } });
  assert.deepEqual(presents().at(-1), { type: 'present', mode: 'lab' }, 'a failed app falls back to the built-in view');
  assert.match(visible(root), /The bots app did not load: ERR_CONNECTION_REFUSED/);
  button(root, 'Retry').click();
  assert.deepEqual(desk.sent.at(-1), { type: 'reload', tabId: 'bots' });
  await desk.set({ bots: { loading: false, failed: null } });
  assert.equal(presents().at(-1).mode, 'bots');

  // Signing out unmounts the view with the session gone.
  desk.api.authenticated = false;
  desk.leave();
  assert.deepEqual(presents().at(-1), { type: 'present', mode: 'lab' });
  assert.equal(listening.size, 0);
});

test('the built-in view shows the main bot, switches at once and drops stale replies', async (t) => {
  const listening = fakeDom(t);
  const pending = new Map();
  const calls = stubFetch(t, (url, init) => (url === '/api/bots' ? json(200, snapshot) : new Promise((resolve) => pending.set(url, { resolve, init }))));
  const chats = () => calls.map((c) => c.url).filter((u) => u !== '/api/bots');

  const root = new FakeElement('main');
  const view = mount(root, { query: new URLSearchParams(), shell: { desktop: null, expired() {}, sync() {} }, navigate() {} });
  assert.equal(view.native(), null);
  await settle();
  assert.deepEqual(chats(), ['/api/bots/conversation?bot=t-main'], 'no pick shows the main bot');
  const rows = byClass(root, 'bot-row');
  assert.deepEqual(rows.map((r) => r.getAttribute('href')), ['#/bots?bot=t-main', '#/bots?bot=t-watch']);
  assert.equal(rows[0].getAttribute('aria-current'), 'true');
  assert.deepEqual(rows.map((r) => r.getAttribute('tabindex')), ['0', '-1'], 'one tab stop; arrows move inside');
  assert.ok(rows[0].getAttribute('class').includes('unread'));
  assert.match(one(rows[1], 'row-detail').textContent, /^Stopped$/);

  const list = one(root, 'roster-list');
  list.fire('keydown', { key: 'ArrowDown', target: rows[0] });
  assert.equal(document.activeElement, rows[1]);
  list.fire('keydown', { key: 'ArrowUp', target: rows[0] });
  assert.equal(document.activeElement.getAttribute('aria-label'), 'Search bots');

  pending.get('/api/bots/conversation?bot=t-main').resolve(json(200, { bot: 't-main', messages: [{ from: 'owner', text: 'Hello' }] }));
  await settle();
  const reply = button(root, 'Reply to Main (new tab)');
  assert.equal(reply.tagName, 'A');
  assert.equal(reply.getAttribute('href'), 'https://bots.example/bots?thread=t-main');
  assert.equal(reply.getAttribute('target'), '_blank');

  view.query(new URLSearchParams('bot=t-watch'));
  await settle();
  view.query(new URLSearchParams('bot=t-main'));
  assert.match(visible(root), /Hello/, 'a chat seen before shows at once');
  const stale = pending.get('/api/bots/conversation?bot=t-watch');
  assert.equal(stale.init.signal.aborted, true);
  stale.resolve(json(200, { bot: 't-watch', messages: [{ from: 'owner', text: 'STALE' }] }));
  await settle();
  assert.doesNotMatch(visible(root), /STALE/);

  button(root, 'Details').click();
  assert.match(visible(root), /Tokens today1200 \/ 20\.0M/);
  assert.match(visible(root), /Sandbox/);

  view.query(new URLSearchParams('bot=t-watch'));
  await settle();
  const before = chats().length;
  view.query(new URLSearchParams('bot=t-missing'));
  await settle();
  assert.equal(chats().length, before, 'an id outside the bot list is never fetched');
  assert.match(visible(root), /That bot is not in the list/);

  view.unmount();
  assert.equal(listening.size, 0);

  const again = new FakeElement('main');
  const next = mount(again, { query: new URLSearchParams(), shell: { desktop: null, expired() {}, sync() {} }, navigate() {} });
  await settle();
  assert.equal(chats().at(-1), '/api/bots/conversation?bot=t-watch', 'the bot picked last comes back');
  assert.deepEqual(byClass(again, 'bot-row').map((r) => r.getAttribute('aria-current')), [null, 'true']);
  next.unmount();
});

test('an expired session drops what the view and search remember', async (t) => {
  fakeDom(t);
  let reply = json(200, snapshot);
  const calls = stubFetch(t, (url) => (url === '/api/bots' ? reply : json(200, { bot: 't-main', messages: [] })));
  await searchBots('main', { navigate() {} });
  const seen = calls.length;
  let expired = 0;
  reply = json(401, { error: 'unauthorized' });
  const root = new FakeElement('main');
  const view = mount(root, { query: new URLSearchParams(), shell: { desktop: null, expired: () => expired++, sync() {} }, navigate() {} });
  await settle();
  view.unmount();
  assert.equal(expired, 1);
  reply = json(200, snapshot);
  await searchBots('main', { navigate() {} });
  assert.equal(calls.filter((c) => c.url === '/api/bots').length, seen + 2, 'search loads again after the session ended');
});
