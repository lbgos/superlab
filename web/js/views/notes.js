import { h, replace, empty, ago } from '../dom.js';
import { icon } from '../visuals.js';
import { NOTE_LIST_LIMIT } from '../api.js';
import { renderMarkdown } from '../markdown.js';

/** Normalizes a typed path for a new note; '' when unusable. */
export function newNotePath(raw) {
  const p = raw.trim().replace(/^\/+/, '');
  if (!p || p.endsWith('/') || p.split('/').some((s) => s === '..' || s === '.' || s === '')) return '';
  return /\.md$/i.test(p) ? p : `${p}.md`;
}

// The hub counts UTF-8 bytes. A textarea counts UTF-16 units and normalizes line endings.
export function noteCaret(body, offset) {
  const bytes = new TextEncoder().encode(body);
  let end = /^\d+$/.test(offset) ? Math.min(Number(offset), bytes.length) : bytes.length;
  while (end > 0 && (bytes[end] & 0xc0) === 0x80) end--;
  return new TextDecoder('utf-8', { ignoreBOM: true }).decode(bytes.subarray(0, end)).replace(/\r\n?/g, '\n').length;
}

export function mount(root, ctx) {
  // note: { path, revision (null for a new note), base, locked: '' | reason }
  let note = null;
  let conflict = null; // { revision: string|null, remote: note|null }
  let saving = false;
  let saveError = '';
  let commitWarning = '';
  let mode = 'preview';
  let searchAbort = null;
  let searchTimer = 0;
  let previewTimer = 0;
  let openSeq = 0;

  const q = h('input', { type: 'search', placeholder: 'Search notes', 'aria-label': 'Search notes', autocomplete: 'off', spellcheck: 'false' });
  const newBtn = h('button', { class: 'icon-btn', 'aria-label': 'New note', title: 'New note', onclick: startNew }, icon('Plus', 16));
  const results = h('ul', { class: 'note-results' });
  const list = h('div', { class: 'note-list' }, h('div', { class: 'note-list-head' }, icon('Search', 16), q, newBtn), results);

  const title = h('span', { class: 'note-path' });
  const rev = h('span', { class: 'note-rev muted mono' });
  const stateEl = h('span', { class: 'note-state', role: 'status' });
  const modeBtns = Object.entries({ preview: 'Read', edit: 'Edit', split: 'Split' }).map(([m, label]) => h('button', { 'data-mode': m, onclick: () => setMode(m) }, label));
  const saveBtn = h('button', { class: 'primary', title: 'Save (Ctrl+S)', onclick: () => save() }, 'Save');
  const back = h('button', { class: 'link back', onclick: () => close() }, '‹ Notes');
  const bar = h('div', { class: 'note-bar' }, back, title, rev, stateEl, h('div', { class: 'switch', role: 'group', 'aria-label': 'Layout' }, modeBtns), saveBtn);
  const banner = h('div', { class: 'banner', role: 'alert', hidden: true });
  const area = h('textarea', { class: 'editor mono', spellcheck: 'false', 'aria-label': 'Note body' });
  const preview = h('article', { class: 'md' });
  const remotePane = h('pre', { class: 'remote mono', hidden: true, 'aria-label': 'Server version' });
  const panes = h('div', { class: 'note-panes' }, area, remotePane, preview);
  const editor = h('div', { class: 'note-editor' }, bar, banner, panes);
  const wrap = h('div', { class: 'notes dv-notes' }, list, editor);
  root.append(wrap);

  const dirty = () => note !== null && !note.locked && area.value !== note.base;

  function paint() {
    wrap.classList.toggle('has-note', note !== null);
    panes.dataset.mode = mode;
    for (const b of modeBtns) b.setAttribute('aria-pressed', String(b.dataset.mode === mode));
    const d = dirty();
    saveBtn.hidden = mode === 'preview' && !d;
    rev.hidden = mode === 'preview';
    if (!note) {
      title.removeAttribute('title');
      replace(title, 'No note open');
      replace(rev);
      replace(stateEl);
      saveBtn.disabled = true;
      area.disabled = true;
      paintBanner();
      return;
    }
    area.disabled = false;
    area.readOnly = Boolean(note.locked);
    replace(title, note.path);
    title.title = note.path;
    replace(rev, note.revision ? `r${note.revision.slice(0, 10)}` : 'new');
    saveBtn.disabled = saving || !d || Boolean(conflict) || Boolean(note.locked);
    stateEl.className = `note-state ${conflict || saveError ? 'crit' : d || commitWarning ? 'warn' : 'muted'}`;
    replace(
      stateEl,
      note.locked ? 'Read-only' : saving ? 'Saving…' : conflict ? 'Conflict' : saveError ? 'Save failed' : d ? 'Unsaved' : note.revision === null ? 'Not saved yet' : commitWarning ? 'Saved, not committed' : 'Saved',
    );
    for (const r of results.querySelectorAll('li')) r.classList.toggle('selected', r.dataset.path === note.path);
    paintBanner();
  }

  function paintBanner() {
    remotePane.hidden = remotePane.hidden || !conflict?.remote;
    const msg = !note ? null : note.locked ? ['info', h('span', {}, note.locked)] : conflict ? ['crit', conflictBody()] : saveError ? ['crit', h('span', {}, `Save failed: ${saveError}`)] : commitWarning ? ['warn', h('span', {}, `Saved to disk, but the git commit failed: ${commitWarning}`)] : null;
    banner.hidden = !msg;
    banner.className = msg ? `banner banner-${msg[0]}` : 'banner';
    replace(banner, msg?.[1] ?? null);
  }

  function conflictBody() {
    const created = note.revision === null;
    const text = created
      ? 'A note already exists at this path. Saving is blocked so it is not overwritten.'
      : conflict.revision === null
        ? 'This note was deleted on the server. Saving is blocked.'
        : 'This note changed on the server since you opened it. Saving is blocked so the other change is not lost.';
    return [
      h('span', {}, text),
      h('button', { onclick: () => copyDraft() }, 'Copy my draft'),
      conflict.revision !== null && !conflict.remote ? h('button', { onclick: () => fetchRemote() }, created ? 'Show existing' : 'Show server version') : null,
      conflict.remote ? h('button', { onclick: toggleRemote }, remotePane.hidden ? 'Compare' : 'Hide server version') : null,
      conflict.revision !== null ? h('button', { class: 'danger', onclick: () => loadServer() }, created ? 'Open existing' : 'Load server version') : null,
    ];
  }

  function renderPreview() {
    if (mode === 'edit') return;
    replace(preview, area.value.trim() ? renderMarkdown(area.value, { h, notePath: note?.path ?? '' }) : empty('Empty note.'));
  }

  function setMode(m) {
    mode = m;
    if (mode === 'preview') remotePane.hidden = true;
    paint();
    renderPreview();
    if (mode !== 'preview') area.focus();
  }

  async function copyDraft() {
    try {
      await navigator.clipboard.writeText(area.value);
      replace(stateEl, 'Draft copied');
    } catch {
      if (mode === 'preview') setMode('edit');
      area.select();
      replace(stateEl, 'Select all and copy manually');
    }
  }

  function toggleRemote() {
    remotePane.hidden = !remotePane.hidden;
    if (mode === 'preview') mode = 'edit';
    paint();
  }

  async function fetchRemote() {
    try {
      const remote = await ctx.api.readNote(note.path);
      conflict = { revision: remote.revision, remote };
      remotePane.textContent = remote.body;
      toggleRemote();
    } catch (err) {
      saveError = err.message;
      paint();
    }
  }

  async function loadServer() {
    if (!window.confirm('Replace your draft with the server version? Copy your draft first if you need it.')) return;
    const path = note.path;
    note = null;
    await open(path);
  }

  async function save() {
    if (!note || saving || conflict || note.locked || !dirty()) return;
    saving = true;
    saveError = '';
    commitWarning = '';
    paint();
    const body = area.value;
    const wasNew = note.revision === null;
    try {
      const res = await ctx.api.saveNote({ path: note.path, revision: note.revision, body });
      note.revision = res.note.revision;
      note.base = body;
      note.locked = lockReason(res.note);
      commitWarning = res.commitError;
      if (wasNew) {
        history.replaceState(null, '', `#/notes?${new URLSearchParams({ path: note.path })}`);
        refreshList();
      }
    } catch (err) {
      if (err.kind === 'conflict') {
        conflict = { revision: err.currentRevision, remote: null };
        remotePane.hidden = true;
      } else saveError = err.message;
    } finally {
      saving = false;
      paint();
    }
  }

  function reset() {
    conflict = null;
    saveError = '';
    commitWarning = '';
    remotePane.hidden = true;
  }

  async function open(path, offset = null) {
    if (note?.path === path) return;
    if (dirty() && !window.confirm('Discard unsaved changes?')) return;
    const seq = ++openSeq;
    note = null;
    reset();
    area.value = '';
    paint();
    replace(title, path);
    replace(stateEl, 'Loading…');
    replace(preview);
    try {
      const n = await ctx.api.readNote(path);
      if (seq !== openSeq) return;
      note = { path: n.path || path, revision: n.revision, base: n.body, locked: lockReason(n) };
      area.value = n.body;
      if (offset !== null) mode = 'edit';
      paint();
      renderPreview();
      if (offset !== null) {
        const at = noteCaret(n.body, offset);
        area.setSelectionRange(at, at);
        area.focus();
      } else if (mode !== 'preview' && !note.locked && matchMedia('(min-width: 800px)').matches) area.focus();
    } catch (err) {
      if (seq !== openSeq) return;
      paint();
      replace(preview, h('div', { class: 'state state-error' }, err.status === 404 ? `Not found: ${path}` : err.message));
      replace(title, path);
    }
  }

  function startNew() {
    if (dirty() && !window.confirm('Discard unsaved changes?')) return;
    const raw = window.prompt('Path for the new note (folders with /):', q.value.trim() ? `${q.value.trim()}.md` : '');
    if (raw === null) return;
    const path = newNotePath(raw);
    if (!path) return window.alert('Use a relative path like ops/disk-replacement.md');
    openSeq++;
    reset();
    note = { path, revision: null, base: '', locked: '' };
    area.value = `# ${path.split('/').pop().replace(/\.md$/i, '')}\n\n`;
    if (mode === 'preview') mode = 'edit';
    history.replaceState(null, '', '#/notes');
    paint();
    renderPreview();
    area.focus();
    area.setSelectionRange(area.value.length, area.value.length);
  }

  function close() {
    if (dirty() && !window.confirm('Discard unsaved changes?')) return;
    note = null;
    reset();
    area.value = '';
    replace(preview);
    results.querySelector('.selected')?.classList.remove('selected');
    history.replaceState(null, '', '#/notes');
    paint();
  }

  function paintList(items, { term = '', more = false } = {}) {
    replace(
      results,
      items.length
        ? items.map((n) =>
            h(
              'li',
              { 'data-path': n.path, class: note?.path === n.path ? 'selected' : undefined },
              h(
                'a',
                { href: `#/notes?${new URLSearchParams(term ? { path: n.path, q: term } : { path: n.path })}` },
                h('span', { class: 'note-title' }, n.title),
                n.snippet ? h('span', { class: 'note-snippet', title: n.snippet }, n.snippet) : null,
                h('span', { class: 'note-sub', title: n.path }, n.path, n.modified ? ` · ${ago(n.modified)}` : null),
              ),
            ),
          )
        : h('li', { class: 'muted hint' }, term ? 'No matching notes.' : 'No notes yet.'),
      more ? h('li', { class: 'muted hint' }, `Showing the first ${items.length} notes. Search to find others.`) : null,
    );
  }

  function search() {
    const term = q.value.trim();
    searchAbort?.abort();
    clearTimeout(searchTimer);
    searchTimer = setTimeout(
      async () => {
        searchAbort = new AbortController();
        const signal = searchAbort.signal;
        replace(results, h('li', { class: 'muted hint' }, term ? 'Searching…' : 'Loading…'));
        try {
          if (term) paintList(await ctx.api.searchNotes(term, { signal }), { term });
          else {
            const all = await ctx.api.listNotes({ signal });
            paintList(all, { more: all.length >= NOTE_LIST_LIMIT });
          }
        } catch (err) {
          if (err.name !== 'AbortError') replace(results, h('li', { class: 'crit hint' }, err.kind === 'offline' ? 'Server unreachable.' : err.status === 404 ? 'Notes are not configured on this server.' : err.message));
        }
      },
      term ? 160 : 0,
    );
  }

  const refreshList = () => search();

  function onKey(e) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      e.preventDefault();
      save();
    }
  }

  q.addEventListener('input', search);
  area.addEventListener('input', () => {
    paint();
    clearTimeout(previewTimer);
    previewTimer = setTimeout(renderPreview, 120);
  });
  area.addEventListener('keydown', (e) => {
    if (e.key === 'Tab' && !e.shiftKey && !area.readOnly) {
      e.preventDefault();
      area.setRangeText('  ', area.selectionStart, area.selectionEnd, 'end');
      area.dispatchEvent(new Event('input'));
    }
  });
  document.addEventListener('keydown', onKey);

  function query(params) {
    const term = params.get('q');
    if (term !== null && term !== q.value) {
      q.value = term;
      search();
    }
    const path = params.get('path');
    if (path) open(path, params.get('offset'));
  }

  if (!ctx.query.get('q')) search();
  query(ctx.query);
  paint();

  return {
    query,
    canLeave: (silent = false) => !dirty() || (!silent && window.confirm('Discard unsaved changes?')),
    unmount() {
      document.removeEventListener('keydown', onKey);
      searchAbort?.abort();
      clearTimeout(searchTimer);
      clearTimeout(previewTimer);
    },
  };
}

/** Why a note must not be edited here, or '' when it can be. */
export function lockReason(n) {
  if (n.redacted) return 'Read-only: secrets in this note are redacted, and saving would replace them with the redaction marks.';
  if (n.truncated) return 'Read-only: this note is too large to load in full, and saving would cut it off.';
  return '';
}
