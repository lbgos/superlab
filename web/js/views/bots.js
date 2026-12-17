// Read-only roster and chat are available immediately. The desktop can show the official
// Bots app in its own partition when paired, or on request for pairing and replies.
import { THREAD_ID } from '../desktop.js';
import { ApiError } from '../api.js';
import { h, replace, dot, stamp, clock } from '../dom.js';
import { icon } from '../visuals.js';
import { renderMarkdown } from '../markdown.js';
import { facts, count } from './common.js';

const REFRESH_MS = 30000;
const CHAT_MS = 15000;
const SEARCH_CACHE_MS = 15000;
const LOOPBACK = new Set(['localhost', '127.0.0.1', '[::1]']);
const CHECK_DOT = { ok: 'up', off: 'unknown', missing: 'degraded', error: 'down' };
/** Scrolled within this many pixels of the end counts as reading the newest message. */
const STICK_PX = 48;
/** A time label goes between messages this far apart. */
const GAP_MS = 30 * 60000;
const DAY_MS = 86400000;

// ---- data ------------------------------------------------------------------

const str = (v) => (typeof v === 'string' ? v : '');
const text = (v) => (typeof v === 'string' && v ? v : null);
const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const list = (v) => (Array.isArray(v) ? v : []);
const record = (v) => (v && typeof v === 'object' ? v : {});

function date(v) {
  if (typeof v !== 'string') return null;
  const d = new Date(v);
  return Number.isNaN(d.getTime()) ? null : d;
}

/** The origin of an `https` URL (or `http` on loopback) without credentials; null otherwise. */
export function safeOrigin(v) {
  if (typeof v !== 'string') return null;
  try {
    const u = new URL(v);
    const ok = u.protocol === 'https:' || (u.protocol === 'http:' && LOOPBACK.has(u.hostname));
    return ok && !u.username && !u.password ? u.origin : null;
  } catch {
    return null;
  }
}

export function normalizeBots(raw) {
  const o = record(raw);
  return {
    ui: safeOrigin(o.ui),
    bots: list(o.bots).map(normalizeBot).filter((b) => b.id && b.name),
    readiness: Array.isArray(o.readiness)
      ? o.readiness.map((c) => ({ id: str(c?.id), label: str(c?.label), state: str(c?.state) || 'unknown', detail: str(c?.detail) })).filter((c) => c.id)
      : null,
    environments: Array.isArray(o.environments)
      ? o.environments.map((e) => ({ id: str(e?.id), label: str(e?.label), linkAccess: str(e?.linkAccess), writes: e?.writes === true })).filter((e) => e.id)
      : null,
  };
}

function normalizeBot(raw) {
  const b = record(raw);
  return {
    id: str(b.id),
    name: str(b.name),
    description: text(b.description),
    model: text(b.model),
    workerModel: text(b.workerModel),
    createdAt: date(b.createdAt),
    notifiedAt: date(b.notifiedAt),
    resumesAt: date(b.resumesAt),
    unread: b.unread === true,
    stopped: b.stopped === true,
    stopReason: text(b.stopReason),
    muted: b.muted === true,
    main: b.main === true,
    standalone: b.standalone === true,
    tokensToday: num(b.tokensToday),
    dailyTokenCap: num(b.dailyTokenCap),
    noteCount: num(b.noteCount),
    grants: list(b.grants)
      .map((g) => ({ environment: str(g?.environment), access: str(g?.access) }))
      .filter((g) => g.environment && g.access),
    pendingRequests: num(b.pendingRequests),
  };
}

/** The normalized snapshot, or null when bots are not configured on the server. */
export async function loadBots({ signal } = {}) {
  let res;
  try {
    res = await globalThis.fetch('/api/bots', { headers: { accept: 'application/json' }, credentials: 'same-origin', signal });
  } catch (err) {
    if (err?.name === 'AbortError') throw err;
    throw new ApiError('offline', 'Server unreachable');
  }
  if (res.status === 404) return null;
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    const message = typeof data?.error === 'string' ? data.error : `HTTP ${res.status}`;
    throw new ApiError(res.status === 401 ? 'auth' : 'http', message, res.status, data);
  }
  return normalizeBots(data);
}

// Session memory: the snapshot search reuses, the bot shown last and the owner's view choice.
let session = 0;
let recent = null; // { at, data }
let lastBot = null;
let builtIn = false;

/** Drops everything this module remembers about the signed-in owner. */
export function forget() {
  session++;
  recent = null;
  lastBot = null;
  builtIn = false;
}

async function load(signal) {
  const started = session;
  try {
    const data = await loadBots({ signal });
    if (started !== session) return null;
    recent = { at: Date.now(), data };
    return data;
  } catch (err) {
    if (started !== session) return null;
    if (err?.kind === 'auth') forget();
    throw err;
  }
}

/** Bots whose name, description or model contains `query`; name matches first. */
export function matchBots(bots, query) {
  const q = query.trim().toLowerCase();
  if (!q) return [];
  const rank = (b) => {
    const name = b.name.toLowerCase();
    if (name.startsWith(q)) return 0;
    if (name.includes(q)) return 1;
    return [b.description, b.model].some((f) => f?.toLowerCase().includes(q)) ? 2 : -1;
  };
  return bots
    .map((b) => [rank(b), b])
    .filter(([r]) => r >= 0)
    .sort((a, b) => a[0] - b[0] || a[1].name.localeCompare(b[1].name))
    .map(([, b]) => b);
}

/** The roster's order, as in the bots app: the main bot, then the most recent activity first. */
export function rosterOrder(bots) {
  const at = (b) => (b.notifiedAt ?? b.createdAt)?.getTime() ?? 0;
  return [...bots].sort((a, b) => Number(b.main) - Number(a.main) || at(b) - at(a) || a.name.localeCompare(b.name));
}

/** Search integration. Resolves to [] when bots are not configured. */
export async function searchBots(query, { signal, navigate } = {}) {
  if (!String(query ?? '').trim()) return [];
  const data = recent && Date.now() - recent.at < SEARCH_CACHE_MS ? recent.data : await load(signal);
  if (!data) return [];
  return matchBots(data.bots, String(query))
    .slice(0, 8)
    .map((b) => ({ id: b.id, label: b.name, detail: b.description ?? b.model ?? '', kind: 'bot', go: () => navigate('bots', { bot: b.id }) }));
}

// ---- conversation ----------------------------------------------------------------

const FROM = new Set(['bot', 'owner', 'agent', 'linked', 'scheduled', 'service', 'unknown']);

export function normalizeConversation(raw) {
  const o = record(raw);
  return {
    bot: str(o.bot),
    earlier: o.earlier === true,
    messages: list(o.messages).map((m) => ({
      from: FROM.has(m?.from) ? m.from : 'unknown',
      via: m?.via === 'telegram' || m?.via === 'mcp' ? m.via : null,
      sender: text(m?.sender),
      text: text(m?.text),
      at: date(m?.at),
      streaming: m?.streaming === true,
    })),
  };
}

/**
 * One bot's recent chat. Errors carry `kind`: `offline`, `auth`, `gone` (not in the bot list),
 * `drift` (the bots server answers in a shape this view cannot read) or `http`.
 */
export async function loadConversation(id, { signal } = {}) {
  let res;
  try {
    res = await globalThis.fetch(`/api/bots/conversation?bot=${encodeURIComponent(id)}`, {
      headers: { accept: 'application/json' },
      credentials: 'same-origin',
      cache: 'no-store',
      signal,
    });
  } catch (err) {
    if (err?.name === 'AbortError') throw err;
    throw new ApiError('offline', 'Server unreachable');
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    const message = typeof data?.error === 'string' ? data.error : `HTTP ${res.status}`;
    const kind = res.status === 401 ? 'auth' : res.status === 404 ? 'gone' : message === 'conversation format changed' ? 'drift' : 'http';
    throw new ApiError(kind, message, res.status);
  }
  const conversation = normalizeConversation(data);
  if (conversation.bot !== id) throw new ApiError('drift', 'conversation for another bot');
  return conversation;
}

/** Who a message is from, in words. Only the owner's own messages read as "You". */
export function authorLabel(m, botName) {
  switch (m.from) {
    case 'bot':
      return botName;
    case 'owner':
      return m.via === 'telegram' ? 'You · Telegram' : 'You';
    case 'agent':
      return m.sender ? `${m.sender} (bot)` : 'Another agent';
    case 'linked':
      return 'Agent in a linked environment';
    case 'scheduled':
      return 'Scheduled task';
    case 'service':
      return m.via === 'mcp' ? 'Sent over MCP' : 'Bots server';
    default:
      return 'Unknown sender';
  }
}

// ---- time --------------------------------------------------------------------

const startOfDay = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
const hm = (d) => d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

/** A roster time, as in the bots app: the clock today, then Yesterday, a weekday, a date. */
export function listTime(d, now = new Date()) {
  if (!d) return '';
  const days = Math.round((startOfDay(now) - startOfDay(d)) / DAY_MS);
  if (days <= 0) return hm(d);
  if (days === 1) return 'Yesterday';
  if (days < 7) return d.toLocaleDateString([], { weekday: 'short' });
  return d.toLocaleDateString([], { day: 'numeric', month: 'short' });
}

const timeLabel = (d, now) => (startOfDay(d) === startOfDay(now) ? `Today ${hm(d)}` : `${listTime(d, now)} ${hm(d)}`);

// ---- bots app ------------------------------------------------------------------

export const botsUiHref = (ui) => `${ui}/bots`;
export const chatHref = (ui, id) => `${ui}/bots?thread=${encodeURIComponent(id)}`;

const newTab = () => h('span', { class: 'sr' }, ' (new tab)');

// ---- chat rows ------------------------------------------------------------------

/** Markdown for bot text: only external links stay links; anything else reads as text. */
const mdH = (tag, props, ...kids) => (tag === 'a' && !props?.target ? h('span', {}, ...kids) : h(tag, props, ...kids));

/**
 * Message rows for a conversation, oldest first, with a time label wherever 30 minutes pass or
 * the day changes. `open(label)` links to the full chat, or is null when there is no way there.
 * Text always goes in as text nodes.
 */
export function conversationRows(conversation, botName, open, now = new Date()) {
  const rows = [];
  if (conversation.earlier) rows.push(h('p', { class: 'chat-note' }, 'Earlier messages are in the bots app. ', open?.('Open chat')));
  if (!conversation.messages.length) rows.push(h('p', { class: 'chat-note' }, 'No messages yet.'));
  let prev = null;
  for (const m of conversation.messages) {
    if (m.at && (!prev || m.at - prev >= GAP_MS || startOfDay(m.at) !== startOfDay(prev))) rows.push(h('p', { class: 'chat-sep' }, timeLabel(m.at, now)));
    if (m.at) prev = m.at;
    rows.push(messageRow(m, botName, open));
  }
  return rows;
}

function messageRow(m, botName, open) {
  const side = m.from === 'owner' ? 'msg-owner' : m.from === 'bot' ? 'msg-bot' : 'msg-other';
  // The bot's and the owner's messages say who wrote them by their side; others carry a caption.
  const plain = m.from === 'bot' || m.from === 'owner';
  let body;
  if (m.text === null) body = h('p', { class: 'msg-text msg-missing' }, 'Not shown here. ', open?.('Open chat'));
  else if (m.from === 'owner') body = h('p', { class: 'msg-text' }, m.text);
  else body = h('div', { class: 'msg-text msg-md' }, renderMarkdown(m.text, { h: mdH }));
  return h(
    'article',
    { class: ['msg', side], title: m.at ? m.at.toLocaleString() : undefined },
    h('span', { class: ['msg-from', plain && 'sr'] }, authorLabel(m, botName)),
    body,
    m.at || m.streaming
      ? h(
          'div',
          { class: 'msg-meta' },
          m.at ? h('time', { datetime: m.at.toISOString() }, hm(m.at)) : null,
          m.streaming ? h('span', { class: 'msg-live' }, 'Writing…') : null,
        )
      : null,
  );
}

// ---- view ----------------------------------------------------------------------

const selectedId = (q) => q?.get('bot') || q?.get('thread') || null;

/** A stable hue per bot, so its face is easy to find again in the roster. */
function hue(id) {
  let n = 7;
  for (const c of id) n = (n * 31 + c.codePointAt(0)) % 360;
  return n;
}

const face = (b, size = '') => h('span', { class: ['bot-face', size], style: { '--hue': String(hue(b.id)) }, 'aria-hidden': 'true' }, [...b.name.trim()][0]?.toUpperCase() ?? '?');

/** "Stopped", with when it resumes: the clock today, the date otherwise. */
function stopLine(b, now = new Date()) {
  if (!b.stopped) return null;
  if (!b.resumesAt) return 'Stopped';
  return `Stopped until ${startOfDay(b.resumesAt) === startOfDay(now) ? hm(b.resumesAt) : stamp(b.resumesAt)}`;
}

/** Replaces `el`'s children with `build()` only when `key` changed, so focus and selection survive refreshes. */
function put(el, key, build) {
  const k = JSON.stringify(key);
  if (el.paintKey === k) return false;
  el.paintKey = k;
  replace(el, build());
  return true;
}

/**
 * `#/bots?bot=ID` (or `thread=ID`) asks for one bot. In the desktop's bots app that opens its
 * chat once; in the built-in view it selects it. Without one, the bots app stays where it was and
 * the built-in view shows the bot shown last, else the main bot (a phone shows the roster).
 */
export function mount(root, ctx) {
  const desktop = ctx.shell.desktop;
  const phone = globalThis.matchMedia?.('(max-width: 740px)') ?? null;
  const isPhone = () => Boolean(phone?.matches);
  /** The desktop has a working bots app to show. */
  const appUp = () => Boolean(desktop?.state.botsOrigin) && !desktop.state.bots?.failed;
  let mode = builtIn ? 'builtin' : 'auto';
  const appMode = () => appUp() && (mode === 'paired' || mode === 'explicit');
  const viewport = h('div', { class: 'native-viewport bots-viewport', role: 'region', 'aria-label': 'Bots app' });

  // The built-in view: roster, chat, details.
  const search = h('input', { type: 'search', value: '', class: 'roster-search', placeholder: 'Search bots', 'aria-label': 'Search bots', autocomplete: 'off', spellcheck: 'false', oninput: () => paintRoster(), onkeydown: onSearchKey });
  const rosterTool = h('div', { class: 'roster-tool' });
  const rosterNote = h('div', { class: 'roster-note' });
  const rosterList = h('ul', { class: 'roster-list', onkeydown: onListKey });
  const roster = h('nav', { class: 'bot-roster', 'aria-label': 'Bots' }, h('div', { class: 'roster-head' }, search, rosterTool), rosterNote, rosterList);

  const back = h('button', { type: 'button', class: 'icon-btn chat-back', 'aria-label': 'All bots', title: 'All bots', onclick: goBack }, icon('Back', 18));
  const chatFace = h('span', { class: 'chat-face' });
  const title = h('h2', { id: 'bot-chat-title', class: 'chat-title', tabindex: '-1' });
  const sub = h('p', { class: 'chat-sub' });
  const detailsBtn = h('button', { type: 'button', class: 'chat-tool', 'aria-pressed': 'false', 'aria-controls': 'bot-details', onclick: toggleDetails }, 'Details');
  const refreshBtn = h('button', { type: 'button', class: 'icon-btn', 'aria-label': 'Refresh chat', title: 'Refresh chat', onclick: () => refreshChat() }, icon('Refresh', 16));
  const tools = h('div', { class: 'chat-tools' }, detailsBtn, refreshBtn);
  const head = h('header', { class: 'chat-head' }, back, chatFace, h('div', { class: 'chat-name' }, title, sub), tools);
  const status = h('div', { class: 'chat-status', role: 'status' });
  const col = h('div', { class: 'chat-col' });
  const log = h('div', { class: 'chat-log', role: 'log', tabindex: '0', 'aria-labelledby': 'bot-chat-title' }, col);
  const details = h('aside', { class: 'chat-details', id: 'bot-details', 'aria-label': 'Details' });
  const foot = h('div', { class: 'chat-foot' });
  const chatEl = h('section', { class: 'bot-chat', 'aria-labelledby': 'bot-chat-title' }, head, status, h('div', { class: 'chat-body' }, log, details), foot);
  const chatUi = h('div', { class: 'bots-chat-ui', onpointerdown: stayHere, onkeydown: stayHere }, roster, chatEl);
  const lone = h('div', { class: 'bots-lone' });
  const el = h('div', { class: 'botsv' }, viewport, chatUi, lone);
  root.append(el);
  details.hidden = true;

  let data; // undefined while loading, null when not configured
  let error = '';
  let loadedAt = null;
  let picked = selectedId(ctx.query);
  /** A bot the bots app opens on its next present; sent once, so the app keeps its own place. */
  let pendingThread = picked;
  let listing = false;
  let listTimer = 0;
  let listAbort = null;
  // The shown bot's chat: { id, state: 'loading'|'ready'|'error', conversation, error, at }.
  let chat = null;
  let chatAbort = null;
  let chatTimer = 0;
  const cache = new Map(); // bot id → { conversation, at }, for instant switching
  let detailsOn = false;
  let rows = new Map(); // bot id → roster link, in roster order
  let fromList = false; // a phone opened this chat from the roster, so Back is history back
  let focusRow = null; // roster row to focus once the roster shows again

  let mounted = true;
  let checking = false;
  let sessionTimer = 0;

  // A slow check must never take the roster away from someone already using it.
  function stayHere() {
    if (mode === 'auto') mode = 'builtin';
  }

  async function checkSession() {
    clearTimeout(sessionTimer);
    sessionTimer = 0;
    if (!mounted || checking || mode === 'builtin' || !desktop?.getBotsSession || !appUp()) return;
    checking = true;
    const paired = await desktop.getBotsSession();
    checking = false;
    if (!mounted || mode === 'builtin') return;
    // Explicit opens stay on the pairing page until paired. A later loss returns to chat.
    if (paired === true && (!pendingThread || THREAD_ID.test(pendingThread))) mode = 'paired';
    else if (mode !== 'explicit') mode = 'builtin';
    paint();
    ctx.shell.sync();
    if (appMode()) sessionTimer = setTimeout(checkSession, CHAT_MS);
  }

  function showBuiltIn() {
    builtIn = true;
    mode = 'builtin';
    clearTimeout(sessionTimer);
    paint();
    ctx.shell.sync();
    search.focus?.();
  }

  function openApp(id = null) {
    builtIn = false;
    mode = 'explicit';
    pendingThread = id;
    paint();
    ctx.shell.sync();
    checkSession();
  }

  function reloadApp() {
    desktop?.dispatch({ type: 'reload', tabId: 'bots' });
  }

  /** A control that opens the bot's full chat, or null when there is no way there. */
  function opener(id, label, cls) {
    if (appUp() && THREAD_ID.test(id)) return h('button', { type: 'button', class: cls, title: 'Open this chat in the Bots app', onclick: () => openApp(id) }, label);
    if (!data?.ui) return null;
    return h('a', { class: cls, href: chatHref(data.ui, id), target: '_blank', rel: 'noopener noreferrer' }, label, cls === 'reply' ? icon('Arrow', 15) : null, newTab());
  }

  // ---- loading ----

  function startList() {
    if (listing) return;
    listing = true;
    refreshList();
  }

  function stopList() {
    listing = false;
    clearTimeout(listTimer);
    listAbort?.abort();
    listAbort = null;
  }

  async function refreshList() {
    clearTimeout(listTimer);
    if (!listing) return;
    if (document.visibilityState === 'hidden') {
      listTimer = setTimeout(refreshList, REFRESH_MS);
      return;
    }
    listAbort?.abort();
    const ctl = (listAbort = new AbortController());
    try {
      const snapshot = await load(ctl.signal);
      if (ctl !== listAbort) return;
      data = snapshot;
      error = '';
      loadedAt = new Date();
    } catch (err) {
      if (err?.name === 'AbortError' || ctl !== listAbort) return;
      if (err.kind === 'auth') return ctx.shell.expired();
      error = err.kind === 'offline' ? 'Server unreachable.' : err.message === 'bots unavailable' ? 'The bots server did not answer.' : err.message;
    }
    listAbort = null;
    if (data !== null) listTimer = setTimeout(refreshList, REFRESH_MS);
    paint();
  }

  function stopChat() {
    chatAbort?.abort();
    chatAbort = null;
    clearTimeout(chatTimer);
    chat = null;
  }

  /** Loads `id`'s chat once per selection, or again when `again`; cached chats show at once. */
  async function loadChat(id, again = false) {
    if (chat?.id === id && !again) return;
    chatAbort?.abort();
    clearTimeout(chatTimer);
    const ctl = (chatAbort = new AbortController());
    const fresh = chat?.id !== id;
    const hit = fresh ? cache.get(id) : null;
    chat = fresh ? { id, state: 'loading', conversation: hit?.conversation ?? null, error: null, at: hit?.at ?? null } : { ...chat, state: 'loading' };
    paintLog(fresh);
    try {
      const conversation = await loadConversation(id, { signal: ctl.signal });
      if (ctl !== chatAbort) return;
      const at = new Date();
      cache.set(id, { conversation, at });
      chat = { id, state: 'ready', conversation, error: null, at };
    } catch (err) {
      if (err?.name === 'AbortError' || ctl !== chatAbort) return;
      if (err.kind === 'auth') return (forget(), ctx.shell.expired());
      chat = { ...chat, state: 'error', error: err };
    }
    chatAbort = null;
    chatTimer = setTimeout(tick, CHAT_MS);
    paintLog(false);
    if (detailsOn) paintDetails();
  }

  function tick() {
    if (!chat) return;
    if (document.visibilityState === 'hidden') chatTimer = setTimeout(tick, CHAT_MS);
    else loadChat(chat.id, true);
  }

  function refreshChat() {
    if (chat) loadChat(chat.id, true);
  }

  // ---- selection ----

  const findBot = (id) => (id && data ? (data.bots.find((b) => b.id === id) ?? null) : null);

  /** The bot the built-in chat shows: the picked one, else (wide screens) the last shown or main. */
  function shownId() {
    if (picked) return picked;
    if (isPhone() || !data?.bots.length) return null;
    const order = rosterOrder(data.bots);
    return (findBot(lastBot) ?? order.find((b) => b.main) ?? order[0]).id;
  }

  function goBack() {
    focusRow = picked;
    if (fromList && history.length > 1) history.back();
    else ctx.navigate('bots');
  }

  function toggleDetails() {
    detailsOn = !detailsOn;
    paintChat();
  }

  // ---- keys ----

  function onSearchKey(e) {
    const first = rows.values().next().value;
    if (e.key === 'ArrowDown' && first) {
      e.preventDefault();
      first.focus();
    } else if (e.key === 'Enter' && first) {
      e.preventDefault();
      first.click();
    } else if (e.key === 'Escape' && search.value) {
      e.preventDefault();
      e.stopPropagation();
      search.value = '';
      paintRoster();
    }
  }

  function onListKey(e) {
    const all = [...rows.values()];
    const i = all.indexOf(e.target);
    if (i < 0) return;
    const next = { ArrowDown: all[i + 1], ArrowUp: i ? all[i - 1] : search, Home: all[0], End: all.at(-1) }[e.key];
    if (!next) return;
    e.preventDefault();
    next.focus();
  }

  // ---- painting ----

  function paint() {
    const app = appMode();
    viewport.hidden = !app;
    if (app) {
      stopList();
      stopChat();
      chatUi.hidden = true;
      lone.hidden = true;
      return;
    }
    startList();
    if (data === null) {
      chatUi.hidden = true;
      lone.hidden = false;
      replace(lone, h('p', {}, 'Bots are not configured on this server.'), appUp() ? appButton() : null);
      return;
    }
    lone.hidden = true;
    chatUi.hidden = false;
    paintRoster();
    paintChat();
  }

  function appButton() {
    return h('button', { type: 'button', class: 'roster-app', title: 'Open the Bots app to pair or chat', onclick: () => openApp() }, 'Bots app');
  }

  function paintRoster() {
    const up = appUp();
    const ui = data?.ui ?? null;
    put(rosterTool, [up, ui], () =>
      up
        ? appButton()
        : ui
          ? h('a', { class: 'roster-app', href: botsUiHref(ui), target: '_blank', rel: 'noopener noreferrer', title: 'Open the bots app in a new tab' }, 'Bots app', icon('Arrow', 13), newTab())
          : null,
    );
    const failed = desktop?.state.botsOrigin ? desktop.state.bots?.failed : null;
    const stale = error && data ? error : '';
    put(rosterNote, [failed, stale, stale && loadedAt?.getTime()], () => [
      failed ? h('p', { class: 'roster-warn' }, `The bots app did not load: ${failed} `, h('button', { type: 'button', class: 'link', onclick: reloadApp }, 'Retry')) : null,
      stale ? h('p', { class: 'roster-warn' }, `${stale} Showing bots from ${clock(loadedAt)}. `, h('button', { type: 'button', class: 'link', onclick: refreshList }, 'Retry')) : null,
    ]);

    const q = search.value.trim();
    const now = new Date();
    const bots = data ? (q ? matchBots(data.bots, q) : rosterOrder(data.bots)) : [];
    const current = data ? shownId() : null;
    const stop = bots.some((b) => b.id === current) ? current : bots[0]?.id;
    const view = bots.map((b) => ({ b, detail: b.description ?? b.model ?? '', stopped: stopLine(b, now), time: listTime(b.notifiedAt, now), on: b.id === current, tabbable: b.id === stop }));
    const key = [data === undefined && error, Boolean(q), data?.bots.length ?? null, Boolean(ui && !up), view.map((v) => [v.b.id, v.b.name, v.detail, v.stopped, v.b.unread, v.time, v.on, v.tabbable])];
    const active = document.activeElement;
    const refocus = focusRow ?? [...rows].find(([, a]) => a === active)?.[0] ?? null;
    focusRow = null;
    if (!put(rosterList, key, () => rosterRows(view, q, ui && !up ? ui : null))) return;
    if (refocus) rows.get(refocus)?.focus?.();
  }

  function rosterRows(view, q, createIn) {
    rows = new Map();
    if (data === undefined) {
      return error
        ? h('li', { class: 'roster-empty' }, h('p', { class: 'crit' }, error), h('button', { type: 'button', class: 'link', onclick: refreshList }, 'Retry'))
        : h('li', { class: 'roster-empty' }, 'Loading bots…');
    }
    if (!view.length) {
      return h(
        'li',
        { class: 'roster-empty' },
        q ? 'No bots match.' : 'No bots yet.',
        !q && createIn ? [' ', h('a', { href: botsUiHref(createIn), target: '_blank', rel: 'noopener noreferrer' }, 'Create one in the bots app', newTab())] : null,
      );
    }
    return view.map(({ b, detail, stopped, time, on, tabbable }) => {
      const a = h(
        'a',
        {
          class: ['bot-row', on && 'on', b.unread && 'unread'],
          href: `#/bots?bot=${encodeURIComponent(b.id)}`,
          'data-bot': b.id,
          tabindex: tabbable ? '0' : '-1',
          'aria-current': on ? 'true' : undefined,
          onclick: () => (fromList = true),
        },
        face(b),
        h(
          'span',
          { class: 'row-main' },
          h('span', { class: 'row-top' }, h('span', { class: 'row-name' }, b.name), time ? h('span', { class: 'row-time' }, time) : null),
          h('span', { class: 'row-sub' }, h('span', { class: ['row-detail', stopped && 'warn'] }, stopped ?? detail), b.unread ? h('span', { class: 'row-unread' }, h('span', { class: 'sr' }, 'unread')) : null),
        ),
      );
      rows.set(b.id, a);
      return h('li', {}, a);
    });
  }

  function paintChat() {
    const id = data ? shownId() : null;
    const bot = findBot(id);
    if (picked) el.setAttribute('data-picked', '');
    else el.removeAttribute('data-picked');
    chatEl.hidden = !id && (isPhone() || !data?.bots.length);
    if (!bot) {
      stopChat();
      put(chatFace, null, () => []);
      title.textContent = '';
      put(sub, null, () => []);
      tools.hidden = true;
      details.hidden = true;
      put(foot, null, () => []);
      put(col, null, () => []);
      put(status, [Boolean(id && data)], () => (id && data ? 'That bot is not in the list.' : ''));
      return;
    }
    if (picked) lastBot = bot.id;
    const stopped = stopLine(bot);
    put(chatFace, [bot.id, bot.name], () => face(bot, 'lg'));
    title.textContent = bot.name;
    put(sub, [stopped, bot.description, bot.model], () => (stopped ? h('span', { class: 'warn' }, stopped) : (bot.description ?? bot.model ?? '')));
    tools.hidden = false;
    detailsBtn.setAttribute('aria-pressed', String(detailsOn));
    if (detailsOn) chatEl.setAttribute('data-details', '');
    else chatEl.removeAttribute('data-details');
    details.hidden = !detailsOn;
    if (detailsOn) paintDetails();
    put(foot, [bot.id, bot.name, appUp(), data.ui], () => opener(bot.id, `Reply to ${bot.name}`, 'reply'));
    if (chat?.id === bot.id) paintLog(false);
    else loadChat(bot.id);
  }

  function paintLog(fresh) {
    if (!chat) return;
    const name = findBot(chat.id)?.name ?? '';
    const loading = chat.state === 'loading';
    if (loading) log.setAttribute('aria-busy', 'true');
    else log.removeAttribute('aria-busy');
    const linked = Boolean(data?.ui || appUp());
    const open = (label) => opener(chat.id, label, 'chat-link');
    const problem = chat.state === 'error' ? chat.error?.kind ?? 'http' : null;
    put(status, [chat.id, problem, loading && !chat.conversation, Boolean(chat.conversation), linked], () =>
      problem ? chatProblem(chat.error, open, Boolean(chat.conversation)) : loading && !chat.conversation ? 'Loading conversation…' : '',
    );
    const atEnd = fresh || log.scrollHeight - log.scrollTop - log.clientHeight <= STICK_PX;
    const keep = log.scrollTop;
    const today = new Date().toDateString();
    if (!put(col, [chat.id, name, linked, today, chat.conversation], () => (chat.conversation ? conversationRows(chat.conversation, name, linked ? open : null) : []))) return;
    log.scrollTop = atEnd ? log.scrollHeight : keep;
  }

  function paintDetails() {
    const bot = findBot(chat?.id ?? shownId());
    if (!bot) return replace(details);
    replace(
      details,
      h('h3', {}, bot.name),
      botFacts(bot),
      h('h3', {}, 'Bots server'),
      data.readiness === null ? h('p', { class: 'warn' }, 'Readiness unavailable.') : checkList(data.readiness),
      data.environments === null ? h('p', { class: 'warn' }, 'Bridge state unavailable.') : data.environments.length ? envList(data.environments) : null,
      h('p', { class: 'details-when' }, `List ${clock(loadedAt)}`, chat?.at ? ` · chat ${clock(chat.at)}` : ''),
    );
  }

  // ---- lifecycle ----

  function onOnline() {
    if (appMode()) return checkSession();
    refreshList();
    refreshChat();
  }

  function onVisible() {
    if (document.visibilityState === 'visible') onOnline();
  }

  function onPhone() {
    paint();
  }

  addEventListener('online', onOnline);
  document.addEventListener('visibilitychange', onVisible);
  phone?.addEventListener?.('change', onPhone);
  paint();
  checkSession();

  return {
    commands() {
      if (!appUp()) return [];
      const command = (id, label, go, terms) => ({ kind: 'view', id, label, detail: 'Bots', go, terms, suggest: true });
      return appMode()
        ? [command('bots-builtin', 'Built-in view', showBuiltIn, ['bots', 'chat', 'roster', 'built in']), command('bots-reload', 'Reload Bots app', reloadApp, ['refresh'])]
        : [command('bots-open', 'Open Bots app', () => openApp(), ['pair', 'native'])];
    },
    query(q) {
      picked = selectedId(q);
      pendingThread = picked;
      if (!picked) fromList = false;
      if (picked && !THREAD_ID.test(picked)) mode = 'builtin';
      paint();
      if (picked && isPhone() && !appMode()) title.focus?.();
    },
    /** Desktop state changed: the bots app came, went or failed; the shell syncs after this. */
    desktop() {
      paint();
      if (!sessionTimer) checkSession();
    },
    native() {
      if (!appMode()) return null;
      const thread = pendingThread ?? undefined;
      if (thread) {
        // Asked once; the next present leaves the thread out so the app keeps its own place.
        pendingThread = null;
        queueMicrotask(() => ctx.shell.sync());
      }
      return { mode: 'bots', el: viewport, thread };
    },
    unmount() {
      mounted = false;
      clearTimeout(sessionTimer);
      stopList();
      stopChat();
      cache.clear();
      removeEventListener('online', onOnline);
      document.removeEventListener('visibilitychange', onVisible);
      phone?.removeEventListener?.('change', onPhone);
      if (ctx.api && !ctx.api.authenticated) forget();
      data = undefined;
    },
  };
}

function chatProblem(err, open, stale) {
  const also = stale ? ' Showing the last loaded messages.' : '';
  switch (err?.kind) {
    case 'drift':
      return h('span', {}, 'This chat cannot be shown here. ', open('Open chat'));
    case 'gone':
      return 'That bot is not in the list.';
    case 'offline':
      return `Server unreachable.${also}`;
    case 'auth':
      return 'Sign in again to load this chat.';
    default:
      return h('span', {}, `The bots server did not answer.${also} `, open('Open chat'));
  }
}

function botFacts(b) {
  const status = b.stopped ? (b.resumesAt ? `Stopped until ${stamp(b.resumesAt)}` : 'Stopped') : 'Ready';
  const bridge = b.pendingRequests === null ? '—' : b.grants.length ? b.grants.map((g) => `${g.environment} (${g.access})`).join(', ') : 'None';
  return facts([
    ['Status', status],
    b.stopReason && ['Stop reason', b.stopReason],
    ['Model', b.model ?? '—'],
    b.workerModel && ['Worker model', b.workerModel],
    ['Tokens today', b.dailyTokenCap ? `${compact(b.tokensToday)} / ${compact(b.dailyTokenCap)}` : compact(b.tokensToday)],
    ['Memory notes', count(b.noteCount)],
    ['Notifications', b.muted ? 'Muted' : 'On'],
    ['Created', stamp(b.createdAt)],
    ['Last notified', stamp(b.notifiedAt)],
    ['Bridge access', bridge],
    b.pendingRequests ? ['Pending requests', String(b.pendingRequests)] : null,
    b.standalone && ['Standalone', 'Sealed from other bots'],
  ]);
}

function checkList(checks) {
  if (!checks.length) return h('p', { class: 'muted' }, 'No checks reported.');
  return h(
    'ul',
    { class: 'diag' },
    checks.map((c) =>
      h(
        'li',
        {},
        dot(CHECK_DOT[c.state] ?? 'unknown', c.state),
        h('span', { class: 'diag-name' }, c.label || c.id),
        h('span', { class: c.state === 'error' ? 'crit' : c.state === 'missing' ? 'warn' : 'muted' }, c.state),
        c.detail ? h('span', { class: 'diag-detail' }, c.detail) : null,
      ),
    ),
  );
}

function envList(envs) {
  return h(
    'ul',
    { class: 'diag' },
    envs.map((e) =>
      h(
        'li',
        {},
        h('span', { class: 'diag-name' }, e.label || e.id),
        h('span', { class: 'muted' }, e.linkAccess || '—'),
        h('span', { class: e.writes ? 'warn' : 'muted' }, e.writes ? 'Writes allowed' : 'Read-only'),
      ),
    ),
  );
}

function compact(n) {
  if (n === null || n === undefined) return '—';
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e4) return `${Math.round(n / 1e3)}k`;
  return String(Math.round(n));
}
