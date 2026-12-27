/**
 * Control view (M2-3a): the usable control surface, replacing the M1 skeleton.
 *
 * Every write is an explicit operator action; nothing here auto-connects,
 * persists a port (D5), retries, or turns a refusal into a success. The backend
 * text is shown verbatim. The all-stop is the `apply` shape `0/0/0 + 0x00`
 * behind an 800 ms hold (pointer or F8) — a single click never sends.
 */
import { createCalibrationStore } from '../calibration.js';
import { boardRequestOutcome, canStopBoard, canUseLegacyBoard } from '../board.js';
import { hasKey, t } from '../i18n/index.js';
import { DASH, fixed, hexFlags, integer } from '../selectors/format.js';
import { createCard, createNotice, createTag, holdMeter } from './components.js';
import { createBoardConnection, createBoardControls, createBoardReadout } from './board-device.js';
import { createBoardConfirmation } from './board-confirm.js';
import { h, icon, scrollInWorkarea, setAttr, setHidden, setText, setTone } from './dom.js';
import { createSectionTabs } from './section-tabs.js';

const HOLD_MS = 800;
const DUTY_MIN = 0;
const DUTY_MAX = 100;
const HIGH_DUTY_PCT = 80;
const KEY_STEPS = Object.freeze({
  ArrowLeft: -1,
  ArrowDown: -1,
  ArrowRight: 1,
  ArrowUp: 1,
  PageDown: -10,
  PageUp: 10,
});

/**
 * The backend's start gate reads this same bound (`AUTO_INPUT_MAX_AGE_MS`). It is copied
 * here only to disable the button with a sentence before a doomed click; the engine still
 * judges every gate itself.
 */
const AUTO_INPUT_MAX_AGE_MS = 250;

/**
 * `link.error` is the one live auto channel: the engine writes its stop sentence there and
 * `heartbeat.reason=auto_aborted` when the re-send is held. These sets only choose a tone —
 * they never turn a sentence into a success, and an unknown word stays a warning.
 */
const AUTO_ABORT_WORDS = new Set([
  'stale',
  'sensor_invalid',
  'telemetry_missing',
  'service_gap',
  'switch_open',
  'pi_failure',
  'latched',
  'owner_failsafe',
  'owner_not_host',
  'write_failed',
]);
const AUTO_WARN_WORDS = new Set(['authority_lost']);
const AUTO_NORMAL_WORDS = new Set([
  'operator_stop',
  'manual_apply',
  'disarm',
  'disconnect',
  'session_boundary',
  'link_closed',
]);

function autoSentenceReason(text) {
  const match = /^host auto 已停止（([a-z_]+)）/.exec(text || '');
  return match ? match[1] : null;
}

/** `danger` for an abort, `warn` for an authority loss, `null` for an ordinary stop. */
function autoSentenceTone(text) {
  if (!text || !text.startsWith('host auto')) return null;
  if (text.includes('写出失败')) return 'danger';
  const reason = autoSentenceReason(text);
  if (reason === null) return 'warn';
  if (AUTO_ABORT_WORDS.has(reason)) return 'danger';
  if (AUTO_WARN_WORDS.has(reason)) return 'warn';
  if (AUTO_NORMAL_WORDS.has(reason)) return null;
  return 'warn';
}

function clampDuty(value) {
  const number = Number(value);
  if (!Number.isFinite(number)) return null;
  return Math.min(DUTY_MAX, Math.max(DUTY_MIN, Math.round(number)));
}

function actionButton(label, onClick, variant) {
  return h('button', {
    class: `button${variant ? ` button--${variant}` : ''}`,
    attrs: { type: 'button' },
    text: label,
    on: onClick ? { click: onClick } : undefined,
  });
}

/**
 * Explanatory prose follows display preferences, including safety instructions.
 * Command gates and confirmation state remain independent of prose visibility.
 */
function explainParagraph(className, text) {
  return h('p', { class: className, data: { explain: 'true' }, text });
}

/**
 * One duty channel: a range slider for the hands plus an editable numeric
 * readout with a fixed tabular slot and a visible `%`. The numeric input keeps
 * the historical id (`#control-duty-a`), so `readDuty`, the clear-latch reset
 * and the tests keep one source of truth.
 *
 * Dragging, arrow keys and typing only change this page: nothing here invokes
 * a command, and the explicit Apply remains the one writer. The value is
 * clamped 0..100 here; `readDuty` still refuses a typed out-of-range value so
 * the backend never receives a silently folded duty.
 */
function dutyField(id, labelText, initial, onEdit = () => {}) {
  const labelId = `${id}-label`;
  const sliderId = `${id}-slider`;
  const number = h('input', {
    id,
    class: 'control-input control-input--num control-duty-value',
    attrs: {
      type: 'number',
      min: String(DUTY_MIN),
      max: String(DUTY_MAX),
      step: '1',
      inputmode: 'numeric',
      value: String(initial),
      'aria-labelledby': labelId,
      'aria-describedby': 'control-duty-help',
    },
  });
  const slider = h('input', {
    id: sliderId,
    class: 'control-range',
    attrs: {
      type: 'range',
      min: String(DUTY_MIN),
      max: String(DUTY_MAX),
      step: '1',
      value: String(initial),
      'aria-labelledby': labelId,
      'aria-describedby': 'control-duty-help',
    },
  });
  const dirty = h('span', { class: 'control-duty-dirty', text: t('view.control.apply.dirty') });
  const high = h('span', {
    class: 'control-duty-high',
    text: t('view.control.apply.high'),
    attrs: { title: t('view.control.apply.highTitle') },
  });
  setHidden(dirty, true);
  const note = h('p', { class: 'control-duty-note' }, [dirty, high]);
  const el = h('div', { class: 'control-duty' }, [
    h('div', { class: 'control-duty-head' }, [
      h('label', { class: 'control-duty-label', id: labelId, attrs: { for: sliderId }, text: labelText }),
      h('span', { class: 'control-duty-readout' }, [
        number,
        h('span', { class: 'control-duty-unit', attrs: { 'aria-hidden': 'true' }, text: '%' }),
      ]),
    ]),
    slider,
    note,
  ]);

  let committed = clampDuty(initial) ?? DUTY_MIN;
  let lastDisabled = null;
  let lastReason = null;

  function setDirty(flag) {
    setHidden(dirty, !flag);
  }

  function render(value) {
    number.value = String(value);
    slider.value = String(value);
    setAttr(slider, 'aria-valuetext', t('view.control.apply.sliderValue', { channel: labelText, value }));
    setHidden(high, value <= HIGH_DUTY_PCT);
  }

  function set(value, options = {}) {
    const clamped = clampDuty(value);
    if (clamped === null) return false;
    render(clamped);
    if (options.mark !== false) setDirty(clamped !== committed);
    return true;
  }

  slider.addEventListener('input', () => { if (!slider.disabled) { set(Number(slider.value)); onEdit(); } });
  slider.addEventListener('change', () => {
    if (!slider.disabled && slider.value !== number.value) {
      set(Number(slider.value));
      onEdit();
    }
  });
  slider.addEventListener('keydown', (event) => {
    if (slider.disabled) return;
    const current = Number(slider.value);
    let next = null;
    if (Object.prototype.hasOwnProperty.call(KEY_STEPS, event.key)) {
      next = (Number.isFinite(current) ? current : DUTY_MIN) + KEY_STEPS[event.key];
    } else if (event.key === 'Home') {
      next = DUTY_MIN;
    } else if (event.key === 'End') {
      next = DUTY_MAX;
    }
    if (next === null) return;
    event.preventDefault();
    set(next);
    onEdit();
  });
  number.addEventListener('input', () => {
    if (number.disabled) return;
    onEdit();
    const raw = number.value.trim();
    // Mid-typing a partial or out-of-range value changes nothing; Apply still
    // refuses it rather than folding it to a legal duty.
    if (!/^\d+$/.test(raw)) return;
    const typed = Number(raw);
    if (!Number.isInteger(typed) || typed < DUTY_MIN || typed > DUTY_MAX) return;
    slider.value = String(typed);
    setAttr(slider, 'aria-valuetext', t('view.control.apply.sliderValue', { channel: labelText, value: typed }));
    setHidden(high, typed <= HIGH_DUTY_PCT);
    setDirty(typed !== committed);
  });
  number.addEventListener('change', () => {
    if (number.disabled) return;
    const raw = number.value.trim();
    const typed = raw === '' ? null : Number(raw);
    if (typed === null || !Number.isFinite(typed)) {
      const restored = clampDuty(slider.value) ?? DUTY_MIN;
      render(restored);
      setDirty(restored !== committed);
      onEdit();
      return;
    }
    // Focusing the takeover dialog commits the number field. Do not queue the
    // same value a second time when its input event already updated the slider.
    const changed = typed !== Number(slider.value);
    set(typed);
    if (changed) onEdit();
  });

  render(clampDuty(initial) ?? DUTY_MIN);
  setDirty(false);

  return {
    el,
    input: number,
    slider,
    set,
    commit() {
      committed = clampDuty(number.value) ?? committed;
      setDirty(false);
    },
    disable(disabled, reason) {
      if (disabled === lastDisabled && reason === lastReason) return;
      lastDisabled = disabled;
      lastReason = reason;
      slider.disabled = disabled;
      number.disabled = disabled;
      el.classList.toggle('control-duty--closed', disabled);
      for (const node of [slider, number]) {
        if (disabled && reason) setAttr(node, 'title', reason);
        else node.removeAttribute('title');
      }
    },
  };
}

function checkField(id, labelText, checked, asSwitch = false) {
  const input = h('input', {
    id,
    class: `control-check-input${asSwitch ? ' pref-switch-input output-switch-input' : ''}`,
    attrs: { type: 'checkbox', role: asSwitch ? 'switch' : null },
  });
  input.checked = checked;
  if (asSwitch) {
    setAttr(input, 'aria-checked', checked ? 'true' : 'false');
    input.addEventListener('change', () => setAttr(input, 'aria-checked', input.checked ? 'true' : 'false'));
  }
  const control = asSwitch ? h('span', { class: 'pref-control' }, [
    input,
    h('span', { class: 'pref-switch', attrs: { 'aria-hidden': 'true' } }, [h('span', { class: 'pref-switch-thumb' })]),
  ]) : input;
  return {
    input,
    el: h('label', { class: `control-check${asSwitch ? ' output-switch' : ''}`, attrs: { for: id } },
      asSwitch ? [h('span', { text: labelText }), control] : [control, h('span', { text: labelText })]),
  };
}

function createReason() {
  const el = h('p', { class: 'control-reason' });
  setHidden(el, true);
  return {
    el,
    set(text, tone = 'unknown') {
      setText(el, text || '');
      setTone(el, tone);
      setHidden(el, !text);
    },
  };
}

/** One `dt`/`dd` pair in the auto snapshot grid. */
function autoRow(labelKey) {
  const value = h('dd', { class: 'auto-value' });
  return {
    value,
    el: h('div', { class: 'auto-row' }, [
      h('dt', { class: 'auto-label', text: t(labelKey) }),
      value,
    ]),
  };
}

function createResult() {
  const el = h('p', { class: 'control-result', attrs: { role: 'status' } });
  setHidden(el, true);
  return {
    el,
    show(text, tone = 'unknown') {
      setText(el, text || '');
      setTone(el, tone);
      setHidden(el, !text);
    },
    clear() {
      setText(el, '');
      setHidden(el, true);
    },
  };
}

export function createControlView({
  commands = null,
  onNotice = null,
  holdButtons = [],
  calibration = null,
  onGoSettings = null,
  board = null,
} = {}) {
  const canCommand = Boolean(commands && typeof commands.invoke === 'function');
  const notify = typeof onNotice === 'function' ? onNotice : () => {};
  const extraHoldButtons = Array.isArray(holdButtons) ? holdButtons.filter(Boolean) : [];
  // One store for the whole app: the shell passes the store the settings page saves into.
  // A direct mount (tests, a page without the shell) gets a memory-only twin whose only
  // writer is the same 17th command; it still starts at the factory calibration.
  const calibrationStore =
    calibration &&
    typeof calibration.get === 'function' &&
    typeof calibration.requestAuto === 'function'
      ? calibration
      : createCalibrationStore({
          invoke:
            commands && typeof commands.invoke === 'function'
              ? (name, args) => commands.invoke(name, args)
              : null,
        });
  let lastModel = null;
  let manualOverride = false;
  let boardStatus = null;
  let manualDraftEndpoint = null;
  let manualDraftInitialized = false;
  let immediateApply = false;
  let manualTimer = null;
  let manualQueued = false;
  let manualEpoch = 0;
  let takeoverDialog = null;
  let legacyIdentity = null;
  let stopGeneration = null;
  let v2StopReceipt = null;
  let inFlight = 0;
  let clearingLatch = false;
  let seqCursor = null;
  let seqSession = null;
  let holdTimer = null;
  let holdSource = null;
  const auto = {
    known: false,
    active: false,
    phase: null,
    reason: null,
    pumpPct: null,
    fanPct: null,
    applied: null,
    fanIntegral: null,
    pumpIntegral: null,
    frameIndex: null,
    heartbeatSuspended: null,
    valid: null,
    notice: null,
    revision: null,
    replies: 0,
    liveError: null,
    liveTone: null,
    aborted: false,
    ignoreError: null,
    hbBaseline: null,
    stopped: false,
  };

  // Heading ---------------------------------------------------------------
  const badge = createTag(t('view.control.badge'), 'unknown');
  const heading = h('header', { class: 'page-head' }, [
    h('div', {}, [
      h('p', { class: 'page-eyebrow', text: t('app.subtitle') }),
      h('h1', { class: 'page-title', text: t('view.control.title') }),
      h('p', { class: 'page-subtitle', text: t('view.control.subtitle') }),
    ]),
    badge,
  ]);
  const notice = createNotice({
    title: t('view.control.notice.title'),
    body: t('view.control.notice.body'),
    tone: 'unknown',
    iconName: 'control',
  });
  notice.el.classList.add('page-notice');

  // Connection ------------------------------------------------------------
  const connectCard = createCard(t('view.control.connect.title'), { className: 'card--connect' });
  const boardConnection = board ? createBoardConnection(board) : null;
  const boardControls = board ? createBoardControls(board) : null;
  const boardDiagnostics = board ? createBoardReadout({ view: 'control' }) : null;
  const linkLine = h('p', { class: 'pending-current', text: t('view.control.connect.currentNone') });
  const portList = h('datalist', { id: 'control-port-list' });
  const portInput = h('input', {
    id: 'control-port',
    class: 'control-input',
    attrs: {
      type: 'text',
      list: 'control-port-list',
      placeholder: t('view.control.connect.portPlaceholder'),
      autocomplete: 'off',
      spellcheck: 'false',
    },
  });
  const baudInput = h('input', {
    id: 'control-baud',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: '1', step: '1', inputmode: 'numeric', value: '115200' },
  });
  const portField = h('label', { class: 'control-field', attrs: { for: 'control-port' } }, [
    h('span', { class: 'control-field-label', text: t('view.control.connect.port') }),
    portInput,
  ]);
  const baudField = h('label', { class: 'control-field', attrs: { for: 'control-baud' } }, [
    h('span', { class: 'control-field-label', text: t('view.control.connect.baud') }),
    baudInput,
  ]);
  const refreshButton = actionButton(t('view.control.connect.refresh'), () => refreshPorts());
  const portChoices = h('div', { class: 'port-choices', attrs: { role: 'group', 'aria-label': t('ux.ports.aria') } });
  setHidden(portChoices, true);
  const connectButton = actionButton(t('view.control.connect.action'), () => doConnect(), 'primary');
  const disconnectButton = actionButton(t('view.control.connect.disconnect'), () => showDisconnectConfirm(), 'danger');
  const connectReason = createReason();
  const connectResult = createResult();

  const disconnectRule = h('p', { class: 'control-confirm-body', text: t('view.control.connect.confirmBody') });
  const confirmBox = h('div', { class: 'control-confirm' }, [
    h('p', { class: 'control-confirm-title', text: t('view.control.connect.confirmTitle') }),
    disconnectRule,
    h('div', { class: 'control-actions' }, [
      actionButton(t('view.control.connect.confirmAction'), () => doDisconnect(), 'danger'),
      actionButton(t('view.control.connect.cancel'), () => hideDisconnectConfirm()),
    ]),
  ]);
  setHidden(confirmBox, true);

  const connectionDetails = h('details', { class: 'connection-details' }, [
    h('summary', { text: t('ux.ports.details') }),
    explainParagraph('card-copy', t('view.control.connect.body')),
    h('div', { class: 'control-form' }, [portField, baudField, portList]),
    portChoices,
  ]);
  connectCard.body.append(
    linkLine,
    ...(boardConnection ? [boardConnection.el] : []),
    connectionDetails,
    h('div', { class: 'control-actions' }, [refreshButton, connectButton, disconnectButton]),
    connectReason.el,
    confirmBox,
    h('p', { class: 'control-note', data: { explain: 'true' }, text: t('view.control.connect.closeNote') }),
    connectResult.el,
  );

  // Authority -------------------------------------------------------------
  const authorityCard = createCard(t('view.control.authority.title'), { className: 'card--authority' });
  const authIntent = h('span', { class: 'control-readout-item' });
  const authArmed = h('span', { class: 'control-readout-item' });
  const authReleased = h('span', { class: 'control-readout-item' });
  const authVerdict = h('span', { class: 'control-readout-item' });
  const authAge = h('span', { class: 'control-readout-item' });
  const armButton = actionButton(t('view.control.authority.arm'), () =>
    runCommand('set_authority', { armed: true, released: false }, authorityResult),
  );
  const releaseButton = actionButton(t('view.control.authority.release'), () =>
    runCommand('set_authority', { armed: false, released: true }, authorityResult),
  );
  const clearAuthorityButton = actionButton(t('view.control.authority.clear'), () =>
    runCommand('set_authority', { armed: false, released: false }, authorityResult),
  );
  const authorityReason = createReason();
  const authorityResult = createResult();
  authorityCard.body.append(
    explainParagraph('card-copy', t('view.control.authority.body')),
    // The local registration caveat follows the same prose display preference.
    h('p', { class: 'control-note control-note--safety', text: t('view.control.authority.safety') }),
    h('div', { class: 'control-readout' }, [authIntent, authArmed, authReleased, authVerdict, authAge]),
    h('div', { class: 'control-actions' }, [armButton, releaseButton, clearAuthorityButton]),
    authorityReason.el,
    authorityResult.el,
  );

  // Host auto -------------------------------------------------------------
  const autoCard = createCard(t('view.control.auto.title'), { sub: t('view.control.auto.sub'), className: 'card--auto' });
  const autoModeTag = createTag(t('view.control.auto.badge.manual'), 'unknown');
  autoCard.setBadge(autoModeTag);
  const autoChip = createTag(t('view.control.auto.chip'), 'ok');
  setHidden(autoChip, true);
  const autoModeLine = h('p', {
    class: 'auto-mode',
    attrs: { role: 'status', 'aria-live': 'polite' },
    text: t('view.control.auto.mode.manual'),
  });
  const autoToggle = actionButton(t('view.control.auto.enable'), () => void doToggleAuto(), 'primary');
  autoToggle.id = 'control-auto-toggle';
  setAttr(
    autoToggle,
    'aria-describedby',
    'control-auto-safety control-auto-arbitration control-auto-feed',
  );
  autoToggle.dataset.active = 'false';
  const autoReason = createReason();
  const autoResult = createResult();
  autoResult.el.classList.add('auto-result');
  const autoNotice = h('p', { class: 'auto-notice', attrs: { role: 'alert' } });
  setHidden(autoNotice, true);
  const autoAbortText = h('p', { class: 'auto-abort-text' });
  const autoAbort = h('div', { class: 'auto-abort', attrs: { role: 'alert' } }, [
    h('p', { class: 'auto-abort-label', text: t('view.control.auto.abortLabel') }),
    autoAbortText,
  ]);
  setHidden(autoAbort, true);

  const autoPhase = autoRow('view.control.auto.phase');
  const autoReasonWord = autoRow('view.control.auto.reason');
  const autoTargets = autoRow('view.control.auto.targets');
  const autoApplied = autoRow('view.control.auto.applied');
  const autoIntegrals = autoRow('view.control.auto.integrals');
  const autoFrame = autoRow('view.control.auto.frame');
  const autoLease = autoRow('view.control.auto.lease');
  const autoReply = autoRow('view.control.auto.reply');
  const autoReadback = h('dl', { class: 'auto-readback' }, [
    autoPhase.el,
    autoReasonWord.el,
    autoTargets.el,
    autoApplied.el,
    autoIntegrals.el,
    autoFrame.el,
    autoLease.el,
    autoReply.el,
  ]);

  const autoCalTargets = h('p', { class: 'auto-cal-line' });
  const autoCalGains = h('p', { class: 'auto-cal-line' });
  const autoCalSensors = h('p', { class: 'auto-cal-line' });
  const autoCalRevision = h('p', { class: 'auto-cal-line auto-cal-revision' });
  const autoCal = h('div', { class: 'auto-cal' }, [
    h('p', { class: 'auto-cal-title', text: t('view.control.auto.readback.title') }),
    autoCalTargets,
    autoCalGains,
    autoCalSensors,
    autoCalRevision,
    h('p', { class: 'auto-cal-hint', text: t('view.control.auto.readback.edit') }),
  ]);

  const autoSafety = h('p', {
    class: 'control-note control-note--safety auto-safety',
    id: 'control-auto-safety',
    text: t('view.control.auto.safety'),
  });
  const autoArbitration = h('p', {
    class: 'control-note control-note--safety auto-arbitration',
    id: 'control-auto-arbitration',
    text: t('view.control.auto.arbitration'),
  });
  const autoFeed = h('p', {
    class: 'control-note auto-feed',
    id: 'control-auto-feed',
    text: t('view.control.auto.feed'),
  });
  const autoSnapshot = h('p', {
    class: 'control-note auto-snapshot',
    text: t('view.control.auto.snapshotOnly'),
  });

  autoCard.body.append(
    explainParagraph('card-copy', t('view.control.auto.body')),
    h('div', { class: 'auto-mode-row' }, [autoModeLine, autoChip]),
    h('div', { class: 'control-actions' }, [autoToggle]),
    autoReason.el,
    autoResult.el,
    autoNotice,
    autoAbort,
    autoSafety,
    autoArbitration,
    autoFeed,
    autoSnapshot,
    h('details', { class: 'control-details' }, [
      h('summary', { text: t('ux.auto.details') }),
      autoCal,
    ]),
  );
  if (typeof onGoSettings === 'function') {
    autoCard.actions.appendChild(actionButton(t('ux.auto.settings'), onGoSettings));
  }

  // Apply -----------------------------------------------------------------
  const applyCard = createCard(t('view.control.apply.title'), { className: 'card--apply' });
  const dutyA = dutyField('control-duty-a', t('view.control.apply.pumpA'), 30, manualEdited);
  const dutyB = dutyField('control-duty-b', t('view.control.apply.pumpB'), 30, manualEdited);
  const dutyFan = dutyField('control-duty-fan', t('view.control.apply.fan'), 20, manualEdited);
  const swA = checkField('control-sw-a', t('view.control.apply.pumpA'), true, true);
  const swB = checkField('control-sw-b', t('view.control.apply.pumpB'), true, true);
  const swFan = checkField('control-sw-fan', t('view.control.apply.fan'), true, true);
  const switchesLine = h('p', { class: 'control-note control-switch-intent' });
  const switchesEcho = h('p', { class: 'control-note control-switch-board' });
  const switchesNote = h('p', { class: 'control-note control-switch-note' });
  setHidden(switchesNote, true);
  const applyButton = actionButton(t('view.control.apply.action'), () => doApply(), 'primary');
  const applyReason = createReason();
  const applyResult = createResult();

  /**
   * The checkbox is this page's command intent; the board echo is a status-flag
   * bit. They are deliberately kept apart: a tick never writes a checkbox, so a
   * board echo can never silently re-enable an output after a stop, and an
   * operator's intent is never overwritten by the last frame.
   */
  function switchEchoEl(channel) {
    const el = h('span', {
      id: `control-sw-${channel}-echo`,
      class: 'control-switch-echo',
      data: { echo: 'unknown' },
    });
    return el;
  }
  const echoA = switchEchoEl('a');
  const echoB = switchEchoEl('b');
  const echoFan = switchEchoEl('fan');
  setAttr(swA.input, 'aria-describedby', 'control-sw-a-echo');
  setAttr(swB.input, 'aria-describedby', 'control-sw-b-echo');
  setAttr(swFan.input, 'aria-describedby', 'control-sw-fan-echo');

  const switchPairs = [
    { id: 'pumpA', field: swA, echoEl: echoA },
    { id: 'pumpB', field: swB, echoEl: echoB },
    { id: 'fan', field: swFan, echoEl: echoFan },
  ];

  function currentSwitches() {
    return (swA.input.checked ? 1 : 0) | (swB.input.checked ? 2 : 0) | (swFan.input.checked ? 4 : 0);
  }

  function switchWord(value) {
    if (value === null || value === undefined) return DASH;
    return value ? t('view.control.apply.sw.on') : t('view.control.apply.sw.off');
  }

  function renderSwitches() {
    setText(switchesLine, t('view.control.apply.switchesValue', { value: hexFlags(currentSwitches()) }));
    const echo = lastModel && lastModel.switches ? lastModel.switches : null;
    const channels = echo ? echo.channels : [];
    for (const pair of switchPairs) {
      setAttr(pair.field.input, 'aria-checked', pair.field.input.checked ? 'true' : 'false');
      const channel = channels.find((entry) => entry.id === pair.id);
      const boardEcho = channel ? channel.echo : null;
      const staleSuffix = echo && echo.stale && boardEcho !== null ? ` · ${t('view.control.apply.echoStale')}` : '';
      setText(
        pair.echoEl,
        t('view.control.apply.echoPair', {
          intent: switchWord(pair.field.input.checked),
          echo: switchWord(boardEcho),
        }) + staleSuffix,
      );
      pair.echoEl.dataset.echo = boardEcho === null ? 'unknown' : boardEcho ? 'on' : 'off';
      setAttr(
        pair.echoEl,
        'title',
        boardEcho === null
          ? t('view.control.apply.echoMissingHint')
          : echo && echo.stale
            ? t('view.control.apply.echoStaleHint')
            : t('view.control.apply.echoHint'),
      );
    }
    setText(switchesEcho, t('view.control.apply.echoValue', { value: echo ? echo.echoText : DASH }));

    let note = '';
    if (!echo || !echo.present) {
      note = t('view.control.apply.echoNoTelemetry');
    } else if (echo.lastCommandOff && echo.echoByte === 0) {
      note = t('view.control.apply.echoLastCommandOff');
    } else if (echo.mismatch) {
      note = t('view.control.apply.echoMismatch', {
        echo: echo.echoText,
        command: echo.lastCommandText,
      });
    }
    setText(switchesNote, note);
    setHidden(switchesNote, !note);
  }
  function syncSwitches() {
    renderSwitches();
  }
  for (const box of [swA.input, swB.input, swFan.input]) {
    box.addEventListener('change', () => { syncSwitches(); if (!box.disabled) manualEdited(); });
  }

  const switchesLabel = h('span', {
    class: 'control-field-label',
    id: 'control-switches-label',
    text: t('view.control.apply.switches'),
  });

  applyCard.body.append(
    explainParagraph('card-copy', t('view.control.apply.body')),
    h('div', { class: 'control-duty-grid' }, [dutyA.el, dutyB.el, dutyFan.el]),
    h('p', { class: 'control-note control-duty-help', id: 'control-duty-help', text: t('view.control.apply.help') }),
    h('div', {
      class: 'control-switches',
      attrs: { role: 'group', 'aria-labelledby': 'control-switches-label' },
    }, [
      switchesLabel,
      h('span', { class: 'control-switch-item' }, [swA.el, echoA]),
      h('span', { class: 'control-switch-item' }, [swB.el, echoB]),
      h('span', { class: 'control-switch-item' }, [swFan.el, echoFan]),
      switchesLine,
      switchesEcho,
    ]),
    switchesNote,
    // The manual path has the same INA exposure as auto (DA-01).
    h('p', {
      class: 'control-note control-note--safety',
      id: 'control-apply-ina',
      text: t('view.control.apply.inaCaveat'),
    }),
    explainParagraph('control-note', t('view.control.apply.seq')),
    h('div', { class: 'control-actions' }, [applyButton]),
    applyReason.el,
    applyResult.el,
  );
  syncSwitches();

  // All-stop + latch ------------------------------------------------------
  const stopCard = createCard(t('view.control.stop.title'), { className: 'card--stop' });
  const holdButton = h(
    'button',
    {
      class: 'button button--danger control-hold hold-button',
      attrs: { type: 'button' },
      on: {
        pointerdown: (event) => {
          if (typeof event.button === 'number' && event.button !== 0) return;
          event.preventDefault();
          beginStopHold('pointer');
        },
        contextmenu: (event) => event.preventDefault(),
      },
    },
    [icon('stop'), h('span', { text: t('view.control.stop.hold') }), holdMeter()],
  );
  const holdHint = h('p', { class: 'control-note', data: { explain: 'true' }, text: t('view.control.stop.hint') });
  const latchLine = h('p', { class: 'control-note' });
  const clearLatchButton = actionButton(t('view.control.stop.clear'), () => doClearLatch(), 'danger');
  const stopReason = createReason();
  const stopResult = createResult();
  stopCard.body.append(
    h('p', { class: 'card-copy', text: t('view.control.stop.body') }),
    h('div', { class: 'control-actions' }, [holdButton]),
    holdHint,
    latchLine,
    h('div', { class: 'control-actions' }, [clearLatchButton]),
    h('p', { class: 'control-note', data: { explain: 'true' }, text: t('view.control.stop.clearNote') }),
    stopReason.el,
    stopResult.el,
  );

  // Feed-forward ----------------------------------------------------------
  const feedCard = createCard(t('view.control.feedforward.title'), { className: 'card--feedforward' });
  const ffActive = checkField('control-ff-active', t('view.control.feedforward.active'), false);
  const ffMax = h('input', {
    id: 'control-ff-max',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: '0', step: 'any', inputmode: 'decimal', placeholder: '—' },
  });
  const ffMaxField = h('label', { class: 'control-field', attrs: { for: 'control-ff-max' } }, [
    h('span', { class: 'control-field-label', text: t('view.control.feedforward.max') }),
    ffMax,
  ]);
  const ffButton = actionButton(t('view.control.feedforward.action'), () => doFeedforward(), 'primary');
  const ffReason = createReason();
  const ffResult = createResult();
  feedCard.body.append(
    explainParagraph('card-copy', t('view.control.feedforward.body')),
    h('div', { class: 'control-form' }, [ffActive.el, ffMaxField]),
    explainParagraph('control-note', t('view.control.feedforward.note')),
    h('div', { class: 'control-actions' }, [ffButton]),
    ffReason.el,
    ffResult.el,
  );

  const legacyDiagnostics = createCard(t('subnav.control.feedback'));
  legacyDiagnostics.body.append(autoReadback);
  const sectionCards = { connect: connectCard, authority: authorityCard, apply: applyCard, auto: autoCard, stop: stopCard };
  for (const [id, card] of Object.entries(sectionCards)) {
    card.el.id = `control-section-${id}`;
    card.el.setAttribute('tabindex', '-1');
    const title = card.head.querySelector('.card-title');
    title.id = `control-section-${id}-title`;
    card.el.setAttribute('aria-labelledby', title.id);
  }
  for (const [index, card] of [connectCard, authorityCard, applyCard].entries()) {
    card.setBadge(h('span', { class: 'step-badge', text: t('ux.step.number', { n: index + 1 }) }));
  }
  const stepRefs = new Map();
  const workflow = h('nav', { class: 'control-workflow', attrs: { 'aria-label': t('ux.steps.aria') } });
  for (const [index, id] of ['connect', 'authority', 'apply'].entries()) {
    const status = h('span', { class: 'workflow-status' });
    const button = h('button', {
      class: 'workflow-step',
      attrs: { type: 'button', 'aria-controls': `control-section-${id}` },
      data: { step: id },
      on: { click: () => focusSection(id) },
    }, [
      h('span', { class: 'workflow-number', text: String(index + 1), attrs: { 'aria-hidden': 'true' } }),
      h('span', { class: 'workflow-copy' }, [h('span', { class: 'workflow-label', text: t(`ux.step.${id}`) }), status]),
      h('span', { class: 'workflow-arrow', attrs: { 'aria-hidden': 'true' } }, [icon('arrow')]),
    ]);
    stepRefs.set(id, { button, status });
    workflow.appendChild(button);
  }
  const grid = h('div', { class: 'pending-grid control-grid' }, [
    connectCard.el,
    authorityCard.el,
    stopCard.el,
  ]);
  const boardOperation = h('div', { class: 'board-controls' }, boardControls?.operation);
  const sections = {
    operation: h('div', { class: 'control-section' }, [workflow, grid, boardOperation]),
    manual: h('div', { class: 'control-section board-controls' }, [applyCard.el, boardControls?.manual]),
    automatic: h('div', { class: 'control-section board-controls' }, [autoCard.el, boardControls?.automatic]),
    feedback: h('div', { class: 'control-section' }, [legacyDiagnostics.el, boardDiagnostics?.el]),
  };
  const tabs = createSectionTabs('control', sections, () => cancelStopHold('pointer'));
  const controlToolbar = h('div', { class: 'control-toolbar' }, [tabs.nav, boardControls?.modeLine]);
  setHidden(boardControls?.modeLine, true);
  const el = h('section', { class: 'view view--pending view--control', data: { viewPanel: 'control' } }, [
    heading,
    controlToolbar,
    notice.el,
    boardControls?.result,
    ...Object.values(sections),
  ]);
  setHidden(boardOperation, true);
  setHidden(boardControls?.manual, true);
  setHidden(boardControls?.automatic, true);
  setHidden(boardDiagnostics?.el, true);

  // Helpers ---------------------------------------------------------------
  function focusSection(id) {
    const section = { apply: 'manual', auto: 'automatic' }[id] || 'operation';
    if (!tabs.select(section)) return;
    const card = sectionCards[id];
    if (!card) return;
    scrollInWorkarea(card.el, tabs.nav);
    card.el.focus({ preventScroll: true });
  }

  let connectionDetailsOpenFor = null;
  function renderWorkflow() {
    const connected = linkOpen();
    // Only a link transition changes the default; ticks never undo a user's disclosure choice.
    if (connectionDetailsOpenFor !== connected) {
      connectionDetails.open = !connected;
      connectionDetailsOpenFor = connected;
    }
    const auth = authOf();
    const armed = connected && auth.present && auth.armed && !auth.released;
    const current = !connected ? 'connect' : !armed ? 'authority' : 'apply';
    for (const [id, refs] of stepRefs) {
      const complete = id === 'connect' ? connected : id === 'authority' && armed;
      const state = complete ? 'done' : id === current ? 'current' : 'waiting';
      refs.button.dataset.state = state;
      setAttr(refs.button, 'aria-current', id === current ? 'step' : null);
      setText(refs.status, t(`ux.step.${id}.${complete ? 'done' : id === current ? 'current' : 'waiting'}`));
    }
    for (const button of portChoices.querySelectorAll('button')) {
      setAttr(button, 'aria-pressed', button.dataset.port === portInput.value.trim() ? 'true' : 'false');
      button.disabled = !canCommand || inFlight > 0 || connected;
    }
    portInput.disabled = !canCommand || inFlight > 0 || connected;
    baudInput.disabled = !canCommand || inFlight > 0 || connected;
    setHidden(connectButton, connected);
    setHidden(disconnectButton, !connected);
  }

  // Enter is an explicit connect action and follows the same gate as the button.
  for (const input of [portInput, baudInput]) {
    input.addEventListener('keydown', event => {
      if (event.key !== 'Enter' || event.isComposing || event.repeat || connectButton.disabled) return;
      event.preventDefault();
      void doConnect();
    });
  }
  for (const input of [portInput, baudInput]) {
    input.addEventListener('input', refreshGates);
    input.addEventListener('change', refreshGates);
  }
  function authOf() {
    return lastModel && lastModel.authority
      ? lastModel.authority
      : { present: false, armed: false, released: false, allowWrite: false };
  }

  function linkOpen() {
    return Boolean(lastModel && lastModel.link && lastModel.link.open);
  }

  function manualSession() {
    const auth = authOf();
    const telemetry = lastModel?.telemetry;
    if (!canUseLegacyBoard(boardStatus) || !linkOpen() || !lastModel?.link.alive ||
        lastModel.link.stale || !telemetry || !Number.isFinite(telemetry.age_ms) || telemetry.age_ms > 500 ||
        !auth.present || !auth.armed || auth.released) return null;
    return `${lastModel.rpm.sessionId}:${lastModel.link.port}`;
  }

  function cancelManualQueue() {
    manualEpoch += 1;
    takeoverDialog?.cancel();
    manualQueued = false;
    if (manualTimer !== null) window.clearTimeout(manualTimer);
    manualTimer = null;
  }

  function manualEdited() {
    if (clearingLatch) return;
    manualDraftInitialized = true;
    cancelManualQueue();
    if (!immediateApply || !manualSession()) return;
    manualTimer = window.setTimeout(() => {
      manualTimer = null;
      manualQueued = true;
      drainManualQueue();
    }, 200);
  }

  function drainManualQueue() {
    if (!manualQueued || inFlight > 0 || !immediateApply || manualTimer !== null) return;
    manualQueued = false;
    if (manualSession()) void doApply(true);
  }

  function writeGate() {
    if (!canCommand) return { allowed: false, reasonKey: 'view.control.reason.noChannel' };
    if (!canUseLegacyBoard(boardStatus)) return { allowed: false, reasonKey: 'board.confirm_required' };
    if (inFlight > 0) return { allowed: false, reasonKey: 'view.control.reason.busy' };
    if (!linkOpen()) return { allowed: false, reasonKey: 'view.control.reason.linkClosed' };
    const auth = authOf();
    if (!auth.present) return { allowed: false, reasonKey: 'view.control.reason.authorityMissing' };
    if (auth.released) return { allowed: false, reasonKey: 'view.control.reason.released' };
    if (!auth.armed) return { allowed: false, reasonKey: 'view.control.reason.notArmed' };
    return { allowed: true, reasonKey: null };
  }

  /**
   * The hold gate is deliberately narrower than `writeGate`: only a closed
   * link or lost authority can stop an all-stop from being armed. `inFlight`
   * is absent because the backend serializes writes under its own turn lock —
   * an emergency frame may wait behind one reply but must never be discarded
   * because another command is awaiting its answer.
   */
  function holdGate() {
    if (!canCommand) return { allowed: false, reasonKey: 'view.control.reason.noChannel' };
    if (boardStatus?.generation === 'v2') return { allowed: canStopBoard(boardStatus), reasonKey: 'board.unavailable' };
    if (!canUseLegacyBoard(boardStatus)) return { allowed: false, reasonKey: 'board.confirm_required' };
    if (!linkOpen()) return { allowed: false, reasonKey: 'view.control.reason.linkClosed' };
    const auth = authOf();
    if (!auth.present) return { allowed: false, reasonKey: 'view.control.reason.authorityMissing' };
    if (auth.released) return { allowed: false, reasonKey: 'view.control.reason.released' };
    if (!auth.armed) return { allowed: false, reasonKey: 'view.control.reason.notArmed' };
    return { allowed: true, reasonKey: null };
  }

  function gateText(gate) {
    return gate.reasonKey ? t(gate.reasonKey, gate.params) : '';
  }

  // Host auto helpers -----------------------------------------------------
  function calibrationOf() {
    return calibrationStore && typeof calibrationStore.get === 'function'
      ? calibrationStore.get()
      : null;
  }

  function currentLinkError() {
    return lastModel && lastModel.link && typeof lastModel.link.error === 'string'
      ? lastModel.link.error
      : null;
  }

  function currentHeartbeatReason() {
    return lastModel && lastModel.chips && lastModel.chips.heartbeat
      ? lastModel.chips.heartbeat.reason
      : null;
  }

  /**
   * The mode is the one truth this page can state: a reply said running, the link/authority
   * still allow a write, and no auto stop sentence arrived. `unconfirmed` exists only because
   * a `valid:false` reply may describe a loop that is running with factory calibration; the
   * page refuses to call that "enabled".
   */
  function currentAutoMode() {
    if (!auto.known) return 'manual';
    if (auto.liveError) return 'manual';
    if (auto.valid === false && auto.active) return 'unconfirmed';
    if (!auto.active) return 'manual';
    if (!linkOpen()) return 'manual';
    const auth = authOf();
    if (!auth.present || auth.released || !auth.armed) return 'manual';
    return 'host_auto';
  }

  /**
   * The start gate, mirroring the backend's order (link/authority, frame, sensors, latch,
   * switches, owner). This only disables the button with a sentence; the engine judges every
   * gate again and its refusal is shown verbatim. A disabled action is never a local stop.
   *
   * In normal mode, `ina_ok` is part of the sensor gate (DA-01): the firmware's 5 A trip is armed only on a
   * fresh valid INA sample, so starting host auto with `ina_ok=false` would drive duties with
   * the guard unarmed.
   */
  function autoEnableGate() {
    const gate = writeGate();
    if (!gate.allowed) return gate;
    const snapshot = calibrationOf();
    if (snapshot && snapshot.valid === false) {
      return { allowed: false, reasonKey: 'view.control.auto.gate.calibration' };
    }
    const telemetry = lastModel && lastModel.telemetry ? lastModel.telemetry : null;
    if (!telemetry) return { allowed: false, reasonKey: 'view.control.auto.gate.noTelemetry' };
    const age = Number.isFinite(telemetry.age_ms) ? telemetry.age_ms : null;
    if (age === null || age > AUTO_INPUT_MAX_AGE_MS) {
      return {
        allowed: false,
        reasonKey: 'view.control.auto.gate.stale',
        params: { age: age === null ? DASH : `${age} ms` },
      };
    }
    const temperaturesValid = telemetry.adc_ok === true && telemetry.aht_ok === true;
    if (manualOverride) {
      return temperaturesValid ? gate : { allowed: false, reasonKey: 'view.control.auto.gate.temperature' };
    }
    if (!temperaturesValid || telemetry.ina_ok !== true) {
      return {
        allowed: false,
        reasonKey: 'view.control.auto.gate.sensor',
        params: {
          adc: telemetry.adc_ok === true ? 'true' : 'false',
          aht: telemetry.aht_ok === true ? 'true' : 'false',
          ina: telemetry.ina_ok === true ? 'true' : 'false',
        },
      };
    }
    const secure = lastModel.safety || {};
    if (secure.ocLatched === true) {
      return { allowed: false, reasonKey: 'view.control.auto.gate.latched' };
    }
    if (
      telemetry.sw_pump_a !== true ||
      telemetry.sw_pump_b !== true ||
      telemetry.sw_fan !== true
    ) {
      const switches =
        (telemetry.sw_pump_a === true ? 1 : 0) |
        (telemetry.sw_pump_b === true ? 2 : 0) |
        (telemetry.sw_fan === true ? 4 : 0);
      return {
        allowed: false,
        reasonKey: 'view.control.auto.gate.switches',
        params: { switches: hexFlags(switches) },
      };
    }
    const owner = telemetry.owner;
    if (!(owner === 0 || owner === 1 || owner === 2)) {
      return {
        allowed: false,
        reasonKey: 'view.control.auto.gate.owner',
        params: {
          owner: Number.isInteger(owner)
            ? `0x${owner.toString(16).toUpperCase().padStart(2, '0')}`
            : DASH,
        },
      };
    }
    return { allowed: true, reasonKey: null };
  }

  /**
   * `link.error` is written by the engine when an auto run stops. An ordinary operator stop
   * stays silent here (the disable receipt already said it); an abort gets the alarm block.
   * The text is shown verbatim; nothing is reconstructed from a tick key.
   */
  function observeAutoError(error) {
    if (!error) {
      auto.ignoreError = null;
      return;
    }
    if (!error.startsWith('host auto')) return;
    if (error === auto.ignoreError) return;
    auto.ignoreError = error;
    const tone = autoSentenceTone(error);
    const reason = autoSentenceReason(error);
    if (tone === null) {
      // An ordinary operator stop replaces any older abort sentence: no red on a
      // normal disable, and the old alarm must not outlive the state it described.
      auto.liveError = null;
      auto.liveTone = null;
      auto.aborted = false;
      if (auto.active) {
        auto.active = false;
        auto.phase = 'off';
        auto.stopped = true;
        if (!auto.reason && reason) auto.reason = reason;
      }
      return;
    }
    auto.liveError = error;
    auto.liveTone = tone;
    auto.aborted = true;
    if (auto.active) {
      auto.active = false;
      auto.phase = 'aborted';
      auto.stopped = true;
    }
    if (!auto.reason && reason) auto.reason = reason;
  }

  /** Fold the live link/authority/heartbeat facts into the last reply's belief. */
  function observeAuto(model) {
    observeAutoError(currentLinkError());
    if (auto.active) {
      if (!linkOpen()) {
        auto.active = false;
        auto.phase = 'off';
        auto.stopped = true;
        if (!auto.reason) auto.reason = 'link_closed';
      } else {
        const auth = authOf();
        if (!auth.present || auth.released || !auth.armed) {
          auto.active = false;
          auto.phase = 'off';
          auto.stopped = true;
          if (!auto.reason) auto.reason = 'disarm';
        }
      }
    }
    const hbReason = currentHeartbeatReason();
    if (hbReason !== auto.hbBaseline) {
      if (hbReason === 'auto_aborted' && auto.active) {
        auto.active = false;
        auto.phase = 'aborted';
        auto.stopped = true;
      }
      auto.hbBaseline = hbReason;
    }
  }

  function applyAutoReply(reply) {
    auto.known = true;
    auto.replies += 1;
    auto.active = reply.active === true;
    auto.phase = typeof reply.phase === 'string' ? reply.phase : null;
    auto.reason =
      typeof reply.reason === 'string' && reply.reason !== '' ? reply.reason : null;
    auto.pumpPct = Number.isInteger(reply.pump_pct) ? reply.pump_pct : null;
    auto.fanPct = Number.isInteger(reply.fan_pct) ? reply.fan_pct : null;
    auto.applied = {
      a: Number.isInteger(reply.applied_pump_a) ? reply.applied_pump_a : null,
      b: Number.isInteger(reply.applied_pump_b) ? reply.applied_pump_b : null,
      fan: Number.isInteger(reply.applied_fan) ? reply.applied_fan : null,
    };
    auto.fanIntegral = Number.isFinite(reply.fan_integral) ? reply.fan_integral : null;
    auto.pumpIntegral = Number.isFinite(reply.pump_integral) ? reply.pump_integral : null;
    auto.frameIndex = Number.isInteger(reply.frame_index) ? reply.frame_index : null;
    auto.heartbeatSuspended =
      typeof reply.heartbeat_suspended === 'boolean' ? reply.heartbeat_suspended : null;
    auto.valid = reply.valid === false ? false : true;
    auto.notice =
      typeof reply.notice === 'string' && reply.notice !== '' ? reply.notice : null;
    auto.revision = Number.isInteger(reply.revision) ? reply.revision : null;
    auto.stopped = !auto.active;
    auto.aborted = false;
    auto.ignoreError = currentLinkError();
    auto.hbBaseline = currentHeartbeatReason();
    if (auto.active) {
      auto.liveError = null;
      auto.liveTone = null;
    }
  }

  function renderAutoNotice() {
    const snapshot = calibrationOf();
    const notices = [];
    if (auto.valid === false) notices.push(t('view.control.auto.invalid'));
    const notice = auto.notice || (snapshot && snapshot.notice) || null;
    if (notice) notices.push(t('view.control.auto.notice', { notice }));
    else if (auto.valid === false) notices.push(t('view.control.auto.invalidNoNotice'));
    setText(autoNotice, notices.join(' · '));
    setTone(autoNotice, 'warn');
    setHidden(autoNotice, notices.length === 0);
  }

  function renderAutoCalibration() {
    const snapshot = calibrationOf();
    if (!snapshot) {
      setText(autoCalTargets, t('view.control.auto.readback.missing'));
      setText(autoCalGains, '');
      setText(autoCalSensors, '');
      setText(autoCalRevision, '');
      setTone(autoCalRevision, 'unknown');
      return;
    }
    const params = snapshot.params || {};
    const sensors = snapshot.sensors || {};
    setText(
      autoCalTargets,
      t('view.control.auto.readback.targets', {
        approach: fixed(params.approach_target_c, 1),
        delta: fixed(params.delta_rad_target_c, 1),
      }),
    );
    setText(
      autoCalGains,
      t('view.control.auto.readback.gains', {
        fanKp: fixed(params.fan_kp, 1),
        fanKi: fixed(params.fan_ki_per_s, 2),
        pumpKp: fixed(params.pump_kp, 1),
        pumpKi: fixed(params.pump_ki_per_s, 2),
      }),
    );
    setText(
      autoCalSensors,
      t('view.control.auto.readback.sensors', {
        tIn: fixed(sensors.t_in_offset_c, 1),
        tOut: fixed(sensors.t_out_offset_c, 1),
        tAmb: fixed(sensors.t_amb_offset_c, 1),
        flowK: integer(sensors.flow_k_ppl),
      }),
    );
    setText(
      autoCalRevision,
      t('view.control.auto.readback.revision', {
        revision: snapshot.revision,
        valid: snapshot.valid
          ? t('view.control.auto.readback.valid')
          : t('view.control.auto.readback.invalid'),
      }),
    );
    setTone(autoCalRevision, snapshot.valid ? 'unknown' : 'warn');
  }

  function renderAuto() {
    const mode = currentAutoMode();
    const modeText =
      mode === 'host_auto'
        ? t('view.control.auto.mode.auto')
        : mode === 'unconfirmed'
          ? t('view.control.auto.mode.unconfirmed')
          : auto.stopped
            ? t('view.control.auto.mode.manualStopped')
            : t('view.control.auto.mode.manual');
    const tone = mode === 'host_auto' ? 'ok' : mode === 'unconfirmed' ? 'warn' : 'unknown';
    const badgeText =
      mode === 'host_auto'
        ? t('view.control.auto.badge.auto')
        : mode === 'unconfirmed'
          ? t('view.control.auto.badge.unconfirmed')
          : t('view.control.auto.badge.manual');
    setText(autoModeLine, modeText);
    setTone(autoModeLine, tone);
    setText(autoModeTag, badgeText);
    setTone(autoModeTag, tone);
    setHidden(autoChip, mode !== 'host_auto');

    setText(autoPhase.value, auto.phase || DASH);
    setText(autoReasonWord.value, auto.reason || DASH);
    setText(
      autoTargets.value,
      auto.pumpPct === null || auto.fanPct === null
        ? DASH
        : t('view.control.auto.targetsValue', {
            pump: integer(auto.pumpPct),
            fan: integer(auto.fanPct),
          }),
    );
    // The reply's applied triple is the snapshot that belongs to this card. After a live
    // abort there is no newer reply, so the board's current output comes from the existing
    // `telemetry` fields (not a new tick key) — a host stop must show the fallback the board
    // is actually at, not the old auto frame the last receipt carried.
    const liveTelemetry = lastModel && lastModel.telemetry ? lastModel.telemetry : null;
    const liveApplied =
      auto.aborted &&
      liveTelemetry &&
      Number.isInteger(liveTelemetry.applied_pump_a_duty) &&
      Number.isInteger(liveTelemetry.applied_pump_b_duty) &&
      Number.isInteger(liveTelemetry.applied_fan_duty)
        ? {
            a: liveTelemetry.applied_pump_a_duty,
            b: liveTelemetry.applied_pump_b_duty,
            fan: liveTelemetry.applied_fan_duty,
          }
        : auto.applied;
    setText(
      autoApplied.value,
      !liveApplied || liveApplied.a === null || liveApplied.b === null || liveApplied.fan === null
        ? DASH
        : t('view.control.auto.appliedValue', {
            a: integer(liveApplied.a),
            b: integer(liveApplied.b),
            f: integer(liveApplied.fan),
          }),
    );
    setText(
      autoIntegrals.value,
      // Every stop resets the controller, so an abort cannot show the pre-stop
      // integrators as if they were still live; the reply's numbers are historical.
      auto.aborted || auto.fanIntegral === null || auto.pumpIntegral === null
        ? DASH
        : t('view.control.auto.integralsValue', {
            fan: fixed(auto.fanIntegral, 2),
            pump: fixed(auto.pumpIntegral, 2),
          }),
    );
    setText(autoFrame.value, auto.frameIndex === null ? DASH : `#${integer(auto.frameIndex)}`);
    const leaseSuspended =
      auto.heartbeatSuspended === true || currentHeartbeatReason() === 'auto_aborted';
    setText(
      autoLease.value,
      !auto.known && !leaseSuspended
        ? DASH
        : t(
            leaseSuspended
              ? 'view.control.auto.lease.suspended'
              : 'view.control.auto.lease.running',
          ),
    );
    setText(
      autoReply.value,
      auto.known
        ? t('view.control.auto.reply.count', { n: auto.replies })
        : t('view.control.auto.reply.none'),
    );

    renderAutoCalibration();
    renderAutoNotice();

    setHidden(autoAbort, !auto.liveError);
    if (auto.liveError) {
      setText(autoAbortText, auto.liveError);
      setTone(autoAbort, auto.liveTone || 'warn');
      // The red block is the current verdict; an earlier green "enabled" receipt is
      // history and must not sit beside it as if the loop were still running.
      if (auto.aborted) autoResult.clear();
    } else {
      setText(autoAbortText, '');
      setTone(autoAbort, 'unknown');
    }

    const disable = mode === 'host_auto' || (mode === 'unconfirmed' && auto.active);
    setText(autoToggle, t(disable ? 'view.control.auto.disable' : 'view.control.auto.enable'));
    autoToggle.dataset.active = disable ? 'true' : 'false';
  }

  /** Any other successful manual action stops auto in the engine; mirror that immediately. */
  function markAutoStopped(reason) {
    if (!auto.active) return;
    auto.active = false;
    auto.phase = 'off';
    auto.reason = reason;
    auto.stopped = true;
    refreshGates();
  }

  async function doToggleAuto() {
    if (!canCommand) {
      autoResult.show(t('view.control.reason.noChannel'), 'error');
      return;
    }
    if (inFlight > 0) {
      autoResult.show(t('view.control.reason.busy'), 'warn');
      return;
    }
    const mode = currentAutoMode();
    const disable = mode === 'host_auto' || (mode === 'unconfirmed' && auto.active);
    if (!disable) {
      const gate = autoEnableGate();
      if (!gate.allowed) {
        autoResult.show(gateText(gate), 'warn');
        return;
      }
    }
    cancelManualQueue();
    inFlight += 1;
    refreshGates();
    autoResult.show(t('view.control.result.pending'), 'unknown');
    let result;
    try {
      result = await calibrationStore.requestAuto(!disable);
    } catch (error) {
      result = { ok: false, error: String(error) };
    }
    inFlight -= 1;
    if (!result || (!result.auto && result.error)) {
      autoResult.show((result && result.error) || t('view.control.unknown'), 'error');
      refreshGates();
      return;
    }
    if (!result.auto) {
      autoResult.show(t('view.control.auto.invalidReply'), 'warn');
      refreshGates();
      return;
    }
    const reply = result.auto;
    cancelManualQueue();
    applyAutoReply(reply);
    auto.ignoreError = currentLinkError();
    if (result.persistError) {
      // The engine is already stopped (R-A8); only the calibration save failed. Show the store's
      // error verbatim and never claim success — the mode above is already back to manual.
      autoResult.show(t('view.control.auto.persistFailed', { error: result.persistError }), 'error');
      refreshGates();
      return;
    }
    const requested = !disable;
    const reasonText = reply.reason
      ? t('view.control.auto.reasonSuffix', { reason: reply.reason })
      : '';
    if (!result.accepted) {
      autoResult.show(
        t(requested ? 'view.control.auto.notRunning' : 'view.control.auto.stillRunning', {
          phase: reply.phase || DASH,
          reason: reasonText,
        }),
        'warn',
      );
    } else if (result.invalid) {
      autoResult.show(
        requested
          ? t('view.control.auto.enabledInvalid')
          : t('view.control.auto.disabled'),
        'warn',
      );
    } else if (requested) {
      autoResult.show(
        t('view.control.auto.enabled', { phase: reply.phase || DASH, n: auto.replies }),
        'ok',
      );
    } else {
      autoResult.show(
        reply.heartbeat_suspended === true
          ? t('view.control.auto.disabled')
          : t('view.control.auto.disabled.noFrame'),
        'ok',
      );
    }
    refreshGates();
  }

  function setButtonState(button, enabled, title) {
    button.disabled = !enabled;
    setAttr(button, 'aria-disabled', enabled ? 'false' : 'true');
    if (title) setAttr(button, 'title', title);
    else button.removeAttribute('title');
  }

  async function runCommand(name, args, result) {
    if (name === 'disconnect' || (name === 'set_authority' && !args.armed)) cancelManualQueue();
    if (!canCommand) {
      result.show(t('view.control.reason.noChannel'), 'error');
      return { ok: false, error: t('view.control.reason.noChannel') };
    }
    if (inFlight > 0) {
      result.show(t('view.control.reason.busy'), 'warn');
      return { ok: false, error: t('view.control.reason.busy') };
    }
    clearingLatch = name === 'clear_latch';
    inFlight += 1;
    result.show(t('view.control.result.pending'), 'unknown');
    refreshGates();
    let response;
    try {
      response = await commands.invoke(name, args);
    } catch (error) {
      response = { ok: false, error: String(error) };
    }
    inFlight -= 1;
    clearingLatch = false;
    if (response && response.ok) {
      result.show(String(response.value === undefined || response.value === null ? '' : response.value), 'ok');
    } else {
      result.show((response && response.error) || t('view.control.unknown'), 'error');
    }
    refreshGates();
    // Apply first updates the local automatic-mode state after a takeover.
    if (name !== 'apply') drainManualQueue();
    return response;
  }

  async function refreshPorts() {
    if (!canCommand) {
      connectResult.show(t('view.control.reason.noChannel'), 'error');
      return;
    }
    if (inFlight > 0) {
      connectResult.show(t('view.control.reason.busy'), 'warn');
      return;
    }
    inFlight += 1;
    refreshGates();
    connectResult.show(t('view.control.result.pending'), 'unknown');
    let response;
    try {
      response = await commands.invoke('list_ports', {});
    } catch (error) {
      response = { ok: false, error: String(error) };
    }
    inFlight -= 1;
    drainManualQueue();
    if (response && response.ok && Array.isArray(response.value)) {
      portList.replaceChildren(
        ...response.value.map((port) => h('option', { attrs: { value: String(port) } })),
      );
      portChoices.replaceChildren(...response.value.map(port => {
        const value = String(port);
        const button = actionButton(value, () => {
          if (button.disabled) return;
          portInput.value = value;
          refreshGates();
          connectButton.focus();
        });
        button.dataset.port = value;
        button.setAttribute('aria-label', t('ux.ports.choose', { port: value }));
        return button;
      }));
      setHidden(portChoices, response.value.length === 0);
      connectResult.show(
        response.value.length > 0
          ? t('view.control.connect.enumerated', { n: response.value.length })
          : t('view.control.connect.empty'),
        response.value.length > 0 ? 'ok' : 'unknown',
      );
    } else {
      portChoices.replaceChildren();
      setHidden(portChoices, true);
      connectResult.show((response && response.error) || t('view.control.unknown'), 'error');
    }
    refreshGates();
  }

  async function doConnect() {
    const gate = canCommand ? null : { reasonKey: 'view.control.reason.noChannel' };
    if (gate) {
      connectResult.show(gateText(gate), 'error');
      return;
    }
    if (linkOpen()) {
      connectResult.show(t('view.control.reason.linkOpen', { port: lastModel.link.port || DASH }), 'warn');
      return;
    }
    const port = portInput.value.trim();
    if (!port) {
      connectResult.show(t('view.control.reason.portEmpty'), 'warn');
      return;
    }
    const baudRaw = baudInput.value.trim();
    let baud = null;
    if (baudRaw !== '') {
      baud = Number(baudRaw);
      if (!Number.isInteger(baud) || baud <= 0) {
        connectResult.show(t('view.control.reason.baud'), 'warn');
        return;
      }
    }
    hideDisconnectConfirm();
    const args = { port };
    if (baud !== null) args.baud = baud;
    await runCommand('connect', args, connectResult);
  }

  function showDisconnectConfirm() {
    if (!canCommand) {
      connectResult.show(t('view.control.reason.noChannel'), 'error');
      return;
    }
    if (!linkOpen()) {
      connectResult.show(t('view.control.reason.linkClosed'), 'warn');
      return;
    }
    setHidden(confirmBox, false);
  }

  function hideDisconnectConfirm() {
    setHidden(confirmBox, true);
  }

  async function doDisconnect() {
    hideDisconnectConfirm();
    await runCommand('disconnect', {}, connectResult);
  }

  function readDuty(field) {
    const raw = field.input.value.trim();
    if (!/^\d+$/.test(raw)) return null;
    const value = Number(raw);
    if (!Number.isInteger(value) || value < 0 || value > 100) return null;
    return value;
  }

  function nextSeq() {
    // One monotonic cursor per session: a command that is refused, or two
    // commands inside the same tick, must never reuse the readback's seq.
    const sessionId = lastModel && lastModel.session ? lastModel.session.idText : null;
    if (sessionId !== seqSession) {
      seqSession = sessionId;
      seqCursor = null;
    }
    const last = lastModel && lastModel.readback ? lastModel.readback.seq : null;
    if (Number.isInteger(last) && (seqCursor === null || last >= seqCursor)) seqCursor = (last + 1) & 0xff;
    if (seqCursor === null) seqCursor = 0;
    const value = seqCursor;
    seqCursor = (seqCursor + 1) & 0xff;
    return value;
  }

  function allStopFrame() {
    return { pump_a: 0, pump_b: 0, fan: 0, switches: 0, seq: nextSeq(), self_test: false };
  }

  async function doApply(automatic = false) {
    if (!automatic) cancelManualQueue();
    const submittedEpoch = manualEpoch;
    const gate = writeGate();
    if (!gate.allowed) {
      applyResult.show(gateText(gate), 'warn');
      return;
    }
    const pumpA = readDuty(dutyA);
    const pumpB = readDuty(dutyB);
    const fan = readDuty(dutyFan);
    if (pumpA === null || pumpB === null || fan === null) {
      applyResult.show(t('view.control.apply.badDuty'), 'warn');
      return;
    }
    const submitted = [pumpA, pumpB, fan];
    const switches = currentSwitches();
    // The legacy board interprets a zero frame as a latch clear, even after a delayed write.
    if (automatic && switches === 0 && submitted.every((duty) => duty === 0)) {
      applyResult.show(t('view.control.apply.zeroExplicit'), 'warn');
      return;
    }
    if (immediateApply && auto.active) {
      const session = manualSession();
      if (!session) return;
      takeoverDialog ??= createBoardConfirmation();
      const [pumpA, pumpB, fan] = submitted.map((duty, index) =>
        `${duty}% (${switchWord(Boolean(switches & (1 << index)))})`);
      const confirmed = await takeoverDialog.confirm({
        kind: 'consequence', action: 'manual_takeover', fields: { pumpA, pumpB, fan },
      });
      if (!confirmed || submittedEpoch !== manualEpoch || !auto.active || !immediateApply ||
          session !== manualSession() || !writeGate().allowed || clearingLatch) return;
    }
    const response = await runCommand(
      'apply',
      {
        cmd: {
          pump_a: pumpA,
          pump_b: pumpB,
          fan,
          switches,
          seq: nextSeq(),
          self_test: false,
        },
      },
      applyResult,
    );
    // A manual apply (including an all-stop) is a takeover: the engine halts auto under
    // the same session lock before it judges the frame. Mirror that immediately instead
    // of waiting for the next tick.
    if (response) markAutoStopped('manual_apply');
    // Only a written frame clears the "未下发" markers; a refusal leaves the
    // page exactly as the operator entered it.
    if (response && response.ok && submittedEpoch === manualEpoch) {
      [dutyA, dutyB, dutyFan].forEach((field, index) => {
        if (readDuty(field) === submitted[index]) field.commit();
      });
    }
    if (manualQueued) drainManualQueue();
  }

  function removeHoldListeners() {
    document.removeEventListener('pointerup', onStopPointerUp, true);
    document.removeEventListener('pointercancel', onStopPointerUp, true);
  }

  function onStopPointerUp() {
    if (holdTimer !== null && holdSource === 'pointer') cancelStopHold('pointer');
  }

  // The control-page button and the top bar's stop share one hold state, so
  // both show the same pressed background and progress meter.
  const holdTargets = [holdButton, ...extraHoldButtons];

  function setHoldVisual(active) {
    for (const button of holdTargets) {
      button.classList.toggle('is-holding', active);
      if (active) button.dataset.holding = 'true';
      else delete button.dataset.holding;
    }
  }

  function isHoldKey(event) {
    return event.key === 'Enter' || event.key === ' ' || event.key === 'Spacebar';
  }

  function attachHoldKeys(button, source) {
    button.addEventListener('keydown', (event) => {
      if (!isHoldKey(event)) return;
      event.preventDefault();
      if (event.repeat) return;
      beginStopHold(source);
    });
    button.addEventListener('keyup', (event) => {
      if (!isHoldKey(event)) return;
      event.preventDefault();
      cancelStopHold(source);
    });
    button.addEventListener('blur', () => cancelStopHold(source));
  }
  attachHoldKeys(holdButton, 'key:control');
  for (const [index, button] of extraHoldButtons.entries()) attachHoldKeys(button, `key:extra-${index}`);

  function beginStopHold(source = 'pointer') {
    if (holdTimer !== null) return false;
    const gate = holdGate();
    if (!gate.allowed) {
      const text = gateText(gate);
      stopResult.show(text, 'warn');
      notify(text, 'warn');
      return false;
    }
    holdSource = source;
    stopGeneration = boardStatus?.generation;
    setHoldVisual(true);
    setText(holdHint, t('view.control.stop.holding', { ms: HOLD_MS }));
    holdTimer = window.setTimeout(fireStop, HOLD_MS);
    document.addEventListener('pointerup', onStopPointerUp, true);
    document.addEventListener('pointercancel', onStopPointerUp, true);
    return true;
  }

  function cancelStopHold(source) {
    if (holdTimer === null) return;
    if (source && holdSource && source !== holdSource) return;
    window.clearTimeout(holdTimer);
    holdTimer = null;
    holdSource = null;
    removeHoldListeners();
    setHoldVisual(false);
    setText(holdHint, t('view.control.stop.cancelled'));
    if (source) notify(t('view.control.stop.cancelled'), 'info');
  }

  async function fireStop() {
    cancelManualQueue();
    boardControls?.manualTargets?.reset();
    [dutyA, dutyB, dutyFan].forEach((field) => { field.set(0, { mark: false }); field.commit(); });
    [swA, swB, swFan].forEach(({ input }) => { input.checked = false; });
    syncSwitches();
    holdTimer = null;
    holdSource = null;
    removeHoldListeners();
    setHoldVisual(false);
    setText(holdHint, t('view.control.stop.hint'));
    if (!holdGate().allowed || stopGeneration !== boardStatus?.generation) {
      notify(t('board.unavailable'), 'warn');
      return;
    }
    if (stopGeneration === 'v2') {
      const response = await board.request('stop', {}, { consequencesConfirmed: true });
      if (response?.ok && response.value) {
        v2StopReceipt = response.value;
        if (boardRequestOutcome(board.get(), v2StopReceipt)?.state === 'pending') {
          notify(t('board.stop_queued'), 'info');
        }
        reportV2Stop(board.get());
      } else {
        notify(response?.error || t(response?.ok ? 'board.request_unconfirmed' : 'board.unavailable'),
          'danger', { sticky: true });
      }
      return;
    }
    // An all-stop must not be refused because another command is awaiting its
    // answer, so it deliberately bypasses `runCommand`'s shared busy gate and
    // talks to the backend directly. The backend serializes the two writes
    // under its turn lock and re-checks link and authority; a refusal is
    // reported as "not sent", never turned into a success here.
    if (!canCommand) {
      const reason = t('view.control.reason.noChannel');
      const text = t('view.control.stop.failed', { reason });
      stopResult.show(text, 'error');
      notify(text, 'danger', { sticky: true });
      return;
    }
    const frame = allStopFrame();
    stopResult.show(t('view.control.result.pending'), 'unknown');
    let response;
    try {
      response = await commands.invoke('apply', { cmd: frame });
    } catch (error) {
      response = { ok: false, error: String(error) };
    }
    if (response) markAutoStopped('manual_apply');
    if (response && response.ok) {
      stopResult.show(String(response.value === undefined || response.value === null ? '' : response.value), 'ok');
      notify(t('view.control.stop.sent'), 'ok');
    } else {
      const reason = (response && response.error) || t('view.control.unknown');
      const text = t('view.control.stop.failed', { reason });
      stopResult.show(text, 'error');
      notify(text, 'danger', { sticky: true });
    }
    refreshGates();
  }

  async function doClearLatch() {
    const gate = writeGate();
    if (!gate.allowed) {
      stopResult.show(gateText(gate), 'warn');
      return;
    }
    // FC2-02: `clear_latch` carries the same `0/0/0 + 0x00` shape as the
    // all-stop. Only a board that actually reports the latch may send it;
    // clicking from a non-latched state must not become a one-click all-stop.
    if (!lastModel || !lastModel.safety || lastModel.safety.ocLatched !== true) {
      stopResult.show(t('view.control.stop.clearGate'), 'warn');
      return;
    }
    // `clear_latch` only accepts 0/0/0 + switches == 0x00; `allStopFrame()`
    // supplies that shape regardless of the panel, so the operator's duty
    // inputs are zeroed only after a successful write. A refusal leaves the
    // panel exactly as entered.
    cancelManualQueue();
    const response = await runCommand('clear_latch', { cmd: allStopFrame() }, stopResult);
    if (response) markAutoStopped('manual_apply');
    if (!response || !response.ok) return;
    for (const field of [dutyA, dutyB, dutyFan]) {
      field.set(0, { mark: false });
      field.commit();
    }
    // The written frame really was 0/0/0 + switches=0x00, so the three command
    // intents are off after a successful clear. This is a mirror of the frame
    // we just wrote, never a response to the board echo: nothing here turns an
    // output back on, and the next Apply is a fresh operator decision.
    swA.input.checked = false;
    swB.input.checked = false;
    swFan.input.checked = false;
    syncSwitches();
  }

  async function doFeedforward() {
    if (!canCommand) {
      ffResult.show(t('view.control.reason.noChannel'), 'error');
      return;
    }
    if (inFlight > 0) {
      ffResult.show(t('view.control.reason.busy'), 'warn');
      return;
    }
    const raw = ffMax.value.trim();
    let maxPowerW = null;
    if (raw !== '') {
      maxPowerW = Number(raw);
      if (!Number.isFinite(maxPowerW) || maxPowerW <= 0) {
        ffResult.show(t('view.control.feedforward.badMax'), 'warn');
        return;
      }
    }
    await runCommand(
      'set_feedforward',
      { active: ffActive.input.checked, maxPowerW },
      ffResult,
    );
  }

  function refreshGates() {
    renderWorkflow();
    setAttr(connectCard.el, 'aria-busy', inFlight > 0 ? 'true' : null);
    const busy = inFlight > 0;
    const link = lastModel && lastModel.link ? lastModel.link : null;
    const hold = holdGate();
    const holdText = hold.allowed ? '' : gateText(hold);

    if (!canCommand) {
      connectReason.set(t('view.control.reason.noChannel'), 'warn');
      authorityReason.set(t('view.control.reason.noChannel'), 'warn');
      applyReason.set(t('view.control.reason.noChannel'), 'warn');
      stopReason.set(t('view.control.reason.noChannel'), 'warn');
      ffReason.set(t('view.control.reason.noChannel'), 'warn');
      autoReason.set(t('view.control.reason.noChannel'), 'warn');
    } else if (busy) {
      connectReason.set(t('view.control.reason.busy'), 'unknown');
      authorityReason.set(t('view.control.reason.busy'), 'unknown');
      applyReason.set(t('view.control.reason.busy'), 'unknown');
      // Busy never closes the hold: an all-stop stays available while another
      // command is awaiting its reply, so it gets no busy warning here.
      stopReason.set(holdText, hold.allowed ? 'unknown' : 'warn');
      ffReason.set(t('view.control.reason.busy'), 'unknown');
      autoReason.set(t('view.control.reason.busy'), 'unknown');
    } else {
      const open = Boolean(link && link.open);
      connectReason.set(
        open
          ? t('view.control.reason.linkOpen', { port: link.port || DASH })
          : t('view.control.reason.linkClosed'),
        'unknown',
      );
      authorityReason.set('', 'unknown');
      const gate = writeGate();
      const text = gate.allowed ? '' : gateText(gate);
      applyReason.set(text, gate.allowed ? 'unknown' : 'warn');
      stopReason.set(holdText, hold.allowed ? 'unknown' : 'warn');
      ffReason.set('', 'unknown');
    }

    const portReady = portInput.value.trim().length > 0;
    const baudValue = baudInput.value.trim();
    const baudReady =
      baudValue === '' || (Number.isInteger(Number(baudValue)) && Number(baudValue) > 0);
    const open = Boolean(link && link.open);
    setButtonState(
      connectButton,
      canCommand && !busy && !open && portReady && baudReady,
      !canCommand
        ? t('view.control.reason.noChannel')
        : open
          ? t('view.control.reason.linkOpen', { port: link.port || DASH })
          : !portReady
            ? t('view.control.reason.portEmpty')
            : !baudReady
              ? t('view.control.reason.baud')
              : '',
    );
    setButtonState(refreshButton, canCommand && !busy, !canCommand ? t('view.control.reason.noChannel') : '');
    setButtonState(
      disconnectButton,
      canCommand && !busy && open,
      !canCommand
        ? t('view.control.reason.noChannel')
        : !open
          ? t('view.control.reason.linkClosed')
          : '',
    );

    const settingReady = canCommand && !busy;
    setButtonState(armButton, settingReady, canCommand ? '' : t('view.control.reason.noChannel'));
    setButtonState(releaseButton, settingReady, canCommand ? '' : t('view.control.reason.noChannel'));
    setButtonState(clearAuthorityButton, settingReady, canCommand ? '' : t('view.control.reason.noChannel'));
    setButtonState(ffButton, settingReady, canCommand ? '' : t('view.control.reason.noChannel'));

    const gate = writeGate();
    setButtonState(applyButton, gate.allowed, gate.allowed ? '' : gateText(gate));
    // FC2-02: the clear action is only available while the board reports
    // `oc_latched=1`; an unknown or clear latch leaves it disabled instead of
    // letting one click send the all-stop-shaped frame.
    const latched = Boolean(lastModel && lastModel.safety && lastModel.safety.ocLatched === true);
    setButtonState(
      clearLatchButton,
      gate.allowed && latched,
      !gate.allowed ? gateText(gate) : latched ? '' : t('view.control.stop.clearGate'),
    );
    // Ordinary writes allow a newer target. A latch clear requires a fresh edit after its reply.
    const manualReady = !clearingLatch && Boolean(manualSession());
    for (const field of [dutyA, dutyB, dutyFan]) {
      field.disable(!manualReady, manualReady ? '' : gateText(gate));
    }
    for (const { input } of [swA, swB, swFan]) input.disabled = !manualReady;
    setButtonState(holdButton, hold.allowed, holdText);
    if (!hold.allowed) {
      // A hold whose link closed or whose authority was lost must not keep its
      // 800 ms timer running: clear it and say the hold was cancelled. Busy is
      // not in this condition; an in-flight reply never cancels an all-stop.
      if (holdTimer !== null) cancelStopHold();
      else setHoldVisual(false);
    }

    // Auto: enabling needs the same arm/link gate as every other write plus the frame
    // gates; disabling needs only a command channel because stopping needs no arm. The
    // engine judges all of it again and its refusal is shown verbatim.
    const autoMode = currentAutoMode();
    const autoDisable =
      autoMode === 'host_auto' || (autoMode === 'unconfirmed' && auto.active);
    if (autoDisable) {
      setButtonState(
        autoToggle,
        canCommand && !busy,
        !canCommand
          ? t('view.control.reason.noChannel')
          : busy
            ? t('view.control.reason.busy')
            : '',
      );
      if (canCommand && !busy) autoReason.set('', 'unknown');
    } else {
      const autoGate = autoEnableGate();
      setButtonState(autoToggle, autoGate.allowed, autoGate.allowed ? '' : gateText(autoGate));
      if (canCommand && !busy) {
        autoReason.set(autoGate.allowed ? '' : gateText(autoGate), autoGate.allowed ? 'unknown' : 'warn');
      }
    }
    if (canCommand && busy) autoReason.set(t('view.control.reason.busy'), 'unknown');
    if (!canCommand) autoReason.set(t('view.control.reason.noChannel'), 'warn');
    renderAuto();
  }

  // Update ----------------------------------------------------------------
  let prefilledPort = false;

  function update(model) {
    setModel(model);
    const link = model.link;
    const auth = model.authority || authOf();
    const secure = model.safety || { ocLatched: null };

    setText(
      linkLine,
      link.open && link.port
        ? t('view.control.connect.current', { port: link.port, baud: link.baud === null ? DASH : link.baud })
        : t('view.control.connect.currentNone'),
    );
    if (!prefilledPort && link.open && link.port) {
      portInput.value = link.port;
      if (link.baud !== null && typeof link.baud === 'number') baudInput.value = String(link.baud);
      prefilledPort = true;
    }

    setText(authIntent, t('view.control.authority.intent', { value: t(auth.intentKey || 'authority.intent.unknown') }));
    setText(authArmed, t('view.control.authority.armed', { value: auth.armed ? t('view.control.yes') : t('view.control.no') }));
    setText(
      authReleased,
      t('view.control.authority.released', { value: auth.released ? t('view.control.yes') : t('view.control.no') }),
    );
    setText(authVerdict, t('view.control.authority.verdict', { value: t(auth.verdictKey || 'authority.verdict.unknown') }));
    setText(authAge, t('view.control.authority.age', { age: auth.ageText || DASH }));
    setTone(authVerdict, auth.tone || 'unknown');

    setText(
      latchLine,
      t('view.control.stop.latch', {
        state:
          secure.ocLatched === true
            ? t('view.control.yes')
            : secure.ocLatched === false
              ? t('view.control.no')
              : t('view.control.unknown'),
      }),
    );

    if (!canCommand) {
      notice.update({ title: t('view.control.nochannel.title'), body: t('view.control.nochannel.body'), tone: 'warn' });
    } else if (model.mock) {
      notice.update({ title: t('view.control.mock.title'), body: t('view.control.mock.body'), tone: 'warn' });
    } else {
      notice.update({ title: t('view.control.notice.title'), body: t('view.control.notice.body'), tone: 'unknown' });
    }

    // Board switch echo is read-only: this only prints status-flag bits and the
    // last written switches byte; it never writes a checkbox (no auto re-enable).
    renderSwitches();
    refreshGates();
  }

  function destroy() {
    cancelManualQueue();
    takeoverDialog?.destroy();
    boardControls?.manualTargets?.destroy();
    if (holdTimer !== null) {
      window.clearTimeout(holdTimer);
      holdTimer = null;
    }
    holdSource = null;
    removeHoldListeners();
    setHoldVisual(false);
  }

  function reportV2Stop(status) {
    const outcome = boardRequestOutcome(status, v2StopReceipt);
    if (!outcome || outcome.state === 'pending') return;
    v2StopReceipt = null;
    if (outcome.state === 'succeeded') {
      notify(t('board.stop_confirmed'), 'ok');
    } else {
      const key = `board.error.${outcome.error}`;
      const reason = hasKey(key) ? t(key) : outcome.error || t('board.request_unconfirmed');
      notify(t('view.control.stop.failed', { reason }), 'danger', { sticky: true });
    }
  }

  function updateBoard(status, prefs) {
    boardStatus = status;
    if (!canUseLegacyBoard(status)) cancelManualQueue();
    reportV2Stop(status);
    boardConnection?.update(status);
    boardControls?.update(status);
    const hideLegacy = !canUseLegacyBoard(status);
    const v2 = status?.generation === 'v2';
    setText(disconnectRule, t(status?.generation === 'v2' ? 'board.disconnect_rule' : 'view.control.connect.confirmBody'));
    for (const card of [authorityCard, applyCard, autoCard, stopCard, legacyDiagnostics]) setHidden(card.el, hideLegacy);
    setHidden(workflow, hideLegacy);
    setHidden(boardOperation, !v2);
    setHidden(boardControls?.manual, !v2);
    setHidden(boardControls?.automatic, !v2);
    setHidden(boardDiagnostics?.el, !v2);
    if (v2) boardDiagnostics?.update(status, prefs);
    tabs.setAvailable(!hideLegacy || v2 ? Object.keys(sections) : ['operation']);
    setHidden(notice.el, status?.generation === 'v2');
    grid.classList.toggle('board-single-column', hideLegacy);
    if (holdTimer !== null && (!holdGate().allowed || stopGeneration !== status?.generation)) cancelStopHold();
    refreshGates();
  }

  /**
   * Store the newest model even while the control page is hidden, so the
   * global F8 hold judges the current link/authority instead of a stale page.
   * DOM work still happens only in `update` (the active view).
   */
  function setModel(model) {
    if (model.safety?.ocLatched === true &&
        (lastModel?.safety?.ocLatched !== true || manualQueued || manualTimer !== null)) {
      cancelManualQueue();
    }
    lastModel = model;
    const endpoint = model.link.open && canUseLegacyBoard(boardStatus)
      ? `${model.rpm.sessionId}:${model.link.port}`
      : null;
    if (manualDraftEndpoint !== null && endpoint !== manualDraftEndpoint) {
      cancelManualQueue();
      manualDraftInitialized = false;
      for (const field of [dutyA, dutyB, dutyFan]) {
        field.set(0, { mark: false });
        field.commit();
      }
      for (const { input } of [swA, swB, swFan]) input.checked = false;
      syncSwitches();
      applyResult.clear();
    }
    manualDraftEndpoint = endpoint;
    const currentIdentity = manualSession();
    if (legacyIdentity !== currentIdentity) {
      cancelManualQueue();
      legacyIdentity = currentIdentity;
    }
    if (!manualDraftInitialized && currentIdentity) {
      const values = model.readback?.rows.map((entry) => entry.written ?? entry.applied);
      const mask = model.switches?.lastCommand ?? model.switches?.echoByte;
      if (values?.length === 3 && values.every((value) => Number.isInteger(value) && value >= 0 && value <= 100) && Number.isInteger(mask)) {
        [dutyA, dutyB, dutyFan].forEach((field, index) => { field.set(values[index], { mark: false }); field.commit(); });
        [swA, swB, swFan].forEach((field, index) => { field.input.checked = Boolean(mask & (1 << index)); });
        syncSwitches();
        manualDraftInitialized = true;
      }
    }
    // Keep the auto belief current while the page is hidden: link/authority closures and
    // the engine's auto stop sentence are live facts, and the mode must be truthful when
    // the operator returns. DOM work still happens only in `update`.
    const wasAutomatic = auto.active;
    observeAuto(model);
    if (wasAutomatic && !auto.active) cancelManualQueue();
    // The hold gate is global (the top-bar stop and F8 are live on every
    // page). If link or authority closes while a hold is counting, cancel the
    // timer even when this page is hidden; the 800 ms frame must not be sent
    // under a closed gate. Busy is not part of this gate: a pending reply must
    // not cancel an all-stop.
    if (holdTimer !== null && !holdGate().allowed) cancelStopHold();
  }

  return {
    el,
    boardSettings: boardControls?.settings,
    feedforwardSettings: feedCard.el,
    update,
    setModel,
    setManualOverride(active) {
      manualOverride = active;
      refreshGates();
    },
    updateBoard,
    updateDisplayPrefs(prefs) {
      if (immediateApply && prefs?.immediateApply !== true) cancelManualQueue();
      immediateApply = prefs?.immediateApply === true;
      boardControls?.updateDisplayPrefs?.(prefs);
      if (boardStatus?.generation === 'v2') boardDiagnostics?.update(boardStatus, prefs);
    },
    focusSection,
    destroy,
    beginStopHold,
    cancelStopHold,
  };
}
