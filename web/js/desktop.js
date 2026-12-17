// Optional bridge to the desktop app (window.superlabDesktop). In a plain browser it is
// absent and every caller falls back to web behavior.
//
// Contract (prototypes/workspace/src/desktop/contract.ts):
//   getState() => Promise<{ mode, tabs: [{ id, spaceId, title, url, loading, canGoBack, canGoForward, failed }],
//                           activeTabId, t3Origin, botsOrigin, code, bots }>
//   getBotsSession() => Promise<boolean | null> (optional)
//   onChange(callback) => unsubscribe, dispatch(command) => Promise<{ ok, tabId? } | { ok: false, error }>.
// Commands:
//   { type: 'present', mode: 'lab' | 'code' | 'browser' | 'bots', tabId? (browser), thread? (bots), bounds? }
//   { type: 'open', spaceId, url }   { type: 'navigate', tabId, url }   { type: 'close', tabId }
//   { type: 'back' | 'forward' | 'reload', tabId: tab ID | 'code' | 'bots' }
//   { type: 't3Settings' }   { type: 't3Origin', origin }
// Bounds are CSS pixels of the hub page viewport (getBoundingClientRect). The desktop
// raises 'superlab-search', 'superlab-new-tab' and 'superlab-address' on window.

const MODES = new Set(['lab', 'code', 'browser', 'bots']);
/** Bot thread IDs the desktop accepts (commands.ts). */
export const THREAD_ID = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;

/** Integer CSS-pixel bounds of an element's box, or null when it has no area. */
export function boundsOf(rect) {
  if (!rect || !(rect.width > 0) || !(rect.height > 0)) return null;
  const x = Math.round(rect.left ?? rect.x);
  const y = Math.round(rect.top ?? rect.y);
  return { x, y, width: Math.round((rect.left ?? rect.x) + rect.width) - x, height: Math.round((rect.top ?? rect.y) + rect.height) - y };
}

/** The part of `rect` inside `clip` (both viewport rects); `rect` itself without a clip. */
export function clipRect(rect, clip) {
  if (!rect || !clip) return rect;
  const left = Math.max(rect.left ?? rect.x, clip.left ?? clip.x);
  const top = Math.max(rect.top ?? rect.y, clip.top ?? clip.y);
  const right = Math.min((rect.left ?? rect.x) + rect.width, (clip.left ?? clip.x) + clip.width);
  const bottom = Math.min((rect.top ?? rect.y) + rect.height, (clip.top ?? clip.y) + clip.height);
  return { left, top, width: Math.max(0, right - left), height: Math.max(0, bottom - top) };
}

/**
 * What the hub should follow when the desktop switched views on its own, or null: a tab it
 * just opened and showed (a link from T3, the bots UI or the hub, or a popup), or T3 shown
 * for a pairing link. States that only echo the hub's own presents never qualify.
 */
export function followOf(prev, next, presented, settled) {
  const id = next.activeTabId;
  if (next.mode === 'browser' && id && id !== presented.tabId && !prev.tabs.some((t) => t.id === id)) {
    const tab = next.tabs.find((t) => t.id === id);
    return tab ? { view: 'browser', tab } : null;
  }
  if (settled && next.mode === 'code' && prev.mode !== 'code' && presented.mode !== 'code') return { view: 'code' };
  return null;
}

const appInfo = (v) => (v && typeof v === 'object' ? { loading: v.loading === true, failed: typeof v.failed === 'string' ? v.failed : null } : null);
const origin = (v) => (typeof v === 'string' && v ? v : null);

export function createDesktop(win = globalThis.window) {
  const api = win?.superlabDesktop;
  if (!api || typeof api.getState !== 'function' || typeof api.dispatch !== 'function') return null;
  let state = { mode: 'lab', tabs: [], activeTabId: null, t3Origin: null, botsOrigin: null, code: null, bots: null };
  let ready = false; // a state from the desktop has arrived
  let last = '';
  let presented = { mode: 'lab' };
  let pending = 0; // present commands the desktop has not answered yet
  const subs = new Set();

  const adopt = (raw) => {
    const r = raw && typeof raw === 'object' ? raw : {};
    const prev = state;
    ready = true;
    state = {
      mode: MODES.has(r.mode) ? r.mode : 'lab',
      tabs: (Array.isArray(r.tabs) ? r.tabs : [])
        .filter((t) => t && typeof t.id === 'string')
        .map((t) => ({
          id: t.id,
          spaceId: String(t.spaceId ?? ''),
          title: String(t.title ?? ''),
          url: String(t.url ?? ''),
          loading: t.loading === true,
          canGoBack: t.canGoBack === true,
          canGoForward: t.canGoForward === true,
          failed: typeof t.failed === 'string' ? t.failed : null,
        })),
      activeTabId: typeof r.activeTabId === 'string' ? r.activeTabId : null,
      t3Origin: origin(r.t3Origin),
      botsOrigin: origin(r.botsOrigin),
      code: appInfo(r.code),
      bots: appInfo(r.bots),
    };
    // The desktop hid or switched views on its own (sign-out, 401/403, a link or popup):
    // the next present must reach it even if it repeats the last one.
    if (!pending && state.mode !== presented.mode) last = '';
    const follow = followOf(prev, state, presented, !pending);
    for (const fn of subs) fn(state, follow);
  };

  const refresh = () => Promise.resolve(api.getState()).then(adopt, () => {});
  if (typeof api.onChange === 'function') api.onChange((next) => (next ? adopt(next) : refresh()));
  refresh();

  async function dispatch(command) {
    try {
      return await api.dispatch(command);
    } catch (err) {
      console.warn('desktop command failed', command.type, err);
      return null;
    }
  }

  return {
    get state() {
      return state;
    },
    /** True once the desktop has sent its state; until then `state` holds placeholders. */
    get ready() {
      return ready;
    },
    /** The last present command sent: { mode, tabId?, thread? }. */
    get presented() {
      return presented;
    },
    /** `fn(state, follow)`; `follow` is followOf's answer for this change. */
    subscribe(fn) {
      subs.add(fn);
      return () => subs.delete(fn);
    },
    refresh,
    dispatch,
    getBotsSession: typeof api.getBotsSession !== 'function' ? null : async () => {
      try {
        const value = await api.getBotsSession();
        return typeof value === 'boolean' ? value : null;
      } catch {
        return null;
      }
    },
    /**
     * Shows native content over `el`, cut to `clip` (or hides it with mode 'lab'); repeats are
     * dropped. `tabId` goes with browser, `thread` with bots; an ID the desktop would refuse is left out.
     */
    present(mode, { tabId, thread, el, clip } = {}) {
      const bounds = el ? boundsOf(clipRect(el.getBoundingClientRect(), clip?.getBoundingClientRect())) : null;
      let command = { type: 'present', mode: 'lab' };
      if (mode !== 'lab' && bounds && MODES.has(mode)) {
        command = { type: 'present', mode };
        if (mode === 'browser' && tabId) command.tabId = tabId;
        if (mode === 'bots' && thread && THREAD_ID.test(thread)) command.thread = thread;
        command.bounds = bounds;
      }
      const key = JSON.stringify(command);
      if (key === last) return;
      last = key;
      presented = { mode: command.mode, tabId: command.tabId, thread: command.thread };
      pending++;
      dispatch(command).finally(() => pending--);
    },
    /** Tabs of a space; with `known` space ids, tabs from unknown spaces join it too. */
    tabsIn: (spaceId, known = null) => state.tabs.filter((t) => t.spaceId === spaceId || (known && !known.includes(t.spaceId))),
  };
}
