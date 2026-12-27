/**
 * Service mode (M2-CONTRACT §7.7, D3/D12).
 *
 * `dissect` / `replay` / `inject_bad_ctrl` exist only behind an explicit entry
 * and a persistent banner; they are not first-level navigation. `replay` and
 * `inject_bad_ctrl` need a second click inside five seconds — the first click
 * only arms the button. The backend's refusals are shown verbatim; nothing here
 * retries, guesses a frame or reports a write that did not happen.
 */
import { t } from '../i18n/index.js';
import { createCard, createTag } from './components.js';
import { h, setHidden, setText, setTone } from './dom.js';

const TWO_STEP_MS = 5000;

export function createServiceView({ commands = null, onModeChange = null, onOverrideChange = () => {} } = {}) {
  const canCommand = Boolean(commands && typeof commands.invoke === 'function');
  const modeChanged = typeof onModeChange === 'function' ? onModeChange : () => {};
  let active = false;
  let v2 = false;
  let armed = null; // 'replay' | 'inject'
  let armTimer = null;
  let enterTimer = null;
  // FS2-02: only operator commands are counted here. The 400 ms run poll is
  // background traffic and must never make a cancel or an exit answer "busy".
  let userInFlight = 0;
  let runArm = null;
  let runArmTimer = null;
  let runRefreshTimer = null;
  let exiting = false;
  let overrideActive = false;
  let overridePending = false;
  let overrideConfirmTimer = null;
  let overrideRequest = 0;
  let fallbackLoaded = false;
  let fallbackSaving = false;

  const entryCard = createCard(t('service.entry.title'), {
    sub: t('service.entry.sub'),
    className: 'service-entry',
  });
  const entryResult = h('p', { class: 'control-result', attrs: { role: 'status' } });
  setHidden(entryResult, true);
  const entryHint = h('p', { class: 'control-note' });
  const enterButton = h('button', {
    id: 'service-enter',
    class: 'button button--ghost',
    attrs: { type: 'button' },
    text: t('service.entry.action'),
    on: { click: () => pressEnter() },
  });
  entryCard.body.append(
    h('p', { class: 'card-copy', text: t('service.entry.body') }),
    h('div', { class: 'control-actions' }, [enterButton]),
    entryHint,
    entryResult,
  );

  const panelCard = createCard(t('service.panel.title'), {
    className: 'service-panel',
  });
  panelCard.setBadge(createTag(t('service.panel.badge'), 'warn'));

  const modeHint = h('p', { class: 'control-note' });
  const wireList = h('div', { class: 'service-wire' });
  const refreshButton = h('button', {
    class: 'button button--ghost',
    attrs: { type: 'button' },
    text: t('service.panel.refresh'),
    on: { click: () => refreshWire() },
  });
  const indexInput = h('input', {
    id: 'service-index',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: '0', step: '1', inputmode: 'numeric', placeholder: '0' },
  });
  const indexField = h('label', { class: 'control-field', attrs: { for: 'service-index' } }, [
    h('span', { class: 'control-field-label', text: t('service.panel.index') }),
    indexInput,
  ]);
  const dissectButton = h('button', {
    class: 'button',
    attrs: { type: 'button' },
    text: t('service.panel.dissect'),
    on: { click: () => doDissect() },
  });
  const replayButton = h('button', {
    class: 'button button--danger',
    attrs: { type: 'button' },
    text: t('service.panel.replay'),
    on: { click: () => pressReplay() },
  });
  const injectButton = h('button', {
    class: 'button button--danger',
    attrs: { type: 'button' },
    text: t('service.panel.inject'),
    on: { click: () => pressInject() },
  });
  const armHint = h('p', { class: 'control-note', data: { explain: 'true' } });
  setHidden(armHint, true);
  const resultEl = h('pre', { class: 'service-json' });
  setHidden(resultEl, true);
  // M4-S6: read-only self-test + run cancellation. Neither button is bench/verify
  // (D12 keeps those out of primary navigation and S7 owns their entry).
  const selfTestButton = h('button', {
    id: 'service-self-test',
    class: 'button',
    attrs: { type: 'button' },
    text: t('service.selftest.run'),
    on: { click: () => doSelfTest() },
  });
  const stopRunButton = h('button', {
    id: 'service-stop-run',
    class: 'button button--danger',
    attrs: { type: 'button' },
    text: t('service.stoprun.action'),
    on: { click: () => doStopRun() },
  });
  const selfTestSummary = h('p', { class: 'control-note service-selftest-summary' });
  setHidden(selfTestSummary, true);
  const selfTestList = h('div', { class: 'service-checks' });
  setHidden(selfTestList, true);
  // M4-S7: scripted bench + read-only verify. Both live inside the service panel
  // only (D12); the first click arms, the second invokes with `confirm: true`
  // (the service-mode attestation the backend requires).
  const benchPa = h('input', {
    id: 'service-bench-pa',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: '0', max: '100', step: '1', inputmode: 'numeric', value: '50' },
  });
  const benchPb = h('input', {
    id: 'service-bench-pb',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: '0', max: '100', step: '1', inputmode: 'numeric', value: '50' },
  });
  const benchFan = h('input', {
    id: 'service-bench-fan',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: '0', max: '100', step: '1', inputmode: 'numeric', value: '50' },
  });
  const benchDuration = h('input', {
    id: 'service-bench-duration',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: '1', max: '60', step: '1', inputmode: 'numeric', value: '1' },
  });
  const benchButton = h('button', {
    id: 'service-run-bench',
    class: 'button',
    attrs: { type: 'button' },
    text: t('service.runs.startBench'),
    on: { click: () => pressBench() },
  });
  const verifyButton = h('button', {
    id: 'service-run-verify',
    class: 'button',
    attrs: { type: 'button' },
    text: t('service.runs.startVerify'),
    on: { click: () => pressVerify() },
  });
  const overrideButton = h('button', {
    id: 'service-manual-override',
    class: 'button button--danger',
    attrs: { type: 'button', 'aria-pressed': 'false', 'aria-describedby': 'service-override-details' },
    text: t('service.override.enable'),
    on: { click: () => void pressOverride() },
  });
  const overrideResult = h('p', { class: 'control-note', attrs: { role: 'status' } });
  setHidden(overrideResult, true);
  const fallbackFields = [
    { key: 'pump_a', label: 'service.runs.benchPa' },
    { key: 'pump_b', label: 'service.runs.benchPb' },
    { key: 'fan', label: 'service.runs.benchFan' },
  ].map(({ key, label }) => {
    const input = h('input', {
      id: `service-fallback-${key}`,
      class: 'control-input control-input--num',
      attrs: { type: 'number', min: '0', max: '100', step: '1', inputmode: 'numeric' },
      on: { input: updateFallbackFields },
    });
    const field = h('label', { class: 'control-field' }, [
      h('span', { class: 'control-field-label', text: t(label) }), input,
    ]);
    return { key, input, field };
  });
  const fallbackResult = h('p', { id: 'service-fallback-result', class: 'control-note', attrs: { role: 'status' } });
  setHidden(fallbackResult, true);
  const saveFallback = h('button', {
    id: 'service-save-fallback',
    class: 'button',
    attrs: { type: 'button' },
    text: t('service.fallback.save'),
    on: { click: () => void saveFallbackDuties() },
  });
  updateFallbackFields();
  const runResult = h('p', { class: 'control-result', attrs: { role: 'status' } });
  setHidden(runResult, true);
  const runList = h('div', { class: 'service-runs' });
  runList.replaceChildren(h('p', { class: 'control-note', text: t('service.runs.empty') }));
  const exitButton = h('button', {
    class: 'button button--ghost',
    attrs: { type: 'button' },
    text: t('service.panel.exit'),
    on: { click: () => exit() },
  });

  panelCard.body.append(
    modeHint,
    h('p', { class: 'control-field-label', text: t('service.override.title') }),
    h('p', { id: 'service-override-details', class: 'control-note', text: t('service.override.body') }),
    h('div', { class: 'control-actions' }, [overrideButton]),
    overrideResult,
    h('p', { class: 'control-field-label', text: t('service.fallback.title') }),
    h('p', { class: 'control-note', text: t('service.fallback.body') }),
    h('div', { class: 'control-form control-form--3' }, fallbackFields.map(({ field }) => field)),
    h('div', { class: 'control-actions' }, [saveFallback]),
    fallbackResult,
    h('p', { class: 'control-field-label', text: t('service.selftest.title') }),
    h('p', { class: 'control-note', data: { explain: 'true' }, text: t('service.selftest.body') }),
    h('div', { class: 'control-actions' }, [selfTestButton, stopRunButton]),
    selfTestSummary,
    selfTestList,
    h('p', { class: 'control-field-label', text: t('service.runs.title') }),
    h('p', { class: 'control-note', data: { explain: 'true' }, text: t('service.runs.body') }),
    h('div', { class: 'control-form control-form--3' }, [
      h('label', { class: 'control-field', attrs: { for: 'service-bench-pa' } }, [
        h('span', { class: 'control-field-label', text: t('service.runs.benchPa') }),
        benchPa,
      ]),
      h('label', { class: 'control-field', attrs: { for: 'service-bench-pb' } }, [
        h('span', { class: 'control-field-label', text: t('service.runs.benchPb') }),
        benchPb,
      ]),
      h('label', { class: 'control-field', attrs: { for: 'service-bench-fan' } }, [
        h('span', { class: 'control-field-label', text: t('service.runs.benchFan') }),
        benchFan,
      ]),
    ]),
    h('div', { class: 'control-form control-form--3' }, [
      h('label', { class: 'control-field', attrs: { for: 'service-bench-duration' } }, [
        h('span', { class: 'control-field-label', text: t('service.runs.benchDuration') }),
        benchDuration,
      ]),
      h('div', { class: 'control-actions' }, [benchButton, verifyButton]),
    ]),
    runResult,
    runList,
    h('div', { class: 'service-wire-head' }, [
      h('span', { class: 'control-field-label', text: t('service.panel.wire') }),
      refreshButton,
    ]),
    wireList,
    h('div', { class: 'control-form control-form--3' }, [indexField]),
    h('div', { class: 'control-actions' }, [dissectButton, replayButton, injectButton]),
    armHint,
    h('p', { class: 'control-field-label', text: t('service.panel.result') }),
    resultEl,
    h('div', { class: 'control-actions' }, [exitButton]),
  );
  setHidden(panelCard.el, true);

  function updateFallbackFields() {
    for (const { input } of fallbackFields) input.disabled = !fallbackLoaded || fallbackSaving;
    saveFallback.disabled = !fallbackLoaded || fallbackSaving || fallbackFields.some(({ input }) => readDuty(input) === null);
  }

  function adoptFallback(value) {
    if (!value || fallbackFields.some(({ key }) => !Number.isInteger(value[key]) || value[key] < 0 || value[key] > 100)) return false;
    for (const { key, input } of fallbackFields) input.value = String(value[key]);
    fallbackLoaded = true;
    updateFallbackFields();
    return true;
  }

  async function saveFallbackDuties() {
    if (!active || v2 || exiting || saveFallback.disabled) return;
    const duties = Object.fromEntries(fallbackFields.map(({ key, input }) => [key, readDuty(input)]));
    fallbackSaving = true;
    updateFallbackFields();
    const response = await invokeService('set_host_fallback', { duties, confirm: true }, { silent: true });
    fallbackSaving = false;
    const saved = response?.ok && adoptFallback(response.value);
    setText(fallbackResult, saved ? t('service.fallback.saved')
      : t('service.fallback.error', { reason: response?.error || t('view.control.unknown') }));
    setTone(fallbackResult, saved ? 'ok' : 'warn');
    setHidden(fallbackResult, false);
    updateFallbackFields();
  }

  function updateOverrideButton() {
    overrideButton.disabled = overridePending;
    overrideButton.setAttribute('aria-pressed', String(overrideActive));
    setText(overrideButton, t(overrideActive ? 'service.override.disable'
      : overrideConfirmTimer !== null ? 'service.override.confirm' : 'service.override.enable'));
  }

  function setOverrideState(next) {
    if (next === overrideActive) return;
    overrideActive = next;
    benchButton.disabled = next;
    onOverrideChange(next);
    updateOverrideButton();
  }

  function resetOverrideConfirm() {
    if (overrideConfirmTimer !== null) window.clearTimeout(overrideConfirmTimer);
    overrideConfirmTimer = null;
    updateOverrideButton();
  }

  async function writeOverride(next) {
    overrideRequest += 1;
    overridePending = true;
    resetOverrideConfirm();
    const response = await invokeService('set_manual_override', { active: next, confirm: next }, { silent: true, urgent: !next });
    overridePending = false;
    if (response?.ok && response.value === next) {
      setOverrideState(next);
      setHidden(overrideResult, true);
      updateOverrideButton();
      if (next) scheduleRefresh(0);
      return true;
    }
    setText(overrideResult, t('service.override.error', { reason: runReasonText(response?.error) }));
    setTone(overrideResult, 'warn');
    setHidden(overrideResult, false);
    updateOverrideButton();
    return false;
  }

  async function pressOverride() {
    if (!active || exiting || v2 || overridePending) return;
    if (!overrideActive && overrideConfirmTimer === null) {
      overrideConfirmTimer = window.setTimeout(resetOverrideConfirm, TWO_STEP_MS);
      updateOverrideButton();
      return;
    }
    await writeOverride(!overrideActive);
  }

  function showEntryResult(text, tone = 'unknown') {
    setText(entryResult, text || '');
    setTone(entryResult, tone);
    setHidden(entryResult, !text);
  }

  function showResult(text, tone = 'unknown') {
    setText(resultEl, text || '');
    setTone(resultEl, tone);
    setHidden(resultEl, !text);
  }

  function resetArm() {
    armed = null;
    if (armTimer !== null) {
      window.clearTimeout(armTimer);
      armTimer = null;
    }
    setText(replayButton, t('service.panel.replay'));
    setText(injectButton, t('service.panel.inject'));
    setHidden(armHint, true);
  }

  function armTwoStep(kind) {
    if (armed === kind) {
      resetArm();
      return true;
    }
    resetArm();
    armed = kind;
    setText(replayButton, kind === 'replay' ? t('service.panel.armReplay') : t('service.panel.replay'));
    setText(injectButton, kind === 'inject' ? t('service.panel.armInject') : t('service.panel.inject'));
    setHidden(armHint, false);
    setText(armHint, t('service.panel.armed'));
    armTimer = window.setTimeout(resetArm, TWO_STEP_MS);
    return false;
  }

  function readIndex() {
    const raw = indexInput.value.trim();
    if (!/^\d+$/.test(raw)) {
      showResult(t('service.panel.badIndex'), 'warn');
      return null;
    }
    const value = Number(raw);
    if (!Number.isSafeInteger(value) || value < 0) {
      showResult(t('service.panel.badIndex'), 'warn');
      return null;
    }
    return value;
  }

  /**
   * FS2-02: `polling` marks the background `engine_mode` poll and `urgent` marks
   * the two safety-adjacent calls (`stop_run`, and the reads/writes exit owes).
   * Neither takes the busy gate: the backend already serializes commands under
   * its own turn lock, so a cancel may wait behind one reply but must never be
   * discarded because another command is awaiting its answer — the same rule
   * `control.js::holdGate` applies to all-stop. The busy word is left to the
   * replay/inject/bench-style clicks, where dropping a reply would lose the
   * operator's answer and reset the arm state underneath them.
   */
  async function invokeService(name, args, { silent = false, polling = false, urgent = false } = {}) {
    if (!canCommand) {
      showResult(t('view.control.reason.noChannel'), 'error');
      return { ok: false, error: t('view.control.reason.noChannel') };
    }
    if (!polling && !urgent && userInFlight > 0) {
      showResult(t('view.control.reason.busy'), 'warn');
      return { ok: false, error: t('view.control.reason.busy') };
    }
    if (!polling) {
      userInFlight += 1;
      refreshButton.disabled = true;
    }
    if (!silent) showResult(t('view.control.result.pending'), 'unknown');
    let response;
    try {
      response = await commands.invoke(name, args);
    } catch (error) {
      response = { ok: false, error: String(error) };
    }
    if (!polling) {
      userInFlight -= 1;
      if (userInFlight === 0) refreshButton.disabled = false;
    }
    return response;
  }

  function present(response) {
    if (!response || response.ok !== true) {
      showResult((response && response.error) || t('view.control.unknown'), 'error');
      return false;
    }
    const value = response.value;
    if (value && typeof value === 'object' && typeof value.error === 'string') {
      showResult(value.error, 'error');
      return false;
    }
    try {
      showResult(JSON.stringify(value, null, 2), 'ok');
    } catch {
      showResult(String(value), 'ok');
    }
    return true;
  }

  async function doDissect() {
    const index = readIndex();
    if (index === null) return;
    present(await invokeService('dissect', { index }));
  }

  async function doReplay() {
    const index = readIndex();
    if (index === null) return;
    const ok = present(await invokeService('replay', { index }));
    if (ok) refreshWire(false);
  }

  async function doInject() {
    const ok = present(await invokeService('inject_bad_ctrl', {}));
    if (ok) refreshWire(false);
  }

  function pressReplay() {
    if (!armTwoStep('replay')) return;
    doReplay();
  }

  function pressInject() {
    if (!armTwoStep('inject')) return;
    doInject();
  }

  function resetSelfTest() {
    setText(selfTestSummary, '');
    setTone(selfTestSummary, 'unknown');
    setHidden(selfTestSummary, true);
    selfTestList.replaceChildren();
    setHidden(selfTestList, true);
  }

  function showSelfTestSummary(text, tone = 'unknown') {
    setText(selfTestSummary, text || '');
    setTone(selfTestSummary, tone);
    setHidden(selfTestSummary, !text);
  }

  function checkTone(status) {
    if (status === 'pass') return 'ok';
    if (status === 'fail') return 'error';
    return 'warn';
  }

  function renderSelfTest(report) {
    if (!report || typeof report !== 'object') {
      showSelfTestSummary(t('service.selftest.badReply'), 'warn');
      return;
    }
    const checks = Array.isArray(report.checks) ? report.checks : [];
    const state = String(report.state || 'unknown');
    const passes = Number(report.passes) || 0;
    const failures = Number(report.failures) || 0;
    const unsupported = Number(report.unsupported) || 0;
    const writes = Number(report.writes_emitted) || 0;
    const stateKey = hasState(state) ? `service.selftest.state.${state}` : 'service.selftest.state.unknown';
    const tone = failures > 0 ? 'error' : unsupported > 0 ? 'warn' : 'ok';
    showSelfTestSummary(
      t('service.selftest.summary', {
        state: t(stateKey),
        passes,
        failures,
        unsupported,
        writes,
      }),
      tone,
    );
    if (checks.length === 0) {
      selfTestList.replaceChildren(
        h('p', { class: 'control-note', text: t('service.selftest.noChecks') }),
      );
    } else {
      selfTestList.replaceChildren(
        ...checks.map((check) => {
          const status = ['pass', 'fail', 'unsupported'].includes(String(check.status))
            ? String(check.status)
            : 'unsupported';
          return h('div', { class: 'service-check-row' }, [
            h('span', { class: 'service-check-name', text: t(`service.check.${check.id}`) }),
            h('span', {
              class: `service-check-status service-check-status--${status}`,
              text: t(`service.selftest.status.${status}`),
            }),
            h('span', { class: 'service-check-detail', text: String(check.detail || '') }),
          ]);
        }),
      );
    }
    setHidden(selfTestList, false);
  }

  function hasState(state) {
    return state === 'completed' || state === 'cancelled';
  }

  async function doSelfTest() {
    showSelfTestSummary(t('service.selftest.pending'), 'unknown');
    resetCheckList();
    const response = await invokeService('self_test', {}, { silent: true });
    if (!response || response.ok !== true) {
      showSelfTestSummary((response && response.error) || t('view.control.unknown'), 'error');
      return;
    }
    const value = response.value;
    if (value && typeof value === 'object' && typeof value.error === 'string') {
      showSelfTestSummary(value.error, 'error');
      return;
    }
    renderSelfTest(value);
  }

  async function doStopRun() {
    showSelfTestSummary(t('service.stoprun.pending'), 'unknown');
    const response = await invokeService('stop_run', {}, { silent: true, urgent: true });
    if (!response || response.ok !== true) {
      showSelfTestSummary((response && response.error) || t('view.control.unknown'), 'error');
      return;
    }
    const value = response.value || {};
    const reason = String(value.reason || 'nothing_running');
    const reasonKey = hasStopReason(reason)
      ? `service.stoprun.reason.${reason}`
      : 'service.stoprun.reason.unknown';
    showSelfTestSummary(
      t('service.stoprun.result', { reason: t(reasonKey) }),
      value.accepted === true ? 'ok' : 'error',
    );
    refreshRuns();
  }

  function hasStopReason(reason) {
    return reason === 'cancelled' || reason === 'nothing_running' || reason === 'already_stopping';
  }

  // M4-S7 run controls -----------------------------------------------------
  const RUN_REASONS = new Set([
    'service-mode-required',
    'bench-duty-invalid',
    'bench-duration-invalid',
    'no-command-channel',
    'run-in-progress',
    'link-not-open',
    'not-armed',
    'released',
    'telemetry-missing',
    'telemetry-stale',
    'sensors-invalid',
    'latch-set',
    'auto-active',
    'auto-unknown',
    'switches-open',
    'owner-fallback',
    'all-stop-observed',
    'session-changed',
    'write-failed',
    'manual-override-active',
  ]);
  const RUN_STATES = new Set(['completed', 'cancelled', 'aborted', 'failed']);
  const RUN_PHASES = new Set([
    'pending',
    'preflight',
    'ramp_up',
    'soak',
    'ramp_down',
    'baseline',
    'arrival',
    'sensors',
    'state_line',
    'report',
    'done',
  ]);

  function showRunResult(text, tone = 'unknown') {
    setText(runResult, text || '');
    setTone(runResult, tone);
    setHidden(runResult, !text);
  }

  function resetRunArm() {
    runArm = null;
    if (runArmTimer !== null) {
      window.clearTimeout(runArmTimer);
      runArmTimer = null;
    }
    setText(benchButton, t('service.runs.startBench'));
    setText(verifyButton, t('service.runs.startVerify'));
  }

  function armRun(kind) {
    if (runArm === kind) return true;
    resetRunArm();
    runArm = kind;
    setText(benchButton, kind === 'bench' ? t('service.runs.armBench') : t('service.runs.startBench'));
    setText(verifyButton, kind === 'verify' ? t('service.runs.armVerify') : t('service.runs.startVerify'));
    runArmTimer = window.setTimeout(resetRunArm, TWO_STEP_MS);
    return false;
  }

  function readDuty(input) {
    const raw = String(input.value || '').trim();
    if (!/^\d+$/.test(raw)) return null;
    const value = Number(raw);
    if (!Number.isInteger(value) || value < 0 || value > 100) return null;
    return value;
  }

  function readDuration() {
    const raw = String(benchDuration.value || '').trim();
    if (!/^\d+$/.test(raw)) return null;
    const value = Number(raw);
    if (!Number.isInteger(value) || value < 1 || value > 60) return null;
    return value;
  }

  function runReasonText(reason) {
    return RUN_REASONS.has(reason)
      ? t(`service.runs.reason.${reason}`)
      : String(reason || t('service.runs.reason.unknown'));
  }

  function handleRunReply(response) {
    if (!response || response.ok !== true) {
      showRunResult((response && response.error) || t('view.control.unknown'), 'error');
      return;
    }
    const value = response.value;
    if (value && typeof value === 'object' && typeof value.error === 'string') {
      showRunResult(value.error, 'error');
      return;
    }
    if (!value || value.accepted !== true) {
      const reason = value && value.reason ? String(value.reason) : 'unknown';
      showRunResult(t('service.runs.refused', { reason: runReasonText(reason) }), 'warn');
      return;
    }
    showRunResult(t('service.runs.accepted', { run: Number(value.run_id) || '—' }), 'ok');
    refreshRuns();
  }

  async function doRunBench() {
    if (!active || v2 || exiting || overrideActive) return;
    resetRunArm();
    const pa = readDuty(benchPa);
    const pb = readDuty(benchPb);
    const fan = readDuty(benchFan);
    if (pa === null || pb === null || fan === null) {
      showRunResult(t('service.runs.badDuty'), 'warn');
      return;
    }
    const duration = readDuration();
    if (duration === null) {
      showRunResult(t('service.runs.badDuration'), 'warn');
      return;
    }
    showRunResult(t('service.runs.pending'), 'unknown');
    const response = await invokeService(
      'run_bench',
      { duty: { pa, pb, fn_duty: fan }, duration_s: duration, confirm: true },
      { silent: true },
    );
    handleRunReply(response);
  }

  async function doRunVerify() {
    showRunResult(t('service.runs.pending'), 'unknown');
    const response = await invokeService('run_verify', { confirm: true }, { silent: true });
    handleRunReply(response);
  }

  function pressBench() {
    if (!armRun('bench')) return;
    void doRunBench();
  }

  function pressVerify() {
    if (!armRun('verify')) return;
    doRunVerify();
  }

  function runTone(state) {
    if (state === 'completed') return 'ok';
    if (state === 'failed') return 'error';
    if (state === 'cancelled' || state === 'aborted') return 'warn';
    return 'unknown';
  }

  function renderRunRow(entry, recent) {
    const kindKey = `service.runs.kind.${entry.kind || 'unknown'}`;
    const phase = RUN_PHASES.has(String(entry.phase)) ? String(entry.phase) : 'pending';
    const progress = Math.max(0, Math.min(100, Number(entry.progress) || 0));
    const frames = Number(entry.frames) || 0;
    const writes = Number(entry.writes_emitted) || 0;
    const row = h('div', {
      class: recent
        ? 'service-run-row service-run-row--recent'
        : 'service-run-row service-run-row--running',
      data: { tone: recent ? runTone(String(entry.state)) : 'unknown' },
    }, [
      h('span', { class: 'service-run-kind', text: t(kindKey) }),
      h('span', {
        class: 'service-run-phase',
        text: recent
          ? t('service.runs.state.' + (RUN_STATES.has(String(entry.state)) ? String(entry.state) : 'unknown'))
          : t(`service.runs.phase.${phase}`),
      }),
      h('span', {
        class: 'service-run-meta',
        text: recent
          ? t('service.runs.recentRow', {
              kind: t(kindKey),
              state: t(
                'service.runs.state.' +
                  (RUN_STATES.has(String(entry.state)) ? String(entry.state) : 'unknown'),
              ),
              phase: t(`service.runs.phase.${phase}`),
              writes,
            })
          : t('service.runs.row', {
              kind: t(kindKey),
              phase: t(`service.runs.phase.${phase}`),
              progress,
              frames,
              writes,
            }),
      }),
    ]);
    const bar = h('div', { class: 'service-run-bar' });
    bar.style.width = `${progress}%`;
    row.appendChild(h('div', { class: 'service-run-track' }, [bar]));
    if (recent && entry.detail) {
      row.appendChild(h('span', { class: 'service-run-detail', text: String(entry.detail) }));
    }
    return row;
  }

  function renderRuns(service) {
    const data = service && typeof service === 'object' ? service : {};
    const running = Array.isArray(data.running) ? data.running : [];
    const recent = Array.isArray(data.recent) ? data.recent.slice(0, 5) : [];
    if (running.length === 0 && recent.length === 0) {
      runList.replaceChildren(h('p', { class: 'control-note', text: t('service.runs.empty') }));
      return;
    }
    const blocks = [];
    if (running.length > 0) {
      blocks.push(h('p', { class: 'control-field-label', text: t('service.runs.running') }));
      blocks.push(...running.map((entry) => renderRunRow(entry, false)));
    }
    if (recent.length > 0) {
      blocks.push(h('p', { class: 'control-field-label', text: t('service.runs.recent') }));
      blocks.push(...recent.map((entry) => renderRunRow(entry, true)));
    }
    runList.replaceChildren(...blocks);
  }

  function scheduleRefresh(delayMs) {
    if (!active) return;
    if (runRefreshTimer !== null) window.clearTimeout(runRefreshTimer);
    runRefreshTimer = window.setTimeout(() => {
      runRefreshTimer = null;
      refreshRuns();
    }, delayMs);
  }

  async function refreshRuns({ announce = false } = {}) {
    if (!active) return;
    // FS2-02: this read runs every 400 ms while a job is alive, so it is
    // background traffic, not an operator command (see `invokeService`).
    const request = overrideRequest;
    const response = await invokeService('engine_mode', {}, { silent: true, polling: true });
    if (!active) return;
    if (!response || response.ok !== true) {
      if (announce) {
        showRunResult((response && response.error) || t('view.control.unknown'), 'error');
      }
      if (overrideActive) scheduleRefresh(400);
      return;
    }
    const value = response.value || {};
    if (request === overrideRequest && !overridePending && typeof value.manual_override === 'boolean') {
      setOverrideState(value.manual_override);
    }
    if (!fallbackLoaded) adoptFallback(value.host_auto_fallback);
    renderRuns(value.service);
    if (overrideActive || value.service?.running?.length > 0) {
      scheduleRefresh(400);
    }
  }

  function resetRuns() {
    if (runRefreshTimer !== null) {
      window.clearTimeout(runRefreshTimer);
      runRefreshTimer = null;
    }
    resetRunArm();
    showRunResult('');
    runList.replaceChildren(h('p', { class: 'control-note', text: t('service.runs.empty') }));
  }

  function resetCheckList() {
    selfTestList.replaceChildren();
    setHidden(selfTestList, true);
  }

  function renderWire(entries) {
    if (!Array.isArray(entries) || entries.length === 0) {
      wireList.replaceChildren(h('p', { class: 'control-note', text: t('service.panel.emptyWire') }));
      return;
    }
    wireList.replaceChildren(
      ...entries.slice(-24).map((entry) =>
        h(
          'button',
          {
            class: 'service-wire-row',
            attrs: { type: 'button', title: entry.hex || '' },
            on: {
              click: () => {
                indexInput.value = String(entry.n);
              },
            },
          },
          [
            h('span', {
              text: t('service.wire.row', {
                n: entry.n,
                dir: entry.dir,
                tag: entry.tag,
                len: entry.len,
              }),
            }),
          ],
        ),
      ),
    );
  }

  async function refreshWire(showCount = true) {
    if (!active) return;
    const response = await invokeService('get_wire', { limit: 32 }, { silent: !showCount });
    if (!response || response.ok !== true) {
      showResult((response && response.error) || t('view.control.unknown'), 'error');
      return;
    }
    const page = response.value || {};
    renderWire(page.entries);
    if (!showCount) return;
    const count = Array.isArray(page.entries) ? page.entries.length : 0;
    showResult(t('service.wire.entry', { n: count }), count > 0 ? 'ok' : 'unknown');
  }

  function pressEnter() {
    if (!canCommand) {
      showEntryResult(t('service.entry.noChannel'), 'warn');
      return;
    }
    if (enterTimer === null) {
      setText(enterButton, t('service.entry.confirm'));
      enterTimer = window.setTimeout(() => {
        enterTimer = null;
        setText(enterButton, t('service.entry.action'));
      }, TWO_STEP_MS);
      return;
    }
    window.clearTimeout(enterTimer);
    enterTimer = null;
    setText(enterButton, t('service.entry.action'));
    enter();
  }

  function enter() {
    if (!canCommand || active || v2) return;
    active = true;
    fallbackLoaded = false;
    setHidden(fallbackResult, true);
    updateFallbackFields();
    showResult('');
    resetSelfTest();
    resetRuns();
    setHidden(entryCard.el, true);
    setHidden(panelCard.el, false);
    modeChanged(true);
    // One command at a time: read the wire page first, then the run status.
    refreshWire().then(() => refreshRuns());
  }

  function leave() {
    active = false;
    setOverrideState(false);
    resetOverrideConfirm();
    resetArm();
    resetRunArm();
    if (runRefreshTimer !== null) {
      window.clearTimeout(runRefreshTimer);
      runRefreshTimer = null;
    }
    setHidden(panelCard.el, true);
    setHidden(entryCard.el, false);
    modeChanged(false);
  }

  /**
   * FS2-01: hiding the panel also stops polling, but a running bench keeps its
   * worker writing until cancel/gate/frame count, and that state would become
   * invisible. Exit therefore asks the existing read-only `engine_mode` first
   * and cancels any running service job through the existing `stop_run`
   * command. If the status cannot be read or the stop is refused, exit is
   * refused and the panel (with its run rows) stays visible.
   *
   * FS2-02: the 400 ms poll is not an operator command, so it neither blocks
   * this exit nor the stop it owes; only a still-unanswered replay/inject (a
   * reply the operator is waiting for) defers the teardown.
   */
  async function exit() {
    if (!active || exiting) return;
    if (userInFlight > 0) {
      // Tearing the panel down while a replay/inject answer is still in flight
      // would drop the reply and reset the arm state under the operator.
      showResult(t('service.panel.exitBusy'), 'warn');
      return;
    }
    exiting = true;
    exitButton.disabled = true;
    try {
      const status = await invokeService('engine_mode', {}, { silent: true, urgent: true });
      if (!status || status.ok !== true) {
        showResult(
          t('service.panel.exitStatusFailed', {
            reason: (status && status.error) || t('view.control.unknown'),
          }),
          'error',
        );
        return;
      }
      const value = status.value && typeof status.value === 'object' ? status.value : {};
      if ((overrideActive || value.manual_override === true) && !await writeOverride(false)) {
        return;
      }
      const running =
        value.service && Array.isArray(value.service.running) ? value.service.running : [];
      if (running.length > 0) {
        showRunResult(t('service.panel.exitStopping'), 'warn');
        const stopped = await invokeService('stop_run', {}, { silent: true, urgent: true });
        if (!stopped || stopped.ok !== true) {
          showRunResult(
            t('service.panel.exitStopFailed', {
              reason: (stopped && stopped.error) || t('view.control.unknown'),
            }),
            'error',
          );
          void refreshRuns();
          return;
        }
        const stoppedValue =
          stopped.value && typeof stopped.value === 'object' ? stopped.value : {};
        if (stoppedValue.accepted !== true) {
          const reason = stoppedValue.reason
            ? runReasonText(String(stoppedValue.reason))
            : t('service.stoprun.reason.unknown');
          showRunResult(t('service.panel.exitStopFailed', { reason }), 'error');
          void refreshRuns();
          return;
        }
        showRunResult(t('service.panel.exitStopped'), 'ok');
      }
      leave();
    } finally {
      exiting = false;
      exitButton.disabled = false;
    }
  }

  function update(model) {
    const mock = Boolean(model && model.mock);
    if (v2) {
      setText(entryHint, t('service.entry.v2'));
      enterButton.disabled = true;
      enterButton.setAttribute('aria-disabled', 'true');
      enterButton.title = t('service.entry.v2');
    } else if (!canCommand) {
      setText(modeHint, t('view.control.reason.noChannel'));
      setText(entryHint, t('service.entry.noChannel'));
      enterButton.disabled = true;
      enterButton.setAttribute('aria-disabled', 'true');
      enterButton.title = t('service.entry.noChannel');
    } else {
      modeHint.dataset.explain = 'true';
      setText(modeHint, mock ? t('service.panel.fixture') : t('service.panel.body'));
      setText(entryHint, '');
      enterButton.disabled = false;
      enterButton.setAttribute('aria-disabled', 'false');
      enterButton.removeAttribute('title');
    }
  }

  function destroy() {
    resetOverrideConfirm();
    if (armTimer !== null) window.clearTimeout(armTimer);
    if (enterTimer !== null) window.clearTimeout(enterTimer);
    if (runArmTimer !== null) window.clearTimeout(runArmTimer);
    if (runRefreshTimer !== null) window.clearTimeout(runRefreshTimer);
  }

  return {
    el: entryCard.el,
    panelEl: panelCard.el,
    enter,
    restoreOverride() {
      if (v2 || !canCommand) return;
      enter();
      setOverrideState(true);
    },
    exit,
    isActive: () => active,
    update,
    setV2(next) {
      if (next === v2) return;
      v2 = next;
      resetRunArm();
      if (v2 && active) void exit();
      update();
    },
    destroy,
  };
}
