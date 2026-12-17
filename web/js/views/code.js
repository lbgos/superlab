// Code: T3 Code. The desktop app shows it natively over this view, with setup or a load
// failure drawn here underneath; in a plain browser it opens the configured address (plus an
// optional same-origin path) in a new tab.
import { h, replace } from '../dom.js';
import { icon } from '../visuals.js';
import { codeTarget, normalizeUrl, shortUrl } from '../store.js';

const BAD_ADDRESS = 'Enter an http or https address.';

export function mount(root, ctx) {
  const { store, desktop, openExternal } = ctx.shell;
  let path = ctx.query.get('path') ?? '';
  const viewport = h('div', { class: 'native-viewport code-viewport', 'aria-label': 'T3 Code' });
  const page = h('div', { class: 'codev page' });
  root.append(desktop ? viewport : page);
  let shown = null; // what the viewport holds: '' (T3 itself), 'setup' or the failure it reports
  let retried = false; // Retry was pressed and T3 has not loaded since

  function paint() {
    if (desktop) return paintDesktop();
    const base = store.state.code.url;
    const target = base ? codeTarget(base, path) : null;
    replace(
      page,
      h('h1', {}, 'T3 Code'),
      base
        ? [
            h(
              'a',
              { class: 'code-launch', href: target ?? base, target: '_blank', rel: 'noopener noreferrer', onclick: (e) => (e.preventDefault(), openExternal(target ?? base)) },
              h('span', { class: 'code-mark' }, icon('Code', 26)),
              h('span', { class: 'code-text' }, h('strong', {}, 'Open T3 Code'), h('small', {}, shortUrl(target ?? base))),
              icon('Arrow', 18),
            ),
            path && !target ? h('p', { class: 'warn' }, 'This link points outside the configured T3 Code address, so it opens the start page instead.') : null,
            h('p', { class: 'muted' }, 'T3 Code opens in a new tab of this browser.'),
          ]
        : addressForm('Enter the address of your T3 Code server to open it from here.', saveUrl),
      base ? h('a', { class: 'link-btn', href: '#/settings?tab=code' }, 'Change address', icon('Arrow', 15)) : null,
    );
  }

  /** Redrawn only when what it shows changes, so typing in the setup form survives state pushes. */
  function paintDesktop() {
    const { t3Origin, code } = desktop.state;
    const failed = t3Origin ? (code?.failed ?? null) : null;
    if (t3Origin && code && !code.loading && !failed) retried = false;
    const next = !desktop.ready ? '' : !t3Origin ? 'setup' : (failed ?? '');
    if (next !== shown) {
      shown = next;
      replace(
        viewport,
        next === 'setup'
          ? h('div', { class: 'codev page' }, h('h1', {}, 'T3 Code'), addressForm('Enter the address of your T3 Code server to show it here.', saveOrigin))
          : failed
            ? unreachable(t3Origin, failed)
            : null,
      );
    }
    ctx.shell.sync();
  }

  function unreachable(origin, failed) {
    const msg = h('p', { class: 'form-msg', role: 'status' });
    const retry = h(
      'button',
      {
        type: 'button',
        class: 'primary',
        onclick: async () => {
          retried = true;
          msg.textContent = '';
          const result = await desktop.dispatch({ type: 'reload', tabId: 'code' });
          if (!result?.ok) msg.textContent = result?.error ?? 'The desktop app did not retry.';
        },
      },
      'Retry',
    );
    if (retried) queueMicrotask(() => retry.focus());
    return h(
      'div',
      { class: 'codev page' },
      h('h1', {}, 'T3 Code'),
      h('div', { class: 'state state-error', role: 'alert' }, h('p', {}, 'T3 Code is not reachable'), h('p', { class: 'muted' }, `${origin} · ${failed}`)),
      h('div', { class: 'code-actions' }, retry, h('a', { class: 'link-btn', href: '#/settings?tab=code' }, 'Change address', icon('Arrow', 15))),
      msg,
    );
  }

  function addressForm(lead, save) {
    const input = h('input', { type: 'text', placeholder: 'https://…', 'aria-label': 'T3 Code address', autocomplete: 'off', spellcheck: 'false' });
    const msg = h('span', { class: 'form-msg', role: 'status' });
    queueMicrotask(() => input.focus());
    return h(
      'form',
      {
        class: 'add-link code-setup',
        onsubmit: async (e) => {
          e.preventDefault();
          msg.textContent = (await save(input)) ?? '';
        },
      },
      h('p', { class: 'muted' }, lead),
      input,
      h('button', { type: 'submit', class: 'control' }, 'Save'),
      msg,
    );
  }

  /** Web: the address is kept in this browser. Returns an error, or nothing once saved. */
  function saveUrl(input) {
    if (!input.value.trim() || !store.setCodeUrl(input.value)) return BAD_ADDRESS;
  }

  /** Desktop: only the origin goes to the app, and the field keeps nothing more. */
  async function saveOrigin(input) {
    const url = normalizeUrl(input.value);
    if (!url) return BAD_ADDRESS;
    input.value = new URL(url).origin;
    const result = await desktop.dispatch({ type: 't3Origin', origin: input.value });
    if (!result?.ok) return result?.error ?? 'The desktop app did not save the address.';
  }

  const unsub = store.subscribe(paint);
  paint();
  return {
    query(q) {
      path = q.get('path') ?? '';
      paint();
    },
    desktop: paint,
    native: () => (desktop?.state.t3Origin ? { mode: 'code', el: viewport } : null),
    unmount: unsub,
  };
}
