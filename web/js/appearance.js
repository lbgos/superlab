// Appearance controls. theme.js owns the saved values (global `appearance`); this module
// only draws the controls, in Settings and as a popup on the sign-in page.
import { h, s, replace } from './dom.js';
import { icon, popup } from './visuals.js';

const THEMES = { obsidian: 'Obsidian', dusk: 'Dusk', marine: 'Marine', pine: 'Pine', rose: 'Rose', ember: 'Ember' };
const MODES = [['system', 'System', 'Monitor'], ['dark', 'Dark', 'Moon'], ['light', 'Light', 'Sun']];
const CANVAS = [['theme', 'Tinted'], ['neutral', 'Neutral'], ['pure', 'Pure']];
const FONTS = [['inter', 'Inter'], ['system', 'System']];
const ACCENTS = { theme: 'Theme', mint: 'Mint', blue: 'Blue', violet: 'Violet', pink: 'Pink', orange: 'Orange', gold: 'Gold' };

const settings = () => document.documentElement.dataset;
const save = (patch) => globalThis.appearance.save(patch);

/** Miniature Superlab screen painted with one palette's tokens. */
function preview() {
  const bars = (y, cls, phase) =>
    Array.from({ length: 26 }, (_, j) => {
      const v = 2 + Math.round(9 * Math.abs(Math.sin(j * 0.37 + phase)) * (0.55 + 0.45 * Math.cos(j * 0.19 + phase * 2)));
      return s('rect', { class: cls, x: 92 + j * 3.1, y: y - v, width: 2, height: v, rx: 0.5 });
    });
  const rows = [26, 31, 36, 41, 50, 55];
  return s(
    'svg',
    { class: 'sample', viewBox: '0 0 200 110', 'aria-hidden': 'true' },
    s('rect', { class: 'pv-base', width: 200, height: 110 }),
    s('rect', { class: 'pv-rail', width: 44, height: 110 }),
    s('rect', { class: 'pv-key', x: 8, y: 9, width: 22, height: 4, rx: 2 }),
    rows.map((y, i) => s('rect', { class: 'pv-ink faint', x: 8, y, width: [27, 20, 24, 15, 22, 19][i], height: 2.2, rx: 1.1 })),
    s('rect', { class: 'pv-key', x: 56, y: 9, width: 18, height: 2.5, rx: 1.2 }),
    [80, 106, 132].map((x) => s('rect', { class: 'pv-ink faint', x, y: 9, width: 20, height: 2.5, rx: 1.2 })),
    [36, 64, 92].map((y, i) => [
      s('rect', { class: 'pv-ink', x: 56, y: y - 8, width: 22, height: 4, rx: 1.5 }),
      s('rect', { class: 'pv-ink faint', x: 56, y: y - 1, width: 15, height: 2.2, rx: 1.1 }),
      bars(y, `pv-s${i + 1}`, i * 1.7),
      s('rect', { class: 'pv-ink', x: 176, y: y - 7, width: 14, height: 3.5, rx: 1.5 }),
    ]),
  );
}

function segmented(name, options, onPick) {
  const buttons = options.map(([value, label, ic]) =>
    h('button', { type: 'button', 'aria-pressed': String(settings()[name] === value), 'data-key': `${name}:${value}`, onclick: () => onPick({ [name]: value }) }, ic ? icon(ic, 15) : null, label),
  );
  return h('div', { class: 'segmented', role: 'group', 'aria-label': name }, buttons);
}

function row(title, hint, control) {
  return h('div', { class: 'setrow' }, h('div', { class: 'setrow-text' }, h('span', {}, title), hint ? h('small', {}, hint) : null), control);
}

/** Every appearance control; repaints itself after each change. */
export function appearancePanel({ compact = false } = {}) {
  const el = h('div', { class: ['appearance', compact && 'compact'] });
  const message = h('p', { class: 'form-msg', role: 'status' });

  function pick(patch) {
    const key = el.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    message.textContent = save(patch) ? '' : 'Storage unavailable. Changes apply to this tab only.';
    paint();
    if (key) el.querySelector(`[data-key="${key}"]`)?.focus();
  }

  function paint() {
    const cur = settings();
    const cards = Object.entries(THEMES).map(([value, label]) =>
      h(
        'button',
        { type: 'button', class: 'theme-card', 'data-theme': value, 'data-key': `theme:${value}`, 'aria-pressed': String(cur.theme === value), onclick: () => pick({ theme: value }) },
        preview(),
        h('span', { class: 'theme-name' }, label, cur.theme === value ? icon('Check', 16) : null),
      ),
    );
    const accents = h(
      'div',
      { class: 'accents', role: 'group', 'aria-label': 'Accent' },
      Object.entries(ACCENTS).map(([value, label]) =>
        h('button', { type: 'button', class: 'accent-chip', 'data-chip': value, 'data-key': `accent:${value}`, title: label, 'aria-label': `${label} accent`, 'aria-pressed': String(cur.accent === value), onclick: () => pick({ accent: value }) }, cur.accent === value ? icon('Check', 14) : null),
      ),
    );
    replace(
      el,
      h('div', { class: 'theme-cards' }, cards),
      row('Color mode', compact ? '' : 'System follows your device.', segmented('mode', MODES, pick)),
      row('Accent', compact ? '' : 'Theme uses each palette’s own color.', accents),
      compact ? null : row('Background', 'Tinted follows the palette; Pure is true black or white.', segmented('canvas', CANVAS, pick)),
      compact ? null : row('Interface font', 'Used for menus, controls and dashboards.', segmented('font', FONTS, pick)),
      message,
    );
  }
  paint();
  return el;
}

export function appearanceButton() {
  return h(
    'button',
    { type: 'button', class: 'appearance-btn', title: 'Appearance', 'aria-label': 'Appearance', 'aria-haspopup': 'dialog', onclick: () => popup('Appearance', appearancePanel({ compact: true }), { wide: true }) },
    icon('Appearance', 20),
  );
}
