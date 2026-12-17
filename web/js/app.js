import { createApi } from './api.js';
import { h, replace, clock } from './dom.js';
import { icon, logo, popup, scene, siteGlyph, sidebarLayout, connectionLabel, SCENES } from './visuals.js';
import { appearanceButton } from './appearance.js';
import { createStore, shortUrl } from './store.js';
import { createDesktop } from './desktop.js';
import { jobsRoute } from './flow.js';
import { openSearch as openPalette, closeSearch } from './search.js';
import * as fleet from './views/fleet.js';
import * as jobs from './views/jobs.js';
import * as storage from './views/storage.js';
import * as agents from './views/agents.js';
import * as notes from './views/notes.js';
import * as maintenance from './views/maintenance.js';
import * as activity from './views/activity.js';
import * as backups from './views/backups.js';
import * as bots from './views/bots.js';
import * as browser from './views/browser.js';
import * as code from './views/code.js';
import * as settings from './views/settings.js';

const POLL_MS = 15000;

/** #/jobs is Forge for ?view=queue, ?repo= or ?job=, and Workloads otherwise (jobs.js). */
const forgePanel = (q) => jobsRoute(q).panel === 'forge';

/**
 * Routes. `lab` views live in the sidebar's Homelab group; `section` names the top-nav
 * entry a route belongs to. A view's native() names what the desktop shows over it.
 */
const VIEWS = [
  { id: 'fleet', label: 'Fleet', key: 'f', mod: fleet, section: () => 'fleet' },
  { id: 'jobs', label: 'Workloads', key: 'j', mod: jobs, section: (q) => (forgePanel(q) ? 'forge' : 'fleet'), title: (q) => (forgePanel(q) ? 'Forge' : 'Workloads') },
  { id: 'bots', label: 'Bots', key: 'o', mod: bots, section: () => 'bots' },
  { id: 'storage', label: 'Storage', key: 's', mod: storage, lab: true, count: (s) => s.storage.filter((p) => p.status === 'unavailable').length, urgent: true },
  { id: 'backups', label: 'Backups', key: 'b', mod: backups, lab: true, count: (s) => backups.attention(s.backups, s.alerts), urgent: true },
  { id: 'agents', label: 'AI', icon: 'Agents', key: 'a', mod: agents, lab: true, terms: ['usage', 'costs', 'running'], count: (s) => s.agents.data?.length ?? 0 },
  { id: 'notes', label: 'Notes', key: 'n', mod: notes, lab: true },
  { id: 'maintenance', label: 'Maintenance', key: 'm', mod: maintenance, lab: true },
  { id: 'activity', label: 'Activity', key: 'p', mod: activity, lab: true, terms: ['log'] },
  { id: 'browser', label: 'Browser', key: 'w', mod: browser, section: () => 'browser', bare: true },
  { id: 'code', label: 'T3 Code', key: 'c', mod: code, section: () => 'code', bare: true },
  { id: 'settings', label: 'Settings', key: ',', mod: settings },
];

const SECTIONS = [
  { id: 'fleet', label: 'Fleet', icon: 'Fleet', href: '#/fleet', count: (s) => s.hosts.filter((x) => x.state !== 'up').length },
  { id: 'forge', label: 'Forge', icon: 'Forge', href: '#/jobs?view=queue' },
  { id: 'bots', label: 'Bots', icon: 'Bots', href: '#/bots' },
  { id: 'browser', label: 'Browser', icon: 'Browser', href: '#/browser' },
  { id: 'code', label: 'T3 Code', icon: 'Code', href: '#/code' },
];

const state = { status: null, error: null, updatedAt: null, plan: null, online: navigator.onLine };
const listeners = new Set();
const api = createApi({ onUnauthorized: () => showLogin('Session expired. Sign in again.'), onReauth: confirmToken });
const store = createStore();
const desktop = createDesktop();
const app = document.getElementById('app');
const phone = matchMedia('(max-width: 740px)');
const isMac = /Mac|iPhone|iPad/.test(navigator.platform);

let current = null; // { id, view, listener, query }
let pollTimer = 0;
let pollAbort = null;
let shell = null;
let lastRoute = '#/fleet';
let focusWanted = false;

function setState(patch) {
  Object.assign(state, patch);
  for (const fn of listeners) fn(state);
}

function parseHash() {
  const raw = location.hash.replace(/^#\/?/, '');
  const [id, qs = ''] = raw.split('?');
  if (id === 'approvals') {
    history.replaceState(null, '', '#/activity');
    return { id: 'activity', query: new URLSearchParams() };
  }
  return { id: VIEWS.some((v) => v.id === id) ? id : 'fleet', query: new URLSearchParams(qs) };
}

export function navigate(id, params = {}) {
  const qs = new URLSearchParams(params).toString();
  const next = `#/${id}${qs ? `?${qs}` : ''}`;
  if (location.hash === next) route();
  else location.hash = next;
}

const openExternal = (url) => window.open(url, '_blank', 'noopener,noreferrer');
/** Desktop tabs shown in the current space, including tabs whose space the hub does not know. */
const currentTabs = () => desktop.tabsIn(store.space().id, store.state.spaces.map((s) => s.id));

// ---- auth ----------------------------------------------------------------

/** Ends the signed-in shell: no view keeps listening and no old status survives into the next session. */
function showLogin(message = '') {
  stopPolling();
  desktop?.present('lab');
  closeSearch();
  for (const d of document.querySelectorAll('dialog[open]:not(.reauth)')) d.close();
  if (current) listeners.delete(current.listener);
  current?.view.unmount?.();
  bots.forget();
  jobs.forget();
  current = null;
  shell?.teardown();
  shell = null;
  Object.assign(state, { status: null, plan: null, updatedAt: null, error: null });
  const input = h('input', { type: 'password', id: 'login-token', name: 'token', autocomplete: 'current-password', required: true });
  const error = h('p', { class: 'login-error', role: 'alert' }, message);
  const button = h('button', { type: 'submit', class: 'primary' }, 'Sign in');
  const form = h(
    'form',
    {
      class: 'login',
      onsubmit: async (e) => {
        e.preventDefault();
        button.disabled = true;
        error.textContent = '';
        try {
          await api.login(input.value.trim());
          input.value = '';
          start();
        } catch (err) {
          error.textContent = err.kind === 'auth' ? 'Token rejected.' : err.message;
          button.disabled = false;
          input.select();
        }
      },
    },
    h('div', { class: 'login-brand' }, logo(32), h('span', {}, 'Superlab'), appearanceButton()),
    h('label', { class: 'login-label', for: 'login-token' }, 'Admin token'),
    input,
    button,
    error,
  );
  replace(app, h('main', { class: 'login-wrap' }, form));
  document.title = 'Sign in · Superlab';
  input.focus();
}

/**
 * Modal that proves the admin token again before a sensitive action. The token
 * goes from the password field straight to /api/auth/reauth and is cleared.
 */
function confirmToken(purpose) {
  return new Promise((resolve) => {
    const input = h('input', { type: 'password', name: 'token', autocomplete: 'current-password', required: true, 'aria-label': 'Admin token', placeholder: 'Admin token' });
    const error = h('p', { class: 'login-error', role: 'alert' });
    const confirm = h('button', { type: 'submit', class: 'primary' }, 'Confirm');
    const cancel = h('button', { type: 'button', class: 'ghost', onclick: () => dialog.close() }, 'Cancel');
    let ok = false;
    const dialog = h(
      'dialog',
      { class: 'reauth', 'aria-labelledby': 'reauth-title' },
      h(
        'form',
        {
          onsubmit: async (e) => {
            e.preventDefault();
            confirm.disabled = true;
            error.textContent = '';
            try {
              await api.reauth(input.value.trim());
              ok = true;
              dialog.close();
            } catch (err) {
              error.textContent = err.status === 403 ? 'Token rejected.' : err.message;
              confirm.disabled = false;
              input.select();
            }
          },
        },
        h('h2', { id: 'reauth-title' }, 'Confirm admin token'),
        h('p', { class: 'muted' }, `Enter the admin token to ${purpose}. It stays valid for 5 minutes.`),
        input,
        error,
        h('div', { class: 'form-actions' }, confirm, cancel),
      ),
    );
    dialog.addEventListener('close', () => {
      input.value = '';
      dialog.remove();
      syncNative();
      resolve(ok);
    });
    document.body.append(dialog);
    dialog.showModal();
    syncNative();
    input.focus();
  });
}

async function logout() {
  desktop?.present('lab');
  closeSearch();
  try {
    await api.logout();
  } catch {
    // Session is cleared locally either way.
  }
  showLogin();
}

// ---- shell ---------------------------------------------------------------

const sectionOf = (id, query) => VIEWS.find((v) => v.id === id)?.section?.(query) ?? '';

function buildShell() {
  const side = h('aside', { class: 'side', 'aria-label': 'Sidebar' });
  const sections = h('nav', { class: 'sections', 'aria-label': 'Apps' });
  const tabbar = h('nav', { class: 'tabbar', 'aria-label': 'Apps' });
  const conn = h('span', { class: 'conn', role: 'status' });
  const find = h(
    'button',
    { type: 'button', class: 'find', title: 'Search (/)', 'aria-label': 'Search', onclick: () => openSearch() },
    icon('Search', 17),
    h('span', { class: 'find-label' }, 'Search'),
    h('kbd', {}, isMac ? '⌘ K' : 'Ctrl K'),
  );
  const topbar = h(
    'header',
    { class: 'topbar' },
    h('button', { type: 'button', class: 'icon-btn menu-btn', 'aria-label': 'Open sidebar', onclick: () => setSideOpen(true) }, icon('Menu', 21)),
    h('a', { class: 'top-brand', href: '#/fleet', 'aria-label': 'Superlab' }, logo(25)),
    sections,
    h('div', { class: 'top-right' }, conn, find),
  );
  const localbar = h('div', { class: 'localbar' });
  const view = h('div', { class: 'view' });
  const content = h('main', { class: 'content', id: 'content', tabindex: '-1' }, localbar, view);
  const scrim = h('div', { class: 'scrim', onclick: () => setSideOpen(false) });
  const root = h('div', { class: 'shell' }, side, scrim, h('div', { class: 'main' }, topbar, content), tabbar);
  replace(app, root);

  const resize = new ResizeObserver(() => syncNative());
  resize.observe(content);
  const onDesktop = (_, follow) => {
    if (follow && followDesktop(follow)) return;
    paintChrome(state);
    current?.view.desktop?.();
    syncNative();
  };
  const unsubs = [store.subscribe(() => paintChrome(state)), desktop?.subscribe(onDesktop)].filter(Boolean);
  const onWidth = () => paintChrome(state);
  window.addEventListener('resize', onWidth);

  shell = {
    root, side, sections, tabbar, conn, find, localbar, view, content, sideKey: '',
    teardown() {
      resize.disconnect();
      unsubs.forEach((u) => u());
      window.removeEventListener('resize', onWidth);
      closeMenu();
      listeners.delete(paintChrome);
    },
  };
  listeners.add(paintChrome);
  paintChrome(state);
}

const layout = () => sidebarLayout({ ...store.state.prefs, view: current?.id ?? '', phone: phone.matches, width: window.innerWidth });

function toggleFold() {
  store.setPref('fold', !layout().folded);
}

function setSideOpen(open) {
  if (!shell) return;
  shell.root.classList.toggle('side-open', open && phone.matches);
  if (open) shell.side.querySelector('a, button')?.focus();
  syncNative();
}

const countOf = (def, st) => (st.status && def.count ? def.count(st.status, st) : 0);

function paintChrome(st) {
  if (!shell) return;
  const id = current?.id ?? '';
  const query = current?.query ?? new URLSearchParams();
  const section = sectionOf(id, query);
  shell.root.classList.toggle('folded', layout().folded);
  shell.find.title = id === 'bots' && desktop?.state.botsOrigin ? 'Search and Bots commands (Ctrl K)' : 'Search (/)';
  shell.root.dataset.view = id;
  shell.root.dataset.section = section;
  shell.content.classList.toggle('bare', Boolean(VIEWS.find((v) => v.id === id)?.bare));

  const link = (sec, cls) => {
    const n = countOf(sec, st);
    return h(
      'a',
      { class: cls, href: sec.href, 'aria-current': section === sec.id ? 'page' : undefined, title: sec.label },
      icon(sec.icon, cls === 'tab' ? 20 : 18),
      h('span', { class: 'label' }, sec.label),
      n ? h('span', { class: 'count urgent' }, String(n)) : null,
    );
  };
  replace(shell.sections, SECTIONS.map((sec) => link(sec, 'sec-link')));
  replace(shell.tabbar, SECTIONS.map((sec) => link(sec, 'tab')));

  const onJobs = id === 'jobs';
  replace(
    shell.localbar,
    section === 'fleet'
      ? h(
          'div',
          { class: 'switch local', role: 'group', 'aria-label': 'Fleet view' },
          h('a', { href: '#/fleet', 'aria-current': onJobs ? undefined : 'page' }, icon('Fleet', 15), 'Hosts'),
          h('a', { href: '#/jobs', 'aria-current': onJobs ? 'page' : undefined }, icon('Workloads', 15), 'Workloads'),
        )
      : null,
  );

  const bad = !st.online || Boolean(st.error);
  replace(shell.conn, bad ? icon('Offline', 16) : null, connectionLabel(st, ''));
  shell.conn.title = st.error?.message ?? (st.updatedAt ? `Updated ${clock(st.updatedAt)}` : '');
  shell.conn.classList.toggle('bad', bad);

  paintSide(st);
}

// ---- sidebar -------------------------------------------------------------

function paintSide(st) {
  const sp = store.space();
  const id = current?.id ?? '';
  const dTabs = desktop ? currentTabs() : null;
  const activeTab = desktop && id === 'browser' ? current?.view.activeTab?.() : null;
  const { folded, tabs: showTabs } = layout();
  const key = JSON.stringify([id, current?.query?.toString(), store.state, dTabs, activeTab, folded, showTabs]);
  if (key !== shell.sideKey) {
    shell.sideKey = key;
    const tabs = dTabs ?? sp.tabs;
    const fold = folded ? 'Expand sidebar' : 'Collapse sidebar';
    const lab = group('lab', 'Homelab', VIEWS.filter((v) => v.lab).map(navItem), null, folded);
    const tabList = tabs.length ? tabs.map((t) => tabItem(t, Boolean(dTabs), activeTab === t.id)) : h('p', { class: 'side-empty' }, 'No open tabs');
    const add = h('button', { type: 'button', class: 'icon-btn add', title: 'New tab', 'aria-label': 'New tab', onclick: () => newTab() }, icon('Plus', 16));
    // The rail has no room for the empty note, so an empty Tabs group leaves it.
    const tabGroup = showTabs && (tabs.length || !folded) ? group('tabs', 'Tabs', tabList, add, folded) : null;
    replace(
      shell.side,
      h(
        'div',
        { class: 'brand' },
        h('a', { class: 'brand-link', href: '#/fleet' }, logo(26), h('b', {}, 'Superlab')),
        h('button', { type: 'button', class: 'icon-btn fold-btn', title: fold, 'aria-label': fold, 'aria-expanded': String(!folded), onclick: toggleFold }, icon('Panel', 18)),
        h('button', { type: 'button', class: 'icon-btn close-side', 'aria-label': 'Close sidebar', onclick: () => setSideOpen(false) }, icon('Close', 18)),
      ),
      h(
        'div',
        { class: 'side-scroll' },
        h('button', { type: 'button', class: 'space', title: `Space: ${sp.name}`, 'aria-haspopup': 'menu', 'aria-expanded': 'false', onclick: (e) => toggleMenu(e.currentTarget) }, scene(sp.scene), h('span', { class: 'space-name' }, sp.name), icon('UpDown', 15)),
        sp.pins.length ? h('div', { class: 'pins' }, sp.pins.map((p) => pinItem(p, dTabs, activeTab))) : null,
        h('div', { class: 'groups' }, lab, tabGroup && h('div', { class: 'rule' }), tabGroup),
      ),
      h(
        'div',
        { class: 'bottom' },
        h('a', { class: 'item', href: '#/settings', title: `Settings (${isMac ? '⌘' : 'Ctrl'} ,)`, 'aria-current': id === 'settings' ? 'page' : undefined }, icon('Settings', 19), h('span', { class: 'label' }, 'Settings'), icon('Open', 14)),
        h('button', { type: 'button', class: 'icon-btn signout', title: 'Sign out', 'aria-label': 'Sign out', onclick: logout }, icon('SignOut', 17)),
      ),
    );
  }
  for (const a of shell.side.querySelectorAll('[data-view]')) {
    const def = VIEWS.find((v) => v.id === a.dataset.view);
    const n = countOf(def, st);
    const badge = a.querySelector('.count');
    badge.textContent = n ? String(n) : '';
    badge.classList.toggle('urgent', Boolean(def.urgent && n));
  }
}

/** A titled sidebar group. The rail has no group titles, so there every group shows its items. */
function group(name, title, items, extra, folded) {
  const collapsed = store.state.prefs.collapsed[name] && !folded;
  return h(
    'section',
    { class: ['group', collapsed && 'collapsed'], 'aria-label': title },
    h('div', { class: 'group-head' }, h('button', { type: 'button', class: 'group-toggle', 'aria-expanded': String(!collapsed), onclick: () => store.setPref('collapsed', { [name]: !collapsed }) }, title, icon(collapsed ? 'Open' : 'Down', 13)), extra),
    collapsed ? null : h('div', { class: 'group-items' }, items),
  );
}

function navItem(v) {
  return h(
    'a',
    { class: 'item', href: `#/${v.id}`, 'data-view': v.id, title: `${v.label} (g ${v.key})`, 'aria-current': current?.id === v.id ? 'page' : undefined },
    icon(v.icon ?? v.label, 18),
    h('span', { class: 'label' }, v.label),
    h('span', { class: 'count' }),
  );
}

function tabItem(t, native, selected) {
  const title = t.title || shortUrl(t.url);
  const open = native ? () => navigate('browser', { tab: t.id }) : () => (store.visit(t.url, title), openExternal(t.url));
  const close = native ? () => desktop.dispatch({ type: 'close', tabId: t.id }) : () => store.closeTab(t.id);
  return h(
    'div',
    { class: ['item', 'tab', selected && 'selected'] },
    h('button', { type: 'button', class: 'tab-open', title: `${title}\n${shortUrl(t.url)}`, onclick: open }, siteGlyph(t.url, title, 16), h('span', { class: 'label' }, title)),
    h('button', { type: 'button', class: 'tab-close', 'aria-label': `Close ${title}`, title: 'Close tab', onclick: close }, icon('Close', 13)),
  );
}

/** Opens a saved page: a new desktop tab in this space, shown once it exists, or a browser tab. */
async function openPage(url, title) {
  store.visit(url, title);
  if (!desktop) return openExternal(url);
  const result = await desktop.dispatch({ type: 'open', spaceId: store.space().id, url });
  if (result?.ok && result.tabId) navigate('browser', { tab: result.tabId });
}

function pinItem(p, dTabs, activeTab) {
  const match = dTabs?.find((t) => t.url === p.url);
  const go = () => (match ? navigate('browser', { tab: match.id }) : openPage(p.url, p.title));
  return h('button', { type: 'button', class: ['pin', match && match.id === activeTab && 'selected'], title: `${p.title}\n${shortUrl(p.url)}`, onclick: go }, siteGlyph(p.url, p.title, 21), h('span', { class: 'label' }, p.title));
}

function newTab() {
  focusWanted = true;
  setSideOpen(false);
  navigate('browser', { tab: 'new' });
}

function focusAddress() {
  if (current?.id === 'browser' && current.view.focusAddress) return current.view.focusAddress();
  focusWanted = true;
  navigate('browser');
}

// ---- spaces menu ---------------------------------------------------------

let menu = null;

function closeMenu() {
  if (!menu) return;
  menu.el.remove();
  menu.button?.setAttribute('aria-expanded', 'false');
  document.removeEventListener('pointerdown', menu.outside, true);
  menu = null;
  syncNative();
}

function toggleMenu(button) {
  if (menu) return closeMenu();
  const sp = store.space();
  const pick = (fn) => () => (closeMenu(), fn());
  const el = h(
    'div',
    { class: 'menu', role: 'menu', 'aria-label': 'Spaces' },
    store.state.spaces.map((s) =>
      h('button', { type: 'button', role: 'menuitemradio', 'aria-checked': String(s.id === sp.id), class: 'menu-space', onclick: pick(() => store.switchSpace(s.id)) }, scene(s.scene), h('span', {}, s.name), s.id === sp.id ? icon('Check', 17) : null),
    ),
    h('div', { class: 'rule' }),
    h('button', { type: 'button', role: 'menuitem', class: 'menu-item', onclick: pick(newSpaceDialog) }, icon('Plus', 16), 'New space'),
    h('button', { type: 'button', role: 'menuitem', class: 'menu-item', onclick: pick(() => navigate('settings', { tab: 'spaces' })) }, icon('Settings', 16), 'Manage spaces'),
  );
  el.addEventListener('keydown', (e) => {
    const items = [...el.querySelectorAll('button')];
    const i = items.indexOf(document.activeElement);
    if (e.key === 'Escape') (closeMenu(), button.focus());
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      items[(i + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length].focus();
    }
  });
  shell.root.append(el);
  const r = button.getBoundingClientRect();
  const width = Math.max(240, r.width);
  el.style.setProperty('left', `${Math.max(8, Math.min(r.left, window.innerWidth - width - 8))}px`);
  el.style.setProperty('top', `${r.bottom + 6}px`);
  el.style.setProperty('min-width', `${width}px`);
  const outside = (e) => !el.contains(e.target) && !button.contains(e.target) && closeMenu();
  document.addEventListener('pointerdown', outside, true);
  menu = { el, button, outside };
  button.setAttribute('aria-expanded', 'true');
  el.querySelector('[aria-checked="true"]')?.focus();
  syncNative();
}

export function newSpaceDialog() {
  let chosen = store.state.spaces.length % SCENES.length;
  const name = h('input', { type: 'text', required: true, maxlength: 40, placeholder: 'Space name', 'aria-label': 'Space name', autocomplete: 'off' });
  const scenes = h('div', { class: 'scene-pick', role: 'radiogroup', 'aria-label': 'Artwork' });
  const paintScenes = () =>
    replace(scenes, SCENES.map((sc, i) => h('button', { type: 'button', role: 'radio', 'aria-checked': String(i === chosen), 'aria-label': sc.name, title: sc.name, onclick: () => ((chosen = i), paintScenes()) }, scene(i))));
  paintScenes();
  const dialog = popup(
    'New space',
    h(
      'form',
      {
        class: 'form',
        onsubmit: (e) => {
          e.preventDefault();
          if (!name.value.trim()) return;
          store.addSpace(name.value, chosen);
          dialog.close();
        },
      },
      h('p', { class: 'muted' }, 'A space keeps its own tabs, pins, bookmarks and history.'),
      name,
      scenes,
      h('div', { class: 'form-actions' }, h('button', { type: 'submit', class: 'primary' }, 'Create space'), h('button', { type: 'button', class: 'ghost', onclick: () => dialog.close() }, 'Cancel')),
    ),
  );
  name.focus();
}

// ---- desktop presentation ------------------------------------------------

/** Shows the current view's native content, or the lab whenever anything covers it. */
function syncNative() {
  if (!desktop) return;
  const covered = !shell || document.querySelector('dialog[open]') || menu || shell.root.classList.contains('side-open');
  const target = covered ? null : current?.view.native?.();
  if (!target) desktop.present('lab');
  else desktop.present(target.mode, { ...target, clip: shell.content });
}

/**
 * The desktop showed a tab it just opened (a link from T3, the bots UI or the hub, or a
 * popup) or T3 for a pairing link: the hub moves to that view, in the tab's space.
 */
function followDesktop(follow) {
  if (!shell) return false;
  if (follow.view === 'code') {
    navigate('code');
    return true;
  }
  const { tab } = follow;
  if (tab.spaceId !== store.space().id && store.state.spaces.some((s) => s.id === tab.spaceId)) store.switchSpace(tab.spaceId);
  navigate('browser', { tab: tab.id });
  return true;
}

document.addEventListener('superlab-overlay', () => syncNative());

// ---- routing -------------------------------------------------------------

function route() {
  if (!shell) return;
  closeMenu();
  setSideOpen(false);
  const { id, query } = parseHash();
  if (id !== 'settings') lastRoute = location.hash || '#/fleet';
  if (current?.id === id) {
    current.query = query;
    current.view.query?.(query);
    document.title = `${titleOf(id, query)} · Superlab`;
    paintChrome(state);
    syncNative();
    return;
  }
  if (current) {
    if (current.view.canLeave && !current.view.canLeave()) {
      history.replaceState(null, '', `#/${current.id}${current.query.size ? `?${current.query}` : ''}`);
      return;
    }
    listeners.delete(current.listener);
    current.view.unmount?.();
  }
  const def = VIEWS.find((v) => v.id === id);
  shell.view.replaceChildren();
  shell.content.scrollTop = 0;
  const ctx = {
    api,
    state,
    navigate,
    setState,
    poll,
    query,
    shell: {
      store,
      desktop,
      logout,
      openSearch,
      openExternal,
      expired: () => showLogin('Session expired. Sign in again.'),
      newSpace: newSpaceDialog,
      back: () => (location.hash = lastRoute),
      sync: () => syncNative(),
      repaint: () => paintChrome(state),
      takeFocus: () => {
        const wanted = focusWanted;
        focusWanted = false;
        return wanted;
      },
    },
  };
  current = { id, query, view: {}, listener: null };
  const view = def.mod.mount(shell.view, ctx) ?? {};
  const listener = (st) => view.update?.(st);
  listeners.add(listener);
  Object.assign(current, { view, listener });
  document.title = `${titleOf(id, query)} · Superlab`;
  view.update?.(state);
  paintChrome(state);
  syncNative();
}

const titleOf = (id, query) => {
  const def = VIEWS.find((v) => v.id === id);
  return def.title?.(query) ?? def.label;
};

// ---- search --------------------------------------------------------------

const SETTINGS_TABS = [
  ['appearance', 'Appearance'],
  ['browser', 'Browser settings'],
  ['spaces', 'Spaces'],
  ['code', 'T3 Code address'],
];

/** Go-to rows: every view except Settings (its tabs are setting rows), plus Forge. */
const searchViews = () => [
  ...VIEWS.filter((v) => v.id !== 'settings').map((v) => ({ id: v.id, label: v.label, terms: v.terms, detail: v.lab ? 'Homelab' : v.id === 'jobs' ? 'Fleet' : '' })),
  { id: 'forge', label: 'Forge', detail: 'Jobs and recipes', terms: ['queue'], go: () => navigate('jobs', { view: 'queue' }) },
  { id: 'quotas', label: 'Quotas', detail: 'AI', terms: ['limits', 'credits', 'plan'], go: () => navigate('agents', { tab: 'quotas' }) },
];

const searchSources = [
  {
    id: 'bots',
    label: 'Bots',
    search: (q, { signal }) =>
      bots.searchBots(q, { signal, navigate }).catch((err) => {
        if (err?.kind === 'auth') showLogin('Session expired. Sign in again.');
        throw err?.message === 'bots unavailable' ? new Error('the bots server did not answer') : err;
      }),
  },
];

let palette = null;

function openSearch() {
  if (!shell) return;
  closeMenu();
  setSideOpen(false);
  const handle = openPalette({ state, api, navigate, views: searchViews(), extras: searchExtras, sources: searchSources });
  if (handle !== palette) {
    palette = handle;
    handle.dialog.addEventListener('close', () => {
      if (palette === handle) palette = null;
      // After a chosen row's route change, so the old view's native content does not flash back.
      setTimeout(syncNative);
    });
  }
  syncNative();
}

/**
 * Shell rows for search, read on every keystroke: tabs, pins and bookmarks (one row per page),
 * spaces, Code and settings.
 */
function searchExtras() {
  const sp = store.space();
  const out = current?.view.commands?.() ?? [];
  const add = (kind, id, label, detail, go, terms = []) => out.push({ kind, id, label, detail, go, terms });
  const seen = new Set();
  const once = (url) => !seen.has(url) && seen.add(url);
  for (const t of desktop ? currentTabs() : sp.tabs) {
    if (!once(t.url)) continue;
    const go = desktop ? () => navigate('browser', { tab: t.id }) : () => (store.visit(t.url, t.title), openExternal(t.url));
    add('tab', t.id, t.title || shortUrl(t.url), shortUrl(t.url), go, [t.url]);
  }
  for (const p of sp.pins) if (once(p.url)) add('pin', p.id, p.title, shortUrl(p.url), () => openPage(p.url, p.title), [p.url]);
  for (const b of sp.bookmarks) if (once(b.url)) add('bookmark', b.id, b.title, shortUrl(b.url), () => openPage(b.url, b.title), [b.url]);
  add('tab', 'new', 'New tab', 'Browser', newTab);
  for (const s of store.state.spaces) if (s.id !== sp.id) add('space', s.id, `Switch to ${s.name}`, 'Space', () => store.switchSpace(s.id));
  add('space', 'new', 'New space', 'Space', newSpaceDialog);
  if (desktop) add('code', 't3-settings', 'T3 Code settings', 'Code', () => (navigate('code'), desktop.dispatch({ type: 't3Settings' })), ['t3']);
  else if (store.state.code.url) add('code', 'open', 'Open T3 Code', shortUrl(store.state.code.url), () => openExternal(store.state.code.url), ['t3']);
  for (const [tab, label] of SETTINGS_TABS) add('setting', tab, label, 'Settings', () => navigate('settings', { tab }));
  add('setting', 'sign-out', 'Sign out', 'Settings', logout);
  return out;
}

// ---- polling -------------------------------------------------------------

async function poll() {
  clearTimeout(pollTimer);
  pollAbort?.abort();
  pollAbort = new AbortController();
  try {
    const status = await api.status({ signal: pollAbort.signal });
    setState({ status, error: null, updatedAt: new Date() });
  } catch (err) {
    if (err.name === 'AbortError' || err.kind === 'auth') return;
    setState({ error: err });
  }
  schedule();
}

function schedule() {
  clearTimeout(pollTimer);
  if (document.visibilityState === 'visible' && api.authenticated) pollTimer = setTimeout(poll, POLL_MS);
}

function stopPolling() {
  clearTimeout(pollTimer);
  pollAbort?.abort();
}

function start() {
  buildShell();
  route();
  poll();
}

// ---- global keys and desktop signals ------------------------------------

let pendingG = 0;
document.addEventListener('keydown', (e) => {
  if (!shell) return;
  const mod = e.ctrlKey || e.metaKey;
  const open = document.querySelector('dialog[open]');
  if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k') {
    e.preventDefault();
    if (!open) openSearch();
    return;
  }
  if (mod && e.key === ',') {
    e.preventDefault();
    if (!open) navigate('settings');
    return;
  }
  if (e.key === 'Escape' && !open) {
    if (menu) return closeMenu();
    if (shell.root.classList.contains('side-open')) return setSideOpen(false);
  }
  if (mod || e.altKey) return;
  const t = e.target;
  if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement || t instanceof HTMLSelectElement || t?.isContentEditable) return;
  if (open) return;
  if (e.key === '/') {
    e.preventDefault();
    openSearch();
  } else if (e.key === 'r') {
    poll();
  } else if (e.key === 'g') {
    pendingG = Date.now();
  } else if (Date.now() - pendingG < 1000) {
    const v = VIEWS.find((x) => x.key === e.key);
    pendingG = 0;
    if (v) navigate(v.id);
  }
});

// Ctrl+K in the desktop app arrives here; the desktop has already stepped its native view aside.
window.addEventListener('superlab-search', () => {
  if (!shell) return;
  if (palette) closeSearch();
  else if (!document.querySelector('dialog[open]')) openSearch();
});
window.addEventListener('superlab-new-tab', () => shell && newTab());
window.addEventListener('superlab-address', () => shell && focusAddress());
window.addEventListener('hashchange', route);
window.addEventListener('online', () => (setState({ online: true }), poll()));
window.addEventListener('offline', () => setState({ online: false }));
window.addEventListener('storage', (e) => {
  if (e.key === 'superlab.shell') store.reload();
  if (e.key === 'superlab.appearance') {
    try {
      globalThis.appearance?.save(JSON.parse(e.newValue));
    } catch {
      // Unreadable value from another tab; keep the current appearance.
    }
  }
});
phone.addEventListener('change', () => (setSideOpen(false), paintChrome(state)));
document.addEventListener('visibilitychange', () => (document.visibilityState === 'visible' ? poll() : stopPolling()));
window.addEventListener('beforeunload', (e) => {
  if (current?.view.canLeave && !current.view.canLeave(true)) e.preventDefault();
});

(async () => {
  try {
    if (await api.session()) start();
    else showLogin();
  } catch (err) {
    showLogin(err.kind === 'offline' ? 'Server unreachable.' : err.message);
  }
})();
