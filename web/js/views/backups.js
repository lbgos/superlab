import { h, replace, dot, empty, ago, stamp } from '../dom.js';
import { statusGate, section, count } from './common.js';
import { displayName, icon, machine } from '../visuals.js';
import { linkTarget } from '../target.js';

/**
 * Server backup alerts sorted by subject. A Proxmox host's subject is its id,
 * a reporter's is its heartbeat id. Task alerts mention vzdump; the coverage
 * alert is kept apart because job coverage says nothing about task outcome.
 */
export function backupAlerts(alerts = []) {
  const task = new Map();
  const reporter = new Map();
  for (const a of alerts) {
    if (a.kind !== 'backup' || /outside native/i.test(a.message)) continue;
    const into = /vzdump/i.test(a.message) ? task : reporter;
    into.set(a.subject, [...(into.get(a.subject) ?? []), a]);
  }
  return { task, reporter };
}

/** Expected reporters that never sent a heartbeat. */
const missing = (backups, reporter) => [...reporter.keys()].filter((id) => !backups.heartbeats.some((b) => b.id === id));

/** Proxmox hosts whose vzdump task list could not be read: alerted, with no task summary. */
const unread = (backups, task) => [...task.keys()].filter((id) => !backups.hosts.some((b) => b.host === id));

const hostBad = (b, task) => b.failing || !b.lastSuccess || task.has(b.host);
const beatBad = (b, reporter) => b.state !== 'ok' || reporter.has(b.id);

/**
 * Task outcome and job coverage are counted apart: a host whose guests are all
 * in a job can still be failing, and a host with guests outside every job can
 * still report successful tasks.
 */
export function attentionParts(backups, alerts = []) {
  const { task, reporter } = backupAlerts(alerts);
  return {
    outcome: backups.hosts.filter((b) => hostBad(b, task)).length + unread(backups, task).length + backups.heartbeats.filter((b) => beatBad(b, reporter)).length + missing(backups, reporter).length,
    coverage: backups.hosts.filter((b) => (b.outsideNativeJobs?.length ?? 0) > 0).length,
  };
}

export function attention(backups, alerts = []) {
  const { outcome, coverage } = attentionParts(backups, alerts);
  return outcome + coverage;
}

function stat(current, total, label) {
  const steps = Math.min(total, 12);
  const lit = total ? Math.round(current * steps / total) : 0;
  const stripes = Array.from({ length: steps }, (_, i) => h('i', { class: i < lit && 'on' }));
  return h('div', { class: 'ops-sum' },
    h('div', {}, h('span', { class: 'ops-num' }, current, h('b', {}, '/'), h('span', {}, total)), h('span', { class: 'ops-stripes', 'aria-hidden': 'true' }, stripes)),
    label,
  );
}

const outsideText = (n) => `${n} guest${n === 1 ? '' : 's'} in no job`;

/** Keep task and coverage problems distinct, even for a host and reporter with the same id. */
export function backupIssues(backups, { task, reporter }) {
  const issues = [];
  function add(type, id, text, critical = false) {
    issues.push({ text: `${type === 'host' ? displayName(id) : id} ${text}`, critical, href: `#/backups?${new URLSearchParams({ [type]: id })}` });
  }
  for (const b of backups.hosts) {
    if (b.failing) add('host', b.host, 'newest vzdump failed', true);
    else if (hostBad(b, task)) add('host', b.host, task.get(b.host)?.[0].message ?? 'has no successful vzdump');
    if (b.outsideNativeJobs?.length) add('host', b.host, `has ${outsideText(b.outsideNativeJobs.length)}`);
  }
  for (const id of unread(backups, task)) add('host', id, task.get(id)[0].message);
  for (const b of backups.heartbeats) {
    const alert = reporter.get(b.id)?.[0];
    if (alert || b.state !== 'ok') add('reporter', b.id, alert?.message ?? b.state, alert ? alert.level === 'critical' : true);
  }
  for (const id of missing(backups, reporter)) add('reporter', id, reporter.get(id)[0].message, reporter.get(id)[0].level === 'critical');
  return issues.sort((a, b) => Number(b.critical) - Number(a.critical));
}

function issueLinks(issues) {
  if (!issues.length) return h('p', {}, icon('Shield', 17), 'No active backup alerts');
  return [
    issues.slice(0, 2).map(({ text, critical, href }) =>
      h('a', { class: critical ? 'crit' : 'warn', href, title: text }, icon('Alert', 17), h('span', {}, text), icon('Arrow', 15))),
    issues.length > 2 ? h('p', { class: 'muted' }, `${issues.length - 2} more below`) : null,
  ];
}

function headings(labels, table = false) {
  return h('div', { class: 'row row-head', role: table && 'row' }, labels.map((t) => h('span', { role: table && 'columnheader' }, t)));
}

export function mount(root, ctx) {
  const live = h('div', { class: 'ops-live' });
  const title = h('div', {}, h('h1', {}, 'Backups'), live);
  const hero = h('header', { class: 'ops-hero' }, title);
  const body = h('div');
  const link = linkTarget(['host', 'reporter']);
  link.query(ctx.query);
  root.append(h('div', { class: 'ops-view dv-backups' }, hero, body));

  function update(st) {
    const offline = !st.online || st.error?.kind === 'offline';
    const status = offline ? 'Offline' : st.error ? 'Error' : st.updatedAt ? 'Live' : 'Connecting';
    replace(live,
      h('span', { class: status === 'Live' ? 'ok' : 'warn' }, h('i', { class: 'led' }), status),
      st.updatedAt ? [h('b', {}, '·'), h('time', { title: stamp(st.updatedAt) }, ago(st.updatedAt))] : null,
    );
    const gate = statusGate(st);
    if (gate) return replace(body, gate), replace(hero, title);
    const { backups, alerts, hosts: fleet } = st.status;
    const { hosts, heartbeats } = backups;
    const grouped = backupAlerts(alerts);
    const { task, reporter } = grouped;
    const absent = missing(backups, reporter);
    const blind = unread(backups, task).sort();
    const rows = [...hosts].sort((a, b) => a.host.localeCompare(b.host));
    const byId = new Map(fleet.map((host) => [host.id, host]));
    replace(
      hero, title,
      stat(hosts.filter((b) => !hostBad(b, task)).length, hosts.length + blind.length, 'Hosts with a current vzdump'),
      stat(heartbeats.filter((b) => !beatBad(b, reporter)).length, heartbeats.length + absent.length, 'Reporters current'),
      h('div', { class: 'ops-alerts' }, issueLinks(backupIssues(backups, grouped))),
    );
    link.paint(body, () => replace(
      body,
      section(
        ['Proxmox hosts', h('small', {}, 'vzdump task history')],
        rows.length || blind.length
          ? h('div', { class: 'grid backups' },
              headings(['Host', 'Last success', 'Last failure', 'Recent tasks', 'Job coverage', '']),
              rows.map((b, i) => hostRow(b, task.get(b.host) ?? [], i, byId.get(b.host))),
              blind.map((host, i) => hostRow({ host }, task.get(host), rows.length + i)),
            )
          : empty('No Proxmox host reported vzdump tasks.'),
      ),
      section(
        ['Reporters', h('small', {}, 'restic and other jobs that send a heartbeat')],
        heartbeats.length || absent.length
          ? h('div', { class: 'grid beats', role: 'table' },
              headings(['Reporter', 'State', 'Metrics', 'Reported'], true),
              [...heartbeats].sort((a, b) => a.id.localeCompare(b.id)).map((b) => beatRow(b, reporter.get(b.id) ?? [])),
              absent.sort().map((id) => beatRow({ id, state: 'missing', metrics: [] }, reporter.get(id))),
            )
          : empty('No backup job reports in.'),
      ),
      h('p', { class: 'ops-note' }, 'Task history shows when vzdump last ran. It does not prove a restore works.'),
    ));
  }

  return { update, query: (q) => (link.query(q), update(ctx.state)) };
}

const age = (at) => ago(at).replace(/ \d+[mh] ago$/, ' ago');
const reason = (alerts) => alerts.map((a) => a.message).join(' · ');

function hostRow(b, alerts, index, host) {
  const f = b.lastFailure;
  const late = !b.failing && b.lastSuccess && alerts.length > 0;
  const state = b.failing ? 'down' : !b.lastSuccess ? 'unknown' : late || b.outsideNativeJobs?.length ? 'degraded' : 'up';
  const label = b.failing ? 'Newest vzdump failed' : reason(alerts) || (b.lastSuccess ? 'Last vzdump succeeded' : 'No successful vzdump seen');
  const lastOK = !b.tasks ? 'unknown' : b.lastSuccess ? age(b.lastSuccess) : 'none seen';
  const lastFail = !b.tasks ? 'unknown' : !f ? 'none seen' : f.at ? age(f.at) : 'time unknown';
  const detail = f && [f.vmid !== null && `guest ${f.vmid}`, f.status].filter(Boolean).join(', ');
  return h(
    'a',
    { class: ['row', b.stale && 'dim-data'], href: `#/fleet?host=${encodeURIComponent(b.host)}`, 'data-target': `host:${b.host}` },
    h('span', { class: 'backup-id', style: { '--c': `var(--series-${index % 6 + 1})` } }, machine(index % 3),
      h('span', {}, h('b', { title: b.host }, displayName(b.host), dot(state, reason(alerts) || label)),
        h('small', { class: late && 'warn' }, label, b.stale ? h('span', { class: 'warn' }, ' · stale') : null))),
    h('span', { class: !b.tasks ? 'warn' : !b.lastSuccess ? 'crit' : (late || b.failing) && 'warn', 'data-label': 'Last success', title: stamp(b.lastSuccess) },
      lastOK),
    h('span', { 'data-label': 'Last failure', title: f ? `${stamp(f.at)} · ${detail}` : '' },
      h('span', { class: b.failing ? 'crit' : 'muted' }, lastFail),
      f && (b.failing || f.vmid !== null) ? h('small', {}, detail) : null),
    taskCell(b.tasks),
    coverageCell(b.outsideNativeJobs, host?.guests.filter((g) => !g.template).length),
    h('span', { class: 'muted' }, icon('Open', 16)),
  );
}

function taskCell(tasks) {
  const groups = tasks?.seen == null ? [] : [
    [tasks.ok, 'ok'], [tasks.warnings, tasks.warnings === 1 ? 'warning' : 'warnings', 'warn'],
    [tasks.failed, 'failed', 'crit'], [tasks.running, 'running', 'running'],
  ];
  return h('span', { class: 'task-cell', 'data-label': 'Recent tasks' },
    tasks?.seen ? h('span', { class: 'task-bars', 'aria-hidden': 'true' },
      groups.map(([n, , tone]) => Array.from({ length: Math.min(n, 50) }, () => h('i', { class: tone })))) : null,
    h('small', {}, groups.length ? groups.filter(([n], i) => !i || n !== 0).map(([n, label]) => `${count(n)} ${label}`).join(', ') : '—'),
  );
}

function coverageCell(outside, guests) {
  const cell = (text, title, tone = 'muted') => h('span', { class: tone, 'data-label': 'Job coverage', title }, text);
  if (outside == null) return cell('unknown', 'Job coverage unavailable');
  if (outside.length) return cell(outsideText(outside.length), `Outside every native Proxmox backup job: ${outside.join(', ')}`, 'warn');
  const text = guests === 1 ? '1 guest in a job' : guests ? `All ${guests} guests in a job` : 'All guests listed';
  return cell(text, 'Every guest is listed in a native Proxmox job (disabled jobs count). Backups made outside Proxmox jobs are not seen.');
}

function beatRow(b, alerts) {
  const ok = b.state === 'ok' && !alerts.length;
  return h('div', { class: 'row', role: 'row', 'data-target': `reporter:${b.id}` },
    h('span', { class: 'reporter-id', role: 'rowheader' }, dot(ok ? 'up' : 'down', reason(alerts) || b.state),
      h('span', {}, b.id, alerts.length ? h('small', { class: alerts.some((a) => a.level === 'critical') ? 'crit' : 'warn' }, reason(alerts)) : null)),
    h('span', { role: 'cell', class: b.state !== 'ok' && 'crit', 'data-label': 'State' }, b.state),
    h('span', { class: 'reporter-metrics', role: 'cell' }, b.metrics.length ? b.metrics.map(([k, v]) => h('span', {}, k, h('b', {}, v))) : '—'),
    h('span', { role: 'cell', class: ok ? 'muted' : 'crit', 'data-label': 'Reported', title: stamp(b.at) }, b.state === 'missing' ? 'never' : age(b.at)),
  );
}
