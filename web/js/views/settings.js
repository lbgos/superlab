import { h, replace } from '../dom.js';
import { icon, scene, siteGlyph, SCENES } from '../visuals.js';
import { appearancePanel } from '../appearance.js';
import { ENGINES, normalizeUrl, shortUrl } from '../store.js';

const TABS = [
  ['appearance', 'Appearance'],
  ['browser', 'Browser'],
  ['spaces', 'Spaces'],
  ['code', 'Code'],
];

export function mount(root, ctx) {
  const { store, desktop, logout, back } = ctx.shell;
  let tab = tabOf(ctx.query);
  let editing = null;
  let degoogNote = ''; // the DeGoog form's last outcome, kept across repaints
  const nav = h('nav', { class: 'subnav', 'aria-label': 'Settings' });
  const body = h('div', { class: 'settings-body' });
  const notice = h('p', { class: 'form-msg', role: 'status' });
  root.append(
    h(
      'div',
      { class: 'page settingsv' },
      h(
        'div',
        { class: 'page-head' },
        h('h1', {}, 'Settings'),
        h('button', { type: 'button', class: 'ghost signout-text', onclick: logout }, icon('SignOut', 16), 'Sign out'),
        h('button', { type: 'button', class: 'icon-btn', 'aria-label': 'Close settings', title: 'Close settings', onclick: back }, icon('Close', 20)),
      ),
      nav,
      notice,
      body,
    ),
  );

  const toggle = (label, hint, value, onChange) =>
    row(label, hint, h('button', { type: 'button', role: 'switch', class: 'toggle', 'aria-checked': String(value), 'aria-label': label, onclick: () => onChange(!value) }));

  function paint() {
    const label = body.contains(document.activeElement) ? document.activeElement.getAttribute('aria-label') : null;
    draw();
    if (label) body.querySelector(`[aria-label="${CSS.escape(label)}"]`)?.focus();
  }

  function draw() {
    notice.textContent = store.persistent ? '' : 'Browser storage is unavailable. Changes last until this tab closes.';
    replace(nav, TABS.map(([id, label]) => h('a', { href: `#/settings?tab=${id}`, 'aria-current': tab === id ? 'page' : undefined }, label)));
    const sp = store.space();
    const prefs = store.state.prefs;
    if (tab === 'appearance') {
      replace(
        body,
        h('h2', {}, 'Theme'),
        h('p', { class: 'muted lead' }, 'Applies to Superlab in every space.'),
        appearancePanel(),
        h('h2', {}, 'Sidebar'),
        toggle('Show browser tabs', 'Keep the current space’s tabs visible while you work in the lab.', prefs.showTabs, (v) => store.setPref('showTabs', v)),
        h('h2', {}, 'T3 Code'),
        row(
          'Appearance',
          'T3 Code manages its own theme, colors and fonts.',
          desktop
            ? h('button', { type: 'button', class: 'control', onclick: () => desktop.dispatch({ type: 't3Settings' }) }, 'Open T3 Code settings', icon('Arrow', 15))
            : store.state.code.url
              ? h('a', { class: 'control', href: store.state.code.url, target: '_blank', rel: 'noopener noreferrer' }, 'Open T3 Code', icon('Arrow', 15))
              : h('a', { class: 'control', href: '#/settings?tab=code' }, 'Set T3 Code address'),
        ),
      );
    } else if (tab === 'browser') {
      replace(
        body,
        h('h2', {}, 'Search'),
        h('p', { class: 'muted lead' }, 'What you type stays on this device until you press Enter.'),
        searchEngine(),
        degoogForm(),
        h('h2', {}, 'New tab page'),
        toggle('Show bookmarks', 'List this space’s bookmarks on its home page.', prefs.showBookmarks, (v) => store.setPref('showBookmarks', v)),
        toggle('Show recent pages', 'List pages recently opened from this space.', prefs.showRecent, (v) => store.setPref('showRecent', v)),
        h('h2', {}, 'Pins ', h('small', {}, `${sp.name} · ${sp.pins.length} of 9`)),
        linkList(sp.pins, 'pins', 'No pins. Pin a page from the browser home, or add one here.'),
        addForm('Pin', 'pins', sp.pins.length >= 9),
        h('h2', {}, 'Bookmarks ', h('small', {}, sp.name)),
        linkList(sp.bookmarks, 'bookmarks', 'No bookmarks yet.'),
        addForm('Bookmark', 'bookmarks'),
        h('h2', {}, 'History'),
        row(sp.name, `${sp.history.length} recent ${sp.history.length === 1 ? 'page' : 'pages'}`, h('button', { type: 'button', class: 'control', disabled: !sp.history.length, onclick: () => store.clearHistory() }, 'Clear history')),
        h(
          'p',
          { class: 'muted fine' },
          desktop
            ? 'Spaces, pins, bookmarks and history are stored in this app on this device.'
            : 'Spaces, pins, bookmarks and history are stored in this browser. Pages open in this browser’s own tabs and share its cookies and sign-ins.',
        ),
      );
    } else if (tab === 'spaces') {
      replace(
        body,
        h('div', { class: 'section-head' }, h('h2', {}, 'Spaces'), h('button', { type: 'button', class: 'control', onclick: () => ctx.shell.newSpace() }, icon('Plus', 15), 'New space')),
        h('p', { class: 'muted lead' }, 'Each space keeps separate tabs, pins, bookmarks and history.'),
        store.state.spaces.map((s) => spaceRow(s, s.id === sp.id)),
      );
    } else {
      replace(body, codeSettings());
    }
  }

  function spaceRow(s, isCurrent) {
    const tabs = desktop ? desktop.tabsIn(s.id).length : s.tabs.length;
    if (editing === s.id) {
      let chosen = s.scene;
      const name = h('input', { type: 'text', value: s.name, maxlength: 40, 'aria-label': 'Space name', required: true });
      const picks = h('div', { class: 'scene-pick', role: 'radiogroup', 'aria-label': 'Artwork' });
      const paintPicks = () => replace(picks, SCENES.map((sc, i) => h('button', { type: 'button', role: 'radio', 'aria-checked': String(i === chosen), 'aria-label': sc.name, title: sc.name, onclick: () => ((chosen = i), paintPicks()) }, scene(i))));
      paintPicks();
      queueMicrotask(() => name.focus());
      return h(
        'form',
        {
          class: 'space-edit',
          onsubmit: (e) => {
            e.preventDefault();
            store.editSpace(s.id, { name: name.value, scene: chosen });
            editing = null;
            paint();
          },
        },
        name,
        picks,
        h('div', { class: 'form-actions' }, h('button', { type: 'submit', class: 'primary' }, 'Save'), h('button', { type: 'button', class: 'ghost', onclick: () => ((editing = null), paint()) }, 'Cancel')),
      );
    }
    return h(
      'div',
      { class: 'setrow space-row' },
      h('div', { class: 'space-card' }, scene(s.scene), h('span', {}, s.name)),
      h('span', { class: 'muted' }, `${tabs} ${tabs === 1 ? 'tab' : 'tabs'} · ${s.bookmarks.length} bookmarks`),
      h(
        'div',
        { class: 'row-actions' },
        isCurrent ? h('span', { class: 'current' }, icon('Check', 15), 'Current') : h('button', { type: 'button', class: 'control', onclick: () => store.switchSpace(s.id) }, 'Switch'),
        h('button', { type: 'button', class: 'icon-btn', title: 'Edit', 'aria-label': `Edit ${s.name}`, onclick: () => ((editing = s.id), paint()) }, icon('Pencil', 16)),
        store.state.spaces.length > 1
          ? h('button', { type: 'button', class: 'icon-btn', title: 'Delete', 'aria-label': `Delete ${s.name}`, onclick: () => window.confirm(`Delete the space “${s.name}” with its pins, bookmarks and history?`) && store.removeSpace(s.id) }, icon('Trash', 16))
          : null,
      ),
    );
  }

  function linkList(list, name, emptyText) {
    if (!list.length) return h('p', { class: 'muted empty-line' }, emptyText);
    return h(
      'div',
      { class: 'link-list' },
      list.map((l) =>
        h(
          'div',
          { class: 'link-row' },
          h('span', { class: 'link-main static' }, siteGlyph(l.url, l.title, 18), h('span', { class: 'link-text' }, h('span', {}, l.title), h('small', {}, shortUrl(l.url)))),
          h(
            'div',
            { class: 'link-actions' },
            h('button', { type: 'button', class: 'icon-btn', title: 'Rename', 'aria-label': `Rename ${l.title}`, onclick: () => { const t = window.prompt('Name', l.title); if (t) store.rename(name, l.id, t); } }, icon('Pencil', 15)),
            h('button', { type: 'button', class: 'icon-btn', title: 'Remove', 'aria-label': `Remove ${l.title}`, onclick: () => (name === 'pins' ? store.togglePin(l.url) : store.toggleBookmark(l.url)) }, icon('Trash', 15)),
          ),
        ),
      ),
    );
  }

  /** Web search goes to DuckDuckGo, or to DeGoog once its address is set. */
  function searchEngine() {
    const { engine, degoog } = store.state.search;
    const choice = (id) =>
      h('button', { type: 'button', 'aria-pressed': String(engine === id), disabled: id === 'degoog' && !degoog, title: id === 'degoog' && !degoog ? 'Add the DeGoog address below first' : undefined, onclick: () => store.setSearchEngine(id) }, ENGINES[id]);
    return row('Search engine', degoog ? 'Used by the browser’s search field and address bar.' : 'DeGoog becomes available once its address is set below.', h('div', { class: 'segmented', role: 'group', 'aria-label': 'Search engine' }, choice('duckduckgo'), choice('degoog')));
  }

  function degoogForm() {
    const current = store.state.search.degoog;
    const input = h('input', { type: 'text', value: current, placeholder: 'https://search.example', 'aria-label': 'DeGoog address', autocomplete: 'off', spellcheck: 'false', maxlength: 2048 });
    const msg = h('span', { class: 'form-msg', role: 'status' }, degoogNote);
    const save = (value) => {
      degoogNote = store.setDegoogTemplate(value) ? (value.trim() ? 'Saved.' : 'Removed.') : 'Enter an https address, such as https://search.example or https://search.example/search?q=%s.';
      paint();
    };
    return h(
      'div',
      { class: 'setrow stack' },
      h('div', { class: 'setrow-text' }, h('span', {}, 'DeGoog address'), h('small', {}, 'Your DeGoog’s https origin. Searches go to its /search?q= page. A full search address with %s for the words also works.')),
      h(
        'form',
        { class: 'add-link', onsubmit: (e) => (e.preventDefault(), save(input.value)) },
        input,
        h('button', { type: 'submit', class: 'control' }, 'Save'),
        current ? h('button', { type: 'button', class: 'ghost', onclick: () => save('') }, 'Remove') : null,
        msg,
      ),
    );
  }

  function addForm(what, listName, full = false) {
    const url = h('input', { type: 'text', placeholder: 'https://…', 'aria-label': `${what} address`, autocomplete: 'off', spellcheck: 'false', disabled: full });
    const title = h('input', { type: 'text', placeholder: 'Name (optional)', 'aria-label': `${what} name`, maxlength: 120, autocomplete: 'off', disabled: full });
    const msg = h('span', { class: 'form-msg', role: 'status' });
    const refusals = {
      exists: listName === 'pins' ? 'Already pinned.' : 'Already bookmarked.',
      full: 'The sidebar holds 9 pins. Remove one first.',
      invalid: 'Enter an http or https address.',
    };
    return h(
      'form',
      {
        class: 'add-link',
        onsubmit: (e) => {
          e.preventDefault();
          const target = normalizeUrl(url.value);
          if (!target) return (msg.textContent = refusals.invalid);
          const result = listName === 'pins' ? store.addPin(target, title.value) : store.addBookmark(target, title.value);
          if (result !== 'added') msg.textContent = refusals[result];
        },
      },
      url,
      title,
      h('button', { type: 'submit', class: 'control', disabled: full }, icon('Plus', 15), `Add ${what.toLowerCase()}`),
      msg,
    );
  }

  function codeSettings() {
    if (desktop) {
      const origin = h('input', { type: 'text', value: desktop.state.t3Origin, 'aria-label': 'T3 Code origin', placeholder: 'https://…', autocomplete: 'off', spellcheck: 'false' });
      const msg = h('span', { class: 'form-msg', role: 'status' });
      return [
        h('h2', {}, 'T3 Code'),
        h('p', { class: 'muted lead' }, 'The desktop app shows T3 Code from this origin in the Code view.'),
        h(
          'form',
          {
            class: 'add-link',
            onsubmit: (e) => {
              e.preventDefault();
              const url = normalizeUrl(origin.value);
              if (!url) return (msg.textContent = 'Enter an http or https address.');
              origin.value = new URL(url).origin;
              desktop.dispatch({ type: 't3Origin', origin: origin.value });
              msg.textContent = 'Saved.';
            },
          },
          origin,
          h('button', { type: 'submit', class: 'control' }, 'Save'),
          msg,
        ),
        row('Settings', 'Theme, providers and keybindings live in T3 Code.', h('button', { type: 'button', class: 'control', onclick: () => desktop.dispatch({ type: 't3Settings' }) }, 'Open T3 Code settings', icon('Arrow', 15))),
      ];
    }
    const input = h('input', { type: 'text', value: store.state.code.url, 'aria-label': 'T3 Code address', placeholder: 'https://…', autocomplete: 'off', spellcheck: 'false' });
    const msg = h('span', { class: 'form-msg', role: 'status' });
    return [
      h('h2', {}, 'T3 Code'),
      h('p', { class: 'muted lead' }, 'Code opens this address in a new tab. Links such as #/code?path=/settings open a path on the same address.'),
      h(
        'form',
        {
          class: 'add-link',
          onsubmit: (e) => {
            e.preventDefault();
            msg.textContent = store.setCodeUrl(input.value) ? 'Saved.' : 'Enter an http or https address.';
          },
        },
        input,
        h('button', { type: 'submit', class: 'control' }, 'Save'),
        msg,
      ),
    ];
  }

  const unsub = [store.subscribe(paint), desktop?.subscribe(paint)].filter(Boolean);
  paint();
  return {
    query(q) {
      tab = tabOf(q);
      editing = null;
      degoogNote = '';
      paint();
    },
    unmount: () => unsub.forEach((u) => u()),
  };
}

const tabOf = (q) => (TABS.some(([id]) => id === q.get('tab')) ? q.get('tab') : 'appearance');

function row(title, hint, control) {
  return h('div', { class: 'setrow' }, h('div', { class: 'setrow-text' }, h('span', {}, title), hint ? h('small', {}, hint) : null), control);
}
