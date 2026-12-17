// Astra visuals: icons, logo, host artwork, space art, pixel history charts and the
// shared dialogs. Data helpers at the bottom are pure so they run under node --test.

import { h, s, ago } from './dom.js';

// One path string, or a list of [tag, attrs] for icons that need more than one shape.
const ICONS = {
  Fleet: 'M4 2h16a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2zM4 14h16a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2v-4a2 2 0 0 1 2-2zM6 6h.01M6 18h.01',
  Workloads: 'M17 16h4a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1h-4a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1zM3 16h4a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1zM10 2h4a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1h-4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zM5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3M12 12V8',
  Forge: 'M12 2l10 5-10 5L2 7zM2 12l10 5 10-5M2 17l10 5 10-5',
  Browser: 'M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0zM12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20M2 12h20',
  Code: 'M18 16l4-4-4-4M6 8l-4 4 4 4M14.5 4l-5 16',
  Jobs: 'M3 7h5m-5 5h5m-5 5h5M13 5l8 7-8 7z',
  Storage: 'M4 6a8 3 0 1 0 16 0 8 3 0 1 0-16 0v12c0 4 16 4 16 0V6M4 12c0 4 16 4 16 0',
  Agents: 'M5 8h14q2 0 2 2v7q0 2-2 2H5q-2 0-2-2v-7q0-2 2-2zM12 8V4m-1 0h2m-5 8v3m8-3v3M1 12v3m22-3v3',
  Notes: 'M2 6h4M2 10h4M2 14h4M2 18h4M6 2h12a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2zM9.5 8h5M9.5 12H16M9.5 16H14',
  Maintenance: 'M20 4l-4 4-2-1-1-2 3-3a6 6 0 0 0-7 7L2.8 16a3 3 0 0 0 4.5 4L14 13a6 6 0 0 0 6-9z',
  Activity: 'M2 12h5l3-9 4 18 3-9h5',
  Backups: 'M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8M3 3v5h5M12 7v5l4 2',
  Settings: [
    ['path', { d: 'M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z' }],
    ['circle', { cx: 12, cy: 12, r: 3 }],
  ],
  Appearance: 'M12 3a9 9 0 1 0 0 18h1.5a2 2 0 0 0 1.6-3.2l-.8-1.1a2 2 0 0 1 1.6-3.2H18a3 3 0 0 0 3-3C21 6.4 16.7 3 12 3ZM7 12h.5M9 8h.5m4-1h.5m3 3h.5',
  Panel: 'M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM9 3v18',
  Check: 'M20 6L9 17l-5-5',
  Search: 'M21 21l-4.34-4.34M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0z',
  Refresh: 'M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8M21 3v5h-5',
  Offline: 'M3 3l18 18M10 6a16 16 0 0 1 12 3M2 9q2-2 5-2.5m7 4a9 9 0 0 1 5 2M5 13q2-2 6-2.5M8.5 16.5q3.5-3 7 0M12 20h.01',
  Arrow: 'M7 7h10v10M7 17L17 7',
  Alert: 'M21.73 18l-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3zM12 9v4M12 17h.01',
  Shield: 'M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1zM9 12l2 2 4-4',
  Down: 'M6 9l6 6 6-6',
  Open: 'M9 18l6-6-6-6',
  UpDown: 'M7 15l5 5 5-5M7 9l5-5 5 5',
  Menu: 'M3 6h18M3 12h18M3 18h18',
  Close: 'M18 6L6 18M6 6l12 12',
  Plus: 'M5 12h14M12 5v14',
  Back: 'M12 19l-7-7 7-7M19 12H5',
  Forward: 'M5 12h14M12 5l7 7-7 7',
  Star: 'M11.53 2.3a.53.53 0 0 1 .95 0l2.31 4.68a2.12 2.12 0 0 0 1.6 1.16l5.16.75a.53.53 0 0 1 .3.91l-3.74 3.64a2.12 2.12 0 0 0-.61 1.88l.88 5.14a.53.53 0 0 1-.77.56l-4.62-2.43a2.12 2.12 0 0 0-1.97 0L6.4 21.01a.53.53 0 0 1-.77-.56l.88-5.14a2.12 2.12 0 0 0-.61-1.88L2.16 9.8a.53.53 0 0 1 .3-.91l5.16-.75a2.12 2.12 0 0 0 1.6-1.16z',
  History: 'M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8M3 3v5h5M12 7v5l4 2',
  Book: 'M12 7v14M3 18a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h5a4 4 0 0 1 4 4 4 4 0 0 1 4-4h5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1h-6a3 3 0 0 0-3 3 3 3 0 0 0-3-3z',
  Box: 'M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16zM3.3 7l8.7 5 8.7-5M12 22V12',
  Moon: 'M20.99 12.49a9 9 0 1 1-9.48-9.47c.41-.02.62.46.4.8a6 6 0 0 0 8.27 8.27c.34-.21.83 0 .8.4',
  Sun: 'M16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0zM12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41',
  Monitor: 'M4 3h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM8 21h8M12 17v4',
  Pin: 'M12 17v5M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z',
  Trash: 'M3 6h18M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2M10 11v6M14 11v6',
  Pencil: 'M21.17 6.81a1 1 0 0 0-3.99-3.99L3.84 16.17a2 2 0 0 0-.5.83l-1.32 4.35a.5.5 0 0 0 .62.62l4.35-1.32a2 2 0 0 0 .83-.5zM15 5l4 4',
  Link: 'M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71',
  SignOut: 'M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9',
  Keyboard: 'M4 5h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zM6 9h.01M10 9h.01M14 9h.01M18 9h.01M8 13h.01M12 13h.01M16 13h.01M7 16h10',
  GitHub: [['path', { stroke: 'none', fill: 'currentColor', d: 'M12 .3a12 12 0 0 0-3.8 23.38c.6.12.83-.26.83-.57L9 21.07c-3.34.72-4.04-1.61-4.04-1.61-.55-1.39-1.34-1.76-1.34-1.76-1.08-.74.09-.73.09-.73 1.2.09 1.83 1.24 1.83 1.24 1.07 1.83 2.81 1.3 3.5 1 .1-.78.42-1.31.76-1.6-2.67-.3-5.47-1.33-5.47-5.93 0-1.31.47-2.38 1.24-3.22-.14-.3-.54-1.52.1-3.18 0 0 1-.32 3.3 1.23a11.5 11.5 0 0 1 6 0c2.28-1.55 3.29-1.23 3.29-1.23.64 1.66.24 2.88.12 3.18a4.65 4.65 0 0 1 1.23 3.22c0 4.61-2.8 5.63-5.48 5.92.42.36.81 1.1.81 2.22l-.01 3.29c0 .31.2.69.82.57A12 12 0 0 0 12 .3' }]],
};
ICONS.Bots = 'M12 2v3M5 5h14a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-7l-5 4v-4H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zM9 10.5v1.5M15 10.5v1.5';

export function icon(name, size = 19) {
  const shape = ICONS[name] ?? '';
  const parts = typeof shape === 'string' ? [['path', { d: shape }]] : shape;
  return s(
    'svg',
    { 'aria-hidden': 'true', width: size, height: size, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.75, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' },
    parts.map(([tag, attrs]) => s(tag, attrs)),
  );
}

export function logo(size = 35) {
  return s(
    'svg',
    { viewBox: '0 0 36 36', width: size, height: size, class: 'logo', 'aria-hidden': 'true' },
    s('path', { d: 'M1 14 12 3H35L28 10H15L11 14ZM1 22 9 14H35L27 22ZM1 33 8 26H21L25 22H35L24 33Z', 'fill-rule': 'evenodd' }),
  );
}

// ---- dialogs -------------------------------------------------------------

/** Tells the shell that a modal opened or closed, so native desktop views can step aside. */
export const overlayChanged = () => document.dispatchEvent(new CustomEvent('superlab-overlay'));

function modal(dialog, onClose) {
  dialog.addEventListener('click', (e) => {
    const rect = dialog.getBoundingClientRect();
    const outside = e.clientX < rect.left || e.clientX > rect.right || e.clientY < rect.top || e.clientY > rect.bottom;
    if ((e.target === dialog && outside) || e.target.closest('a[href]:not([target])')) dialog.close();
  });
  dialog.addEventListener('close', () => {
    dialog.remove();
    onClose?.();
    overlayChanged();
  });
  document.body.append(dialog);
  dialog.showModal();
  overlayChanged();
  return dialog;
}

/** One Astra dialog at a time; `body` is a node or list of nodes. */
export function popup(title, body, { onClose, wide = false } = {}) {
  document.querySelector('dialog.pop[open], dialog.drawer[open]')?.close();
  const close = h('button', { class: 'pop-close', type: 'button', 'aria-label': 'Close' }, icon('Close', 18));
  const dialog = h('dialog', { class: ['pop', wide && 'wide'], 'aria-label': title }, h('div', { class: 'pop-head' }, h('h2', {}, title), close), h('div', { class: 'pop-body' }, body));
  close.addEventListener('click', () => dialog.close());
  return modal(dialog, onClose);
}

/**
 * Side drawer for an alert, host, pool or guest. `trail` is the breadcrumb, a list of
 * strings or [label, onclick] pairs.
 */
export function drawer(label, trail, body) {
  document.querySelector('dialog.pop[open], dialog.drawer[open]')?.close();
  const close = h('button', { class: 'pop-close', type: 'button', 'aria-label': 'Close' }, icon('Close', 18));
  const crumbs = trail.flatMap((t, i) => [
    i ? icon('Open', 14) : null,
    Array.isArray(t) ? h('button', { type: 'button', class: 'crumb', onclick: t[1] }, t[0]) : h('span', {}, t),
  ]);
  const dialog = h('dialog', { class: 'drawer', 'aria-label': label }, h('div', { class: 'trail' }, icon('Fleet', 17), crumbs, close), h('div', { class: 'drawer-body' }, body));
  close.addEventListener('click', () => dialog.close());
  return modal(dialog);
}

// ---- space art -----------------------------------------------------------

const rep = (n, f) => Array.from({ length: n }, (_, i) => f(i));
let artSeq = 0;

/** Space scene palettes: sky, haze, horizon, far hills, near hills, sun. */
export const SCENES = [
  { name: 'Dusk', colors: ['#4e3c69', '#9776c6', '#f2c99d', '#383053', '#282341', '#f8dfc9'] },
  { name: 'Harbor', colors: ['#274b68', '#5695b0', '#ffc88e', '#245572', '#17364f', '#ffe7c7'] },
  { name: 'Grove', colors: ['#305646', '#71a988', '#e4d790', '#2e5d53', '#193e39', '#fff3d0'] },
  { name: 'Ember', colors: ['#5b2c2a', '#b8634a', '#ffc48a', '#4a2a2c', '#2f1c1f', '#ffe2b8'] },
  { name: 'Slate', colors: ['#2a313d', '#5d6b80', '#c9d3e0', '#2b3542', '#1a2029', '#eef3f9'] },
];

const STARS = [[123, 18], [147, 8], [161, 27], [178, 6], [220, 18], [67, 12], [98, 43], [113, 8], [138, 30], [205, 9], [211, 25], [132, 13], [150, 22], [232, 8]];
const TREES = [[170, 58, 7], [184, 57, 6], [189, 57, 9], [195, 54, 8], [208, 50, 13], [212, 48, 9], [219, 45, 12], [222, 44, 9], [233, 40, 16], [239, 38, 21], [112, 61, 6], [122, 63, 10], [132, 64, 8], [153, 61, 6]];

/** Landscape for a space button or banner; anchored right so it crops well at any width. */
export function scene(index) {
  const [sky, haze, horizon, mid, near, sun] = SCENES[((index % SCENES.length) + SCENES.length) % SCENES.length].colors;
  const id = `sky${++artSeq}`;
  return s(
    'svg',
    { class: 'scene', viewBox: '0 0 240 66', preserveAspectRatio: 'xMaxYMid slice', 'aria-hidden': 'true' },
    s('defs', {}, s('linearGradient', { id, x1: 0.24, y1: 0.28, x2: 0.97, y2: 0.48 }, s('stop', { 'stop-color': sky }), s('stop', { offset: 0.7, 'stop-color': haze }), s('stop', { offset: 1, 'stop-color': horizon }))),
    s('path', { fill: `url(#${id})`, d: 'M0 0h240v66H0z' }),
    s('circle', { fill: sun, cx: 189, cy: 23, r: 12 }),
    s('g', { fill: '#fff', opacity: 0.76 }, STARS.map(([x, y], i) => s('circle', { cx: x, cy: y, r: i % 3 ? 0.56 : 0.94 })), s('path', { d: 'm158 12 1 3 3 1-3 .8-1 3.2-.7-3.2-3.3-.8 3.3-1z' })),
    s('path', { fill: mid, opacity: 0.5, d: 'M0 48 90 52 114 40 123 42 144 26 163 40 178 28 190 36 213 19 221 26 240 12v54H0z' }),
    s('path', { fill: mid, d: 'M0 45 30 52 55 46 84 55 109 46 123 49 134 42 145 39 152 36 165 29 171 31 182 38 189 40 209 28 221 36 240 23v43H0z' }),
    s('path', { fill: near, opacity: 0.83, d: 'M0 55 49 58 82 54 116 61 129 56 149 51 166 46 178 49 190 45 199 43 213 36 225 34 240 26v40H0z' }),
    s('path', { fill: near, d: 'm0 50 21 4 11 5 21-2 26 6 32-3 32 3 24-8 18 1 23-8 18-8 14-7v33H0z' }),
    s('g', { fill: near }, TREES.map(([x, y, hh]) => s('path', { transform: `translate(${x} ${y}) scale(${hh / 12})`, d: 'm0-12-2 6h1l-2 4h1l-2 4h8L2-2h1L1-6h1z' }))),
  );
}

// ---- site glyphs ---------------------------------------------------------

/**
 * Icon for a bookmarked site. External favicons are never fetched (the console only
 * loads same-origin assets), so a few well-known services get a drawn mark and every
 * other site a monogram.
 */
export function siteGlyph(url, title = '', size = 18) {
  let host = '';
  let port = '';
  try {
    ({ hostname: host, port } = new URL(url));
  } catch {
    // Not a URL; monogram from the title.
  }
  const hay = `${host} ${title}`.toLowerCase();
  const svg = (...kids) => s('svg', { class: 'glyph', width: size, height: size, viewBox: '0 0 24 24', 'aria-hidden': 'true' }, ...kids);
  if (/(^|\.)github\.com$/.test(host) || /\bgithub\b/.test(hay)) return h('span', { class: 'glyph-icon' }, icon('GitHub', size));
  if (/proxmox/.test(hay) || port === '8006') {
    return svg(
      s('path', { fill: '#ed8b25', d: 'M1 3h5l7 8.9-2.6 3.2zM23 21h-5l-5.8-7.6 2.6-3.2z' }),
      s('path', { fill: 'currentColor', d: 'M18 3h5L8.4 21H3L10.1 12 3 3h5.4l4.3 5.6z' }),
      s('path', { fill: '#fcaa43', d: 'M9.2 3h4.9l1 1.4-2.5 3.1zM14.7 21H10l-1-1.3 2.5-3.1z' }),
    );
  }
  if (/grafana/.test(hay)) {
    const id = `gf${++artSeq}`;
    return svg(
      s('defs', {}, s('linearGradient', { id, x2: 0, y2: 1 }, s('stop', { 'stop-color': '#fddd4d' }), s('stop', { offset: 0.8, 'stop-color': '#f87121' }))),
      s('path', { fill: `url(#${id})`, d: 'm10 2 2-2 3 3h2l2-1 1 4 2 2 1 4-2 4c.2-8-8-11-12-7-3 3-1.4 8 2.6 8.6 4.6.9 6.9-5.5 2.7-6.6-2.7-.6-4 2.4-2 4-3.6-1.3-1.9-6.8 2.7-5.5 6.2 1.6 5.1 10.5-.1 11.7l-2 2.8-3-3-3-1H3l.4-4L2 13H0l3-5 1-1-.6-4L8 4z' }),
    );
  }
  const name = (title || host || '?').replace(/^www\./, '');
  let hash = 0;
  for (const c of host || name) hash = (hash * 31 + c.charCodeAt(0)) >>> 0;
  return h('span', { class: `glyph-mono mono-${(hash % 6) + 1}`, style: { '--g': `${size}px` }, 'aria-hidden': 'true' }, name[0].toUpperCase());
}

// ---- host artwork --------------------------------------------------------

/**
 * Isometric hardware drawing. variant 0 tower, 1 stacked units, 2 fan tower, 3 laptop.
 * Status LEDs use currentColor, so the row's series color (CSS `color`) lights them.
 */
export function machine(variant) {
  const id = `art${++artSeq}`;
  const paint = (k) => `url(#${id}${k})`;
  const grad = (k, a, b, d = 0) =>
    s('linearGradient', { id: id + k, x2: d ? 1 : 0, y2: d === 1 ? 0 : 1 }, s('stop', { 'stop-color': a }), s('stop', { offset: 1, 'stop-color': b }));
  const path = (d, f, st = 'none', w = 0.7) => s('path', { d, fill: f, stroke: st, 'stroke-width': w, 'stroke-linejoin': 'round' });
  const rect = (x, y, w, hh, r, f, st = 'none', sw = 0.6) => s('rect', { x, y, width: w, height: hh, rx: r, fill: f, stroke: st, 'stroke-width': sw });
  const led = (x, y, w, hh) => [rect(x - 1, y - 1, w + 2, hh + 2, 1, '#0b1217'), rect(x, y, w, hh, 1, 'currentColor'), s('rect', { x: x - 1.5, y: y - 1.5, width: w + 3, height: hh + 3, rx: 2, fill: 'currentColor', opacity: 0.22 })];
  const xf = (t, ...v) => s('g', { transform: t }, ...v);
  const box = (x, y, w, z, hh, front, side, top = []) => {
    const dx = z * 0.48;
    const dy = w * 0.28;
    return xf(
      `translate(${x} ${y})`,
      xf('skewY(15.64)', rect(0, 0, w, hh, 2, paint('f'), '#798390'), rect(1.2, 1.2, w - 2.4, hh - 2.4, 1.6, 'none', '#272d36'), front),
      xf(`translate(${w} ${dy}) skewY(-25.64)`, rect(0, 0, z, hh, 1.8, paint('s'), '#535c69'), side),
      xf(`matrix(1 .28 -1 .48 ${z} ${-dx})`, rect(0, 0, w, z, 2.5, paint('t'), '#939eaa', 0.9), top),
      path(`M1 .2l${w - 1} ${dy} ${z - 1} ${-dx}`, 'none', '#b2bdc9', 1),
      path(`M${w} ${dy + 1}v${hh - 2}`, 'none', '#76818c'),
    );
  };
  const holes = (x, y, n, m, sp = 2.4) => rep(n, (a) => rep(m, (b) => rect(x + a * sp, y + b * sp, 1.36, 1.42, 0.36, '#0a0f15')));
  const slits = (x, y, n, hh, gap = 2.6) => rep(n, (a) => rect(x + a * gap, y, 1.3, hh, 0.6, '#090c11', '#768398', 0.18));
  let art;
  if (variant === 0) {
    const tray = (x) =>
      xf(`translate(${x} 5)`, rect(0, 0, 8, 39, 1.2, '#0b0e12', '#919aa6', 0.35), rect(1.4, 1, 5.2, 35, 1, paint('d')), holes(2, 3, 2, 9), rect(2, 25, 4, 8, 1, '#161a20'), rect(2, 34, 4, 2, 0.45, '#78828b'), led(2.7, 36, 2.5, 1.1));
    art = box(
      6, 30, 63, 42, 49,
      [rect(3, 3, 48, 43, 1.3, '#0a0d10', '#b0b7bf'), rep(5, (n) => tray(5 + n * 9)), led(55, 7, 3, 3), rep(4, (j) => led(55, 16 + j * 4, 3, 1.1)), rect(54.5, 38, 4.5, 2.4, 0.6, '#0d1216')],
      [slits(7, 26, 11, 16), slits(7, 21, 11, 3)],
      slits(5, 5, 3, 30, 2),
    );
  } else if (variant === 1) {
    art = rep(3, (j) =>
      box(
        4, 65 - j * 18, 70, 37, 15,
        [rect(3, 3, 64, 9, 1.2, '#13181f', '#687586'), led(6, 6, 3, 3), holes(14, 4.5, 12, 3), rect(44, 4, 12, 7, 0.8, '#414856'), rect(45, 5, 10, 4, 0.6, '#131620'), led(59, 5, 5, 1.4), led(59, 8.5, 3, 1.1)],
        slits(7, 4, 10, 7),
        rep(5, (k) => rect(47 + k * 3, 5, 1.7, 26, 0.8, '#404a57')),
      ),
    );
  } else if (variant === 2) {
    const fan = (x, y, r) =>
      xf(
        `translate(${x} ${y})`,
        s('circle', { r, fill: '#0c1118', stroke: '#6c7785', 'stroke-width': 1 }),
        rep(12, (j) => xf(`rotate(${30 * j})`, path('M0-2Q-4-6-2-11L2-11Q0-6 2-2Z', '#363d48'))),
        rep(4, (j) => s('circle', { r: j * 3 + 2, fill: 'none', stroke: '#727e90', 'stroke-width': 0.5 })),
        s('circle', { r: 2.8, fill: '#89909a' }),
      );
    art = box(
      14, 29, 40, 47, 62,
      [rect(4, 4, 32, 54, 1.5, '#151a22', '#8d99a6'), fan(20, 21, 12), fan(20, 45, 12), led(7, 6, 16, 1.4), led(31, 6, 2, 1.5)],
      [rect(3, 3, 40, 56, 1.4, '#222831', '#596473'), slits(6, 7, 14, 34), slits(6, 44, 14, 10)],
      slits(5, 6, 12, 31),
    );
  } else {
    art = xf(
      'translate(36 59)',
      xf(
        'matrix(1 .28 -1 .5 0 0)',
        rect(0, 4, 71, 32, 3, '#394352', '#77818d'),
        rect(0, 0, 71, 32, 3, paint('t'), '#8e98a3'),
        rect(4, 2, 63, 19, 2, '#151a21'),
        rep(5, (j) => rep(13, (k) => rect(5 + k * 4.7, 3 + j * 3.5, 4, 2.8, 0.45, '#3a4250'))),
        rect(24, 22, 23, 9, 1, '#596371', '#99a2b0'),
      ),
      xf('matrix(1 .28 .14 1 0 0)', rect(0, -48, 71, 48, 3, '#161b22', '#8995a5', 1.3), rect(3, -45, 65, 41, 1, paint('l')), path('M3-45h39L16-4H3Z', '#ffffff06'), rect(24, -2, 23, 1, 0, '#5b6370')),
    );
  }
  return s(
    'svg',
    { class: 'art', viewBox: '0 0 116 104', 'aria-hidden': 'true' },
    s(
      'defs',
      {},
      grad('t', '#a0adbd', '#444e5b', 2),
      grad('s', '#4a5668', '#171c24', 2),
      grad('f', '#727e90', '#2e3640', 2),
      grad('d', '#626b78', '#333a45', 1),
      grad('l', '#2a303c', '#10141a', 2),
      s('radialGradient', { id: `${id}shadow` }, s('stop', { 'stop-color': '#000', 'stop-opacity': 0.85 }), s('stop', { offset: 1, 'stop-color': '#000', 'stop-opacity': 0 })),
    ),
    s('ellipse', { class: 'art-shadow', cx: 57, cy: 84, rx: 56, ry: 18, fill: paint('shadow') }),
    art,
  );
}

// ---- pixel chart ---------------------------------------------------------

// Cell geometry in design units: a 1008 × 95 plot, 2.2 between columns, 1.2 between rows.
const W = 1008;
const H = 95;
const charts = new WeakMap(); // canvas → redraw
const due = new Set();
let sizes = null;

/** Draws changed charts once, at the start of the next frame, when style is resolved once for all. */
function later(draw) {
  if (!due.size) {
    requestAnimationFrame(() => {
      const list = [...due];
      due.clear();
      list.forEach((d) => d());
    });
  }
  due.add(draw);
}

/**
 * Device-pixel size of a box. The exact device-pixel box is used only when it agrees with
 * the device scale; emulators report CSS pixels there, and some browsers lack it.
 */
function devicePixels(width, height, box) {
  const dpr = globalThis.devicePixelRatio || 1;
  const w = width * dpr;
  return box && Math.abs(box.inlineSize - w) <= 1 ? [box.inlineSize, box.blockSize] : [Math.round(w), Math.round(height * dpr)];
}

/** Redraws every chart at a new device scale (zoom, another monitor), which may not resize it. */
function onScale(resize) {
  matchMedia(`(resolution: ${globalThis.devicePixelRatio || 1}dppx)`).addEventListener('change', () => (resize(), onScale(resize)), { once: true });
}

/** Device-pixel sizes of chart canvases; a resize redraws before the frame paints. */
function watch(canvas) {
  if (!sizes) {
    sizes = new ResizeObserver((entries) => {
      for (const e of entries) charts.get(e.target)?.(devicePixels(e.contentRect.width, e.contentRect.height, e.devicePixelContentBoxSize?.[0]));
    });
    const each = (f) => document.querySelectorAll('canvas.pixels').forEach((c) => charts.get(c) && f(c, charts.get(c)));
    const all = () => each((c, draw) => draw());
    document.addEventListener('superlab-appearance', all);
    matchMedia('(prefers-color-scheme: dark)').addEventListener('change', all);
    onScale(() =>
      each((c, draw) => {
        const r = c.getBoundingClientRect();
        draw(devicePixels(r.width, r.height));
      }),
    );
  }
  try {
    sizes.observe(canvas, { box: 'device-pixel-content-box' });
  } catch {
    sizes.observe(canvas);
  }
}

/**
 * Column chart of percentages (null = no data) drawn as stacks of cells on a canvas at
 * device resolution, edges snapped to whole pixels. Lit cells take the canvas's CSS
 * `color`, empty cells its `fill` and grid lines its `stroke`. `set` redraws only when
 * the values, tone or row count change; resizes and theme changes redraw on their own.
 */
export function pixelChart({ ticks }) {
  const canvas = h('canvas', { class: 'pixels', 'aria-hidden': 'true' });
  let values = [];
  let rows = 1;
  let tone = '';
  let size = [0, 0];

  function draw(next) {
    if (next) {
      if (next[0] === size[0] && next[1] === size[1]) return;
      size = next;
      [canvas.width, canvas.height] = size;
    }
    const [w, ht] = size;
    const ctx = w && ht && canvas.getContext('2d');
    if (!ctx) return;
    const css = getComputedStyle(canvas);
    const sx = w / W;
    const sy = ht / H;
    const n = values.length;
    const gx = Math.max(1, Math.round(2.2 * sx));
    const gy = Math.max(1, Math.round(1.2 * sy));
    const xs = rep(n + 1, (j) => Math.round((j * w) / n));
    const ys = rep(rows + 1, (r) => ht - Math.round((r * ht) / rows));
    ctx.clearRect(0, 0, w, ht);

    // Dashed vertical grid (2 on, 3 off), as light as a one-unit line at this scale.
    const lw = Math.max(1, Math.round(sx));
    ctx.fillStyle = css.stroke;
    ctx.globalAlpha = Math.min(1, sx / lw);
    const dash = Math.max(1, Math.round(2 * sy));
    for (let i = 0; i <= ticks; i++) {
      const x = Math.min(w - lw, Math.max(0, Math.round((i * w) / ticks - sx)));
      for (let y = 0; y < ht; y += 5 * sy) ctx.fillRect(x, Math.round(y), lw, dash);
    }

    ctx.fillStyle = css.fill;
    ctx.globalAlpha = 0.055;
    ctx.beginPath();
    const level = values.map((v) => (v === null ? 0 : Math.max(1, Math.round((v * rows) / 100))));
    for (let j = 0; j < n; j++) for (let r = level[j]; r < rows; r++) ctx.rect(xs[j], ys[r + 1], xs[j + 1] - xs[j] - gx, ys[r] - ys[r + 1] - gy);
    ctx.fill();

    ctx.fillStyle = css.color;
    for (let j = 0; j < n; j++) {
      const top = level[j];
      for (let r = 0; r < top; r++) {
        ctx.globalAlpha = r === top - 1 ? 1 : 0.3 + (0.6 * (r + 1)) / top;
        ctx.fillRect(xs[j], ys[r + 1], xs[j + 1] - xs[j] - gx, ys[r] - ys[r + 1] - gy);
      }
    }
    ctx.globalAlpha = 1;
  }

  charts.set(canvas, draw);
  watch(canvas);
  return {
    el: canvas,
    set(next, opts) {
      if (opts.rows === rows && opts.tone === tone && next.length === values.length && next.every((v, j) => v === values[j])) return;
      values = next;
      ({ rows, tone } = opts);
      later(draw);
    },
    drop() {
      sizes.unobserve(canvas);
      due.delete(draw);
    },
  };
}

/**
 * Moves a probe to fraction `f` of its chart. Only transforms and changed text are
 * written, so a move repaints the probe alone.
 */
export function setProbe(probe, f, text) {
  probe.hidden = false;
  probe.style.transform = `translateX(${(f * 100).toFixed(3)}cqw)`;
  const label = probe.firstChild;
  const align = `translateX(${f < 0.18 ? 0 : f > 0.82 ? -100 : -50}%)`;
  if (label.style.transform !== align) label.style.transform = align;
  if (label.textContent !== text) label.textContent = text;
}

// ---- pure data helpers ---------------------------------------------------

/** A failed request can mean the hub is unreachable even while the browser is online. */
export function connectionLabel({ online, error, updatedAt }, live = 'Live') {
  if (!online) return 'Offline';
  if (error) return error.kind === 'offline' ? 'Unreachable' : 'Error';
  return updatedAt ? live : 'Connecting';
}

/**
 * The sidebar's shape, the same on every view so moving between apps never reshapes it.
 * `fold` is the saved choice (null until the operator picks one); the phone drawer never folds.
 * Tabs follow the "Show browser tabs" setting and always show in Browser, after Homelab.
 */
export function sidebarLayout({ fold = null, showTabs = true, view = '', phone = false, width = 1440 }) {
  return { folded: !phone && (fold ?? width < 1120), tabs: showTabs || view === 'browser' };
}

/**
 * Average of the samples covering each of `n` equal columns over [from, to)
 * (unix seconds). A sample covers [t, t + (its own step or `step`)). Columns no
 * sample covers stay null.
 */
export function columns(samples, { from, to, n, value, step = 60 }) {
  const w = (to - from) / n;
  const sum = new Array(n).fill(0);
  const cnt = new Array(n).fill(0);
  for (const smp of samples) {
    const v = value(smp);
    if (v === null || v === undefined || !Number.isFinite(v)) continue;
    const a = Math.floor((smp.t - from) / w);
    const b = Math.floor((smp.t + (smp.step ?? step) - 0.001 - from) / w);
    for (let j = Math.max(0, a); j <= Math.min(n - 1, b); j++) {
      sum[j] += v;
      cnt[j]++;
    }
  }
  return sum.map((v, j) => (cnt[j] ? v / cnt[j] : null));
}

/** /api/history body → Map host id → samples (oldest first), or null if malformed. */
export function normalizeHistory(raw) {
  if (!raw || typeof raw !== 'object' || !Array.isArray(raw.hosts)) return null;
  const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  const out = new Map();
  for (const hs of raw.hosts) {
    if (!hs || typeof hs.host !== 'string') continue;
    const samples = (Array.isArray(hs.samples) ? hs.samples : [])
      .filter((x) => x && num(x.t) !== null)
      .map((x) => ({
        t: x.t,
        cpu: num(x.cpu_busy_pct),
        mem: num(x.mem_used_frac) === null ? null : x.mem_used_frac * 100,
        disk: num(x.storage_used_frac) === null ? null : x.storage_used_frac * 100,
        pool: typeof x.storage_pool === 'string' ? x.storage_pool : '',
        iowait: num(x.iowait_pct),
        guestsRunning: num(x.guests_running),
        guestsTotal: num(x.guests_total),
      }));
    out.set(hs.host, samples);
  }
  return { from: num(raw.from), to: num(raw.to), interval: num(raw.interval_secs) ?? 60, hosts: out };
}

/**
 * Monitored hosts that are also a guest on a Proxmox host, keyed by host id.
 * A host matches a guest when its id is `ct<vmid>`, `lxc<vmid>` or `vm<vmid>`
 * (with an optional `-`), or equals exactly one guest's name.
 */
export function nestedHosts(hosts, guests) {
  const out = new Map();
  const proxmox = new Set(hosts.filter((x) => x.kind === 'proxmox').map((x) => x.id));
  const live = guests.filter((g) => !g.template && proxmox.has(g.host));
  for (const host of hosts) {
    if (host.kind === 'proxmox') continue;
    const id = host.id.toLowerCase();
    const m = /^(ct|lxc|vm)-?(\d+)$/.exec(id);
    let found = m ? live.filter((g) => g.vmid === Number(m[2]) && g.kind === (m[1] === 'vm' ? 'vm' : 'ct')) : [];
    if (!found.length) found = live.filter((g) => g.name.toLowerCase() === id);
    if (found.length === 1) out.set(host.id, found[0]);
  }
  return out;
}

export const isLaptop = (id, kind = '') => kind === 'macos' || /laptop|notebook|macbook|thinkpad/i.test(id);

/** 'run', 'stop' or 'stale': a guest's state is known only while its report and its host are fresh. */
export const guestState = (g, host) => (g.stale || host?.state !== 'up' ? 'stale' : g.status === 'running' ? 'run' : 'stop');

/**
 * "Stale · 12m ago", "Unreachable · 3h ago" or "No data yet"; empty for a fresh host. A failed
 * collection says the collector could not reach the host, not that the host is off.
 */
export function hostStateText(host, now = Date.now()) {
  if (host.state === 'up') return '';
  if (!host.okAt) return host.state === 'down' ? 'Unreachable' : 'No data yet';
  const age = ago(host.okAt, now);
  return `${host.state === 'stale' ? 'Stale' : 'Unreachable'} · ${age === 'now' ? 'just now' : age}`;
}

const NAMES = { macbook: 'MacBook' };

/** "hvx1" → "HVX1", "laptop" → "Laptop", "macbook" → "MacBook". */
export function displayName(id) {
  if (NAMES[id]) return NAMES[id];
  if (/^[a-z]{2,4}\d+$/.test(id)) return id.toUpperCase();
  return id ? id[0].toUpperCase() + id.slice(1) : id;
}

const KINDS = { proxmox: 'Proxmox', macos: 'macOS', linux: 'Linux' };

/** "Proxmox", "macOS", "Linux" or the capitalized kind. */
export const kindLabel = (kind) => KINDS[kind] ?? (kind ? kind[0].toUpperCase() + kind.slice(1) : 'Host');

/**
 * Short hero line for an alert; `extra` is the part phones drop. `pool` names the
 * storage pool of disk and storage alerts.
 */
export function alertLabel(a) {
  const [host, rest] = a.subject.includes(':') ? a.subject.split(/:(.*)/s) : [a.subject, ''];
  const name = displayName(host);
  if (a.kind === 'host') return { text: `${name} ${/^unreachable/.test(a.message) ? 'unreachable' : 'stale'}`, host, icon: 'Offline' };
  // Host staleness has a bare host id as subject; heartbeat staleness is `kind:id`.
  if (a.kind === 'stale' && !rest) return { text: `${name} stale`, host, icon: 'Offline' };
  if (a.kind === 'disk' || a.kind === 'storage') {
    const share = a.network || a.message.startsWith('Network share ');
    const pool = share ? `${name} share ${rest}` : `${name} ${rest}`;
    if (a.kind === 'storage') return { text: `${pool} unavailable`, host, pool: rest, icon: 'Alert' };
    const pct = /(<?\d+(?:\.\d+)?%)/.exec(a.message)?.[1] ?? a.message;
    const text = share || (rest && !rest.startsWith('/')) ? pool : `${name} disk`;
    return { text, extra: ' at', tail: ` ${pct}`, host, pool: rest, icon: 'Alert' };
  }
  if (a.kind === 'pressure') return { text: `${name} ${a.message}`, host, icon: 'Alert' };
  return { text: `${a.subject} ${a.message}`, host: a.kind === 'backup' ? a.subject : '', icon: 'Alert' };
}

/** Axis labels: `ticks + 1` evenly spaced times ending in "Now". */
export function axisLabels(from, to, ticks, fmt) {
  return rep(ticks + 1, (i) => (i === ticks ? 'Now' : fmt(new Date((from + ((to - from) * i) / ticks) * 1000))));
}
