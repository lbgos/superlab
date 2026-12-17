// DOM building without HTML strings. Text always goes through text nodes.

const SVG_NS = 'http://www.w3.org/2000/svg';

function build(el, props, children) {
  for (const [key, value] of Object.entries(props ?? {})) {
    if (value === undefined || value === null || value === false) continue;
    if (key === 'class') el.setAttribute('class', Array.isArray(value) ? value.filter(Boolean).join(' ') : value);
    else if (key === 'text') el.textContent = value;
    else if (key === 'style') for (const [p, v] of Object.entries(value)) el.style.setProperty(p, v);
    else if (key.startsWith('on') && typeof value === 'function') el.addEventListener(key.slice(2), value);
    else if (key === 'value' || key === 'checked' || key === 'disabled' || key === 'selected') el[key] = value;
    else el.setAttribute(key, value === true ? '' : String(value));
  }
  append(el, children);
  return el;
}

function append(el, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    el.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
}

export const h = (tag, props, ...children) => build(document.createElement(tag), props, children);
export const s = (tag, props, ...children) => build(document.createElementNS(SVG_NS, tag), props, children);

export function replace(el, ...children) {
  el.replaceChildren();
  append(el, children);
  return el;
}

export function meter(fraction, { label = '' } = {}) {
  const pct = Number.isFinite(fraction) ? Math.round(fraction * 1000) / 10 : null;
  const level = pct === null ? 'none' : pct >= 90 ? 'crit' : pct >= 75 ? 'warn' : 'ok';
  return h(
    'span',
    { class: `meter meter-${level}`, role: 'meter', 'aria-label': label, 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': pct ?? undefined },
    h('span', { class: 'meter-fill', style: { width: `${pct ?? 0}%` } }),
  );
}

export const dot = (state, label = state) => h('span', { class: `dot dot-${state}`, title: label, 'aria-label': label });

export function empty(text) {
  return h('p', { class: 'empty' }, text);
}

// ---- formatting ----------------------------------------------------------

export function bytes(n) {
  if (!Number.isFinite(n)) return '—';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
  let i = 0;
  while (Math.abs(n) >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)} ${units[i]}`;
}

// Keep the last whole percentage distinct from a genuinely full disk.
export const diskPercent = (f) => (f >= 0.995 && f < 1 ? '<100' : String(Math.round(f * 100)));
export const diskCells = (f, cells) => (f >= 1 ? cells : Math.min(cells - 1, Math.max(f > 0 ? 1 : 0, Math.round(f * cells))));
export const pct = (f) => (Number.isFinite(f) ? `${Math.round(f * 100)}%` : '—');
export const frac = (c) => (Number.isFinite(c.used) && c.total > 0 ? c.used / c.total : NaN);

export function duration(secs) {
  if (!Number.isFinite(secs) || secs < 0) return '—';
  const d = Math.floor(secs / 86400);
  const hr = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d) return hr ? `${d}d ${hr}h` : `${d}d`;
  if (hr) return m ? `${hr}h ${m}m` : `${hr}h`;
  if (m) return `${m}m`;
  return `${Math.floor(secs)}s`;
}

export function ago(date, now = Date.now()) {
  if (!date) return '—';
  const secs = (now - date.getTime()) / 1000;
  if (secs < 0) return `in ${duration(-secs)}`;
  if (secs < 45) return 'now';
  return `${duration(secs)} ago`;
}

export const clock = (date) => (date ? date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' }) : '—');
export const stamp = (date) =>
  date ? date.toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '—';
