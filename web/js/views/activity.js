import { h, replace } from '../dom.js';

const day = new Intl.DateTimeFormat([], { month: 'short', day: 'numeric' });
const clock = new Intl.DateTimeFormat([], { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
const subjects = {
  power: ['Power', '#/fleet'],
  job: ['Job', '#/jobs?view=queue'],
  maintenance: ['Maintenance', '#/maintenance'],
  incident: ['Incident', '#/fleet'],
  note_append: ['Note', '#/notes?path=Inbox.md'],
};

function row({ at, agent, kind, summary, result, offset }) {
  const [label, path] = subjects[kind];
  const href = kind === 'note_append' ? `${path}&offset=${Number.isSafeInteger(offset) && offset >= 0 ? offset : 'end'}` : path;
  const time = at ? clock.format(at) : '—';
  const date = at ? day.format(at) : '';
  return h('a', { class: 'activity-row', href, title: [date + ' ' + time, agent, label, summary, result].join(' · ') },
    h('time', { datetime: at?.toISOString() }, at && h('span', {}, date, ' '), time),
    h('span', {}, agent), h('span', {}, label), h('span', { class: 'subject' }, summary),
    h('span', { class: ['unconfirmed', 'failed', 'unknown'].includes(result) ? 'warn' : '' }, result),
  );
}

export function mount(root, ctx) {
  const list = h('div', { class: 'activity-list' });
  const status = h('p', { class: 'note-line', role: 'status' }, 'Loading…');
  const end = h('div');
  root.append(h('div', { class: 'ops-view activity' }, h('header', { class: 'ops-hero' }, h('h1', {}, 'Activity')), list, status, end));
  const abort = new AbortController();
  let next = null;
  let loading = false;
  let retry = null;
  let updated = ctx.state.updatedAt;
  const observer = new IntersectionObserver(([entry]) => {
    if (entry.isIntersecting && next) load(next);
  }, { rootMargin: '160px' });

  async function load(before) {
    if (loading) return;
    loading = true;
    observer.unobserve(end);
    try {
      const page = await ctx.api.activity(before, { signal: abort.signal });
      if (abort.signal.aborted) return;
      const rows = page?.entries.map(row) ?? [];
      if (before && page) list.append(...rows);
      else replace(list, rows);
      next = page?.next;
      retry = null;
      status.className = 'note-line';
      status.textContent = !page ? 'This hub has no activity log.' : list.childElementCount ? '' : 'No activity.';
      if (next) observer.observe(end);
    } catch (err) {
      if (abort.signal.aborted) return;
      retry = before;
      if (before) list.after(status);
      else list.before(status);
      status.className = 'note-line warn';
      status.textContent = list.childElementCount ? 'Activity out of date.' : 'Could not load activity.';
    } finally {
      loading = false;
    }
  }

  list.addEventListener('keydown', (e) => {
    const target = e.key === 'ArrowDown' ? e.target.nextElementSibling : e.key === 'ArrowUp' ? e.target.previousElementSibling : null;
    if (target) {
      e.preventDefault();
      target.focus();
    }
  });
  load();
  return {
    update(st) {
      if (st.updatedAt === updated) return;
      updated = st.updatedAt;
      if (retry) load(retry);
      else if (!list.matches(':focus-within') && !root.closest('main')?.scrollTop) load();
    },
    unmount() {
      abort.abort();
      observer.disconnect();
    },
  };
}
