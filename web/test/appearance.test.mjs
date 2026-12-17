import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const THEME_JS = readFileSync(new URL('../js/theme.js', import.meta.url), 'utf8');
const KEY = 'superlab.appearance';

// Just enough DOM for theme.js and appearance.js: elements, data attributes, events,
// focus and `[data-key="…"]` lookups.
class Node {}
class Element extends Node {
  constructor(tag) {
    super();
    this.tag = tag;
    this.attrs = {};
    this.dataset = {};
    this.children = [];
    this.parent = null;
    this.listeners = {};
    this.style = { setProperty() {} };
  }
  setAttribute(k, v) {
    this.attrs[k] = String(v);
    if (k.startsWith('data-')) this.dataset[k.slice(5).replace(/-(\w)/g, (_, c) => c.toUpperCase())] = String(v);
  }
  getAttribute(k) {
    return this.attrs[k] ?? null;
  }
  addEventListener(type, fn) {
    (this.listeners[type] ??= []).push(fn);
  }
  dispatchEvent(e) {
    for (const fn of this.listeners[e.type] ?? []) fn(e);
  }
  append(...nodes) {
    for (const n of nodes) {
      n.parent = this;
      this.children.push(n);
    }
  }
  replaceChildren() {
    this.children = [];
  }
  contains(n) {
    for (; n; n = n.parent) if (n === this) return true;
    return false;
  }
  *all() {
    for (const c of this.children) if (c instanceof Element) yield c, yield* c.all();
  }
  querySelector(sel) {
    const key = /^\[data-key="([^"]+)"\]$/.exec(sel)?.[1];
    assert.ok(key, `unsupported selector ${sel}`);
    return [...this.all()].find((e) => e.dataset.key === key) ?? null;
  }
  get textContent() {
    return this.children.map((c) => c.textContent).join('');
  }
  set textContent(v) {
    this.children = [{ textContent: String(v) }];
  }
  focus() {
    document.activeElement = this;
  }
  click() {
    this.focus();
    this.dispatchEvent({ type: 'click' });
  }
}

function memoryStorage(init) {
  const data = new Map(init === undefined ? [] : [[KEY, init]]);
  return { getItem: (k) => data.get(k) ?? null, setItem: (k, v) => data.set(k, String(v)), data };
}

const document = {
  activeElement: null,
  createElement: (tag) => new Element(tag),
  createElementNS: (_, tag) => new Element(tag),
  createTextNode: (text) => Object.assign(new Node(), { textContent: text }),
  dispatchEvent() {},
};
Object.assign(globalThis, { Node, document, CustomEvent: class { constructor(type) { this.type = type; } } });

/** Runs theme.js the way the page does: a classic script against `window`. */
function loadTheme(localStorage) {
  document.documentElement = new Element('html');
  const window = { document, localStorage, CustomEvent: globalThis.CustomEvent };
  vm.runInNewContext(THEME_JS, window);
  globalThis.appearance = window.appearance;
  return { root: document.documentElement, window };
}

const { appearancePanel } = await import('../js/appearance.js');
const pick = (el, key) => el.querySelector(`[data-key="${key}"]`);

test('theme.js publishes its API on the global object for the module scripts', () => {
  const { window } = loadTheme(memoryStorage());
  assert.equal(typeof window.appearance?.save, 'function');
});

test('first paint uses the Fleet defaults and survives unreadable storage', () => {
  const defaults = { mode: 'dark', theme: 'obsidian', canvas: 'theme', accent: 'theme', font: 'inter' };
  for (const stored of [undefined, '{oops', 'null', '[1]', JSON.stringify({ mode: 7, theme: 'neon', accent: '<x>' })]) {
    assert.deepEqual({ ...loadTheme(memoryStorage(stored)).root.dataset }, defaults, String(stored));
  }
  const throwing = { getItem() { throw new Error('SecurityError'); } };
  assert.deepEqual({ ...loadTheme(throwing).root.dataset }, defaults);
  assert.equal(loadTheme(memoryStorage(JSON.stringify({ theme: 'astra' }))).root.dataset.theme, 'obsidian', 'renamed palettes map forward');
});

test('clicking Settings controls repaints <html>, persists, and survives a reload', () => {
  const storage = memoryStorage();
  const { root } = loadTheme(storage);
  const el = appearancePanel();
  for (const key of ['theme:rose', 'mode:light', 'accent:gold', 'canvas:pure', 'font:system']) pick(el, key).click();
  const chosen = { theme: 'rose', mode: 'light', accent: 'gold', canvas: 'pure', font: 'system' };
  assert.deepEqual({ ...root.dataset }, chosen);
  assert.deepEqual(JSON.parse(storage.data.get(KEY)), chosen);
  assert.equal(pick(el, 'theme:rose').getAttribute('aria-pressed'), 'true');
  assert.equal(pick(el, 'theme:obsidian').getAttribute('aria-pressed'), 'false');

  assert.deepEqual({ ...loadTheme(storage).root.dataset }, chosen, 'reload applies the saved choice');
});

test('focus stays on the clicked control when several share a value', () => {
  loadTheme(memoryStorage());
  const el = appearancePanel();
  pick(el, 'font:system').click();
  assert.equal(document.activeElement, pick(el, 'font:system'), 'not the System color mode');
  pick(el, 'canvas:theme').click();
  assert.equal(document.activeElement, pick(el, 'canvas:theme'), 'not the Theme accent');
});

test('sign-in popup controls apply too, and a storage failure is reported', () => {
  const { root } = loadTheme({ getItem: () => null, setItem() { throw new Error('QuotaExceededError'); } });
  const el = appearancePanel({ compact: true });
  assert.equal(pick(el, 'canvas:pure'), null, 'compact panel shows palette, mode and accent only');
  pick(el, 'theme:marine').click();
  assert.equal(root.dataset.theme, 'marine');
  assert.match(el.textContent, /Storage unavailable/);
});
