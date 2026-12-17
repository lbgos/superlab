import { h, replace, empty, bytes, stamp, ago } from '../dom.js';
import { section, facts, count } from './common.js';
import { icon } from '../visuals.js';

export function mount(root, ctx) {
  let policy; // undefined: loading, null: not configured
  let quarantine = null;
  let result = null;
  let busy = false;
  let confirmed = false;
  let shownHash = null;

  const msg = h('p', { class: 'form-msg', role: 'status' });
  const scope = h('div', { class: 'ops-live' });
  const title = h('div', {}, h('h1', {}, 'Maintenance'), scope);
  const hero = h('header', { class: 'ops-hero' }, title);
  const policyEl = h('div', { class: 'maintenance-actions' });
  const planEl = h('div');
  const resultEl = h('div');
  const quarantineEl = h('div');
  root.append(h('div', { class: 'ops-view dv-maintenance' }, hero, msg, policyEl, planEl, resultEl, quarantineEl));

  const say = (text, bad = false) => {
    msg.textContent = text;
    msg.className = bad ? 'form-msg crit' : 'form-msg';
  };

  async function load() {
    try {
      policy = await ctx.api.maintenancePolicy();
      if (policy) quarantine = await ctx.api.quarantine();
    } catch (err) {
      say(err.kind === 'offline' ? 'Server unreachable.' : err.message, true);
    }
    paint();
  }

  async function run(label, fn) {
    busy = true;
    paint();
    say(label);
    try {
      await fn();
      if (msg.textContent === label) say('');
    } catch (err) {
      say(err.kind === 'offline' ? 'Server unreachable.' : err.message, true);
    } finally {
      busy = false;
      paint();
    }
  }

  const preview = (kind) =>
    run(`Building ${kind} plan…`, async () => {
      result = null;
      ctx.setState({ plan: await ctx.api.planMaintenance(kind) });
    });

  async function apply(plan) {
    busy = true;
    paint();
    say(`Applying ${plan.kind} plan ${plan.hash.slice(0, 12)}…`);
    // The server consumes a plan on the first apply attempt past the token check, whatever the outcome.
    let consumed = true;
    try {
      result = await ctx.api.applyMaintenance(plan.hash);
      say('');
      if (plan.kind === 'cleanup') quarantine = await ctx.api.quarantine();
    } catch (err) {
      consumed = err.kind !== 'reauth';
      say(consumed ? `${err.kind === 'offline' ? 'Server unreachable' : err.message}. This plan can no longer be applied; preview again.` : err.message, true);
    } finally {
      busy = false;
      if (consumed) ctx.setState({ plan: null });
      paint();
    }
  }

  const restore = (e) => {
    if (!window.confirm(`Restore ${e.path} (${bytes(e.size)}) into ${e.root}?`)) return;
    run(`Restoring ${e.path}…`, async () => {
      await ctx.api.restoreQuarantined(e.id);
      quarantine = await ctx.api.quarantine();
      say(`Restored ${e.path}.`);
    });
  };

  function paint() {
    const st = ctx.state;
    scope.textContent = st.plan ? 'This host · 1 plan' : 'This host · 0 plans';
    if (policy === undefined) return replace(policyEl, msg.textContent ? null : empty('Loading…'));
    if (policy === null) return replace(policyEl, empty('Maintenance is not configured on this server.'));
    const plan = st.plan;
    const held = quarantine?.filter((e) => e.state === 'quarantined');
    const [size, unit] = bytes(held?.reduce((n, e) => n + (e.size ?? NaN), 0)).split(' ');
    const packages = plan?.kind === 'update' ? plan.actions.length : null;
    replace(hero, title,
      h('div', { class: 'ops-sum' }, h('span', { class: 'ops-num' }, size, unit && h('small', {}, unit)),
        held ? `In quarantine, ${entryCount(held)}` : 'In quarantine'),
      h('div', { class: 'ops-sum' }, h('span', { class: 'ops-num' }, count(packages)),
        packages === null ? 'Package upgrades' : 'Package upgrades in plan'),
      h('div', { class: 'ops-alerts' }, h('p', {}, icon('Shield', 17), 'Plans require admin confirmation'),
        h('small', { class: 'muted' }, `Host role · ${policy.role}`, policy.cleanup.auto ? ' · auto-clean on' : '')),
    );
    replace(policyEl,
      action('cleanup', 'Cache cleanup', 'Moves stale cache files to quarantine. Restore them before purge.'),
      action('update', 'Package update', 'Lists the upgrades apt would install. Nothing installs until you confirm.'),
    );
    if (plan?.hash !== shownHash) {
      shownHash = plan?.hash ?? null;
      confirmed = false;
    }
    replace(planEl, plan ? planView(plan) : null);
    replace(resultEl, result ? resultView(result) : null);
    replace(quarantineEl, held ? quarantineView(held) : null);
  }

  function action(kind, label, description) {
    const { allowed, reason } = policy[kind];
    return h('div', {}, h('h3', {}, label), h('p', {}, reason || description),
      h('button', { disabled: busy || !allowed, title: reason || description, onclick: () => preview(kind) }, `Preview ${kind}`));
  }

  function planView(plan) {
    const check = h('input', { type: 'checkbox', checked: confirmed, disabled: busy, onchange: (e) => ((confirmed = e.target.checked), (applyBtn.disabled = !confirmed || busy)) });
    const applyBtn = h('button', { class: 'primary danger', disabled: !confirmed || busy, onclick: () => apply(plan) }, plan.kind === 'cleanup' ? 'Move to quarantine' : 'Install updates');
    const discard = h('button', { class: 'link', disabled: busy, onclick: () => ctx.setState({ plan: null }) }, 'Discard');
    const size = plan.kind === 'cleanup' ? plan.files : plan.actions.length;
    return section(
      plan.kind === 'cleanup' ? 'Cleanup plan' : 'Update plan',
      h(
        'dl',
        { class: 'facts plan-facts' },
        h('div', {}, h('dt', {}, 'Hash'), h('dd', { class: 'mono' }, plan.hash)),
        plan.kind === 'update' ? h('div', {}, h('dt', {}, 'Host'), h('dd', { class: 'mono' }, plan.host || '—')) : null,
        h('div', {}, h('dt', {}, plan.kind === 'cleanup' ? 'Files' : 'Packages'), h('dd', {}, count(size))),
        plan.kind === 'cleanup' ? h('div', {}, h('dt', {}, 'Size'), h('dd', {}, bytes(plan.totalBytes))) : null,
        h('div', {}, h('dt', {}, 'Expires'), h('dd', { title: stamp(plan.expires) }, plan.expires ? ago(plan.expires) : '—')),
      ),
      plan.kind === 'cleanup' ? cleanupBody(plan) : updateBody(plan),
      size
        ? h(
            'div',
            { class: 'confirm' },
            h('label', { class: 'check' }, check, h('span', {}, `${consent(plan)} in plan `, h('span', { class: 'mono' }, plan.hash.slice(0, 12)))),
            applyBtn,
            discard,
          )
        : h('div', { class: 'confirm' }, empty('Nothing to do.'), discard),
    );
  }

  function quarantineView(held) {
    const history = quarantine.length - held.length;
    return section(
      ['Quarantine', h('small', {}, entryCount(held))],
      held.length
        ? h(
            'div',
            { class: 'grid quarantine', role: 'table' },
            h('div', { class: 'row row-head', role: 'row' }, ['Path', 'Size', 'Moved', ''].map((t) => h('span', { role: 'columnheader' }, t))),
            [...held]
              .sort((a, b) => (b.movedAt?.getTime() ?? 0) - (a.movedAt?.getTime() ?? 0))
              .map((e) =>
                h(
                  'div',
                  { class: 'row', role: 'row' },
                  h('span', { class: 'name wrap-any' }, e.root.replace(/\/$/, ''), '/', e.path),
                  h('span', { class: 'num', 'data-label': 'Size' }, bytes(e.size)),
                  h('span', { class: 'num muted', 'data-label': 'Moved', title: stamp(e.movedAt) }, ago(e.movedAt)),
                  h('span', {}, h('button', { class: 'link', disabled: busy || !policy.cleanup.allowed, onclick: () => restore(e) }, 'Restore')),
                ),
              ),
          )
        : empty('Quarantine is empty.'),
      held.length || history ? h('p', { class: 'ops-note' }, 'Space returns when quarantine is purged.', history ? ` ${history} restored or purged.` : '') : null,
    );
  }

  let lastPlan = ctx.state.plan;
  paint();
  load();
  return {
    update(st) {
      if (st.plan === lastPlan) return;
      lastPlan = st.plan;
      paint();
    },
  };
}

const entryCount = (entries) => `${entries.length} ${entries.length === 1 ? 'entry' : 'entries'}`;
const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;

/** Checkbox text; a cleanup listing only a sample names both the sample and the full count. */
export function consent(plan) {
  if (plan.kind !== 'cleanup') return `I reviewed ${plural(plan.actions.length, 'package')}`;
  const shown = plan.sample.length;
  if (shown >= plan.files) return `I reviewed ${plural(plan.files, 'file')}`;
  return `I reviewed the ${shown} shown and agree to quarantine all ${plural(plan.files, 'file')}`;
}

function cleanupBody(plan) {
  const hidden = plan.files - plan.sample.length;
  return [
    h('p', { class: 'note-line muted' }, 'Files move to quarantine and stay restorable. Disk space is freed only when quarantine is purged.'),
    plan.sample.length ? h('ul', { class: 'paths mono' }, plan.sample.map((p) => h('li', { class: 'ellipsis', title: p }, p))) : null,
    hidden > 0 ? h('p', { class: 'note-line warn' }, `Showing ${plan.sample.length} of ${plan.files} files. The other ${hidden} are not listed but are part of this plan.`) : null,
  ];
}

function updateBody(plan) {
  if (!plan.actions.length) return null;
  return h(
    'div',
    { class: 'grid pkgs', role: 'table' },
    h('div', { class: 'row row-head', role: 'row' }, ['Package', 'Arch', 'From', 'To'].map((t) => h('span', { role: 'columnheader' }, t))),
    plan.actions.map((a) =>
      h(
        'div',
        { class: 'row', role: 'row' },
        h('span', { class: 'mono' }, a.name),
        h('span', { class: 'muted', 'data-label': 'Arch' }, a.arch),
        h('span', { class: 'mono muted ellipsis', 'data-label': 'From', title: a.from }, a.from),
        h('span', { class: 'mono ellipsis', 'data-label': 'To', title: a.to }, a.to),
      ),
    ),
  );
}

function resultView(r) {
  if (r.kind === 'cleanup') {
    return section(
      'Last cleanup',
      facts([
        ['Moved to quarantine', `${count(r.moved)} files · ${bytes(r.movedBytes)}`],
        ['Failed', h('span', { class: r.failed ? 'crit' : '' }, count(r.failed))],
        ['Plan', h('span', { class: 'mono' }, r.planId.slice(0, 12))],
      ]),
    );
  }
  const bad = r.packages.filter((p) => p.state === 'unexpected' || p.state === 'unknown');
  return section(
    'Last update',
    facts([
      ['Outcome', h('span', { class: r.outcome === 'complete' ? '' : 'crit' }, r.outcome)],
      ['Install', r.installOk ? 'ok' : h('span', { class: 'crit' }, 'failed')],
      ['Health problems', h('span', { class: r.healthProblems ? 'crit' : '' }, count(r.healthProblems))],
      ['Rollback point', h('span', { class: 'mono' }, r.rollbackPoint || '—')],
      ['Host', h('span', { class: 'mono' }, r.host || '—')],
      ['Packages', `${r.packages.filter((p) => p.state === 'updated').length} updated of ${r.packages.length}`],
    ]),
    bad.length
      ? h('ul', { class: 'errs' }, bad.map((p) => h('li', {}, h('span', { class: 'mono' }, p.name), ` ${p.state}${p.detail ? `: ${p.detail}` : ''}`)))
      : null,
  );
}
