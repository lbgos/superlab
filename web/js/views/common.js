import { h, empty, ago, stamp } from '../dom.js';

export const head = (title, ...rest) => h('div', { class: 'view-head' }, h('h1', {}, title), ...rest);

/** Placeholder while /api/status has never answered; null once data exists. */
export function statusGate(st) {
  if (st.status) return null;
  if (st.error) return h('div', { class: 'state state-error' }, h('p', {}, st.error.kind === 'offline' ? 'Server unreachable.' : `Status failed: ${st.error.message}`), h('p', { class: 'muted' }, 'Retrying every 15 s.'));
  return empty('Loading…');
}

export function section(title, ...children) {
  return h('section', { class: 'section' }, h('h2', {}, title), ...children);
}

export const tag = (text, cls = '', title = undefined) => h('span', { class: ['tag', cls], title }, text);

/** "stale" marker with the age of the last good data. */
export const staleTag = (okAt) => tag('stale', 'tag-warn', okAt ? `Last good data ${stamp(okAt)}` : 'No data collected yet');

/**
 * Header line for a cached source: null when fresh; otherwise why the data
 * below is old or missing.
 */
export function sourceNote(src, what) {
  if (!src.stale) return null;
  if (src.data === null) return h('p', { class: 'note-line crit' }, src.error ? `${what} unavailable: ${src.error}` : `${what} not collected yet.`);
  const age = src.okAt ? `from ${ago(src.okAt)}` : 'of unknown age';
  return h('p', { class: 'note-line warn' }, src.error ? `Showing ${what.toLowerCase()} ${age}; latest attempt failed: ${src.error}` : `Showing ${what.toLowerCase()} ${age}.`);
}

export const facts = (pairs) => h('dl', { class: 'facts' }, pairs.filter(Boolean).map(([k, v]) => h('div', {}, h('dt', {}, k), h('dd', {}, v))));

/** Small integer or "—" for unknown. */
export const count = (n) => (n === null || n === undefined ? '—' : String(n));
