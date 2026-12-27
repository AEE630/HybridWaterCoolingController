import { boardRequestOutcome, hasFreshBoardTelemetry } from '../board.js';
import { t } from '../i18n/index.js';
import { h, setAttr, setHidden, setText } from './dom.js';

const LOADS = ['pump_a', 'pump_b', 'fan'];
const APPLY_DELAY_MS = 200;
const KEY_STEPS = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1, PageDown: -10, PageUp: 10 };

function dutyField(key, onEdit) {
  const id = `board-target-${key}`;
  const name = t(`board.${key}`);
  const range = h('input', {
    id: `${id}-slider`, class: 'control-range',
    attrs: { type: 'range', min: 0, max: 100, step: 1, value: '0', 'aria-label': name },
  });
  const number = h('input', {
    id, class: 'control-input control-input--num board-target-number', data: { boardField: `target.${key}` },
    attrs: { type: 'number', min: 0, max: 100, step: 1, inputmode: 'numeric', value: '0', 'aria-label': name },
  });
  const el = h('div', { class: 'board-target-field' }, [
    h('div', { class: 'board-target-heading' }, [
      h('label', { class: 'control-field-label', attrs: { for: range.id }, text: name }),
      h('span', { class: 'board-target-value' }, [number, h('span', { class: 'board-target-unit', text: '%' })]),
    ]), range,
  ]);
  function read() {
    const raw = number.value.trim();
    const value = /^\d+$/.test(raw) ? Number(raw) : NaN;
    return Number.isInteger(value) && value >= 0 && value <= 100 ? value : null;
  }
  function set(value) {
    range.value = String(value);
    number.value = String(value);
    setAttr(range, 'aria-valuetext', `${name} ${value}%`);
  }
  function edit(value) {
    if (range.disabled) return;
    set(Math.min(100, Math.max(0, value)));
    onEdit();
  }
  range.addEventListener('input', () => edit(Number(range.value)));
  range.addEventListener('keydown', (event) => {
    if (range.disabled) return;
    const step = KEY_STEPS[event.key];
    const value = event.key === 'Home' ? 0 : event.key === 'End' ? 100 : step === undefined ? null : Number(range.value) + step;
    if (value === null) return;
    event.preventDefault();
    edit(value);
  });
  number.addEventListener('input', () => {
    if (number.disabled) return;
    const value = read();
    if (value !== null) {
      range.value = String(value);
      setAttr(range, 'aria-valuetext', `${name} ${value}%`);
    }
    onEdit();
  });
  return { el, range, number, read, set, disable(value) { range.disabled = value; number.disabled = value; } };
}

function outputSwitch(key, onEdit) {
  const input = h('input', {
    id: `board-switch-${key}`, class: 'pref-switch-input output-switch-input',
    attrs: { type: 'checkbox', role: 'switch' }, data: { boardField: `switch.${key}` },
  });
  const word = h('span', { class: 'board-switch-word' });
  function set(value) {
    input.checked = Boolean(value);
    setAttr(input, 'aria-checked', String(input.checked));
    setText(word, t(input.checked ? 'board.on' : 'board.off'));
  }
  input.addEventListener('change', () => {
    if (input.disabled) return;
    set(input.checked);
    onEdit();
  });
  const el = h('label', { class: 'output-switch', attrs: { for: input.id } }, [
    h('span', { text: t(`board.${key}`) }), word,
    h('span', { class: 'pref-control' }, [input,
      h('span', { class: 'pref-switch', attrs: { 'aria-hidden': 'true' } }, [h('span', { class: 'pref-switch-thumb' })]),
    ]),
  ]);
  set(false);
  return { el, input, set };
}

function manualIdentity(status) {
  const telemetry = status?.telemetry;
  if (status?.generation !== 'v2' || status.closing || !hasFreshBoardTelemetry(status) || !status.write_enabled ||
      telemetry.mode !== 2 || telemetry.output_state !== 1 || !(telemetry.grant_id > 0)) return null;
  return [status.device_id, status.protocol_session, status.intent_epoch ?? 0,
    telemetry.grant_id, telemetry.config_revision].join(':');
}

function sameTarget(a, b) {
  return a?.switches === b?.switches && a?.duty.every((value, index) => value === b?.duty[index]);
}

export function createManualTargets({ send, client } = {}) {
  let status = null;
  let identity = null;
  let epoch = 0;
  let editable = false;
  let transportBusy = false;
  let immediate = false;
  let touched = false;
  let timer = null;
  let editSeq = 0;
  let pending = null;
  let receiptTimer = null;
  const unsubscribe = client?.onIdle?.(drain);
  let active = null;
  const result = h('p', { class: 'control-note board-manual-apply-status', attrs: { role: 'status' } });
  const fields = LOADS.map((key) => dutyField(key, edited));
  const switches = LOADS.map((key) => outputSwitch(key, edited));
  const liveValues = LOADS.map(() => h('strong'));
  const actual = h('div', { class: 'board-target-grid' }, liveValues.map((value, index) =>
    h('div', { class: 'manual-actual' }, [
      h('span', { text: t('board.' + LOADS[index]) + ' · ' + t('board.applied') }), value,
    ])));
  const hint = h('p', { class: 'manual-mode-hint' });
  const apply = h('button', { class: 'button button--primary', attrs: { type: 'button' }, data: { boardAction: 'apply' },
    text: t('board.apply'), on: { click: () => { queueEdit(false); } } });
  const editor = h('div', { class: 'manual-editor' }, [
    h('div', { class: 'board-target-grid' }, fields.map((field) => field.el)),
    h('div', { class: 'board-target-switches control-switches' }, switches.map((item) => item.el)),
    h('div', { class: 'control-actions' }, [apply]),
  ]);
  const el = h('div', { class: 'board-manual-targets' }, [actual, hint, editor, result]);

  function showMode() {
    const key = !editable ? 'manual_readonly' : immediate ? 'manual_instant' : 'manual_explicit';
    setText(hint, t('board.' + key, { ms: APPLY_DELAY_MS }));
    setHidden(editor, !editable);
  }

  function target() {
    const duty = fields.map((field) => field.read());
    if (duty.includes(null)) return null;
    return { duty, switches: switches.reduce((mask, item, index) => mask | (item.input.checked ? 1 << index : 0), 0) };
  }
  function show(key, error) {
    setText(result, error || (key ? t(`board.${key}`) : ''));
    setHidden(result, !result.textContent);
  }
  function cancelTimer() {
    if (timer !== null) window.clearTimeout(timer);
    timer = null;
  }
  function updateApply() {
    apply.disabled = !editable || !target() || Boolean(active) || transportBusy;
  }
  function edited() {
    touched = true;
    updateApply();
    show('manual_draft');
    queueEdit(true);
  }
  function queueEdit(automatic) {
    cancelTimer();
    const value = target();
    editSeq += 1;
    pending = null;
    if (!value || (automatic && !immediate)) return;
    pending = { epoch, identity, target: value, seq: editSeq, automatic, receipt: null };
    if (automatic) {
      timer = window.setTimeout(() => { timer = null; drain(); }, APPLY_DELAY_MS);
    } else drain();
  }
  function settle(expired = false) {
    if (!active?.receipt || active.checking) return;
    const outcome = boardRequestOutcome(status, active.receipt);
    if (!expired && ['pending', 'unconfirmed'].includes(outcome.state)) return;
    window.clearTimeout(receiptTimer);
    receiptTimer = null;
    const submitted = active;
    active = null;
    updateApply();
    if (outcome.state === 'succeeded') {
      if (submitted.seq === editSeq && sameTarget(target(), submitted.target)) show('manual_confirmed');
    } else {
      // A missing acknowledgement is not proof that the write was refused.
      cancelTimer();
      pending = null;
      show('', outcome.error || t('board.request_unconfirmed'));
    }
  }
  async function drain() {
    if (!pending || timer !== null || active || transportBusy || client?.busy?.() ||
        !editable || !identity || manualIdentity(status) !== pending.identity) return;
    const operation = pending;
    pending = null;
    active = operation;
    updateApply();
    show('sending');
    const response = await send('set_targets', operation.target, {
      isCurrent: () => operation.epoch === epoch && manualIdentity(status) === operation.identity,
    });
    if (active !== operation) return;
    if (!response?.ok || !response.value) {
      active = null;
      updateApply();
      if (response?.busy || response?.error === 'board_request_in_progress') {
        // Definitely not queued. Never put an older edit back over its successor.
        if (editSeq === operation.seq && !operation.retryCancelled && (!operation.automatic || immediate)) {
          pending = operation;
        } else if (editSeq === operation.seq) show('manual_draft');
        if (pending && timer === null) {
          show('manual_draft');
          timer = window.setTimeout(() => { timer = null; drain(); }, APPLY_DELAY_MS);
        }
        return;
      }
      cancelTimer();
      pending = null;
      show('', response?.error || t('board.request_unconfirmed'));
      return;
    }
    operation.receipt = response.value;
    if (operation.seq === editSeq) show('manual_sent');
    receiptTimer = window.setTimeout(async () => {
      // Old polls can contain the ACK but predate a panel takeover. Keep the
      // in-flight edit until the fresh read has also checked the grant.
      operation.checking = true;
      if (client?.refreshAfterPending) await client.refreshAfterPending();
      else await client?.refresh?.();
      operation.checking = false;
      if (active === operation) settle(true);
      drain();
    }, 1100);
    settle();
    drain();
  }
  function reset() {
    epoch += 1;
    window.clearTimeout(receiptTimer);
    receiptTimer = null;
    cancelTimer();
    pending = null;
    active = null;
    touched = false;
    show('');
    fields.forEach((field) => field.set(0));
    switches.forEach((item) => item.set(false));
  }
  function update(next, canEdit, busy = false) {
    const nextIdentity = manualIdentity(next);
    if (identity !== nextIdentity) {
      reset();
      identity = nextIdentity;
    }
    status = next;
    editable = Boolean(canEdit && identity);
    transportBusy = busy;
    showMode();
    const live = hasFreshBoardTelemetry(next);
    liveValues.forEach((value, index) => {
      const telemetry = next?.telemetry;
      const duty = telemetry?.applied_duty?.[index];
      const mask = 1 << index;
      const rpm = (telemetry?.rpm_valid & mask) ? telemetry.rpm[index] + ' rpm' : '—';
      const drive = t((telemetry?.switch_drives & mask) ? 'board.on' : 'board.off');
      setText(value, live && Number.isFinite(duty) ? [duty + '%', drive, rpm].join(' · ') : '—');
    });
    if (!touched && editable) {
      const duty = next.requested_duty || next.telemetry.applied_duty;
      const mask = next.requested_switches ?? next.telemetry.switch_drives;
      fields.forEach((field, index) => field.set(duty[index]));
      switches.forEach((item, index) => item.set(mask & (1 << index)));
    }
    fields.forEach((field) => field.disable(!editable));
    switches.forEach((item) => { item.input.disabled = !editable; });
    settle();
    updateApply();
    if (timer === null) drain();
  }
  function updatePrefs(prefs) {
    const enabled = prefs?.immediateApply === true;
    if (immediate && !enabled) {
      // Invalidate automatic submissions still awaiting an enqueue decision.
      // Explicit Apply and receipts for already submitted writes remain valid.
      if (active?.automatic) active.retryCancelled = true;
      if (pending?.automatic) {
        cancelTimer();
        pending = null;
      }
    }
    immediate = enabled;
    showMode();
  }
  update(null, false);
  return { el, update, reset, updatePrefs, apply, fields, switches, destroy() { unsubscribe?.(); reset(); } };
}
