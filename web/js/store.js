// Shell preferences and spaces, kept in this browser's localStorage. A space groups
// its own tabs, bookmarks, pins and history. Everything read back is re-validated.

const KEY = 'superlab.shell';
export const LIMITS = { spaces: 12, tabs: 60, bookmarks: 300, pins: 9, history: 60, name: 40, title: 120 };
export const SCENE_COUNT = 5;

const MAX_INPUT = 4096;
const LOOPBACK = /^(localhost|127(\.\d{1,3}){3}|\[::1\])$/i;
const IPV4 = /^\d{1,3}(\.\d{1,3}){3}$/;
/** Query and fragment keys that carry credentials; the desktop drops the same ones (urls.ts). */
const CREDENTIAL_PARAM =
  /^(access_token|id_token|refresh_token|token|auth|authorization|code|key|api[_-]?key|password|passwd|pwd|secret|client_secret|sig|signature|session|session_?id|sid|ticket|otp|jwt|x-amz-[a-z-]+|x-goog-[a-z-]+)$/i;

/**
 * Typed input as the desktop's address bar reads it (validate.ts parseAddress): bare hosts
 * get https, except loopback, IP literals and single-label hosts with a port, which get http.
 * Bare IPv4 shorthand is not an address here.
 */
function parseAddress(input) {
  const text = String(input ?? '').trim();
  if (!text || text.length > MAX_INPUT || /\s/.test(text)) return null;
  const hasScheme = /^[a-z][a-z0-9+.-]*:\/\//i.test(text);
  if (!hasScheme && /^[a-z][a-z0-9+.-]*:(?!\d)/i.test(text)) return null;
  let url;
  try {
    url = new URL(hasScheme ? text : `http://${text}`);
  } catch {
    return null;
  }
  if ((url.protocol !== 'http:' && url.protocol !== 'https:') || !url.hostname) return null;
  if (!hasScheme) {
    const host = url.hostname;
    const plainHttp = LOOPBACK.test(host) || IPV4.test(host) || host.startsWith('[');
    // Digits such as "8006" parse as IPv4 shorthand (0.0.31.70); the home field searches them.
    if (IPV4.test(host) && !text.startsWith(host)) return null;
    if (!plainHttp && !host.includes('.') && !url.port) return null;
    if (!plainHttp && host.includes('.')) url.protocol = 'https:';
  }
  return url;
}

/** http(s) URL for typed input without credentials, or null. */
export function normalizeUrl(input) {
  const url = parseAddress(input);
  return url && !url.username && !url.password ? url.href : null;
}

/**
 * The /pair route as a server or client router might match it: percent-decoded, any case,
 * repeated and trailing slashes ignored, like the desktop's isPairPath (validate.ts).
 */
function isPairPath(pathname) {
  let path = pathname;
  try {
    path = decodeURIComponent(path);
  } catch {
    // Malformed escapes: match the raw path.
  }
  return path.toLowerCase().replace(/\/{2,}/g, '/').replace(/\/+$/, '') === '/pair';
}

/** A T3 pairing link: the /pair route carrying a credential in its query or fragment. */
export function isPairingUrl(input) {
  const url = parseAddress(input);
  return Boolean(url) && isPairPath(url.pathname) && Boolean(url.search || url.hash);
}

const hasCredential = (params) => [...params.keys()].some((key) => CREDENTIAL_PARAM.test(key));

/**
 * A URL as the shell may keep it, or null: no userinfo, pairing links bare, and no
 * credential query parameters or fragment, like the desktop's sanitizeUrl.
 */
export function safeUrl(input) {
  const url = parseAddress(input);
  if (!url) return null;
  url.username = '';
  url.password = '';
  if (isPairingUrl(url.href)) {
    url.search = '';
    url.hash = '';
    return url.href;
  }
  if (hasCredential(url.searchParams)) {
    for (const key of [...url.searchParams.keys()]) if (CREDENTIAL_PARAM.test(key)) url.searchParams.delete(key);
  }
  if (url.hash && hasCredential(new URLSearchParams(url.hash.slice(1)))) url.hash = '';
  return url.href;
}

/** Text with any URL-like word that carries a credential replaced by its safe form. */
function scrub(text) {
  return text.replace(/\S+/g, (word) => {
    const url = parseAddress(word);
    const safe = url && safeUrl(word);
    return url && safe !== url.href ? safe : word;
  });
}

// ---- omnibox -------------------------------------------------------------

/** Web search engines; DeGoog is offered only once its address is set. */
export const ENGINES = { duckduckgo: 'DuckDuckGo', degoog: 'DeGoog' };
const DUCKDUCKGO = 'https://html.duckduckgo.com/html/';
const MAX_TEMPLATE = 2048;
const TERMS_MARK = 'superlabterms';

/**
 * A DeGoog search address as kept, or null: https, no user name, password, credential or
 * fragment, and one %s in its path or query where the search terms go. An origin (or base
 * path) alone gets DeGoog's OpenSearch address, <origin>/search?q=%s.
 */
export function parseSearchTemplate(input) {
  let text = String(input ?? '').trim();
  if (!text || text.length > MAX_TEMPLATE || /\s/.test(text)) return null;
  if (!text.includes('%s')) {
    const base = parseAddress(text);
    if (!base || base.username || base.password || base.search || base.hash) return null;
    text = `${base.origin}${base.pathname.replace(/\/+$/, '')}/search?q=%s`;
  }
  if (text.split('%s').length !== 2) return null;
  let url;
  try {
    url = new URL(text.replace('%s', TERMS_MARK));
  } catch {
    return null;
  }
  if (url.protocol !== 'https:' || !url.hostname || url.username || url.password || url.hash) return null;
  if (url.host.includes(TERMS_MARK) || url.href.split(TERMS_MARK).length !== 2) return null;
  if (safeUrl(url.href) !== url.href) return null;
  return url.href.replace(TERMS_MARK, '%s');
}

/** The search engine as kept: DeGoog only with a valid address, DuckDuckGo otherwise. */
function searchPrefs(raw) {
  const degoog = parseSearchTemplate(raw?.degoog) ?? '';
  return { engine: raw?.engine === 'degoog' && degoog ? 'degoog' : 'duckduckgo', degoog };
}

/** Results page for `query` on the chosen engine. */
export function searchUrl(search, query) {
  const terms = query.trim().replace(/\s+/g, ' ');
  if (search.engine === 'degoog' && search.degoog) return search.degoog.replace('%s', encodeURIComponent(terms));
  const url = new URL(DUCKDUCKGO);
  url.searchParams.set('q', terms);
  return url.href;
}

/** Schemes that never open and whose text never goes to a search engine. */
const UNSAFE_SCHEME =
  /^(?:(?:javascript|vbscript|livescript)\s*:|data:\s*(?:[a-z-]+\/[a-z0-9.+-]+|[,;])|(?:blob|about|view-source|file|filesystem|intent|mailto|chrome|chrome-extension|edge|moz-extension|resource|jar):\S|(?!https?:)[a-z][a-z0-9+.-]*:\/\/)/i;
const SECRET = [
  /\b(?:gh[pousr]_|github_pat_)[A-Za-z0-9_]{20,}/,
  /\bglpat-[A-Za-z0-9_-]{20,}/,
  /\bxox[abprs]-[A-Za-z0-9-]{10,}/,
  /\bsk-[A-Za-z0-9_-]{20,}/,
  /\bAKIA[0-9A-Z]{16}\b/,
  /\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}/,
  /-----BEGIN [A-Z ]*PRIVATE KEY-----/,
  /\b(?:bearer|basic)\s+[A-Za-z0-9._~+/-]{16,}/i,
  /(?:^|[\s?&#;,])(?:access_token|id_token|refresh_token|token|auth|authorization|api[_-]?key|apikey|password|passwd|pwd|secret|client_secret|session_?id|sid|jwt|otp)\s*=\s*\S/i,
];
/** A long word mixing upper case, lower case and digits, like a generated key. */
const keyLike = (word) => word.length >= 32 && /^[A-Za-z0-9+/_=.-]+$/.test(word) && /[A-Z]/.test(word) && /[a-z]/.test(word) && /\d/.test(word);

/** Text that looks like it carries a password, token or key, or a URL with one. */
export function secretLike(input) {
  const text = String(input ?? '');
  return SECRET.some((re) => re.test(text)) || text.split(/\s+/).some((w) => keyLike(w) || scrub(w) !== w || Boolean(parseAddress(w)?.username || parseAddress(w)?.password));
}

const PRIVATE_V4 = /^(?:0|10|127)\.|^169\.254\.|^192\.168\.|^172\.(?:1[6-9]|2\d|3[01])\.|^100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./;
const PRIVATE_NAME = /(?:^|\.)(?:localhost|lan|local|localdomain|internal|intranet|corp|home|home\.arpa|ts\.net|test|example|invalid)\.?$/i;
/** Hosts only a private network knows: single-label names, private names and IPs, IPv6 literals. */
const privateHost = (host) => !host.includes('.') || host.startsWith('[') || PRIVATE_V4.test(host) || PRIVATE_NAME.test(host);
/** A word naming a private host other than plain loopback, which reveals nothing. */
const privateWord = (word) => {
  const url = parseAddress(word);
  return Boolean(url) && !LOOPBACK.test(url.hostname) && privateHost(url.hostname);
};

/** Bare hosts that read as a file or library name ("node.js", "package.json"); searched first. */
const FILE_NAME = /\.(?:js|mjs|cjs|jsx|ts|tsx|json|html?|txt|ya?ml|toml|css|scss|lock|log|ini|cfg|conf|csv|exe|dll|pdf|png|jpe?g|gif|svg|webp)$/i;

/**
 * What the omnibox offers for typed text, best first: `actions` of
 * { kind: 'open', url } or { kind: 'search', url, query }, or a `blocked` reason when the
 * text is neither opened nor searched. A bare public host also offers the other reading.
 */
export function readInput(input, search) {
  const text = String(input ?? '').replace(/[\t\n\r]/g, '').trim();
  const engine = ENGINES[search.engine] ?? ENGINES.duckduckgo;
  if (!text) return { actions: [], blocked: '' };
  if (UNSAFE_SCHEME.test(text)) return { actions: [], blocked: 'Only http and https addresses open here.' };
  const url = parseAddress(text);
  if (url && (url.username || url.password)) return { actions: [], blocked: 'Addresses with a user name or password are not opened or searched.' };
  if (url) {
    const open = { kind: 'open', url: url.href };
    const typedScheme = /^[a-z][a-z0-9+.-]*:\/\//i.test(text);
    if (typedScheme || privateHost(url.hostname) || secretLike(text)) return { actions: [open], blocked: '' };
    const find = { kind: 'search', url: searchUrl(search, text), query: text };
    if (find.url.length > MAX_INPUT) return { actions: [open], blocked: '' };
    const fileName = !url.port && url.pathname === '/' && !url.search && !url.hash && FILE_NAME.test(url.hostname);
    return { actions: fileName ? [find, open] : [open, find], blocked: '' };
  }
  const terms = text.replace(/\s+/g, ' ');
  if (secretLike(terms)) return { actions: [], blocked: `This looks like a password or key, so it is not sent to ${engine}.` };
  if (terms.split(' ').some(privateWord)) return { actions: [], blocked: `This names a private address, so it is not sent to ${engine}.` };
  const find = { kind: 'search', url: searchUrl(search, terms), query: terms };
  if (find.url.length > MAX_INPUT) return { actions: [], blocked: 'Too long to search.' };
  return { actions: [find], blocked: '' };
}

/** "github.com/acme" style label for a stored URL. */
export function shortUrl(url) {
  try {
    const u = new URL(url);
    const path = u.pathname === '/' ? '' : u.pathname.replace(/\/$/, '');
    return `${u.host.replace(/^www\./, '')}${path}`;
  } catch {
    return String(url);
  }
}

export const siteName = (url) => shortUrl(url).split('/')[0];

const text = (v, max) => (typeof v === 'string' ? scrub(v.trim().slice(0, MAX_INPUT)).slice(0, max) : '');
const uid = () => globalThis.crypto?.randomUUID?.() ?? `id-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;

/** Space IDs name desktop partitions, so they follow the desktop's rule (commands.ts). */
export const SPACE_ID = /^[a-z0-9][a-z0-9-]{0,31}$/;
/** The space desktop links from T3 and the bots UI open in. */
export const DEFAULT_SPACE = 'default';
const spaceUid = () => `s${uid().toLowerCase().replace(/[^a-z0-9]/g, '').slice(0, 16)}`;

/** A valid space ID for a stored one: kept when valid, else derived from it, else fresh. */
function spaceId(raw) {
  if (typeof raw === 'string' && SPACE_ID.test(raw)) return raw;
  const folded = String(raw ?? '').toLowerCase().replace(/[^a-z0-9]/g, '').slice(0, 31);
  return folded ? `s${folded}` : spaceUid();
}

function link(raw) {
  const url = safeUrl(raw?.url);
  if (!url) return null;
  return { id: text(raw.id, 64) || uid(), url, title: text(raw.title, LIMITS.title) || siteName(url) };
}

const links = (list, max) => {
  const seen = new Set();
  return (Array.isArray(list) ? list : []).map(link).filter((l) => l && !seen.has(l.id) && seen.add(l.id)).slice(0, max);
};

export function newSpace(name, scene = 0) {
  return { id: spaceUid(), name: text(name, LIMITS.name) || 'Space', scene: clampScene(scene), tabs: [], bookmarks: [], pins: [], history: [] };
}

const clampScene = (n) => (Number.isInteger(n) && n >= 0 && n < SCENE_COUNT ? n : 0);

function space(raw, id) {
  const s = newSpace(raw.name, raw.scene);
  s.id = id;
  s.tabs = links(raw.tabs, LIMITS.tabs);
  s.bookmarks = links(raw.bookmarks, LIMITS.bookmarks);
  s.pins = links(raw.pins, LIMITS.pins);
  s.history = (Array.isArray(raw.history) ? raw.history : [])
    .map((h) => {
      const l = link(h);
      return l && { url: l.url, title: l.title, at: Number.isFinite(h.at) ? h.at : 0 };
    })
    .filter(Boolean)
    .slice(0, LIMITS.history);
  return s;
}

/** The T3 Code address as kept: a safe URL, or only the origin of a pairing link. */
function codeAddress(raw) {
  const url = safeUrl(raw);
  return url && isPairingUrl(raw) ? `${new URL(url).origin}/` : url;
}

/** Validated shell state from whatever was stored; always has at least one space. */
export function sanitize(raw) {
  const r = raw && typeof raw === 'object' ? raw : {};
  const stored = (Array.isArray(r.spaces) ? r.spaces : []).filter((x) => x && typeof x === 'object');
  // The first space takes the default ID when its stored one is not valid and no space has it.
  const claimed = stored.some((x) => x.id === DEFAULT_SPACE);
  const idOf = (id, first) => (first && !claimed && !SPACE_ID.test(id) ? DEFAULT_SPACE : spaceId(id));
  const seen = new Set();
  const spaces = stored
    .map((x, i) => space(x, idOf(x.id, i === 0)))
    .filter((s) => !seen.has(s.id) && seen.add(s.id))
    .slice(0, LIMITS.spaces);
  if (!spaces.length) spaces.push(Object.assign(newSpace('Home', 0), { id: DEFAULT_SPACE }));
  const current = idOf(r.space, stored.length > 0 && r.space === stored[0].id);
  const p = r.prefs && typeof r.prefs === 'object' ? r.prefs : {};
  const bool = (v, d) => (typeof v === 'boolean' ? v : d);
  const collapsed = p.collapsed && typeof p.collapsed === 'object' ? p.collapsed : {};
  const codeUrl = codeAddress(r.code?.url);
  return {
    space: spaces.some((s) => s.id === current) ? current : spaces[0].id,
    spaces,
    prefs: {
      fold: typeof p.fold === 'boolean' ? p.fold : null,
      showTabs: bool(p.showTabs, true),
      showBookmarks: bool(p.showBookmarks, true),
      showRecent: bool(p.showRecent, true),
      collapsed: { lab: bool(collapsed.lab, false), tabs: bool(collapsed.tabs, false) },
    },
    code: { url: codeUrl ?? '' },
    search: searchPrefs(r.search),
  };
}

export function createStore(storage = globalThis.localStorage) {
  let persistent = true;
  let state = load();
  const subs = new Set();

  /** The stored state, re-validated. A stored copy that validation changed is saved back clean. */
  function load() {
    let raw = null;
    let parsed = null;
    try {
      raw = storage?.getItem(KEY) ?? null;
      parsed = JSON.parse(raw ?? 'null');
    } catch {
      // Unreadable storage or value: start from defaults.
    }
    const next = sanitize(parsed);
    if (raw !== null && JSON.stringify(next) !== raw) save(next);
    return next;
  }

  function save(value) {
    try {
      storage.setItem(KEY, JSON.stringify(value));
      persistent = true;
    } catch {
      persistent = false;
    }
  }

  function commit() {
    save(state);
    for (const fn of subs) fn(state);
  }

  /** Runs `fn` on the current space and saves. */
  const inSpace = (fn) => {
    fn(current());
    commit();
  };
  const current = () => state.spaces.find((s) => s.id === state.space);
  const sameUrl = (a, b) => a.replace(/\/$/, '') === b.replace(/\/$/, '');

  function toggle(listName, rawUrl, title, max) {
    const url = safeUrl(rawUrl);
    if (!url) return false;
    let on = false;
    inSpace((s) => {
      const list = s[listName];
      const i = list.findIndex((l) => sameUrl(l.url, url));
      if (i >= 0) list.splice(i, 1);
      else if (list.length < max) {
        list.push({ id: uid(), url, title: text(title, LIMITS.title) || siteName(url) });
        on = true;
      }
    });
    return on;
  }

  /** Adds a link once: 'added', 'exists' (left as it is), 'full' or 'invalid'. */
  function add(listName, rawUrl, title) {
    const url = safeUrl(rawUrl);
    if (!url) return 'invalid';
    const list = current()[listName];
    if (list.some((l) => sameUrl(l.url, url))) return 'exists';
    if (list.length >= LIMITS[listName]) return 'full';
    inSpace((s) => s[listName].push({ id: uid(), url, title: text(title, LIMITS.title) || siteName(url) }));
    return 'added';
  }

  return {
    get state() {
      return state;
    },
    get persistent() {
      return persistent;
    },
    space: current,
    subscribe(fn) {
      subs.add(fn);
      return () => subs.delete(fn);
    },
    /** Another tab saved; adopt its state. */
    reload() {
      state = load();
      for (const fn of subs) fn(state);
    },
    switchSpace(id) {
      if (!state.spaces.some((s) => s.id === id)) return;
      state.space = id;
      commit();
    },
    addSpace(name, scene) {
      if (state.spaces.length >= LIMITS.spaces) return null;
      const s = newSpace(name, scene);
      state.spaces.push(s);
      state.space = s.id;
      commit();
      return s;
    },
    editSpace(id, { name, scene }) {
      const s = state.spaces.find((x) => x.id === id);
      if (!s) return;
      if (name !== undefined && text(name, LIMITS.name)) s.name = text(name, LIMITS.name);
      if (scene !== undefined) s.scene = clampScene(scene);
      commit();
    },
    removeSpace(id) {
      if (state.spaces.length < 2) return;
      state.spaces = state.spaces.filter((s) => s.id !== id);
      if (state.space === id) state.space = state.spaces[0].id;
      commit();
    },
    /** Records an opened page in this space's tabs and history; returns the tab. */
    openTab(rawUrl, title) {
      const url = safeUrl(rawUrl);
      if (!url) return null;
      let tab;
      inSpace((s) => {
        tab = s.tabs.find((t) => sameUrl(t.url, url));
        if (!tab) {
          tab = { id: uid(), url, title: text(title, LIMITS.title) || siteName(url) };
          s.tabs.push(tab);
          if (s.tabs.length > LIMITS.tabs) s.tabs.shift();
        }
        visitIn(s, tab.url, tab.title);
      });
      return tab;
    },
    closeTab(id) {
      inSpace((s) => (s.tabs = s.tabs.filter((t) => t.id !== id)));
    },
    visit(rawUrl, title) {
      const url = safeUrl(rawUrl);
      if (url) inSpace((s) => visitIn(s, url, text(title, LIMITS.title) || siteName(url)));
    },
    forget(url) {
      inSpace((s) => (s.history = s.history.filter((h) => h.url !== url)));
    },
    clearHistory() {
      inSpace((s) => (s.history = []));
    },
    toggleBookmark: (url, title) => toggle('bookmarks', url, title, LIMITS.bookmarks),
    togglePin: (url, title) => toggle('pins', url, title, LIMITS.pins),
    addBookmark: (url, title) => add('bookmarks', url, title),
    addPin: (url, title) => add('pins', url, title),
    isBookmarked: (url) => current().bookmarks.some((b) => sameUrl(b.url, url)),
    isPinned: (url) => current().pins.some((b) => sameUrl(b.url, url)),
    rename(listName, id, title) {
      const t = text(title, LIMITS.title);
      if (!t) return;
      inSpace((s) => {
        const item = s[listName]?.find((l) => l.id === id);
        if (item) item.title = t;
      });
    },
    setPref(name, value) {
      if (name === 'collapsed') state.prefs.collapsed = { ...state.prefs.collapsed, ...value };
      else state.prefs[name] = value;
      commit();
    },
    /** Empty string clears; returns false for a value that is not an http(s) URL. */
    setCodeUrl(raw) {
      const url = raw.trim() ? normalizeUrl(raw) && codeAddress(raw) : '';
      if (url === null) return false;
      state.code.url = url;
      commit();
      return true;
    },
    /** DeGoog needs its address first; returns whether the engine is now `engine`. */
    setSearchEngine(engine) {
      const next = searchPrefs({ ...state.search, engine });
      if (next.engine !== engine) return false;
      state.search = next;
      commit();
      return true;
    },
    /** Empty string clears it (and DeGoog as the engine); returns false for an invalid address. */
    setDegoogTemplate(raw) {
      const degoog = raw.trim() ? parseSearchTemplate(raw) : '';
      if (degoog === null) return false;
      state.search = searchPrefs({ ...state.search, degoog });
      commit();
      return true;
    },
  };
}

function visitIn(s, url, title) {
  s.history = [{ url, title, at: Date.now() }, ...s.history.filter((h) => h.url !== url)].slice(0, LIMITS.history);
}

/**
 * Deep link into the configured Code origin. Only same-origin paths are accepted, so a
 * crafted #/code link cannot send the operator elsewhere.
 */
export function codeTarget(base, path) {
  const root = normalizeUrl(base);
  if (!root) return null;
  if (!path) return root;
  if (typeof path !== 'string' || !path.startsWith('/') || path.startsWith('//')) return null;
  try {
    const url = new URL(path, root);
    return url.origin === new URL(root).origin ? url.href : null;
  } catch {
    return null;
  }
}
