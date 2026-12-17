// Browser: a home page per space with its bookmarks and recent pages, and an omnibox in the
// home field and in the address bar over a desktop tab. Typed text stays on this device until
// Enter; then it opens as an address or goes to the chosen search engine. In a plain browser,
// pages open in real browser tabs. In the desktop app, tabs are native views placed over this
// view's viewport; while the address is edited, its suggestions take the page's place.
import { h, replace } from '../dom.js';
import { icon, scene, siteGlyph } from '../visuals.js';
import { isPairingUrl, readInput, safeUrl, shortUrl } from '../store.js';

const MAX_LOCAL = 8;

export function mount(root, ctx) {
  const { store, desktop, openExternal } = ctx.shell;
  let tabId = ctx.query.get('tab');
  let homeError = '';
  let editing = false; // the address bar holds typed text and its suggestions show
  const homeOmni = { id: 'home-omni', options: [], actions: 0, active: -1, blocked: '' };
  const barOmni = { id: 'bar-omni', options: [], actions: 0, active: -1, blocked: '' };

  const field = h('input', {
    type: 'text',
    class: 'home-input',
    placeholder: 'Search the web or enter an address',
    'aria-label': 'Search the web, your tabs and bookmarks, or enter an address',
    maxlength: 4096,
    autocomplete: 'off',
    spellcheck: 'false',
    oninput: () => {
      homeError = '';
      suggest(homeOmni, field.value);
      paintHome();
    },
    onkeydown: (e) => {
      if (e.key === 'Escape' && field.value) {
        e.preventDefault();
        clearHome();
      } else keys(e, homeOmni, pickHome, paintHome);
    },
  });
  combobox(field, homeOmni);
  const homeDrop = h('div', { class: 'omni-drop' });
  const homeBox = h('div', { class: 'omni' }, h('div', { class: 'omni-field' }, icon('Search', 18), field), homeDrop);
  const homeMsg = h('p', { class: 'form-msg', role: 'status' });
  const hero = h('div', { class: 'home-hero' });
  const lists = h('div', { class: 'home-lists' });
  const home = h('div', { class: 'home' }, hero, homeBox, homeMsg, lists);

  const addressError = h('p', { class: 'address-error', id: 'address-error', role: 'alert', hidden: true });
  const address = h('input', {
    type: 'text',
    'aria-label': 'Address',
    'aria-describedby': 'address-error',
    maxlength: 4096,
    autocomplete: 'off',
    spellcheck: 'false',
    onfocus: () => address.select(),
    onblur: () => revert(),
    oninput: () => (showError(''), edit()),
    onkeydown: (e) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        revert();
        address.select();
        return;
      }
      if (e.key === 'Enter' && !editing) suggest(barOmni, address.value);
      keys(e, barOmni, pickBar, paintPanel);
    },
  });
  combobox(address, barOmni);
  const star = h('button', { type: 'button', class: 'icon-btn', onclick: () => tab() && (store.toggleBookmark(tab().url, tab().title), paintBar()) });
  const nav = (type, ic, label) => h('button', { type: 'button', class: 'icon-btn', 'aria-label': label, title: label, onclick: () => tab() && desktop.dispatch({ type, tabId: tab().id }) }, icon(ic, 17));
  const back = nav('back', 'Back', 'Back');
  const forward = nav('forward', 'Forward', 'Forward');
  const bar = desktop
    ? h('div', { class: 'browser-bar' }, h('div', { class: 'browser-row' }, back, forward, nav('reload', 'Refresh', 'Reload'), h('div', { class: 'address' }, icon('Browser', 15), address, star)), addressError)
    : null;
  const viewport = h('div', { class: 'native-viewport', 'aria-label': 'Page' });
  const panel = h('div', { class: 'omni-panel', hidden: true });
  const scroller = h('div', { class: 'browser-scroll' }, home);
  root.append(h('div', { class: 'browserv' }, bar, scroller, viewport, panel));

  /** The desktop tab this view shows, if any. */
  function tab() {
    if (!desktop || tabId === 'new') return null;
    const tabs = desktop.tabsIn(store.space().id, store.state.spaces.map((s) => s.id));
    return tabs.find((t) => t.id === tabId) ?? (tabId ? null : tabs.find((t) => t.id === desktop.state.activeTabId)) ?? null;
  }

  // ---- omnibox -----------------------------------------------------------

  /**
   * Fills `omni` for `text`: what Enter does first (picked), then matching tabs and pages.
   * Action rows label themselves; page rows say where they come from.
   */
  function suggest(omni, text) {
    const read = readInput(text, store.state.search);
    const taken = new Set(read.actions.map((a) => safeUrl(a.url)));
    const words = text.toLowerCase().split(/\s+/).filter(Boolean);
    const local = words.length ? matches(words, omni === barOmni ? tab()?.id : null).filter((x) => !taken.has(x.url)).slice(0, MAX_LOCAL) : [];
    omni.blocked = read.blocked;
    omni.actions = read.actions.length;
    omni.options = [
      ...read.actions.map((a) =>
        a.kind === 'search'
          ? { url: a.url, title: ['Search the web for “', h('mark', {}, a.query), '”'], sub: hostOf(a.url), what: 'Search', glyph: () => icon('Search', 17), visitTitle: a.query }
          : { url: a.url, title: [safeUrl(a.url) ?? a.url], sub: '', what: 'Open', glyph: () => icon('Browser', 17) },
      ),
      ...local.map((x) => {
        const title = x.title || shortUrl(x.url);
        const tabbed = desktop && x.kind === 'Tab';
        return { url: x.url, title: marked(title, words), sub: shortUrl(x.url), what: tabbed ? 'Switch to tab' : x.kind, glyph: () => siteGlyph(x.url, title, 18), visitTitle: title, tabId: tabbed ? x.id : null };
      }),
    ];
    omni.active = read.actions.length ? 0 : -1;
  }

  /** The search engine's site as the results row names it: "duckduckgo.com". */
  const hostOf = (url) => new URL(url).hostname.replace(/^(?:www|html)\./, '');

  /** `text` with the typed phrase marked, or each typed word where the phrase is not in it. */
  function marked(text, words) {
    const hits = [];
    const lower = text.toLowerCase();
    const phrase = words.join(' ');
    for (const w of lower.includes(phrase) ? [phrase] : words) for (let i = lower.indexOf(w); i >= 0; i = lower.indexOf(w, i + w.length)) hits.push([i, i + w.length]);
    hits.sort((a, b) => a[0] - b[0]);
    const out = [];
    let at = 0;
    for (const [from, to] of hits) {
      if (to <= at) continue;
      const start = Math.max(from, at);
      if (start > at) out.push(text.slice(at, start));
      out.push(h('mark', {}, text.slice(start, to)));
      at = to;
    }
    if (at < text.length) out.push(text.slice(at));
    return out;
  }

  /** Arrow keys move the pick; Enter runs it. */
  function keys(e, omni, pick, repaint) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      if (!omni.options.length) return;
      e.preventDefault();
      omni.active = e.key === 'ArrowDown' ? Math.min(omni.options.length - 1, omni.active + 1) : Math.max(0, omni.active - 1);
      repaint();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const option = omni.options[omni.active];
      if (option) pick(option);
    }
  }

  function combobox(input, omni) {
    input.setAttribute('role', 'combobox');
    input.setAttribute('aria-autocomplete', 'list');
    input.setAttribute('aria-controls', omni.id);
    input.setAttribute('aria-expanded', 'false');
  }

  function syncCombobox(input, omni, open) {
    input.setAttribute('aria-expanded', String(open && omni.options.length > 0));
    if (open && omni.active >= 0) input.setAttribute('aria-activedescendant', `${omni.id}-${omni.active}`);
    else input.removeAttribute('aria-activedescendant');
  }

  /** The open omnibox under its field: why text is held back, the suggestions and their keys. */
  function dropdown(omni, pick, escape) {
    if (!omni.blocked && !omni.options.length) return null;
    const row = (o, i) =>
      h(
        'div',
        { class: 'omni-opt', id: `${omni.id}-${i}`, role: 'option', 'aria-selected': String(i === omni.active), title: safeUrl(o.url) ?? '', onclick: () => pick(o) },
        h('span', { class: 'omni-glyph' }, o.glyph()),
        h('span', { class: 'txt' }, h('b', {}, o.title), o.sub ? h('small', {}, o.sub) : null),
        h('span', { class: 'what' }, i === omni.active && i < omni.actions ? 'Enter' : o.what),
      );
    const rows = omni.options.map(row);
    if (omni.actions && rows.length > omni.actions) rows.splice(omni.actions, 0, h('div', { class: 'sep', role: 'presentation' }));
    return [
      omni.blocked ? h('p', { class: 'omni-note', role: 'status' }, icon('Shield', 15), omni.blocked) : null,
      rows.length ? h('div', { class: 'omni-list', id: omni.id, role: 'listbox', 'aria-label': 'Suggestions', onmousedown: (e) => e.preventDefault() }, rows) : null,
      rows.length
        ? h('div', { class: 'omni-keys', 'aria-hidden': 'true' }, h('span', {}, h('kbd', {}, '↑'), h('kbd', {}, '↓'), 'Choose'), h('span', {}, h('kbd', {}, 'Enter'), 'Open'), h('span', {}, h('kbd', {}, 'Esc'), escape))
        : null,
    ];
  }

  /** This space's tabs, pins, bookmarks and recent pages holding every typed word. */
  function matches(words, skipTab) {
    const sp = store.space();
    const seen = new Set();
    const tabs = (desktop ? desktop.tabsIn(sp.id, store.state.spaces.map((s) => s.id)) : sp.tabs).filter((t) => t.id !== skipTab);
    return [...tabs.map((t) => ({ ...t, kind: 'Tab' })), ...sp.pins.map((p) => ({ ...p, kind: 'Pinned' })), ...sp.bookmarks.map((b) => ({ ...b, kind: 'Bookmark' })), ...sp.history.map((x) => ({ ...x, kind: 'Recent' }))]
      .filter((x) => {
        const hay = `${x.title} ${x.url}`.toLowerCase();
        return words.every((w) => hay.includes(w));
      })
      .filter((x) => !seen.has(x.url) && seen.add(x.url));
  }

  // ---- home --------------------------------------------------------------

  function clearHome() {
    field.value = '';
    suggest(homeOmni, '');
    paintHome();
  }

  async function pickHome(option) {
    if (option.tabId) return ctx.navigate('browser', { tab: option.tabId });
    const pairing = isPairingUrl(option.url);
    if (pairing) clearHome();
    if (await openPage(option.url, option.visitTitle) && !pairing) clearHome();
  }

  /** Opens a page in a new tab; a pairing link passes through without being kept. */
  async function openPage(url, title) {
    const pairing = isPairingUrl(url);
    if (!desktop) {
      if (!pairing) store.openTab(url, title);
      openExternal(url);
      return true;
    }
    const result = await desktop.dispatch({ type: 'open', spaceId: store.space().id, url });
    if (result?.ok) {
      if (result.tabId) {
        if (!pairing) store.visit(url, title);
        ctx.navigate('browser', { tab: result.tabId });
      }
      return true;
    }
    homeError = result?.error ?? 'The desktop app did not open the page.';
    paintHome();
    return false;
  }

  function row(item, { remove } = {}) {
    const title = item.title || shortUrl(item.url);
    const pinned = store.isPinned(item.url);
    const saved = store.isBookmarked(item.url);
    return h(
      'div',
      { class: 'link-row' },
      h('button', { type: 'button', class: 'link-main', title: item.url, onclick: () => openPage(item.url, title) }, siteGlyph(item.url, title, 18), h('span', { class: 'link-text' }, h('span', {}, title), h('small', {}, shortUrl(item.url)))),
      h('div', { class: 'link-actions' },
        h('button', { type: 'button', class: ['icon-btn', pinned && 'on'], 'data-act': `pin ${item.url}`, title: pinned ? 'Unpin from sidebar' : 'Pin to sidebar', 'aria-label': pinned ? `Unpin ${title}` : `Pin ${title}`, 'aria-pressed': String(pinned), onclick: () => (store.togglePin(item.url, title) || pinned || ((homeError = 'The sidebar holds 9 pins. Unpin one first.'), paintHome())) }, icon('Pin', 16)),
        h('button', { type: 'button', class: ['icon-btn', saved && 'on'], 'data-act': `star ${item.url}`, title: saved ? 'Remove bookmark' : 'Bookmark', 'aria-label': saved ? `Remove bookmark ${title}` : `Bookmark ${title}`, 'aria-pressed': String(saved), onclick: () => store.toggleBookmark(item.url, title) }, icon('Star', 16)),
        remove ? h('button', { type: 'button', class: 'icon-btn', 'data-act': `remove ${item.url}`, title: 'Remove from recent', 'aria-label': `Remove ${title} from recent`, onclick: remove }, icon('Close', 15)) : null,
      ),
    );
  }

  function paintHome() {
    const act = lists.contains(document.activeElement) ? document.activeElement.dataset.act : null;
    drawHome();
    if (act) lists.querySelector(`[data-act="${CSS.escape(act)}"]`)?.focus();
  }

  function drawHome() {
    const sp = store.space();
    const prefs = store.state.prefs;
    replace(hero, scene(sp.scene), h('h1', {}, sp.name));
    const typing = field.value.trim() !== '';
    const drop = typing ? dropdown(homeOmni, pickHome, 'Clear') : null;
    replace(homeDrop, drop);
    homeBox.classList.toggle('open', Boolean(drop));
    homeMsg.textContent = homeError;
    syncCombobox(field, homeOmni, typing);
    lists.hidden = typing;
    if (typing) return;
    const recent = sp.history.filter((x) => !prefs.showBookmarks || !store.isBookmarked(x.url)).slice(0, 8);
    replace(
      lists,
      prefs.showBookmarks ? h('section', {}, h('h2', {}, 'Bookmarks'), sp.bookmarks.length ? sp.bookmarks.map((b) => row(b)) : h('p', { class: 'muted empty-line' }, 'Star a page to keep it here.')) : null,
      prefs.showRecent
        ? h(
            'section',
            {},
            h('div', { class: 'section-head' }, h('h2', {}, 'Recently opened'), sp.history.length ? h('button', { type: 'button', class: 'ghost', onclick: () => store.clearHistory() }, 'Clear') : null),
            recent.length ? recent.map((x) => row(x, { remove: () => store.forget(x.url) })) : h('p', { class: 'muted empty-line' }, 'Pages you open from this space show up here.'),
          )
        : null,
      desktop ? null : h('p', { class: 'home-note' }, 'Pages open in new tabs of this browser.'),
    );
  }

  // ---- address bar -------------------------------------------------------

  /** Typed text other than the page's address shows suggestions in place of the page. */
  function edit() {
    const t = tab();
    const was = editing;
    editing = Boolean(t) && document.activeElement === address && address.value.trim() !== '' && address.value !== t.url;
    if (editing) suggest(barOmni, address.value);
    paintPanel();
    if (editing !== was) paint();
  }

  function paintPanel() {
    syncCombobox(address, barOmni, editing);
    const drop = editing ? dropdown(barOmni, pickBar, 'Back to page') : null;
    replace(panel, drop ? h('div', { class: 'omni open' }, drop) : null);
  }

  /** Loads the pick in the shown tab, or shows the picked tab. A pairing link never stays in the field. */
  async function pickBar(option) {
    const t = tab();
    if (!t) return;
    if (option.tabId) {
      address.blur();
      return ctx.navigate('browser', { tab: option.tabId });
    }
    const pairing = isPairingUrl(option.url);
    if (pairing) {
      suggest(barOmni, '');
      revert();
    }
    const result = await desktop.dispatch({ type: 'navigate', tabId: t.id, url: option.url });
    if (!result?.ok) {
      if (document.activeElement === address || (pairing && tab()?.id === t.id)) showError(result?.error ?? 'The desktop app did not open the page.');
      return;
    }
    if (!pairing) store.visit(option.url, option.visitTitle);
    address.blur();
  }

  /** Abandoned text goes back to the shown page's address. */
  function revert() {
    showError('');
    const t = tab();
    if (t) address.value = t.url;
    if (editing) edit();
  }

  /** The error line below the bar; the native page moves to stay clear of it. */
  function showError(text) {
    if (addressError.textContent === text) return;
    addressError.textContent = text;
    addressError.hidden = !text;
    ctx.shell.sync();
  }

  function paintBar() {
    if (!bar) return;
    const t = tab();
    bar.hidden = !t;
    if (!t) return;
    if (document.activeElement !== address) address.value = t.url;
    back.disabled = !t.canGoBack;
    forward.disabled = !t.canGoForward;
    const saved = store.isBookmarked(t.url);
    star.classList.toggle('on', saved);
    star.setAttribute('aria-label', saved ? 'Remove bookmark' : 'Bookmark this page');
    star.title = star.getAttribute('aria-label');
    replace(star, icon('Star', 16));
  }

  // ---- view --------------------------------------------------------------

  let shownId = null; // the tab this view last showed

  function paint() {
    const t = tab();
    // The shown tab closed (Ctrl+W, the sidebar or the page itself): show the desktop's next tab.
    if (!t && tabId && tabId === shownId) {
      shownId = null;
      return ctx.navigate('browser');
    }
    shownId = t?.id ?? null;
    if (!t) editing = false;
    scroller.hidden = Boolean(t);
    viewport.hidden = !t || editing;
    panel.hidden = !t || !editing;
    // The desktop keeps a tab that failed to load hidden until it reloads.
    replace(
      viewport,
      t?.failed
        ? h(
            'div',
            { class: 'load-failed', role: 'alert' },
            icon('Offline', 22),
            h('h2', {}, 'This page did not load'),
            h('p', {}, shortUrl(t.url), h('span', { class: 'muted' }, ` · ${t.failed}`)),
            h('button', { type: 'button', class: 'control', onclick: () => desktop.dispatch({ type: 'reload', tabId: t.id }) }, icon('Refresh', 15), 'Try again'),
          )
        : null,
    );
    paintBar();
    if (!t) paintHome();
    ctx.shell.sync();
  }

  /** Ctrl+L: focus and select, also when the field already has focus. */
  function focusAddress() {
    const input = tab() ? address : field;
    input.focus();
    input.select();
  }

  const unsub = store.subscribe(() => {
    homeError = '';
    if (field.value.trim()) suggest(homeOmni, field.value);
    paint();
  });
  paint();
  if (ctx.shell.takeFocus()) focusAddress();

  return {
    query(q) {
      tabId = q.get('tab');
      editing = false;
      showError('');
      paint();
      if (ctx.shell.takeFocus()) focusAddress();
    },
    desktop: paint,
    focusAddress,
    activeTab: () => tab()?.id ?? null,
    native: () => {
      const t = tab();
      return t && !editing ? { mode: 'browser', tabId: t.id, el: viewport } : null;
    },
    unmount: unsub,
  };
}
