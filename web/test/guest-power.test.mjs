import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeStatus } from '../js/api.js';
import { guestPower } from '../js/views/shutdown.js';

// Exercise the real row event handlers, including replacing a button between pointer events.
class Element {
  constructor(tag) { this.tag = tag; this.children = []; this.events = {}; this.isConnected = true; }
  focus() { document.activeElement = this; }
  contains(other) { return this === other || this.children.some((child) => child.contains?.(other)); }
  append(node) { node.parent = this; this.children.push(node); }
  remove() { this.parent.children = this.parent.children.filter((child) => child !== this); }
  replaceChildren() {
    for (const child of this.children) child.isConnected = false;
    this.children = [];
  }
  setAttribute() {}
  addEventListener(type, fn) { this.events[type] = fn; }
  get textContent() { return this.children.map((c) => c.textContent).join(''); }
  set textContent(text) { this.children = [{ textContent: text }]; }
  button(label) { return this.children.find((n) => n.tag === 'button' && n.textContent === label); }
  emit(type) { return this.events[type]?.({ pointerType: 'mouse', detail: 1 }); }
}
globalThis.Node = Element;
globalThis.document = Object.assign(new EventTarget(), {
  createElement: (tag) => new Element(tag),
  createTextNode(text) { const el = new Element('text'); el.textContent = text; return el; },
});

function fixture(t, initial = 'stopped', active = [], interrupted = []) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 100_000 });
  const targets = [100, 101, 102].map((vmid) => ({
    host: 'node', id: 'node/' + vmid, vmid, name: 'test' + vmid, kind: 'container', command: 'shutdown',
  }));
  const status = normalizeStatus({
    hosts: [{ id: 'node', transport: 'ssh', kind: 'proxmox', report: { collected_at: 100, collected_us: 100_000_001 } }],
    guests: targets.map((target) => ({ ...target, status: initial })),
  });
  const state = { status, online: true, updatedAt: new Date() };
  const writes = [], polls = [];
  const api = {
    powerTargets: async () => ({ targets, active, interrupted, busy: true, guest_slots: 3 }),
    previewGuest: async (target, action) => ({ target, action, blockers: [], expires: new Date(150_000) }),
    executeShutdown: async ({ target, action }) => {
      writes.push([target.id, action]);
      return { id: target.vmid + 10, state: 'running', action };
    },
    powerOperation: async (target, id) => {
      polls.push([target.id, id]);
      return { id, state: 'accepted', action: 'start', status: 'running', finished: new Date(100_000), finishedUs: 100_000_010 };
    },
  };
  const ctx = { state, api, poll() {} };
  const rows = status.guests.map((g) => guestPower(ctx, status.hosts[0], g));
  return { rows, state, api, writes, polls };
}

const flush = () => new Promise((resolve) => setImmediate(resolve));

test('a reorder cannot transfer a mouse press or hover to another guest', async (t) => {
  const { rows, state, writes } = fixture(t);
  await flush();
  const first = rows[0].el.button('Start'), second = rows[1].el.button('Start');
  first.emit('pointermove');
  state.status.guests.reverse();
  rows.forEach((row) => row.update());
  second.emit('pointerdown');
  await second.emit('click');
  assert.deepEqual(writes, []);
  first.emit('pointerdown');
  state.status.guests.reverse();
  rows.forEach((row) => row.update());
  await second.emit('click');
  assert.deepEqual(writes, []);
  const request = first.emit('click');
  await flush();
  assert.deepEqual(writes, [['node/100', 'start']]);
  t.mock.timers.tick(1000);
  await request;
});

test('three rows submit independently, refuse duplicate presses and follow their own IDs', async (t) => {
  const { rows, writes, polls } = fixture(t);
  await flush();
  const clicks = rows.map(({ el, status }) => {
    const start = el.button('Start');
    const click = start.events.click({ detail: 0 });
    assert.equal(status.textContent, 'Waiting…');
    start.events.click({ detail: 0 });
    return click;
  });
  await flush();
  assert.deepEqual(writes.map(([target]) => target), ['node/100', 'node/101', 'node/102']);
  assert.ok(rows.every((r) => r.status.textContent === 'Starting…'));
  t.mock.timers.tick(1000);
  await Promise.all(clicks);
  assert.deepEqual(polls, [['node/100', 110], ['node/101', 111], ['node/102', 112]]);
  assert.ok(rows.every((r) => r.status.textContent === 'Running'));
});

test('reload follows the active guest without another write and newer same-second samples win', async (t) => {
  const { rows, state, writes, polls } = fixture(t, 'stopped', [
    { target: 'node/101', kind: 'container', state: 'running', action: 'start', id: 999 },
  ]);
  await flush();
  assert.equal(rows[1].status.textContent, 'Starting…');
  assert.ok(rows[0].el.button('Start'));
  t.mock.timers.tick(1000);
  await flush();
  assert.deepEqual(writes, []);
  assert.deepEqual(polls, [['node/101', 999]]);
  assert.equal(rows[1].status.textContent, 'Running');
  state.status.hosts[0].collectedUs = 100_000_011;
  rows[1].update();
  assert.equal(rows[1].status.textContent, 'Stopped');
});

for (const [reason, status, outcome] of [
  ['locked', 'Stopped', 'failed'], ['missing id', 'Stopped', 'failed'], ['host offline', 'Stopped', 'failed'],
  ['non-zero exit', 'Stopped', 'failed'], ['SSH hang', 'Unknown', 'unknown'], ['SSH drop', 'Unknown', 'unknown'],
  ['guest still stopped', 'Stopped', 'failed'],
]) {
  test('guest row reports ' + reason, async (t) => {
    const { rows, api, writes } = fixture(t);
    await flush();
    const blocked = ['locked', 'missing id', 'host offline'].includes(reason);
    if (blocked) api.previewGuest = async () => ({ blockers: [reason] });
    api.powerOperation = async () => ({ action: 'start', state: outcome, detail: reason,
      finished: new Date(100_000), finishedUs: 100_000_020, status: status.toLowerCase() });
    const row = rows[0];
    const sent = row.el.button('Start').events.click({ detail: 0 });
    await flush();
    t.mock.timers.tick(1000);
    await sent;
    assert.equal(writes.length, blocked ? 0 : 1);
    assert.equal(row.status.textContent, status);
    assert.ok(row.el.textContent.includes(reason));
    assert.equal(rows[1].status.textContent, 'Stopped');
  });
}

test('force stop still needs two presses on the same row within two seconds', async (t) => {
  const { rows, writes, api } = fixture(t, 'running');
  api.powerOperation = async () => ({ action: 'force_stop', status: 'stopped', state: 'accepted', finished: new Date(), finishedUs: 100_000_100 });
  await flush();
  const button = (index) => rows[index].el.button('Force stop');
  button(0).emit('pointermove');
  button(0).emit('pointerdown');
  await button(0).emit('click');
  assert.ok(rows[0].el.button('Press again'));
  t.mock.timers.tick(2001);
  assert.ok(button(0));
  button(0).emit('pointerdown');
  await button(0).emit('click');
  assert.deepEqual(writes, []);
  const confirm = rows[0].el.button('Press again');
  confirm.emit('pointerdown');
  const sent = confirm.emit('click');
  await flush();
  t.mock.timers.tick(1000);
  await sent;
  assert.deepEqual(writes, [['node/100', 'force_stop']]);
  assert.equal(rows[0].status.textContent, 'Stopped');
});

test('reload shows a deadline and explains the interrupted guest hold', async (t) => {
  const { rows, state } = fixture(t, 'running',
    [{ target: 'node/100', kind: 'container', id: 100, state: 'running', action: 'restart', deadline_us: 150_000_000 }],
    [{ target: 'node/101', kind: 'container', finished_us: 100_000_002, deadline_us: 140_000_000 }]);
  await flush();
  assert.match(rows[0].el.textContent, /Deadline/);
  assert.match(rows[1].el.textContent, /Interrupted/);
  assert.equal(rows[1].status.textContent, 'Unknown');
  state.status.hosts[0].collectedUs = 100_000_003;
  rows[1].update();
  assert.equal(rows[1].status.textContent, 'Running');
  assert.equal(rows[1].el.button('Force stop'), undefined);
  assert.ok(rows[2].el.button('Force stop'));
  t.mock.timers.tick(40_001);
  rows[1].update();
  assert.ok(rows[1].el.button('Force stop'));
});

test('inline token entry keeps actions usable and dismisses on Escape or an outside press', async (t) => {
  const { rows, api } = fixture(t, 'running');
  api.executeShutdown = async () => { throw Object.assign(Error(), { kind: 'reauth' }); };
  await flush();
  const first = rows[0].el;
  for (const type of ['keydown', 'pointerdown', 'click']) {
    await first.button('Restart').events.click({ detail: 0 });
    assert.ok(first.children.some((child) => child.tag === 'form'));
    assert.ok(rows[1].el.button('Restart'));
    assert.ok(first.button('Shut down'));
    const event = new Event(type, {cancelable:true});
    if (type === 'keydown') event.key = 'Escape';
    document.dispatchEvent(event);
    assert.ok(!first.children.some((child) => child.tag === 'form'));
    assert.ok(first.button('Restart'));
  }
});

test('missing guest is distinct from an unreadable node and stale errors clear on resolution', async (t) => {
  const { rows, api, state } = fixture(t);
  api.powerOperation = async () => ({action:'start', state:'failed', status:'missing', detail:'Guest does not exist',
    finished: new Date(100_000), finishedUs: 100_000_002});
  await flush();
  const press = rows[0].el.button('Start').events.click({ detail: 0 });
  await flush();
  t.mock.timers.tick(1000);
  await press;
  assert.equal(rows[0].status.textContent, 'Missing');
  state.status.hosts[0].collectedUs = 100_000_003;
  rows[0].update();
  assert.equal(rows[0].status.textContent, 'Stopped');
  assert.ok(!rows[0].el.textContent.includes('does not exist'));
});

test('only confirmed restarts show Restarted, and only until the next reading', async (t) => {
  const { rows, api, state } = fixture(t, 'running');
  await flush();
  for (const confirmed of [false, true]) {
    const at = state.status.hosts[0].collectedUs + 1;
    api.powerOperation = async () => ({action:'restart', state:confirmed ? 'accepted' : 'unknown', status:'running',
      detail:confirmed ? 'Restarted' : 'Restart unconfirmed', finished: new Date(100_000), finishedUs: at});
    const press = rows[0].el.button('Restart').events.click({ detail: 0 });
    await flush();
    t.mock.timers.tick(1000);
    await press;
    assert.equal(rows[0].status.textContent, 'Running');
    assert.equal(rows[0].el.textContent.includes('Restarted'), confirmed);
    assert.equal(rows[0].el.textContent.includes('Restart unconfirmed'), !confirmed);
    state.status.hosts[0].collectedUs = at + 1;
    rows[0].update();
    assert.doesNotMatch(rows[0].el.textContent, /Restarted|unconfirmed/);
  }
});

test('refusal preserves Running through polls until unlock, another press or a state change', async (t) => {
  const { rows, api, state, writes } = fixture(t, 'running');
  await flush();
  const row = rows[0], guest = state.status.guests[0];
  const press = () => row.el.button('Shut down').events.click({ detail: 0 });
  const poll = () => { state.status.hosts[0].collectedUs += 10_000_000; row.update(); };
  guest.locked = true;
  api.previewGuest = async () => ({ blockers: ['Locked · backup'], blockerCode: 'locked' });
  await press();
  assert.equal(row.status.textContent, 'Running');
  poll();
  assert.match(row.el.textContent, /Locked · backup/);
  guest.locked = false;
  poll();
  assert.doesNotMatch(row.el.textContent, /Locked/);
  api.previewGuest = async () => { throw Object.assign(Error('Power busy'), { status: 409 }); };
  await press();
  poll();
  assert.equal(row.status.textContent, 'Running');
  assert.match(row.el.textContent, /Power busy/);
  api.previewGuest = async () => ({ blockers: ['Task active'] });
  await press();
  assert.doesNotMatch(row.el.textContent, /Power busy/);
  poll();
  assert.match(row.el.textContent, /Task active/);
  guest.status = 'stopped';
  poll();
  assert.doesNotMatch(row.el.textContent, /Task active/);
  assert.equal(row.status.textContent, 'Stopped');
  assert.deepEqual(writes, []);
});

test('a refused execute preserves the state, but a lost execute hides it', async (t) => {
  const { rows, api } = fixture(t, 'running');
  await flush();
  const row = rows[0];
  for (const status of [409, 0]) {
    api.executeShutdown = async () => { throw Object.assign(Error('Power busy'), { status }); };
    await row.el.button('Restart').events.click({ detail: 0 });
    assert.equal(row.status.textContent, status ? 'Running' : 'Unknown');
    assert.match(row.el.textContent, status ? /Power busy/ : /Outcome unknown/);
  }
});

test('a fifth guest explains capacity until the hub reports a free slot', async (t) => {
  const { rows, api, state, writes } = fixture(t, 'running');
  await flush();
  const row = rows[0];
  const targets = await api.powerTargets();
  let slots = 0;
  api.powerTargets = async () => ({ ...targets, guest_slots: slots });
  api.previewGuest = async () => { throw Object.assign(Error('Busy · another power operation'), { status: 409 }); };
  await row.el.button('Shut down').events.click({ detail: 0 });
  assert.match(row.el.textContent, /busy/i);
  state.status.hosts[0].collectedUs += 1;
  row.update();
  t.mock.timers.tick(2000);
  await flush();
  assert.equal(row.status.textContent, 'Running');
  assert.match(row.el.textContent, /busy/i);
  assert.deepEqual(writes, []);
  slots = 1;
  t.mock.timers.tick(2000);
  await flush();
  assert.doesNotMatch(row.el.textContent, /busy/i);
  assert.ok(row.el.button('Shut down'));
});

test('a previous readback cannot erase a later capacity refusal', async (t) => {
  const { rows, api, state } = fixture(t);
  await flush();
  const row = rows[0];
  const start = row.el.button('Start').events.click({ detail: 0 });
  await flush();
  t.mock.timers.tick(1000);
  await start;
  state.status.guests[0].status = 'running';
  state.status.hosts[0].collectedUs += 20;
  const data = await api.powerTargets();
  api.powerTargets = async () => ({ ...data, guest_slots: 0 });
  api.previewGuest = async () => { throw Object.assign(Error('Busy · another power operation'), { status: 409 }); };
  await row.el.button('Shut down').events.click({ detail: 0 });
  t.mock.timers.tick(2000);
  await flush();
  assert.match(row.el.textContent, /busy/i);
  assert.equal(row.status.textContent, 'Running');
});
