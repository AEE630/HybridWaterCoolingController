import { boardRequestOutcome, flowWindowValid, hasFreshBoardTelemetry } from '../board.js';
import { hasKey, t } from '../i18n/index.js';
import { createCard, createDraftComparison } from './components.js';
import { h, setHidden, setText, setTone, svgPath } from './dom.js';
import { createAutoCalibration } from './auto-calibration.js';

const label = (key) => t(`tuning.${key}`);
const advanced = [
  ['gains', 0, 'pump_kp'], ['gains', 1, 'pump_ki'], ['gains', 2, 'fan_kp'], ['gains', 3, 'fan_ki'],
  ['minimum', 0, 'pump_min', 100], ['maximum', 0, 'pump_max', 100],
  ['rise_pct_s', 0, 'pump_rise'], ['fall_pct_s', 0, 'pump_fall'], ['flow_stop_ms', null, 'flow_stop', 3000],
];
const fan = [
  ['fan_target_centi_c', null, 'fan_target', 10000],
  ['minimum', 1, 'fan_min', 100], ['maximum', 1, 'fan_max', 100],
  ['rise_pct_s', 1, 'fan_rise'], ['fall_pct_s', 1, 'fan_fall'],
  ['fan_start_duty', null, 'fan_start', 100], ['fan_fault_duty', null, 'fan_fault', 100],
  ['fan_retries', null, 'fan_retries', 255], ['fan_spinup_ms', null, 'fan_spinup'], ['fan_retry_ms', null, 'fan_retry'],
];

// Show the two output floors first, with editable points and readback below.
// Use the existing chart colors and separate solid/dashed lines for overlapping values.
function createWaterChart() {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 100 100');
  svg.setAttribute('preserveAspectRatio', 'none');
  svg.setAttribute('aria-hidden', 'true');
  const lines = ['pump', 'fan'].map((name) => svgPath('', { class: `water-line water-${name}` }));
  svg.append(...lines);
  const ticks = [0, 25, 50, 75, 100];
  const labels = ticks.map(() => h('span'));
  const dots = h('div');
  const note = h('span', { class: 'water-note control-note', attrs: { role: 'status' } });
  const plot = h('div', { class: 'water-plot' }, [
    h('div', { class: 'water-y' }, ticks.map((tick) => h('span', { text: `${tick}%` }))),
    h('div', { class: 'water-x' }, labels), svg, dots, note,
  ]);
  let previous;
  function draw(points) {
    const key = JSON.stringify(points);
    if (key === previous) return;
    previous = key;
    const first = points?.[0]?.temperature_centi_c / 100;
    const last = points?.at(-1)?.temperature_centi_c / 100;
    const min = points?.length ? Math.max(0, Math.floor(first / 5) * 5 - 5) : 0;
    const max = points?.length ? Math.min(100, Math.ceil(last / 5) * 5 + 5) : 100;
    labels.forEach((el, i) => setText(el, `${min + (max - min) * ticks[i] / 100}°`));
    setText(note, points?.length ? '' : label(points ? 'water_empty' : 'water_invalid'));
    setHidden(note, !!points?.length);
    dots.replaceChildren();
    lines.forEach((line, index) => {
      let path = '';
      if (points?.length) {
        path = `M0 ${100 - points[0].floor[index]}`;
        for (const point of points) {
          const x = (point.temperature_centi_c - min * 100) / (max - min);
          const y = 100 - point.floor[index];
          path += ` L${x} ${y}`;
          const dot = h('span', { class: `water-dot water-${index ? 'fan' : 'pump'}` });
          dot.style.left = `${x}%`;
          dot.style.top = `${y}%`;
          dots.append(dot);
        }
        path += ` H100`;
      }
      line.setAttribute('d', path);
    });
  }
  return { plot, draw };
}

export function createBoardTuning(client) {
  let status = null;
  let editingDevice = null;
  let revision = null;
  let pending = null;
  let busy = false;
  let dirty = false;
  let editVersion = 0;
  const feedback = h('p', { class: 'control-note', attrs: { role: 'status' } });
  const current = h('p', { class: 'control-note' });
  const announcements = h('p', { class: 'control-note', attrs: { role: 'status' } });
  const controls = [];

  function change() {
    editVersion += 1;
    dirty = true;
    setText(feedback, '');
    render();
  }

  function group(title, definitions) {
    const card = createCard(label(title));
    const grid = h('div', { class: 'board-field-grid' });
    for (const [key, index, name, max = 65535] of definitions) {
      const input = h('input', { class: 'control-input control-input--num',
        data: { tuningField: name },
        attrs: { type: 'number', min: 0, max, step: 1, required: true }, on: { input: change } });
      const refs = h('small', { class: 'control-note' });
      grid.append(h('label', { class: 'control-field board-field' }, [
        h('span', { class: 'control-field-label', text: label(name) }), input, refs,
      ]));
      controls.push({ key, index, input, refs, max });
    }
    card.body.append(grid);
    return card.el;
  }

  const advancedCard = group('advanced', advanced);
  const fanCard = group('fan', fan);
  const wizard = createCard(label('calibration'));
  const wizardFields = [
    ['ceiling', 'calibration_ceiling', 100, ''],
    ['step', 'calibration_step', 100, '5'],
    ['dwell_ms', 'calibration_dwell', 65535, '1000'],
    ['max_water_centi_c', 'calibration_temperature', 5000, ''],
  ].map(([key, title, max, initial]) => {
    const input = h('input', { class: 'control-input control-input--num',
      attrs: { type: 'number', min: 1, max, step: 1, required: true }, on: { input: render } });
    input.value = initial;
    return { key, max, input, el: h('label', { class: 'control-field board-field' }, [
      h('span', { text: label(title) }), input,
    ]) };
  });
  const ceiling = wizardFields[0].input;
  let ceilingEdited = false;
  ceiling.addEventListener('input', () => { ceilingEdited = true; });
  const wizardStatus = h('p', { class: 'control-note', attrs: { role: 'status' } });
  const water = createCard(label('water'), { className: 'water-card' });
  const chart = createWaterChart();
  const rows = [];
  const fields = h('div', { class: 'water-fields' });
  const waterRefs = h('p', { class: 'control-note water-refs' });
  const columns = ['temp', 'pump', 'fan'];
  const add = button('water_add', () => {
    if (rows.length >= 4) return;
    addPoint();
    change();
    rows.at(-1).inputs[0].focus();
  });
  function addPoint(point) {
    const values = point ? [point.temperature_centi_c / 100, ...point.floor] : ['', '', ''];
    const inputs = columns.map((name, index) => {
      const input = h('input', { class: 'control-input', data: { waterField: name },
        attrs: { type: 'number', min: 0, max: 100, step: index ? 1 : 0.01, required: true,
          'aria-label': label(`water_${name}`) }, on: { input: change } });
      input.value = String(values[index]);
      return input;
    });
    const remove = button('water_remove', () => {
      rows.splice(rows.indexOf(row), 1);
      fields.replaceChildren(...rows.map(({ el }) => el));
      change();
    });
    const row = { inputs, el: h('div', { class: 'water-row' }, [...inputs, remove]) };
    rows.push(row);
    fields.append(row.el);
  }
  water.actions.append(add);
  water.body.append(chart.plot,
    h('div', { class: 'water-row water-head' }, columns.map((name) =>
      h('span', { class: `water-${name}`, text: label(`water_${name}`) }))),
    fields, h('p', { class: 'control-note', text: label('water_format') }), waterRefs);

  function show(text, tone = 'warn') {
    setText(feedback, hasKey(`board.error.${text}`) ? t(`board.error.${text}`) : text);
    setTone(feedback, tone);
  }

  function get(settings, {key, index}) {
    return index === null ? settings[key] : settings[key][index];
  }

  function draft(points) {
    if (!status?.tuning) return null;
    const settings = structuredClone(status.tuning.stored);
    for (const { key, index, input, max } of controls) {
      const value = input.value.trim() === '' ? NaN : Number(input.value);
      if (!Number.isInteger(value) || value < 0 || value > max) return null;
      if (index === null) settings[key] = value;
      else settings[key][index] = value;
    }
    settings.water = points;
    if (!settings.water || settings.minimum.some((min, index) => min > settings.maximum[index]) ||
        (settings.flow_stop_ms !== 0 && settings.flow_stop_ms < 400) ||
        (settings.fan_retries && (!settings.minimum[1] || settings.fan_spinup_ms < 400 || settings.fan_retry_ms < 200 ||
          [settings.fan_start_duty, settings.fan_fault_duty].some(
            (value) => value < settings.minimum[1] || value > settings.maximum[1])))) return null;
    return settings;
  }

  function waterPoints() {
    const maximum = controls.filter(({ key }) => key === 'maximum').map(({ input }) => Number(input.value));
    const points = [];
    for (const { inputs } of rows) {
      const parts = inputs.map((input) => input.value.trim());
      const [temperature, pump, fan] = parts.map(Number);
      if (parts.some((part) => part === '') ||
          !Number.isFinite(temperature) || temperature < 0 || temperature > 100 ||
          Math.abs(Math.round(temperature * 100) - temperature * 100) > 1e-7 ||
          !Number.isInteger(pump) || !Number.isInteger(fan) || pump < 0 || fan < 0 ||
          pump > maximum[0] || fan > maximum[1]) return null;
      const point = { temperature_centi_c: Math.round(temperature * 100), floor: [pump, fan] };
      const previous = points.at(-1);
      if (previous && (point.temperature_centi_c <= previous.temperature_centi_c ||
          pump < previous.floor[0] || fan < previous.floor[1])) return null;
      points.push(point);
    }
    return points;
  }

  function waterText(settings) {
    return settings.water.map((point) =>
      `${point.temperature_centi_c / 100} °C (${point.floor[0]}% / ${point.floor[1]}%)`).join(' · ') || '—';
  }

  function adopt(settings, version) {
    revision = version;
    controls.forEach((field) => { field.input.value = String(get(settings, field)); });
    rows.length = 0;
    fields.replaceChildren();
    settings.water.forEach(addPoint);
    dirty = false;
  }

  function send(operation) {
    const settings = operation === 'cancel' ? null : draft(waterPoints());
    if (operation !== 'cancel' && !settings) return;
    return submit('set_tuning', { operation, revision, settings }, operation);
  }

  async function submit(action, args, operation) {
    busy = true;
    const device = editingDevice;
    const submittedEditVersion = editVersion;
    render();
    const reply = await client.request(action, args);
    busy = false;
    if (device !== editingDevice) { render(); return; }
    if (reply?.ok && reply.value) {
      pending = { receipt: reply.value, operation, revision: args.revision, submittedEditVersion };
    } else show(reply?.error || t('board.request_unconfirmed'));
    update(client.get());
  }

  function button(key, action, primary = false) {
    return h('button', {
      class: primary ? 'button button--primary' : 'button', text: label(key),
      attrs: { type: 'button' }, on: { click: action },
    });
  }
  function calibrationSpec() {
    const spec = {};
    for (const { key, max, input } of wizardFields) {
      const value = Number(input.value);
      if (!Number.isInteger(value) || value < 1 || value > max) return null;
      spec[key] = value;
    }
    if (!status?.tuning || spec.ceiling > status.tuning.effective.maximum[1]) return null;
    return spec.ceiling > spec.step && spec.dwell_ms >= 400 ? spec : null;
  }

  function sendCalibration(spec) {
    return submit('fan_calibration', { revision, spec }, 'calibration');
  }

  const startCal = button('calibration_begin', () => {
    if (startCal.disabled) return;
    const spec = calibrationSpec();
    if (spec) void sendCalibration(spec);
  }, true);
  startCal.disabled = true;
  const clearCal = button('calibration_clear', () => sendCalibration(null));
  const copyCal = button('calibration_copy', () => {
    const calibration = status?.tuning?.fan_calibration;
    if (calibration?.phase !== 5) return;
    controls.find(({ key, index }) => key === 'minimum' && index === 1).input.value = String(calibration.sustaining);
    controls.find(({ key }) => key === 'fan_start_duty').input.value = String(calibration.starting);
    change();
    show(label('calibration_draft'), 'ok');
  });
  wizard.body.append(h('div', { class: 'board-field-grid' }, wizardFields.map(({ el }) => el)),
    h('p', { class: 'control-note', text: label('calibration_conditions') }), wizardStatus,
    h('div', { class: 'control-actions' }, [startCal, clearCal, copyCal]));
  const fanSection = h('div', { class: 'board-controls settings-board-sensors' }, [fanCard, wizard.el]);
  const automaticCalibration = createAutoCalibration(client);

  const comparison = createDraftComparison();
  const tryButton = button('try', () => send('try'), true);
  const saveButton = button('save', () => send('save'), true);
  const cancelButton = button('cancel', () => send('cancel'));
  const discard = button('discard', () => { adopt(status.tuning.stored, status.tuning.revision); show(''); render(); });
  const actions = h('section', { class: 'card board-config-actions', attrs: { 'aria-label': label('advanced') } }, [
    h('div', { class: 'cal-save-row' }, [current, h('div', { class: 'control-actions' }, [
      tryButton, saveButton, cancelButton, discard,
    ])]),
    announcements, comparison.el, feedback,
  ]);

  function render() {
    const tuning = status?.tuning;
    const telemetry = status?.telemetry;
    const currentRevision = tuning && revision === tuning.revision && revision === telemetry?.config_revision;
    const available = hasFreshBoardTelemetry(status) && currentRevision &&
      revision > 0 && !busy && !pending && !status.pending;
    const stopped = telemetry?.output_state === 2 && !telemetry.switch_drives &&
      telemetry.applied_duty.every((value) => value === 0);
    const boardAuto = telemetry?.output_state === 1 && telemetry.mode === 0 && !(telemetry.flags & 8);
    const points = waterPoints();
    const candidate = draft(points);
    add.disabled = rows.length >= 4 || !tuning;
    chart.draw(points);
    const configReady = currentRevision && status.config?.revision === revision;
    const windowMismatch = candidate && configReady && !flowWindowValid(status.config, candidate.flow_stop_ms);
    const valid = !!candidate && configReady && !windowMismatch;
    const maintenanceChanged = valid && (candidate.minimum[1] !== tuning.stored.minimum[1] || [
      'flow_stop_ms', 'fan_start_duty', 'fan_fault_duty', 'fan_retries', 'fan_spinup_ms', 'fan_retry_ms',
    ].some((key) => candidate[key] !== tuning.stored[key]));
    const calibration = tuning?.fan_calibration;
    const calibrating = calibration && calibration.phase >= 1 && calibration.phase <= 4;
    tryButton.disabled = !(available && boardAuto && valid && dirty && !calibrating && !maintenanceChanged);
    saveButton.disabled = !(available && stopped && valid && dirty);
    cancelButton.disabled = !(available && tuning.trial);
    discard.disabled = !tuning || busy || !!pending || !dirty;
    startCal.disabled = !(available && boardAuto && !tuning.trial && calibration?.phase === 0 && calibrationSpec());
    clearCal.disabled = !(available && calibration?.phase);
    copyCal.disabled = calibration?.phase !== 5;
    setText(wizardStatus, calibration?.phase
      ? t(`tuning.calibration.${calibration.phase}`, { ...calibration }) : '');
    setText(current, !tuning ? '' : `${label(tuning.trial ? 'trial_active' : 'stored_active')} · ${tuning.revision}`);
    let message = '';
    if (tuning) {
      if (dirty && !currentRevision) message = label('revision_changed');
      else if (!configReady) message = t('board.await_tuning');
      else if (windowMismatch) message = t('board.flow_window_error');
      else if (dirty && !valid) message = label('invalid');
      else if (stopped) message = label('save_ready');
      else message = label(maintenanceChanged ? 'maintenance_rule' : 'trial_rule');
    }
    setText(announcements, message);
    if (!tuning) return;
    const changes = [];
    for (const field of controls) {
      const saved = get(tuning.stored, field);
      const changed = dirty && (field.input.value === '' || Number(field.input.value) !== saved);
      field.input.classList.toggle('draft-changed', changed);
      if (changed) changes.push([label(field.input.dataset.tuningField), saved, field.input.value || '—']);
      setText(field.refs, t('tuning.values', { active: get(tuning.effective, field), saved: get(tuning.stored, field) }));
    }
    if (dirty && points && waterText({ water: points }) !== waterText(tuning.stored)) {
      changes.push([t('settings.curve'), waterText(tuning.stored), waterText({ water: points })]);
    }
    comparison.update(changes);
    setText(waterRefs, t('tuning.values', {
      active: waterText(tuning.effective),
      saved: waterText(tuning.stored),
    }));
  }

  function update(next) {
    status = next;
    if (next?.device_id && next.device_id !== editingDevice) {
      editingDevice = next.device_id;
      revision = null;
      pending = null;
      dirty = false;
      ceilingEdited = false;
      show('');
    }
    const tuning = status?.tuning;
    if (tuning) {
      // The wizard follows saved limits independently of unsaved tuning edits.
      const savedMax = String(tuning.stored.maximum[1]);
      const activeMax = String(tuning.effective.maximum[1]);
      if (!ceilingEdited && ceiling.value !== savedMax) ceiling.value = savedMax;
      if (ceiling.getAttribute('max') !== activeMax) ceiling.setAttribute('max', activeMax);

      const outcome = boardRequestOutcome(status, pending?.receipt);
      if (outcome && outcome.state !== 'pending') {
        if (outcome.state === 'succeeded') {
          if (pending.operation === 'save') {
            if (editVersion === pending.submittedEditVersion) adopt(tuning.stored, tuning.revision);
            else if (tuning.revision === pending.revision + 1) revision = tuning.revision;
          }
          show(label('confirmed'), 'ok');
        } else show(outcome.error || t('board.request_unconfirmed'));
        pending = null;
      }
      if (!dirty && revision !== tuning.revision) adopt(tuning.stored, tuning.revision);
    }
    render();
  }

  return { sections: { advanced: advancedCard, fan: fanSection, feedforward: water.el, automatic: automaticCalibration.el }, actions, update(next) { automaticCalibration.update(next); update(next); } };
}
