/**
 * Settings view (direction A). Display preferences (P1-A/P1-B) plus the M4-S3 calibration
 * section: host-auto parameter calibration and sensor calibration.
 *
 * The calibration form is a *view* of the one frontend store, which mirrors the Rust
 * `auto-params.json` store. Values are validated against the same bounds as
 * `crates/bypass-auto/src/calibration.rs`; a save sends the whole calibration through the
 * approved 17th command `set_host_auto` without a mode switch and adopts the
 * backend's flat reply. Nothing here writes localStorage for calibration and nothing here
 * invents a calibrated value for a missing/gated sensor: the preview prints an em dash in
 * that case. There is no calibration tick key to read.
 *
 * Explanatory prose (including safety and confirmation text) follows display preferences.
 * Changing presentation never changes the calibration save or confirmation state.
 */
import {
  AUTO_PARAM_DEFS,
  DEFAULT_AUTO_PARAMS,
  DEFAULT_SENSORS,
  FLOW_K_DEF,
  SENSOR_OFFSET_DEFS,
  calibrateTemperature,
  flowDisplayLpm,
  paramsAreFactory,
  sensorsAreIdentity,
  validateCalibration,
  validateParams,
} from '../calibration.js';
import { t } from '../i18n/index.js';
import {
  DEFAULT_DISPLAY_PREFS,
  DEFAULT_RECORD_WINDOW_SECONDS,
  DEFAULT_THEME,
  THEME_OPTIONS,
} from '../prefs.js';
import { DASH, clockSeconds, fixed, integer } from '../selectors/format.js';
import { createCard, createTag } from './components.js';
import { h, scrollInWorkarea, setAttr, setHidden, setText, setTone } from './dom.js';
import { PRESET_NAME_LIMIT } from '../presets.js';
import { createUpdatesView } from './updates.js';
import { createSectionTabs } from './section-tabs.js';

const PREVIEW_ROWS = Object.freeze([
  { id: 'waterIn', readout: 'waterIn', digits: 1, labelKey: 'view.settings.cal.preview.in', unitKey: 'view.settings.cal.unit.c', sensor: 't_in_offset_c' },
  { id: 'waterOut', readout: 'waterOut', digits: 1, labelKey: 'view.settings.cal.preview.out', unitKey: 'view.settings.cal.unit.c', sensor: 't_out_offset_c' },
  { id: 'ambient', readout: 'ambient', digits: 1, labelKey: 'view.settings.cal.preview.amb', unitKey: 'view.settings.cal.unit.c', sensor: 't_amb_offset_c' },
  { id: 'flow', readout: 'flow', digits: 2, labelKey: 'view.settings.cal.preview.flow', unitKey: 'view.settings.cal.unit.lpm', sensor: 'flow_k_ppl' },
  { id: 'current', readout: 'current', digits: 0, labelKey: 'view.settings.cal.preview.current', unitKey: 'view.settings.cal.unit.ma', sensor: null },
]);

function domId(id) {
  return `cal-${id.replace(/_/g, '-')}`;
}

function fieldErrorText(def, error) {
  if (!error) return '';
  if (error.code === 'required') return t('view.settings.cal.err.required');
  if (error.code === 'range') {
    return t('view.settings.cal.err.range', { min: def.min, max: def.max });
  }
  return t('view.settings.cal.err.step', { step: def.step });
}

function setSwitchChecked(input, checked) {
  input.checked = checked;
  setAttr(input, 'aria-checked', checked ? 'true' : 'false');
}

function switchRow({ id, title, desc, checked, onChange }) {
  const input = h('input', {
    id,
    class: 'pref-switch-input',
    attrs: { type: 'checkbox', role: 'switch' },
  });
  setSwitchChecked(input, checked);
  input.addEventListener('change', () => {
    setSwitchChecked(input, input.checked);
    if (typeof onChange === 'function') onChange(input.checked);
  });
  const track = h('span', { class: 'pref-switch', attrs: { 'aria-hidden': 'true' } }, [
    h('span', { class: 'pref-switch-thumb' }),
  ]);
  const el = h('label', { class: 'pref-row', attrs: { for: id } }, [
    h('span', { class: 'pref-copy' }, [
      h('span', { class: 'pref-title', text: title }),
      h('span', { class: 'pref-desc', text: desc }),
    ]),
    h('span', { class: 'pref-control' }, [input, track]),
  ]);
  return { el, input };
}

function startupPreferences(commands) {
  const card = createCard(t('startup.title'), { className: 'card--settings' });
  let current = null;
  let device = null;
  let saving = false;
  let confirming = null;
  let launchTimer = null;
  const notice = h('p', { class: 'control-note', attrs: { role: 'status' } });
  const details = h('p', { class: 'control-note' });
  const approve = h('button', { class: 'button button--primary', text: t('startup.approve'),
    attrs: { type: 'button' }, on: { click: () => {
      if (confirming && confirming === device?.device_id) void save({ key: 'power', enabled: true, device: confirming });
    } } });
  const cancel = h('button', { class: 'button', text: t('startup.cancel'), attrs: { type: 'button' },
    on: { click: () => { confirming = null; render(); } } });
  const confirm = h('div', {}, [details, h('div', { class: 'control-actions' }, [approve, cancel])]);
  const switches = {};
  for (const key of ['login', 'sidecar', 'power']) {
    const row = switchRow({
      id: 'settings-startup-' + key, checked: false, title: t('startup.' + key), desc: t('startup.' + key + '.desc'),
      onChange(enabled) {
        if (key === 'power' && enabled) {
          confirming = device?.device_id;
          render();
        } else {
          void save({ key, enabled, ...(key === 'power' ? { device: current.device } : {}) });
        }
      },
    });
    switches[key] = row.input;
    card.body.append(row.el);
  }
  const binding = h('p', { class: 'control-note' });
  card.body.append(binding, confirm, notice);
  function render() {
    const ready = device?.session_open && !device.closing && device.power?.age_ms < 3500 &&
      (device.power.vbus & 3) === 3 && device.telemetry_age_ms != null && device.telemetry_age_ms <= 500;
    if (!ready || confirming !== device?.device_id) confirming = null;
    for (const [key, input] of Object.entries(switches)) {
      setSwitchChecked(input, key === 'power' ? Boolean(current?.device) : current?.[key] === true);
      input.disabled = saving || !current || !!confirming ||
        (key === 'login' && Boolean(current.login_error)) ||
        (key === 'power' && !current.device && !ready);
    }
    setHidden(confirm, !confirming);
    const guidance = [current?.login ? '' : t('startup.manualLaunch'), t('startup.unbind')].filter(Boolean).join(' ');
    setText(details, confirming ? t('startup.confirm', { device: confirming }) + ' ' + guidance : '');
    const bound = current?.device && t('startup.bound', { device: current.device }) + ' ' + guidance;
    setText(binding, bound || (ready ? t('startup.available', { device: device.device_id }) : t('startup.require')));
  }
  async function save(change = null) {
    if (saving || !commands?.invoke) return;
    confirming = null;
    saving = true;
    render();
    try {
      const result = await commands.invoke('startup_settings', { change });
      if (!result?.ok || !result.value) throw Error(result?.error || t('startup.unavailable'));
      current = result.value;
      const launch = current.launch?.status;
      const messages = [
        current.login_error ? t('startup.loginError') + ' · ' + current.login_error : '',
        launch ? t('sidecar.launch.' + launch) : '',
        change ? t('startup.saved') : '',
      ];
      setText(notice, messages.filter(Boolean).join(' '));
      const launchFailed = launch && !['started', 'starting', 'already_running'].includes(launch);
      setTone(notice, current.login_error || launchFailed ? 'warn' : 'info');
      window.clearTimeout(launchTimer);
      if (launch === 'starting') {
        launchTimer = window.setTimeout(function pollLaunch() {
          if (!card.el.isConnected) return;
          // A read must not dismiss a confirmation or abandon the final launch result.
          if (confirming) launchTimer = window.setTimeout(pollLaunch, 1500);
          else void save();
        }, 1500);
      }
    } catch (error) {
      setText(notice, t('startup.unavailable') + ' · ' + error.message);
      setTone(notice, 'warn');
    } finally {
      saving = false;
      render();
    }
  }
  render();
  void save();
  return { el: card.el, update(status) { device = status; render(); } };
}

function calibrationField(def, onInput) {
  const id = domId(def.id);
  const label = h('label', { class: 'cal-label', attrs: { for: id } }, [
    h('span', { class: 'cal-label-text', text: t(def.labelKey) }),
    def.unitKey ? h('span', { class: 'cal-unit', text: t(def.unitKey) }) : null,
  ]);
  const input = h('input', {
    id,
    class: 'cal-input',
    attrs: {
      type: 'number',
      min: String(def.min),
      max: String(def.max),
      step: String(def.step),
      inputmode: 'decimal',
      'aria-describedby': `${id}-hint ${id}-error`,
    },
  });
  const hint = h('span', {
    id: `${id}-hint`,
    class: 'cal-hint',
    text: t('view.settings.cal.range', { min: def.min, max: def.max, step: def.step }),
  });
  const error = h('span', { id: `${id}-error`, class: 'cal-error', attrs: { role: 'alert' } });
  setHidden(error, true);
  input.addEventListener('input', () => onInput(input.value));
  const row = h('div', { class: 'cal-field', data: { field: def.id } }, [
    label,
    h('div', { class: 'cal-input-wrap' }, [input]),
    hint,
    error,
  ]);
  return {
    def,
    row,
    input,
    error,
    setValue(value) {
      if (input.ownerDocument && input.ownerDocument.activeElement === input) return;
      input.value = String(value);
    },
    setError(errorCode) {
      setText(error, fieldErrorText(def, errorCode));
      setHidden(error, !errorCode);
      setAttr(input, 'aria-invalid', errorCode ? 'true' : 'false');
      input.dataset.invalid = errorCode ? 'true' : 'false';
    },
    setDisabled(disabled) {
      input.disabled = disabled;
    },
  };
}

function previewRow(def) {
  const raw = h('span', { class: 'cal-preview-value' });
  const rawFlag = h('span', { class: 'cal-preview-flag' });
  setHidden(rawFlag, true);
  const calibrated = h('span', { class: 'cal-preview-value' });
  const calibratedFlag = h('span', { class: 'cal-preview-flag' });
  setHidden(calibratedFlag, true);
  const row = h('tr', { data: { row: def.id } }, [
    h('th', { attrs: { scope: 'row' }, text: t(def.labelKey) }),
    h('td', { class: 'cal-preview-raw' }, [raw, h('span', { class: 'cal-unit', text: t(def.unitKey) }), rawFlag]),
    h('td', { class: 'cal-preview-cal' }, [calibrated, h('span', { class: 'cal-unit', text: t(def.unitKey) }), calibratedFlag]),
  ]);
  return { row, raw, rawFlag, calibrated, calibratedFlag };
}

export function createSettingsView({
  prefs = null,
  commands = null,
  calibration = null,
  onChange = null,
  onReset = null,
  onRefreshLogging = null,
  presets = null,
  onDraftChange = null,
  boardSettings = null,
  feedforwardSettings = null,
  board = null,
} = {}) {
  const scope = createTag(t('view.settings.badge'), 'unknown');
  const subtitle = h('p', { class: 'page-subtitle', text: t('view.settings.subtitle') });
  const heading = h('header', { class: 'page-head' }, [
    h('div', {}, [
      h('p', { class: 'page-eyebrow', text: t('app.subtitle') }),
      h('h1', { class: 'page-title', text: t('view.settings.title') }),
      subtitle,
    ]),
    scope,
  ]);

  // Display preferences (P1-A/P1-B) ---------------------------------------
  // Design brief (Refactoring UI §1.1–§2.8): primary = theme preview + name;
  // secondary = light/dark personality; tertiary = local preference explanation.
  // Native radios are the only selection action; calibration Save keeps the
  // page's primary action. Tokens: 12/14/16 type, 8/16/24 group rhythm, 400/600.
  const themeCard = createCard(t('theme.title'), {
    sub: t('theme.sub'), className: 'card--settings card--theme',
  });
  const themeChoices = h('fieldset', { class: 'theme-choices' }, [
    h('legend', { class: 'sr-only', text: t('theme.select') }),
  ]);
  const themeInputs = new Map();
  for (const id of THEME_OPTIONS) {
    const input = h('input', {
      id: `settings-theme-${id}`, class: 'theme-radio',
      attrs: { type: 'radio', name: 'display-theme', value: id, 'aria-describedby': `theme-desc-${id}` },
      on: { change: () => {
        if (input.checked && typeof onChange === 'function') onChange({ theme: id });
      } },
    });
    const preview = h('span', { class: 'theme-mini', data: { variant: id }, attrs: { 'aria-hidden': 'true' } }, [
      h('span', { class: 'theme-mini-rail' }, [h('i'), h('i'), h('i')]),
      h('span', { class: 'theme-mini-work' }, [h('i', { class: 'theme-mini-title' }), h('i', { class: 'theme-mini-metrics' }), h('i', { class: 'theme-mini-cards' })]),
    ]);
    const label = h('label', { class: 'theme-option', attrs: { for: input.id } }, [
      input,
      h('span', { class: 'theme-option-content' }, [preview,
        h('span', { class: 'theme-option-heading' }, [
          h('span', { class: 'theme-option-name', text: t(`theme.${id}.name`) }),
          h('span', { class: 'theme-option-check', attrs: { 'aria-hidden': 'true' }, text: '✓' }),
        ]),
        h('span', { id: `theme-desc-${id}`, class: 'pref-desc', text: t(`theme.${id}.desc`) }),
      ]),
    ]);
    themeInputs.set(id, input);
    themeChoices.appendChild(label);
  }
  themeCard.body.appendChild(themeChoices);
  const displayCard = createCard(t('view.settings.display.title'), {
    sub: t('view.settings.display.sub'),
    className: 'card--settings',
  });
  const fresh = switchRow({
    id: 'settings-fresh-number',
    title: t('view.settings.fresh.title'),
    desc: t('view.settings.fresh.desc'),
    checked: true,
    onChange: (checked) => {
      if (typeof onChange === 'function') onChange({ showFreshnessNumber: checked });
    },
  });
  const lease = switchRow({
    id: 'settings-lease-number',
    title: t('view.settings.lease.title'),
    desc: t('view.settings.lease.desc'),
    checked: true,
    onChange: (checked) => {
      if (typeof onChange === 'function') onChange({ showLeaseNumber: checked });
    },
  });
  const immediateApply = switchRow({
    id: 'settings-immediate-apply',
    title: t('view.settings.immediate.title'),
    desc: t('view.settings.immediate.desc'),
    checked: false,
    onChange: (checked) => {
      if (typeof onChange === 'function') onChange({ immediateApply: checked });
    },
  });
  const smoothing = h('input', {
    id: 'settings-rpm-smoothing',
    class: 'control-input control-input--num',
    attrs: { type: 'number', min: 0, step: 'any',
      'aria-describedby': 'settings-rpm-smoothing-description' },
    on: { change: () => {
      const value = smoothing.value.trim() === '' ? NaN : Number(smoothing.value);
      if (Number.isFinite(value) && value >= 0) {
        onChange?.({ rpmSmoothingSeconds: value });
      } else {
        smoothing.value = String(prefs?.get().rpmSmoothingSeconds ?? DEFAULT_DISPLAY_PREFS.rpmSmoothingSeconds);
      }
    } },
  });
  displayCard.body.append(fresh.el, lease.el, immediateApply.el, h('div', { class: 'pref-row' }, [
    h('div', {}, [
      h('label', { class: 'pref-title', attrs: { for: smoothing.id }, text: t('view.settings.rpm.title') }),
      h('p', { id: 'settings-rpm-smoothing-description', class: 'pref-desc', text: t('view.settings.rpm.desc') }),
    ]),
    smoothing,
  ]));

  const explainCard = createCard(t('view.settings.explain.title'), {
    sub: t('view.settings.explain.sub'),
    className: 'card--settings',
  });
  const explain = switchRow({
    id: 'settings-explain-text',
    title: t('view.settings.explain.switch'),
    desc: t('view.settings.explain.desc'),
    checked: true,
    onChange: (checked) => {
      if (typeof onChange === 'function') onChange({ showExplanatoryText: checked });
    },
  });
  const hoverHelp = switchRow({
    id: 'settings-hover-help',
    title: t('view.settings.hover.switch'),
    desc: t('view.settings.hover.desc'),
    checked: true,
    onChange: (checked) => {
      if (typeof onChange === 'function') onChange({ showHoverHelp: checked });
    },
  });
  const safetyNote = h('p', { class: 'settings-safety', text: t('view.settings.explain.safety') });
  explainCard.body.append(explain.el, hoverHelp.el, safetyNote);

  // Calibration store ------------------------------------------------------
  const calibrationStore = calibration && typeof calibration.get === 'function' ? calibration : null;
  const form = {
    params: {},
    sensors: {},
  };
  let baseline = null;
  let dirty = false;
  let saving = false;
  let latestModel = null;
  let autoActive = false;
  let externalBusy = false;

  const paramFields = new Map();
  const sensorFields = new Map();

  const paramsCard = createCard(t('view.settings.cal.params.title'), {
    sub: t('view.settings.cal.params.sub'),
    className: 'card--settings card--calibration',
  });
  paramsCard.el.id = 'settings-auto-params';
  paramsCard.el.setAttribute('tabindex', '-1');
  const paramsTitle = paramsCard.head.querySelector('.card-title');
  paramsTitle.id = 'settings-auto-params-title';
  paramsCard.el.setAttribute('aria-labelledby', paramsTitle.id);
  const paramsGrid = h('div', { class: 'cal-grid cal-grid--params' });
  const pumpCard = createCard(t('subnav.settings.pumps'), { className: 'card--settings card--calibration' });
  const fanCard = createCard(t('subnav.settings.fan'), { className: 'card--settings card--calibration' });
  const pumpGrid = h('div', { class: 'cal-grid cal-grid--params' });
  const fanGrid = h('div', { class: 'cal-grid cal-grid--params' });
  pumpCard.body.append(pumpGrid);
  fanCard.body.append(fanGrid);
  for (const def of AUTO_PARAM_DEFS) {
    const field = calibrationField(def, (value) => {
      form.params[def.id] = value;
      markDirty();
    });
    paramFields.set(def.id, field);
    const grid = {
      delta_rad_target_c: pumpGrid, pump_min_pct: pumpGrid, pump_deadband_c: pumpGrid,
      approach_target_c: fanGrid, fan_deadband_c: fanGrid,
    }[def.id] || paramsGrid;
    grid.appendChild(field.row);
  }
  const fixedNote = h('p', { class: 'card-foot cal-fixed-note', text: t('view.settings.cal.fixed') });
  paramsCard.body.append(paramsGrid, fixedNote);

  // §2.1 / §2.8 / §3.6: grayscale hierarchy = chosen slot, then its saved
  // summary, then shared name/actions. Native radios select without loading.
  // Local Save/Load stay secondary to Apply and save. Tokens: 12/14 type,
  // 8/12/16/24 spacing, radius 8, existing semantic colors; no per-slot buttons.
  const presetRows = [];
  let selectedPreset = 0;
  const storedNames = presets ? presets.get().map(slot => slot?.name || '') : [];
  const nameDrafts = [...storedNames];
  const presetStatus = h('p', { class: 'preset-result', attrs: { role: 'status', 'aria-live': 'polite' } });
  const presetPanel = h('section', { id: 'settings-auto-presets', class: 'preset-panel', attrs: { 'aria-labelledby': 'preset-panel-title', tabindex: '-1' } }, [
    h('h3', { id: 'preset-panel-title', class: 'preset-title', text: t('preset.title') }),
    h('p', { class: 'card-sub', text: t('preset.help') }),
  ]);
  const presetGrid = h('fieldset', { class: 'preset-grid' }, [
    h('legend', { class: 'sr-only', text: t('preset.choose') }),
  ]);
  for (let index = 0; index < (presets ? presets.get().length : 0); index += 1) {
    const input = h('input', { id: `preset-slot-${index}`, class: 'preset-radio', attrs: {
      type: 'radio', name: 'auto-preset-slot', value: index,
      'aria-labelledby': `preset-slot-label-${index} preset-slot-title-${index}`,
      'aria-describedby': `preset-slot-summary-${index}`,
    }, on: { change: () => {
      if (input.checked && !saving && !externalBusy) {
        selectedPreset = index;
        setText(presetStatus, '');
        renderPresets();
      }
    } } });
    const title = h('span', { id: `preset-slot-title-${index}`, class: 'preset-slot-name' });
    const summary = h('span', { id: `preset-slot-summary-${index}`, class: 'preset-summary' });
    const emptyHint = h('span', { class: 'preset-summary', data: { explain: 'true' }, text: t('preset.emptyHint') });
    const row = h('label', { class: 'preset-slot', data: { slot: index }, attrs: { for: input.id } }, [
      input,
      h('span', { class: 'preset-slot-content' }, [
        h('span', { id: `preset-slot-label-${index}`, class: 'preset-slot-label', text: t('preset.slot', { n: index + 1 }) }),
        title, summary, emptyHint,
      ]),
    ]);
    presetRows.push({ input, title, summary, emptyHint });
    presetGrid.appendChild(row);
  }
  const presetNameLabel = h('label', { class: 'cal-label', attrs: { for: 'preset-name' } });
  const presetName = h('input', { id: 'preset-name', class: 'control-input preset-name', attrs: {
    type: 'text', maxlength: PRESET_NAME_LIMIT,
  }, on: { input: () => { nameDrafts[selectedPreset] = presetName.value; } } });
  const saveSlot = h('button', { id: 'preset-save', class: 'button', attrs: { type: 'button' }, text: t('preset.save'),
    on: { click: () => {
      if (!presets || saving || externalBusy) return;
      const result = presets.save(selectedPreset, presetName.value.trim() || t('preset.slot', { n: selectedPreset + 1 }), form.params);
      if (result.ok) {
        nameDrafts[selectedPreset] = result.value.name;
        renderPresets();
      }
      setText(presetStatus, t(result.ok ? 'preset.saved' : `preset.error.${result.error}`));
      setTone(presetStatus, result.ok ? 'ok' : 'danger');
    } },
  });
  const loadSlot = h('button', { id: 'preset-load', class: 'button', attrs: { type: 'button' }, text: t('preset.load'),
    on: { click: () => {
      const slot = presets?.get()[selectedPreset];
      if (!slot || saving || externalBusy) return;
      for (const def of AUTO_PARAM_DEFS) {
        form.params[def.id] = slot.params[def.id];
        paramFields.get(def.id).setValue(slot.params[def.id]);
      }
      markDirty();
      setText(presetStatus, t('preset.loaded', { name: slot.name }));
      setTone(presetStatus, 'unknown');
    } },
  });
  presetPanel.append(presetGrid,
    h('div', { class: 'preset-editor' }, [
      h('div', { class: 'preset-name-field' }, [presetNameLabel, presetName]),
      h('div', { class: 'preset-actions' }, [loadSlot, saveSlot]),
    ]), presetStatus);
  paramsCard.body.appendChild(presetPanel);

  const sensorCard = createCard(t('view.settings.cal.sensors.title'), {
    sub: t('view.settings.cal.sensors.sub'),
    className: 'card--settings card--calibration',
  });
  const sensorGrid = h('div', { class: 'cal-grid cal-grid--sensors' });
  for (const def of SENSOR_OFFSET_DEFS) {
    const field = calibrationField(def, (value) => {
      form.sensors[def.id] = value;
      markDirty();
    });
    sensorFields.set(def.id, field);
    sensorGrid.appendChild(field.row);
  }
  const flowField = calibrationField(FLOW_K_DEF, (value) => {
    form.sensors[FLOW_K_DEF.id] = value;
    markDirty();
  });
  sensorFields.set(FLOW_K_DEF.id, flowField);
  sensorGrid.appendChild(flowField.row);

  const previewTable = h('table', { class: 'cal-preview' }, [
    h('caption', { class: 'sr-only', text: t('view.settings.cal.preview.caption') }),
    h('thead', {}, [
      h('tr', {}, [
        h('th', { attrs: { scope: 'col' }, text: t('view.settings.cal.preview.channel') }),
        h('th', { attrs: { scope: 'col' }, text: t('view.settings.cal.preview.raw') }),
        h('th', { attrs: { scope: 'col' }, text: t('view.settings.cal.preview.calibrated') }),
      ]),
    ]),
  ]);
  const previewBody = h('tbody');
  const previewRefs = new Map();
  for (const def of PREVIEW_ROWS) {
    const refs = previewRow(def);
    previewRefs.set(def.id, refs);
    previewBody.appendChild(refs.row);
  }
  previewTable.appendChild(previewBody);
  const previewNote = h('p', { class: 'card-foot cal-preview-note', text: t('view.settings.cal.preview.note') });
  const previewEmpty = h('p', { class: 'settings-hint', text: t('view.settings.cal.preview.noTelemetry') });
  setHidden(previewEmpty, true);
  sensorCard.body.append(sensorGrid, previewTable, previewEmpty, previewNote);

  // Save / reset / provenance ---------------------------------------------
  const actionCard = createCard(t('view.settings.cal.actions.title'), {
    sub: t('view.settings.cal.actions.sub'),
    className: 'card--settings card--settings-wide card--calibration-actions',
  });
  const storageLine = h('p', { class: 'settings-storage-key' }, [
    h('span', { text: t('view.settings.cal.actions.store') }),
    h('code', { text: 'config.json' }),
  ]);
  const statusLine = h('p', { class: 'cal-status' });
  const revisionLine = h('p', { class: 'settings-hint cal-revision' });
  const autoNote = h('p', { class: 'settings-safety', text: t('view.settings.cal.actions.autoActive') });
  setHidden(autoNote, true);
  const saveButton = h('button', {
    class: 'button button--primary',
    attrs: { type: 'button' },
    text: t('view.settings.cal.actions.save'),
    on: { click: () => void save() },
  });
  const resetCalibrationButton = h('button', {
    class: 'button',
    attrs: { type: 'button' },
    text: t('view.settings.cal.actions.reset'),
    on: { click: () => void resetCalibration() },
  });
  const resultLine = h('p', { class: 'cal-result', attrs: { role: 'status' } });
  const safetyLine = h('p', { class: 'settings-safety cal-safety', text: t('view.settings.cal.actions.safety') });
  const resetHint = h('p', { class: 'settings-hint', data: { explain: 'true' }, text: t('view.settings.cal.actions.resetHint') });
  actionCard.body.append(
    h('div', { class: 'cal-save-row' }, [
      h('div', {}, [statusLine, revisionLine, autoNote]),
      h('div', { class: 'cal-actions' }, [saveButton, resetCalibrationButton]),
    ]),
    resultLine,
    h('details', { class: 'control-details cal-storage-info' }, [
      h('summary', { text: t('view.settings.cal.actions.title') }),
      storageLine, resetHint, safetyLine,
    ]),
  );

  // Logging / diagnostics export (M4-S8) -----------------------------------
  // Read-only status from the existing `engine_mode.logging` object. There is no new IPC
  // command here: export runs on disconnect/app exit, and "open folder" is deliberately not
  // offered because the capability set has no shell/fs permission (documented in the card).
  const loggingCard = createCard(t('view.settings.log.title'), {
    sub: t('view.settings.log.sub'),
    className: 'card--settings card--settings-wide card--logging',
  });
  loggingCard.el.setAttribute('tabindex', '-1');
  const logStatus = h('p', { class: 'log-status', attrs: { role: 'status' } });
  const logRefresh = h('button', {
    class: 'button',
    attrs: { type: 'button' },
    text: t('view.settings.log.refresh'),
    on: { click: () => void refreshLogging() },
  });
  const logRefreshResult = h('p', { class: 'settings-hint log-refresh-result' });
  const logPath = h('code', { class: 'logging-path' });
  const logSize = h('span', { class: 'logging-value' });
  const logRotations = h('span', { class: 'logging-value' });
  const logFiles = h('span', { class: 'logging-value' });
  const logRecords = h('span', { class: 'logging-value' });
  const logDropped = h('span', { class: 'logging-value' });
  const logErrors = h('span', { class: 'logging-value' });
  const logLastWrite = h('span', { class: 'logging-value' });
  const logLastError = h('p', { class: 'logging-error', attrs: { role: 'status' } });
  setHidden(logLastError, true);
  const logExport = h('p', { class: 'logging-export' });
  const logExportNote = h('p', {
    class: 'settings-hint',
    data: { explain: 'true' },
    text: t('view.settings.log.export.note'),
  });
  // The availability explanation follows the same display preference as other notes.
  const logManualNote = h('p', {
    class: 'settings-safety log-manual',
    text: t('view.settings.log.export.manual'),
  });

  function logRow(labelKey, value) {
    return h('div', { class: 'logging-row' }, [
      h('span', { class: 'logging-label', text: t(labelKey) }),
      value,
    ]);
  }

  loggingCard.body.append(
    h('div', { class: 'logging-head' }, [logStatus, logRefresh]),
    h('div', { class: 'logging-grid' }, [
      logRow('view.settings.log.path', logPath),
      logRow('view.settings.log.size', logSize),
      logRow('view.settings.log.rotations', logRotations),
      logRow('view.settings.log.files', logFiles),
      logRow('view.settings.log.records', logRecords),
      logRow('view.settings.log.dropped', logDropped),
      logRow('view.settings.log.writeErrors', logErrors),
      logRow('view.settings.log.lastWrite', logLastWrite),
    ]),
    logLastError,
    logRefreshResult,
    logExport,
    logExportNote,
    logManualNote,
  );

  function bytesText(bytes) {
    if (!Number.isFinite(bytes) || bytes < 0) return DASH;
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${Math.trunc(bytes)} B`;
  }

  function renderLogging(model) {
    const logging = model && model.logging && typeof model.logging === 'object' ? model.logging : null;
    if (!logging) {
      setText(logStatus, t('view.settings.log.status.unknown'));
      setTone(logStatus, 'unknown');
      setText(logPath, DASH);
      for (const node of [logSize, logRotations, logFiles, logRecords, logDropped, logErrors, logLastWrite]) {
        setText(node, DASH);
      }
      setText(logLastError, '');
      setHidden(logLastError, true);
      setText(logExport, t('view.settings.log.export.none'));
      setTone(logExport, 'unknown');
      return;
    }

    const writeErrors = Number.isFinite(logging.write_errors) ? logging.write_errors : 0;
    if (logging.enabled === true) {
      const failing = writeErrors > 0;
      setText(logStatus, t(failing ? 'view.settings.log.status.error' : 'view.settings.log.status.on'));
      setTone(logStatus, failing ? 'warn' : 'ok');
    } else {
      setText(logStatus, t('view.settings.log.status.off'));
      setTone(logStatus, 'warn');
    }

    setText(logPath, logging.current_path || logging.dir || DASH);
    setText(
      logSize,
      t('view.settings.log.sizeValue', {
        size: bytesText(logging.current_bytes),
        limit: bytesText(logging.max_file_bytes),
      }),
    );
    setText(logRotations, t('view.settings.log.countValue', { count: integer(logging.rotations) }));
    setText(
      logFiles,
      t('view.settings.log.filesValue', {
        files: integer(logging.retained_files),
        max: integer(logging.max_files),
      }),
    );
    setText(logRecords, t('view.settings.log.countValue', { count: integer(logging.records) }));
    setText(logDropped, t('view.settings.log.countValue', { count: integer(logging.dropped) }));
    setText(logErrors, t('view.settings.log.countValue', { count: integer(logging.write_errors) }));
    setText(logLastWrite, clockSeconds(logging.last_write_ms));

    if (logging.last_error) {
      setText(logLastError, t('view.settings.log.lastError', { message: logging.last_error }));
      setTone(logLastError, 'warn');
      setHidden(logLastError, false);
    } else {
      setText(logLastError, '');
      setHidden(logLastError, true);
    }

    const exported = logging.export;
    if (!exported) {
      setText(logExport, t('view.settings.log.export.none'));
      setTone(logExport, 'unknown');
    } else if (exported.ok === true) {
      setText(
        logExport,
        `${t('view.settings.log.export.ok')} · ${clockSeconds(exported.generated_at_ms)} · ${
          exported.path || DASH
        }`,
      );
      setTone(logExport, 'ok');
    } else {
      setText(
        logExport,
        `${t('view.settings.log.export.failed')} · ${exported.error || DASH}`,
      );
      setTone(logExport, 'warn');
    }
  }

  let refreshingLog = false;
  async function refreshLogging() {
    if (refreshingLog) return;
    if (typeof onRefreshLogging !== 'function') {
      setText(logRefreshResult, t('view.settings.log.refresh.unavailable'));
      setTone(logRefreshResult, 'warn');
      return;
    }
    refreshingLog = true;
    logRefresh.disabled = true;
    setText(logRefresh, t('view.settings.log.refreshing'));
    setText(logRefreshResult, '');
    try {
      const result = await onRefreshLogging();
      if (result && typeof result === 'object' && result.error) {
        setText(logRefreshResult, t('view.settings.log.refresh.failed', { message: result.error }));
        setTone(logRefreshResult, 'warn');
      }
    } catch (error) {
      setText(logRefreshResult, t('view.settings.log.refresh.failed', { message: String(error) }));
      setTone(logRefreshResult, 'warn');
    } finally {
      refreshingLog = false;
      logRefresh.disabled = false;
      setText(logRefresh, t('view.settings.log.refresh'));
    }
  }

  // Display preference storage --------------------------------------------
  const storageCard = createCard(t('view.settings.storage.title'), {
    sub: t('view.settings.storage.sub'),
    className: 'card--settings card--settings-storage',
  });
  const storageBody = h('p', {
    class: 'settings-copy',
    text: t('view.settings.storage.body'),
  });
  const lifecycle = h('p', { class: 'settings-safety', text: t('view.settings.storage.lifecycle') });
  const storageKey = h('p', { class: 'settings-storage-key' }, [
    h('span', { text: t('view.settings.storage.key') }),
    h('code', { text: 'config.json' }),
  ]);
  const resetButton = h('button', {
    class: 'button',
    attrs: { type: 'button', 'aria-describedby': 'settings-reset-hint' },
    text: t('view.settings.storage.reset'),
    on: {
      click: () => {
        if (typeof onReset === 'function') onReset();
      },
    },
  });
  const resetHintDisplay = h('p', {
    id: 'settings-reset-hint',
    class: 'settings-hint',
    data: { explain: 'true' },
    text: t('view.settings.storage.resetHint'),
  });
  storageCard.body.append(storageBody, lifecycle, storageKey, resetButton, resetHintDisplay);

  const startup = startupPreferences(commands);
  const updates = createUpdatesView(commands, () => dirty || saving || externalBusy, board);
  const boardSensorCards = h('div', { class: 'board-controls settings-board-sensors' }, boardSettings?.sensors);
  setHidden(boardSensorCards, true);
  setHidden(boardSettings?.pumps, true);
  setHidden(boardSettings?.actions, true);
  const tuning = boardSettings?.tuning;
  for (const node of Object.values(tuning?.sections ?? {})) setHidden(node, true);
  setHidden(tuning?.actions, true);
  setHidden(boardSettings?.heat, true);
  const panels = {
    general: h('div', { class: 'settings-grid' }, [themeCard.el, startup.el, displayCard.el, explainCard.el, storageCard.el]),
    pumps: h('div', { class: 'settings-grid' }, [pumpCard.el, boardSettings?.pumps]),
    fan: h('div', { class: 'settings-grid' }, [fanCard.el, tuning?.sections.fan]),
    ...(feedforwardSettings || boardSettings ? { feedforward: h('div', { class: 'settings-grid' }, [
      feedforwardSettings, tuning?.sections.feedforward, boardSettings?.heat,
    ]) } : {}),
    sensors: h('div', { class: 'settings-grid' }, [sensorCard.el, boardSensorCards]),
    advanced: h('div', { class: 'settings-grid' }, [paramsCard.el, tuning?.sections.advanced, tuning?.sections.automatic]),
    maintenance: h('div', { class: 'settings-grid' }, [updates.el, loggingCard.el]),
  };
  let legacySettings = true;
  let boardTuning = false;
  let hostHeat = false;
  let currentPanel = 'general';
  const tabs = createSectionTabs('settings', panels, (id) => {
    currentPanel = id;
    showCalibrationActions();
  });
  const toolbar = h('div', { class: 'settings-toolbar' }, [
    tabs.nav, actionCard.el, boardSettings?.actions, tuning?.actions,
  ]);
  const el = h('section', { class: 'view view--settings', data: { viewPanel: 'settings' } }, [
    heading, toolbar, ...Object.values(panels),
  ]);

  function showCalibrationActions() {
    let badge = 'view.settings.badge';
    let hint = 'view.settings.subtitle';
    if (currentPanel === 'general' || currentPanel === 'maintenance') {
      const area = currentPanel === 'general' ? 'local' : 'maintenance';
      badge = 'settings.scope.' + area;
      hint = badge + 'Hint';
    } else if (!legacySettings) {
      badge = 'settings.scope.board';
      hint = ['pumps', 'sensors'].includes(currentPanel) ? 'settings.scope.configHint' : 'settings.scope.tuningHint';
      if (currentPanel === 'feedforward' && hostHeat) {
        badge = boardTuning ? 'settings.scope.mixed' : 'view.settings.badge';
        hint = boardTuning ? 'settings.scope.heatHint' : 'settings.scope.hostHeatHint';
      }
    }
    setText(scope, t(badge));
    setText(subtitle, t(hint));
    setHidden(actionCard.el, !(legacySettings && ['pumps', 'fan', 'sensors', 'advanced'].includes(currentPanel)));
    setHidden(boardSettings?.actions, legacySettings || !['pumps', 'sensors'].includes(currentPanel));
    setHidden(tuning?.actions, !boardTuning || !['fan', 'advanced', 'feedforward'].includes(currentPanel));
  }

  function updateBoard(status) {
    startup.update(status);
    const v2 = status?.generation === 'v2';
    hostHeat = v2 && [1, 2].includes(status.control_profile);
    boardTuning = v2 && Boolean(status.tuning);
    legacySettings = !v2;
    setHidden(sensorCard.el, v2);
    setHidden(pumpCard.el, v2);
    setHidden(fanCard.el, v2);
    setHidden(paramsCard.el, v2);
    setHidden(feedforwardSettings, v2);
    setHidden(boardSettings?.heat, !hostHeat);
    for (const node of Object.values(tuning?.sections ?? {})) setHidden(node, !boardTuning);
    setHidden(boardSettings?.pumps, !v2);
    setHidden(boardSensorCards, !v2);
    tabs.setAvailable(v2 ? [
      'general', 'pumps', 'sensors', 'maintenance',
      ...(hostHeat || boardTuning ? ['feedforward'] : []),
      ...(boardTuning ? ['fan', 'advanced'] : []),
    ] : Object.keys(panels));
    showCalibrationActions();
  }

  showCalibrationActions();

  // Form <-> store ---------------------------------------------------------
  function allFields() {
    return [...paramFields.values(), ...sensorFields.values()];
  }

  function formValue(container, def) {
    const value = container[def.id];
    return typeof value === 'string' || typeof value === 'number' ? value : '';
  }

  function numbersMatch(a, b) {
    for (const def of AUTO_PARAM_DEFS) {
      if (Number(formValue(a.params, def)) !== Number(b.params[def.id])) return false;
    }
    for (const def of [...SENSOR_OFFSET_DEFS, FLOW_K_DEF]) {
      if (Number(formValue(a.sensors, def)) !== Number(b.sensors[def.id])) return false;
    }
    return true;
  }

  function snapshotNumbers(snapshot) {
    return {
      params: { ...snapshot.params },
      sensors: { ...snapshot.sensors },
    };
  }

  function setFormFromSnapshot(snapshot) {
    for (const def of AUTO_PARAM_DEFS) {
      form.params[def.id] = snapshot.params[def.id];
      paramFields.get(def.id).setValue(snapshot.params[def.id]);
    }
    for (const def of [...SENSOR_OFFSET_DEFS, FLOW_K_DEF]) {
      form.sensors[def.id] = snapshot.sensors[def.id];
      sensorFields.get(def.id).setValue(snapshot.sensors[def.id]);
    }
    dirty = false;
    validateForm();
    if (onDraftChange) onDraftChange();
  }

  function markDirty() {
    dirty = true;
    validateForm();
    updateActions();
    if (onDraftChange) onDraftChange();
  }

  function readoutOf(model, id) {
    const rows = model && Array.isArray(model.readouts) ? model.readouts : [];
    return rows.find((row) => row.id === id) || null;
  }

  function rawText(readout, digits) {
    if (!readout || !readout.present) return DASH;
    return digits === 0 ? integer(readout.raw) : fixed(readout.raw, digits);
  }

  function calibratedText(def, readout, checked) {
    if (!readout || !readout.present || readout.gated) return DASH;
    if (!def.sensor) return DASH;
    if (checked.errors.sensors[def.sensor]) return DASH;
    const offset = Number(form.sensors[def.sensor]);
    if (!Number.isFinite(offset)) return DASH;
    if (def.sensor === FLOW_K_DEF.id) {
      // Same 450 / K and 0.01 L/min rounding as the run tile and the data chart.
      return fixed(flowDisplayLpm(readout.raw, offset), def.digits);
    }
    return fixed(calibrateTemperature(readout.raw, offset), def.digits);
  }

  function renderPreview(model, checked) {
    const hasTelemetry = Boolean(model && model.hasSnapshot);
    setHidden(previewEmpty, hasTelemetry);
    for (const def of PREVIEW_ROWS) {
      const refs = previewRefs.get(def.id);
      if (!refs) continue;
      const readout = readoutOf(model, def.readout);
      setText(refs.raw, rawText(readout, def.digits));
      setText(refs.calibrated, calibratedText(def, readout, checked));

      // Raw flags explain why a cell has no number; the calibrated cell is
      // withheld for a gated/absent sensor rather than inventing a value.
      const flags = [];
      if (readout && readout.gated) flags.push(t('view.settings.cal.preview.gated'));
      if (readout && readout.stale) flags.push(t('view.settings.cal.preview.stale'));
      setText(refs.rawFlag, flags.join(' · '));
      setHidden(refs.rawFlag, flags.length === 0);
      setTone(refs.rawFlag, readout && readout.gated ? 'warn' : 'unknown');

      if (!def.sensor) {
        setText(refs.calibratedFlag, t('view.settings.cal.preview.currentRaw'));
        setHidden(refs.calibratedFlag, false);
        setTone(refs.calibratedFlag, 'unknown');
      } else if (readout && (readout.gated || !readout.present)) {
        setText(refs.calibratedFlag, t('view.settings.cal.preview.withheld'));
        setHidden(refs.calibratedFlag, false);
        setTone(refs.calibratedFlag, 'warn');
      } else {
        setText(refs.calibratedFlag, '');
        setHidden(refs.calibratedFlag, true);
      }
      refs.row.dataset.calibrated = def.sensor && !sensorsAreIdentity(checked.values.sensors) ? 'true' : 'false';
    }
  }

  function validateForm() {
    const checked = validateCalibration(form.params, form.sensors);
    for (const def of AUTO_PARAM_DEFS) {
      paramFields.get(def.id).setError(checked.errors.params[def.id]);
    }
    for (const def of [...SENSOR_OFFSET_DEFS, FLOW_K_DEF]) {
      sensorFields.get(def.id).setError(checked.errors.sensors[def.id]);
    }
    renderPreview(latestModel, checked);
    return checked;
  }

  function currentSnapshot() {
    return calibrationStore ? calibrationStore.get() : null;
  }

  function updateStatus() {
    const snapshot = currentSnapshot();
    if (!snapshot) {
      setText(statusLine, t('view.settings.cal.status.noStore'));
      setTone(statusLine, 'warn');
      setText(revisionLine, '');
      return;
    }
    setText(statusLine, snapshot.notice || t('view.settings.cal.status.loaded'));
    setTone(statusLine, snapshot.valid ? (snapshot.notice ? 'unknown' : 'ok') : 'warn');
    setText(
      revisionLine,
      t('view.settings.cal.status.revision', {
        revision: snapshot.revision,
        valid: snapshot.valid ? t('view.settings.cal.status.valid') : t('view.settings.cal.status.invalid'),
      }),
    );
  }

  function updateActions() {
    const checked = validateCalibration(form.params, form.sensors);
    const snapshot = currentSnapshot();
    const atFactory =
      snapshot !== null && paramsAreFactory(snapshot.params) && sensorsAreIdentity(snapshot.sensors);
    // A live auto loop accepts a reconfiguration with `active: true`; the store sends the
    // current switch, so saving must not force auto off just to edit numbers.
    const canSave = Boolean(calibrationStore) && !saving && !externalBusy && dirty && checked.ok;
    const canReset = Boolean(calibrationStore) && !saving && !externalBusy && !(atFactory && !dirty);
    saveButton.disabled = !canSave;
    setAttr(saveButton, 'aria-disabled', canSave ? 'false' : 'true');
    resetCalibrationButton.disabled = !canReset;
    setAttr(resetCalibrationButton, 'aria-disabled', canReset ? 'false' : 'true');
    setText(saveButton, saving ? t('view.settings.cal.actions.saving') : t('view.settings.cal.actions.save'));
    setHidden(autoNote, !autoActive);
    for (const field of allFields()) field.setDisabled(saving || externalBusy);
    renderPresets();
  }

  function renderPresets() {
    const slots = presets ? presets.get() : [];
    const paramsValid = Object.keys(validateParams(form.params).errors).length === 0;
    for (const [index, row] of presetRows.entries()) {
      const slot = slots[index];
      row.input.checked = selectedPreset === index;
      row.input.disabled = saving || externalBusy;
      setText(row.title, slot?.name || t('preset.empty'));
      setText(row.summary, slot ? t('preset.summary', { approach: slot.params.approach_target_c,
        delta: slot.params.delta_rad_target_c, min: slot.params.pump_min_pct }) : '');
      setHidden(row.summary, !slot);
      setHidden(row.emptyHint, Boolean(slot));
      const stored = slot?.name || '';
      if (nameDrafts[index] === storedNames[index]) nameDrafts[index] = stored;
      storedNames[index] = stored;
    }
    setText(presetNameLabel, t('preset.name', { n: selectedPreset + 1 }));
    presetName.setAttribute('placeholder', t('preset.slot', { n: selectedPreset + 1 }));
    if (presetName.value !== nameDrafts[selectedPreset]) presetName.value = nameDrafts[selectedPreset] || '';
    presetName.disabled = saving || externalBusy;
    saveSlot.disabled = saving || externalBusy || !presets || !paramsValid;
    loadSlot.disabled = saving || externalBusy || !slots[selectedPreset];
  }

  function showFailure(result) {
    if (result.invalid) {
      const notice = result.notice || t('view.settings.cal.result.invalidNoNotice');
      setText(
        resultLine,
        t('view.settings.cal.result.invalid', { notice, revision: result.revision }),
      );
      setTone(resultLine, 'warn');
      return;
    }
    const message =
      result.error === 'no command channel'
        ? t('view.settings.cal.result.noChannel')
        : result.error;
    setText(resultLine, t('view.settings.cal.result.failed', { message }));
    setTone(resultLine, 'danger');
  }

  async function save() {
    if (!calibrationStore || saving || externalBusy) return;
    const checked = validateForm();
    if (!checked.ok || !dirty) return;
    saving = true;
    updateActions();
    if (onDraftChange) onDraftChange();
    const result = await calibrationStore.save(checked.values.params, checked.values.sensors);
    saving = false;
    autoActive = Boolean(calibrationStore.get().autoActive);
    if (result.ok) {
      baseline = result.value;
      setFormFromSnapshot(result.value);
      setText(resultLine, t('view.settings.cal.result.saved', { revision: result.value.revision }));
      setTone(resultLine, 'ok');
    } else {
      if (result.invalid) {
        // The backend answered, but with `valid: false`: it fell back to factory values.
        // Adopt that state so the form matches the store, then state the notice verbatim.
        baseline = result.value || calibrationStore.get();
        setFormFromSnapshot(baseline);
      }
      showFailure(result);
    }
    updateStatus();
    updateActions();
    if (onDraftChange) onDraftChange();
  }

  async function resetCalibration() {
    if (!calibrationStore || saving || externalBusy) return;
    saving = true;
    updateActions();
    if (onDraftChange) onDraftChange();
    const result = await calibrationStore.reset();
    saving = false;
    autoActive = Boolean(calibrationStore.get().autoActive);
    if (result.ok) {
      baseline = result.value;
      setFormFromSnapshot(result.value);
      setText(resultLine, t('view.settings.cal.result.reset'));
      setTone(resultLine, 'ok');
    } else {
      showFailure(result);
    }
    updateStatus();
    updateActions();
    if (onDraftChange) onDraftChange();
  }

  /**
   * Adopt the store's snapshot unless the operator is mid-edit. A 50 ms tick
   * carries the same snapshot every time; the numeric comparison keeps the
   * inputs (and the caret) still.
   */
  function adoptFromStore(force = false) {
    if (!calibrationStore) {
      updateStatus();
      return;
    }
    const snapshot = calibrationStore.get();
    if (!force && dirty) return;
    if (!force && baseline && numbersMatch(snapshotNumbers(baseline), snapshot)) {
      baseline = snapshot;
      updateStatus();
      return;
    }
    baseline = snapshot;
    setFormFromSnapshot(snapshot);
    updateStatus();
  }

  function updateDisplayPrefs(next) {
    if (!next) return;
    const theme = THEME_OPTIONS.includes(next.theme) ? next.theme : DEFAULT_THEME;
    for (const [id, input] of themeInputs) input.checked = id === theme;
    setSwitchChecked(fresh.input, next.showFreshnessNumber !== false);
    setSwitchChecked(lease.input, next.showLeaseNumber !== false);
    setSwitchChecked(immediateApply.input, next.immediateApply === true);
    setSwitchChecked(explain.input, next.showExplanatoryText !== false);
    setSwitchChecked(hoverHelp.input, next.showHoverHelp !== false);
    const seconds = next.rpmSmoothingSeconds ?? DEFAULT_DISPLAY_PREFS.rpmSmoothingSeconds;
    if (smoothing !== document.activeElement) smoothing.value = String(seconds);
    const isDefault =
      theme === DEFAULT_THEME &&
      next.showFreshnessNumber !== false &&
      next.showLeaseNumber !== false &&
      next.showExplanatoryText !== false &&
      next.showHoverHelp !== false &&
      next.immediateApply !== true &&
      seconds === DEFAULT_DISPLAY_PREFS.rpmSmoothingSeconds &&
      next.recordWindowSeconds === DEFAULT_RECORD_WINDOW_SECONDS;
    resetButton.disabled = isDefault;
    setAttr(resetButton, 'aria-disabled', isDefault ? 'true' : 'false');
  }

  function update(next, model = null) {
    latestModel = model;
    // Auto state comes from the store (last `set_host_auto` reply), never from a tick key.
    const snapshot = currentSnapshot();
    autoActive = Boolean(snapshot && snapshot.autoActive === true);
    updateDisplayPrefs(next);
    renderLogging(model);
    adoptFromStore(false);
    validateForm();
    updateActions();
  }

  // Initial state: the store is the source; a direct mount with no store still
  // shows the factory values and refuses to save (no command channel).
  const initialPrefs = prefs && typeof prefs.get === 'function' ? prefs.get() : { ...DEFAULT_DISPLAY_PREFS };
  const initialSnapshot = currentSnapshot() || {
    params: { ...DEFAULT_AUTO_PARAMS },
    sensors: { ...DEFAULT_SENSORS },
    revision: 0,
    valid: true,
    notice: null,
  };
  baseline = initialSnapshot;
  setFormFromSnapshot(initialSnapshot);
  updateStatus();
  validateForm();
  updateDisplayPrefs(initialPrefs);
  renderLogging(null);
  updateActions();

  return {
    el,
    refreshUpdates: updates.refresh,
    hasDraft: () => dirty,
    isSaving: () => saving,
    setExternalBusy(value) { externalBusy = value; updateActions(); },
    refreshPresets: renderPresets,
    updateBoard,
    focusSection(id) {
      const target = { params: paramsCard.el, presets: presetPanel, logging: loggingCard.el }[id];
      if (!target || !tabs.select(id === 'logging' ? 'maintenance' : 'advanced')) return;
      scrollInWorkarea(target, toolbar);
      target.focus({ preventScroll: true });
    },
    update,
    inputs: {
      freshness: fresh.input,
      lease: lease.input,
      explanatory: explain.input,
      hoverHelp: hoverHelp.input,
      immediateApply: immediateApply.input,
    },
    calibrationInputs: Object.fromEntries(allFields().map((field) => [field.def.id, field.input])),
    saveButton,
    resetCalibrationButton,
    resetButton,
    refreshLogging,
    refreshLoggingButton: logRefresh,
    loggingStatus: logStatus,
  };
}
