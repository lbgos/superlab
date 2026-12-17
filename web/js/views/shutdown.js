import { h, replace } from '../dom.js';
import { drawer, icon, kindLabel } from '../visuals.js';

// Keep the same freshness limit as Workloads. The service checks authority and
// live identity again. Never infer a power target from a monitored-host alias.
export function shutdownProblem(state, host, guest, plan, expected = 'running') {
  if (!state.online || state.error || !state.updatedAt || Date.now() - state.updatedAt > 45_000) return 'Fleet unavailable';
  const matches = state.status?.hosts.filter((x) => x.id === host?.id);
  if (matches?.length !== 1 || !host?.id) return 'Host unavailable';
  const [current] = matches;
  if (host.kind !== current.kind || host.transport !== current.transport) return 'Host changed';
  if (host.state !== 'up' || current.state !== 'up' || current.stale) return 'Host status unavailable';
  if (current.errors.some((e) => ['pve_resources', 'pve_node'].includes(e.section))) return 'Guest inventory unavailable';
  if (!['proxmox', 'linux'].includes(current.kind) || current.transport !== 'ssh') return 'Unsupported host';
  if (!guest) {
    // Still let the service explain a blocked host. A later Fleet poll can
    // invalidate an otherwise clear review if a guest starts meanwhile.
    if (plan && !plan.blockers.length && current.guests.some((g) => !g.template && (g.stale || g.status !== 'stopped'))) return 'Guest shutdown unconfirmed';
    return '';
  }
  if (current.kind !== 'proxmox' || !['ct', 'vm'].includes(guest.kind) || !Number.isSafeInteger(guest.vmid) || guest.vmid <= 0 || guest.host !== host.id || !guest.id) return 'Unsupported guest';
  const guests = current.guests.filter((g) => g.vmid === guest.vmid);
  const [g] = guests;
  if (guests.length !== 1 || g.id !== guest.id || g.kind !== guest.kind || g.name !== guest.name) return 'Guest changed';
  if (g.stale || guest.stale) return 'Guest status unavailable';
  if (g.template || guest.template) return 'Template';
  if (g.status !== expected || guest.status !== expected) return 'Guest state changed';
  return '';
}

// Match the configured target independently of its label in Fleet.
export function powerTarget(data, host, guest) {
  const id = guest ? guest.id : host.id;
  const matches = data?.targets?.filter((t) => t.id === id);
  if (matches?.length !== 1) return null;
  const [t] = matches;
  if (t.host !== host.id || !t.name || !t.command) return null;
  if (!guest) return t.kind === 'machine' && t.vmid === null ? t : null;
  const kind = guest.kind === 'ct' ? 'container' : guest.kind === 'vm' ? 'vm' : null;
  return t.id === `${host.id}/${guest.vmid}` && t.kind === kind && t.vmid === guest.vmid && t.name === guest.name ? t : null;
}

// Keep the submission lock across drawer and route changes.
let submitting = false;

function interruptedUntil(data, target) {
  const conflicts = (op) => op.target === target.id || (op.target.split('/')[0] === target.host &&
    (op.kind === 'machine' || target.kind === 'machine'));
  return Math.max(0, ...(data?.interrupted ?? []).filter(conflicts).map((op) => op.deadline_us / 1000));
}

const clock = (ms) => new Date(ms).toLocaleTimeString();

export function shutdownControl(ctx, host, guest) {
  if (guest) return guestPower(ctx, host, guest);
  let review;
  let target;
  let unavailable = 'Checking…';
  const problem = (plan) => shutdownProblem(ctx.state, host, guest, plan) || (submitting ? 'Shutdown in progress' : unavailable);
  const el = h('span', { class: 'muted' });
  const button = h('button', { type: 'button', class: 'link-btn', onclick: () => {
    if (button.closest('dialog')?.open && !problem()) review = reviewShutdown(ctx, host, guest, target, problem);
  } }, 'Check shutdown', icon('Arrow', 15));
  function update() {
    if (review) return review();
    const reason = problem();
    if (reason ? el.textContent !== reason : !el.contains(button)) replace(el, reason || button);
  }
  update();
  ctx.api.powerTargets().then((data) => {
    if (!el.closest('dialog')?.open) return;
    target = powerTarget(data, host, guest);
    const protectedIds = guest ? data?.protected?.guests : data?.protected?.hosts;
    if (protectedIds?.includes(guest ? guest.id : host.id)) unavailable = 'Protected';
    else if (!target) unavailable = 'Shutdown not configured';
    else {
      const until = interruptedUntil(data, target);
      unavailable = until > Date.now() ? `Interrupted · blocked until ${clock(until)}` : data.busy === false ? '' : 'Shutdown in progress';
      if (until > Date.now()) setTimeout(() => {
        unavailable = '';
        update();
      }, until - Date.now() + 1);
    }
    update();
  }).catch(() => {
    unavailable = 'Shutdown unavailable';
    update();
  });
  return { el, update };
}

function reviewShutdown(ctx, host, guest, target, problem) {
  const kind = guest ? `${guest.kind.toUpperCase()} ${guest.vmid}` : 'host';
  const label = guest ? `${kind} · ${guest.name}` : host.id;
  const scope = guest ? `On ${host.id} · ${kindLabel(host.kind)}` : `Whole host · ${kindLabel(host.kind)}`;
  const impact = h('div');
  const message = h('p', { class: 'muted', role: 'status' }, 'Checking shutdown impact…');
  const actions = h('div', { class: 'form-actions' });
  const controls = h('div', { class: 'shutdown-controls' });
  const cancel = h('button', { type: 'button', onclick: () => dialog.close() }, 'Cancel');
  const dialog = drawer('Check shutdown', ['Fleet', 'Graceful shutdown'], h('div', { class: 'shutdown' },
    h('header', {}, h('h2', {}, label), h('p', {}, scope)),
    impact, message, controls, actions,
  ));
  actions.append(cancel);
  const abort = new AbortController();
  let plan;
  let done = false;
  let expiry;
  let poll;
  const token = h('input', { type: 'password', autocomplete: 'current-password', required: true, placeholder: 'Admin token', 'aria-label': 'Admin token' });
  dialog.addEventListener('close', () => {
    clearTimeout(expiry);
    clearTimeout(poll);
    token.value = '';
    abort.abort();
  });

  function finish(text, tone = 'warn') {
    done = true;
    clearTimeout(expiry);
    token.value = '';
    message.className = tone;
    message.textContent = text;
    replace(controls);
    cancel.textContent = 'Done';
    replace(actions, cancel);
  }

  // A poll, a route change or expiry can retire the review at any step.
  // Check synchronously again on each click and after every await.
  function current() {
    if (done || !dialog.open) return false;
    const reason = problem(plan) || (plan && !plan.blockers.length && plan.expires <= Date.now() && 'Preview expired');
    if (!reason) return true;
    finish(reason);
    return false;
  }

  async function preview() {
    try {
      plan = await ctx.api.previewShutdown(target, { signal: abort.signal });
    } catch (err) {
      if (current()) finish(`Preview unavailable · ${err.message}`);
      return;
    }
    if (!current()) return;
    const row = (name, value) => h('div', { class: 'shutdown-row' }, h('span', {}, name), h('span', { class: 'muted' }, value));
    replace(impact,
      plan.hostname ? row('Hostname', plan.hostname) : null,
      plan.sessions !== null ? row('Login sessions', plan.sessions) : null,
      guest && !plan.blockers.length ? row('Affected guest', `${target.id} · ${plan.guests[0].status}`) :
        plan.guests.length ? [h('h3', {}, 'Guests on host'), plan.guests.map((g) =>
          row(`${g.kind === 'container' ? 'CT' : 'VM'} ${g.vmid} · ${g.name ?? 'Unnamed'}`, g.status))] : null,
      plan.jobs.length ? [h('h3', {}, 'Active jobs'), plan.jobs.map((j) => row(`${j.source} · ${j.kind} ${j.subject}`, j.blocking ? 'Blocking' : 'Active'))] : null,
      h('code', { class: 'shutdown-command mono' }, target.command),
      plan.warnings.map((warning) => h('p', { class: 'warn' }, warning)),
    );
    if (plan.blockers.length) {
      impact.append(h('h3', { class: 'warn' }, 'Shutdown blocked'));
      finish(plan.blockers.join('\n'));
      return;
    }
    expiry = setTimeout(current, plan.expires - Date.now());
    verifyToken();
  }

  function verifyToken() {
    message.className = 'muted';
    message.textContent = 'Verification required';
    token.disabled = false;
    const verify = h('button', { type: 'submit', class: 'primary' }, 'Verify token');
    const form = h('form', { onsubmit: async (event) => {
      event.preventDefault();
      if (!current() || verify.disabled || !token.value.trim()) return;
      verify.disabled = token.disabled = true;
      try {
        const proof = ctx.api.reauth(token.value.trim());
        token.value = '';
        await proof;
      } catch (err) {
        if (!current()) return;
        message.className = 'crit';
        message.textContent = err.status === 403 ? 'Token rejected' : 'Verification unavailable';
        verify.disabled = token.disabled = false;
        token.focus();
        return;
      }
      if (current()) confirm();
    } }, token, h('div', { class: 'form-actions' }, verify, cancel));
    replace(controls, form);
    replace(actions);
  }

  function confirm() {
    message.className = 'ok';
    message.textContent = `Verified · deadline ${plan.expires.toLocaleTimeString()}`;
    const input = h('input', { type: 'text', autocomplete: 'off', autocapitalize: 'none', spellcheck: 'false', 'aria-label': 'Shutdown confirmation' });
    const submit = h('button', { type: 'button', class: 'danger', disabled: true, onclick: () => {
      if (!current() || submit.disabled || input.value !== plan.confirmation) return;
      submit.disabled = true;
      execute(input.value);
    } }, `Shut down ${kind}`);
    input.addEventListener('input', () => { submit.disabled = input.value !== plan.confirmation; });
    replace(controls, h('label', {}, 'Confirmation · ', h('strong', { class: 'mono' }, plan.confirmation), input));
    replace(actions, submit, cancel);
    input.focus();
  }

  async function execute(typed) {
    submitting = true;
    finish('Submitting shutdown…', 'muted');
    cancel.textContent = 'Dismiss';
    try {
      showOperation(await ctx.api.executeShutdown(plan, typed));
    } catch (err) {
      if (!dialog.open) return;
      if (err.kind === 'reauth') {
        // Only this exact 403 is guaranteed to leave the preview unused.
        submitting = done = false;
        if (!current()) return;
        expiry = setTimeout(current, plan.expires - Date.now());
        cancel.textContent = 'Cancel';
        verifyToken();
        message.textContent = 'Verification expired';
      } else if ([400, 403, 404, 409].includes(err.status)) {
        finish(`Refused · ${err.message}`);
      } else {
        finish('Outcome unknown');
        // A lost POST has no operation ID. Show history separately, never
        // attribute another operator's request to this one.
        try {
          const recent = await ctx.api.recentPowerOperations(target, { signal: abort.signal });
          if (dialog.open && recent.length) replace(controls, h('h3', {}, 'Recent operations on this target'),
            recent.map((op) => h('p', {}, `#${op.id} · ${op.state} · ${op.started?.toLocaleString() ?? 'Time unknown'}`)));
        } catch {
          // The submission remains unconfirmed even if history is unavailable.
        }
      }
    } finally {
      submitting = false;
    }
  }

  function showOperation(op) {
    if (!dialog.open) return;
    const outcomes = {
      running: op.deadline_us ? `Shutdown in progress · deadline ${clock(op.deadline_us / 1000)}` : 'Shutdown in progress',
      accepted: 'Accepted',
      failed: 'Failed',
      unknown: 'Outcome unknown',
    };
    finish([`#${op.id} · ${outcomes[op.state]}`, op.detail].filter(Boolean).join('\n'), op.state === 'accepted' ? 'ok' : op.state === 'running' ? 'muted' : 'warn');
    if (op.state !== 'running') return;
    cancel.textContent = 'Dismiss';
    poll = setTimeout(async () => {
      try {
        showOperation(await ctx.api.powerOperation(target, op.id, { signal: abort.signal }));
      } catch {
        if (dialog.open) finish(`Operation #${op.id} · Unknown`);
      }
    }, 3000);
  }

  preview();
  return current;
}

const progress = { waiting: 'Waiting', start: 'Starting', shutdown: 'Stopping', restart: 'Restarting', force_stop: 'Stopping' };
const labels = { start: 'Start', shutdown: 'Shut down', restart: 'Restart', force_stop: 'Force stop' };

// Remember the identity seen on the last real mouse movement. Layout changes can
// dispatch enter/leave events without the pointer moving. Keyboard clicks have detail 0.
let hover;
function gesture(target, action, activate) {
  const identity = JSON.stringify([target.id, target.kind, target.name, action]);
  let down = false;
  return {
    onpointermove: (e) => { if (e.pointerType === 'mouse') hover = identity; },
    onpointerdown: (e) => { down = e.pointerType !== 'mouse' || hover === identity; },
    onpointercancel: () => { down = false; },
    onclick: (e) => {
      const valid = !e.detail || down;
      down = false;
      if (valid) return activate();
    },
  };
}

// Each row owns its own gesture and operation ID. Never replay a lost write.
export function guestPower(ctx, host, guest, targets = ctx.api.powerTargets()) {
  const status = h('span', { role: 'status' });
  const el = h('span', { class: 'guest-power' });
  let target, pending, result, failure, refusal, armed, timer, proof, rendered, deadline, hold;
  const live = () => ctx.state.status?.guests.find((g) => g.id === guest.id);
  const collected = () => ctx.state.status?.hosts.find((h) => h.id === guest.host)?.collectedUs ?? 0;
  const observed = () => result && result.finishedUs > collected() ? result.status : live()?.status;
  function problem() {
    const g = live();
    return !g ? 'Guest unavailable' : shutdownProblem(ctx.state, host, { ...guest, status: g.status }, null, g.status);
  }

  function update() {
    const issue = problem();
    const state = observed();
    status.className = issue ? 'warn' : state === 'running' && !pending ? 'ok' : 'muted';
    status.textContent = pending ? progress[pending] + '…' : issue ? 'Stale' : state === 'running' ? 'Running' : state === 'stopped' ? 'Stopped' : state === 'missing' ? 'Missing' : 'Unknown';
    if (!issue && refusal) {
      if (state !== refusal.state || (refusal.locked && collected() > refusal.at && live()?.locked === false)) {
        refusal = null;
        failure = '';
      }
    } else if (target && !refusal && result && collected() >= result.finishedUs && ['running', 'stopped', 'missing'].includes(state)) failure = '';
    const actions = state === 'running' ? ['shutdown', 'restart', 'force_stop'] : state === 'stopped' ? ['start'] : [];
    const restarted = !issue && !pending && !failure && result?.action === 'restart' && result.state === 'accepted' &&
      result.status === 'running' && result.detail === 'Restarted' && result.finishedUs > collected();
    const blocked = hold > Date.now();
    const key = [state, issue, pending, target?.id, failure, deadline, restarted, blocked, armed > Date.now()].join('|');
    if (rendered === key) return;
    rendered = key;
    const buttons = pending || blocked || issue || !target ? [] : actions.map((action) => h('button', {
      type: 'button', class: ['link-btn', action === 'force_stop' && 'crit'],
      ...gesture(target, action, () => press(action)),
    }, action === 'force_stop' && armed > Date.now() ? 'Press again' : labels[action]));
    const reason = blocked ? `Interrupted · blocked until ${clock(hold)}` : failure;
    replace(el, reason && h('span', { class: 'warn', role: 'alert' }, reason),
      !blocked && restarted && h('span', { class: 'ok' }, 'Restarted'),
      pending && deadline ? h('span', { class: 'muted' }, `Deadline ${clock(deadline)}`) : null, buttons, proof?.form);
  }

  function verify() {
    const input = h('input', { type: 'password', autocomplete: 'current-password', placeholder: 'Admin token', 'aria-label': 'Admin token', required: true });
    const error = h('span', { class: 'warn' });
    const events = new AbortController();
    function dismiss() {
      events.abort();
      input.value = '';
      form.remove();
      if (proof?.form === form) proof = null;
    }
    const form = h('form', { onsubmit: async (e) => {
      e.preventDefault();
      if (input.disabled) return;
      input.disabled = true;
      try {
        const check = ctx.api.reauth(input.value.trim());
        input.value = '';
        await check;
        dismiss();
      } catch {
        input.disabled = false;
        error.textContent = 'Verification failed';
      }
    } }, input, h('button', { type: 'submit' }, 'Verify'), error);
    proof = { form, dismiss };
    const options = { capture: true, signal: events.signal };
    document.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      dismiss();
    }, options);
    const outside = (e) => { if (!form.contains(e.target)) dismiss(); };
    document.addEventListener('pointerdown', outside, options);
    document.addEventListener('click', outside, options);
    pending = null;
    update();
    input.focus();
  }

  function unknown() {
    // Keep the old sample hidden until a subsequent host poll, even on POST loss.
    result = { status: null, finishedUs: collected() + 1 };
    failure = 'Outcome unknown';
  }

  async function follow(action, op) {
    pending = action;
    deadline = op.deadline_us ? op.deadline_us / 1000 : null;
    update();
    while (op.action === action && op.state === 'running') {
      await new Promise((resolve) => setTimeout(resolve, 1000));
      if (!el.isConnected) return;
      op = await ctx.api.powerOperation(target, op.id);
    }
    if (op.action !== action || !op.finished) throw Error('Unconfirmed result');
    result = op;
    if (op.interrupted) hold = op.deadline_us / 1000;
    if (op.state !== 'accepted') failure = op.detail;
  }

  function finish() {
    pending = null;
    deadline = null;
    update();
    ctx.poll();
  }

  async function press(action) {
    const expected = action === 'start' ? 'stopped' : 'running';
    if (pending || hold > Date.now() || submitting || !target || problem() || observed() !== expected || !el.isConnected) return;
    refusal = null;
    failure = '';
    if (action === 'force_stop' && !(armed > Date.now())) {
      armed = Date.now() + 2000;
      clearTimeout(timer);
      timer = setTimeout(update, 2000);
      return update();
    }
    proof?.dismiss();
    armed = 0;
    pending = 'waiting';
    update();
    let phase = 'preview', plan;
    try {
      plan = await ctx.api.previewGuest(target, action);
      if (plan.blockers.length) throw Error(plan.blockers[0]);
      if (!el.isConnected || problem() || observed() !== expected || plan.expires <= Date.now()) throw Error('Preview expired');
      phase = 'execute';
      const op = await ctx.api.executeShutdown(plan, target.id);
      phase = 'poll';
      await follow(action, op);
    } catch (err) {
      if (err.kind === 'reauth') verify();
      else if (phase === 'preview' || (phase === 'execute' && [400, 403, 404, 409, 429].includes(err.status))) {
        // No command was accepted. A fresh sample of the same state does not resolve a refusal.
        if (err.message === 'Busy · another power operation') waitForSlot();
        else {
          failure = err.message;
          refusal = { state: expected, at: collected(), locked: plan?.blockerCode === 'locked' || failure.startsWith('Locked ·') };
        }
      } else unknown();
    } finally {
      finish();
    }
  }

  async function load(data) {
    if (!host || data?.protected?.guests?.includes(guest.id)) return;
    target = powerTarget(data, host, guest);
    if (!target) return;
    failure = '';
    refusal = null;
    hold = interruptedUntil(data, target);
    const lost = data.interrupted?.find((op) => op.target === target.id && op.kind === target.kind);
    if (lost) result = { status: null, finishedUs: lost.finished_us };
    const current = data.active?.find((op) => op.target === target.id && op.kind === target.kind);
    if (current?.state === 'running' && Number.isSafeInteger(current.id) && current.id > 0 && Object.hasOwn(labels, current.action)) {
      try { await follow(current.action, current); }
      catch { unknown(); }
      finally { finish(); }
      return;
    }
    if (data.guest_slots === 0 || (data.guest_slots == null && data.busy)) waitForSlot();
    update();
  }

  function waitForSlot() {
    target = null;
    failure = 'Power busy';
    setTimeout(() => {
      if (el.isConnected) ctx.api.powerTargets().then(load).catch(unavailable);
    }, 2000);
  }

  function unavailable() {
    failure = 'Power unavailable';
    update();
  }

  update();
  targets.then(load).catch(unavailable);
  const refresh = setInterval(() => {
    if (!el.isConnected) { proof?.dismiss(); clearInterval(refresh); }
    else update();
  }, 3000);
  return { status, el, update };
}
