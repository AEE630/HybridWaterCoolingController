import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, test } from 'node:test';

import { makeTick } from '../fixture.js';
import { click, findButton, flush, installDom } from './dom-stub.mjs';
import {
  AUTO_PARAM_DEFS,
  DEFAULT_AUTO_PARAMS,
  DEFAULT_SENSORS,
  FLOW_K_DEF,
  FLOW_K_FACTORY_PPL,
  SENSOR_OFFSET_DEFS,
  calibrateDelta,
  calibrateFlow,
  calibrateTemperature,
  createCalibrationStore,
  flowDisplayLpm,
  flowIsCalibrated,
  validateCalibration,
} from '../../../crates/bypass-gui/frontend/calibration.js';
import { catalogueFor, getLocale, hasKey, LOCALES } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createApp } from '../../../crates/bypass-gui/frontend/main.js';
import { telemetryTrend } from '../../../crates/bypass-gui/frontend/selectors/metrics.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createStore } from '../../../crates/bypass-gui/frontend/store.js';

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

function rustSource() {
  return readFileSync(new URL('../../../crates/bypass-auto/src/calibration.rs', import.meta.url), 'utf8');
}

function rustBound(source, name) {
  const match = source.match(new RegExp(`${name}: (?:f32|u16) = (-?[0-9_.]+)`));
  assert.ok(match, `${name} is not a numeric constant in calibration.rs`);
  return Number(match[1].replace(/_/g, ''));
}

function calibrationSnapshot(overrides = {}) {
  return {
    params: { ...DEFAULT_AUTO_PARAMS, ...(overrides.params || {}) },
    sensors: { ...DEFAULT_SENSORS, ...(overrides.sensors || {}) },
    revision: overrides.revision ?? 0,
    valid: overrides.valid !== false,
    notice: overrides.notice ?? null,
  };
}

function autoState(overrides = {}) {
  return {
    active: false,
    phase: 'off',
    reason: null,
    pump_pct: 30,
    fan_pct: 20,
    applied_pump_a: 30,
    applied_pump_b: 30,
    applied_fan: 20,
    fan_integral: 0,
    pump_integral: 0,
    frame_index: null,
    heartbeat_suspended: false,
    ...overrides,
  };
}

function makeCommands(initial = calibrationSnapshot(), active = false) {
  const calls = [];
  let snapshot = initial;
  return {
    calls,
    get snapshot() {
      return snapshot;
    },
    async invoke(name, args = {}) {
      if (name === 'set_host_auto') {
        calls.push({ name, args });
        if (typeof args.active === 'boolean') active = args.active;
        const checked = validateCalibration(args.params, args.calibration);
        if (!checked.ok) return { ok: false, error: 'invalid calibration' };
        snapshot = {
          params: checked.values.params,
          sensors: checked.values.sensors,
          revision: snapshot.revision + 1,
          valid: true,
          notice: null,
        };
        // The backend's reply is one flat object: auto state + calibration snapshot.
        return {
          ok: true,
          value: {
            ...autoState({ active, phase: active ? 'running' : 'off' }),
            ...snapshot,
          },
        };
      }
      if (name === 'engine_mode') {
        return {
          ok: true,
          value: { engine: 'mock', mock: true, tick_period_ms: 50, emit_errors: 0, calibration: snapshot },
        };
      }
      return { ok: true, value: null };
    },
  };
}

function runningTick(overrides = {}) {
  return makeTick({
    heartbeat: { expected_ms: 500, sent: 12, age_ms: 120, running: true, reason: null },
    telemetry: {
      t_water_in_c: 24.8,
      t_water_out_c: 31.2,
      t_ambient_c: 23.1,
      delta_t_c: 6.4,
      flow_lpm: 1.42,
      current_ma: 820,
      adc_ok: true,
      aht_ok: true,
      ina_ok: true,
    },
    ...overrides,
  });
}

function createHarness({ snapshot = calibrationSnapshot(), commands = null } = {}) {
  const root = env.doc.createElement('div');
  root.id = 'app';
  env.doc.register(root);
  const store = createStore({ capacity: 64 });
  const cmd = commands || makeCommands(snapshot);
  const calibration = createCalibrationStore({
    invoke: (name, args) => cmd.invoke(name, args),
  });
  calibration.adoptSnapshot(snapshot);
  const app = createApp({
    store,
    environment: { tauri: true, preview: false },
    commands: cmd,
    calibration,
    doc: env.doc,
    win: env.win,
  });
  app.start();
  store.ingest(runningTick({ seq: 1 }));
  env.clock.advance(20);
  return { app, store, cmd, calibration, root };
}

function settingsOf(app) {
  return app.shell.el.querySelector('.view--settings');
}

function type(input, value) {
  input.value = String(value);
  input.dispatchEvent({ type: 'input' });
}

function previewRow(settings, rowId) {
  return settings.querySelector(`[data-row="${rowId}"]`);
}

test('the frontend bounds and factory values match the Rust calibration model', () => {
  const source = rustSource();
  const pairs = [
    ['FAN_KP_MIN', AUTO_PARAM_DEFS.find((def) => def.id === 'fan_kp').min],
    ['FAN_KP_MAX', AUTO_PARAM_DEFS.find((def) => def.id === 'fan_kp').max],
    ['FAN_KI_MIN', AUTO_PARAM_DEFS.find((def) => def.id === 'fan_ki_per_s').min],
    ['FAN_KI_MAX', AUTO_PARAM_DEFS.find((def) => def.id === 'fan_ki_per_s').max],
    ['PUMP_KP_MIN', AUTO_PARAM_DEFS.find((def) => def.id === 'pump_kp').min],
    ['PUMP_KP_MAX', AUTO_PARAM_DEFS.find((def) => def.id === 'pump_kp').max],
    ['PUMP_KI_MIN', AUTO_PARAM_DEFS.find((def) => def.id === 'pump_ki_per_s').min],
    ['PUMP_KI_MAX', AUTO_PARAM_DEFS.find((def) => def.id === 'pump_ki_per_s').max],
    ['APPROACH_TARGET_MIN_C', AUTO_PARAM_DEFS.find((def) => def.id === 'approach_target_c').min],
    ['APPROACH_TARGET_MAX_C', AUTO_PARAM_DEFS.find((def) => def.id === 'approach_target_c').max],
    ['DELTA_RAD_TARGET_MIN_C', AUTO_PARAM_DEFS.find((def) => def.id === 'delta_rad_target_c').min],
    ['DELTA_RAD_TARGET_MAX_C', AUTO_PARAM_DEFS.find((def) => def.id === 'delta_rad_target_c').max],
    ['DEADBAND_MIN_C', AUTO_PARAM_DEFS.find((def) => def.id === 'fan_deadband_c').min],
    ['DEADBAND_MAX_C', AUTO_PARAM_DEFS.find((def) => def.id === 'fan_deadband_c').max],
    ['PUMP_MIN_PCT_MIN', AUTO_PARAM_DEFS.find((def) => def.id === 'pump_min_pct').min],
    ['PUMP_MIN_PCT_MAX', AUTO_PARAM_DEFS.find((def) => def.id === 'pump_min_pct').max],
    ['TEMPERATURE_OFFSET_LIMIT_C', SENSOR_OFFSET_DEFS[0].max],
    ['TEMPERATURE_OFFSET_STEP_C', SENSOR_OFFSET_DEFS[0].step],
    ['FLOW_K_MIN_PPL', FLOW_K_DEF.min],
    ['FLOW_K_MAX_PPL', FLOW_K_DEF.max],
    ['FLOW_K_STEP_PPL', FLOW_K_DEF.step],
    ['FLOW_K_FACTORY_PPL', FLOW_K_FACTORY_PPL],
  ];
  for (const [name, actual] of pairs) {
    assert.equal(actual, rustBound(source, name), `${name} drifted from the Rust model`);
  }

  assert.deepEqual(
    { ...DEFAULT_AUTO_PARAMS },
    {
      fan_kp: 5,
      fan_ki_per_s: 0.5,
      pump_kp: 10,
      pump_ki_per_s: 1,
      approach_target_c: 8,
      delta_rad_target_c: 3,
      fan_deadband_c: 0.3,
      pump_deadband_c: 0.5,
      pump_min_pct: 30,
    },
  );
  assert.deepEqual({ ...DEFAULT_SENSORS }, {
    t_in_offset_c: 0,
    t_out_offset_c: 0,
    t_amb_offset_c: 0,
    flow_k_ppl: 450,
  });
});

test('field validation refuses each bound and the off-step cases with stable codes', () => {
  for (const def of AUTO_PARAM_DEFS) {
    assert.deepEqual(validateCalibration({ ...DEFAULT_AUTO_PARAMS, [def.id]: def.min - 0.01 }, DEFAULT_SENSORS).errors.params[def.id], { code: 'range' });
    assert.deepEqual(validateCalibration({ ...DEFAULT_AUTO_PARAMS, [def.id]: def.max + 0.01 }, DEFAULT_SENSORS).errors.params[def.id], { code: 'range' });
    assert.deepEqual(validateCalibration({ ...DEFAULT_AUTO_PARAMS, [def.id]: Number.NaN }, DEFAULT_SENSORS).errors.params[def.id], { code: 'required' });
    assert.equal(validateCalibration({ ...DEFAULT_AUTO_PARAMS, [def.id]: def.min }, DEFAULT_SENSORS).ok, true, `${def.id} lower edge`);
    assert.equal(validateCalibration({ ...DEFAULT_AUTO_PARAMS, [def.id]: def.max }, DEFAULT_SENSORS).ok, true, `${def.id} upper edge`);
  }
  for (const def of SENSOR_OFFSET_DEFS) {
    assert.deepEqual(validateCalibration(DEFAULT_AUTO_PARAMS, { ...DEFAULT_SENSORS, [def.id]: 5.1 }).errors.sensors[def.id], { code: 'range' });
    assert.deepEqual(validateCalibration(DEFAULT_AUTO_PARAMS, { ...DEFAULT_SENSORS, [def.id]: -5.1 }).errors.sensors[def.id], { code: 'range' });
    assert.deepEqual(validateCalibration(DEFAULT_AUTO_PARAMS, { ...DEFAULT_SENSORS, [def.id]: 0.15 }).errors.sensors[def.id], { code: 'step' });
    assert.equal(validateCalibration(DEFAULT_AUTO_PARAMS, { ...DEFAULT_SENSORS, [def.id]: 0.1 }).ok, true);
  }
  for (const k of [99, 2001]) {
    assert.deepEqual(validateCalibration(DEFAULT_AUTO_PARAMS, { ...DEFAULT_SENSORS, flow_k_ppl: k }).errors.sensors.flow_k_ppl, { code: 'range' });
  }
  for (const k of [451, 1001]) {
    assert.deepEqual(validateCalibration(DEFAULT_AUTO_PARAMS, { ...DEFAULT_SENSORS, flow_k_ppl: k }).errors.sensors.flow_k_ppl, { code: 'step' });
  }
  assert.equal(validateCalibration(DEFAULT_AUTO_PARAMS, { ...DEFAULT_SENSORS, flow_k_ppl: 460 }).ok, true);
});

test('sensor math is offset for temperature and 450/K for flow', () => {
  assert.equal(calibrateTemperature(24.8, 0.5), 25.3);
  assert.ok(Math.abs(calibrateTemperature(31.2, -0.5) - 30.7) < 1e-12);
  assert.ok(Math.abs(calibrateFlow(1.42, 460) - (1.42 * 450) / 460) < 1e-12);
  assert.equal(calibrateFlow(1.42, 450), 1.42);
  assert.ok(Number.isNaN(calibrateTemperature(Number.NaN, 0.5)));
});

test('delta follows out - in: raw + off_out - off_in for both signs of each offset', () => {
  const raw = 6.4;
  // Both offsets positive: outlet correction adds, inlet correction subtracts.
  assert.ok(Math.abs(calibrateDelta(raw, 0.5, 2) - (raw + 2 - 0.5)) < 1e-12);
  // Both offsets negative.
  assert.ok(Math.abs(calibrateDelta(raw, -1, -0.5) - (raw - 0.5 + 1)) < 1e-12);
  // One-sided offsets, both directions.
  assert.equal(calibrateDelta(raw, 1, 0), raw - 1);
  assert.equal(calibrateDelta(raw, 0, 1), raw + 1);
  // The payload delta is `out - in`, so the sign is the reverse of the old
  // `raw + off_in - off_out` implementation.
  assert.equal(calibrateDelta(raw, 0, 1), 7.4);
  assert.equal(calibrateDelta(raw, 1, 0), 5.4);
});

test('delta calibration is bounded by 20 °C of error at the ±5 °C offset limits', () => {
  const raw = 6.4;
  // The two offsets can add 10 °C or subtract 10 °C from the raw delta.
  assert.equal(calibrateDelta(raw, -5, 5), raw + 10);
  assert.equal(calibrateDelta(raw, 5, -5), raw - 10);
  // A reversed sign would differ by exactly 20 °C at these corners.
  const reversed = (delta, tIn, tOut) => delta + tIn - tOut;
  assert.equal(calibrateDelta(raw, -5, 5) - reversed(raw, -5, 5), 20);
  assert.equal(reversed(raw, 5, -5) - calibrateDelta(raw, 5, -5), 20);
  assert.ok(Number.isNaN(calibrateDelta(Number.NaN, 5, -5)));
});

test('a tick cannot carry calibration or auto: engine_mode and set_host_auto are the only reads', async () => {
  const { app, store, calibration } = createHarness();
  try {
    const before = calibration.get();
    const tick = runningTick({ seq: 2 });
    // Both are deliberately injected where S3 used to expect a tick key. Nothing may read them.
    tick.calibration = {
      revision: 99,
      t_in_offset: 4.5,
      t_out_offset: 4.5,
      t_amb_offset: 4.5,
      flow_k: 1000,
      valid: true,
      dirty: false,
    };
    tick.auto = { active: true, phase: 'running' };
    store.ingest(tick);
    app.navigate('settings');
    env.clock.advance(20);
    await flush();
    assert.deepEqual(calibration.get(), before, 'a tick key moved the calibration store');
    const settings = settingsOf(app);
    assert.equal(settings.querySelector('#cal-flow-k-ppl').value, '450');
    assert.equal(settings.querySelector('#cal-fan-kp').disabled, false, 'a tick key gated the form');
    const note = settings
      .querySelectorAll('.settings-safety')
      .find((node) => node.textContent.includes('保存标定会更新'));
    assert.ok(note);
    assert.equal(note.hidden, true, 'a tick key claimed auto was running');
  } finally {
    app.destroy();
  }
});

test('the settings form starts at the factory calibration and previews raw values unchanged', async () => {
  const { app } = createHarness();
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    assert.equal(settings.querySelector('#cal-fan-kp').value, '5');
    assert.equal(settings.querySelector('#cal-fan-ki-per-s').value, '0.5');
    assert.equal(settings.querySelector('#cal-pump-min-pct').value, '30');
    assert.equal(settings.querySelector('#cal-t-in-offset-c').value, '0');
    assert.equal(settings.querySelector('#cal-flow-k-ppl').value, '450');
    assert.equal(findButton(settings, '应用并保存').disabled, true, 'clean form must not save');

    const inlet = previewRow(settings, 'waterIn');
    const cells = inlet.querySelectorAll('td');
    assert.equal(cells[0].textContent, '24.8°C');
    assert.equal(cells[1].textContent, '24.8°C');
    const flow = previewRow(settings, 'flow');
    assert.match(flow.querySelectorAll('td')[0].textContent, /1\.42L\/min/);
    assert.match(flow.querySelectorAll('td')[1].textContent, /1\.42L\/min/);

    const current = previewRow(settings, 'current');
    assert.match(current.querySelectorAll('td')[0].textContent, /^820mA/);
    assert.match(current.querySelectorAll('td')[1].textContent, /^—mA/);
    assert.match(current.textContent, /原始 · 不可校准/);
  } finally {
    app.destroy();
  }
});

test('an out-of-range parameter is refused inline, disables save and never calls the backend', async () => {
  const { app, cmd } = createHarness();
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    type(settings.querySelector('#cal-fan-kp'), 25);
    const error = settings.querySelector('#cal-fan-kp-error');
    assert.equal(error.hidden, false);
    assert.match(error.textContent, /必须在 1–20 之间/);
    assert.equal(settings.querySelector('#cal-fan-kp').getAttribute('aria-invalid'), 'true');
    assert.equal(findButton(settings, '应用并保存').disabled, true);
    click(findButton(settings, '应用并保存'));
    await flush();
    assert.equal(cmd.calls.filter((call) => call.name === 'set_host_auto').length, 0, 'invalid form reached the backend');

    type(settings.querySelector('#cal-fan-kp'), 7.5);
    assert.equal(error.hidden, true);
    assert.equal(findButton(settings, '应用并保存').disabled, false);
  } finally {
    app.destroy();
  }
});

test('saving sends the whole calibration through set_host_auto and the preview follows', async () => {
  const { app, cmd, calibration } = createHarness();
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    type(settings.querySelector('#cal-fan-kp'), 7.5);
    type(settings.querySelector('#cal-t-in-offset-c'), 0.5);
    type(settings.querySelector('#cal-flow-k-ppl'), 460);
    // Live preview before the save: 24.8 + 0.5 and 1.42 × 450 / 460.
    const inlet = previewRow(settings, 'waterIn').querySelectorAll('td');
    assert.equal(inlet[1].textContent, '25.3°C');
    const flow = previewRow(settings, 'flow').querySelectorAll('td');
    assert.equal(flow[1].textContent, '1.39L/min');

    click(findButton(settings, '应用并保存'));
    await flush();

    const saves = cmd.calls.filter((call) => call.name === 'set_host_auto');
    assert.equal(saves.length, 1);
    assert.equal(saves[0].args.active, undefined, 'a settings save must not start auto');
    assert.equal(saves[0].args.params.fan_kp, 7.5);
    assert.equal(saves[0].args.params.pump_kp, 10);
    assert.equal(saves[0].args.calibration.t_in_offset_c, 0.5);
    assert.equal(saves[0].args.calibration.flow_k_ppl, 460);
    assert.match(settings.querySelector('.cal-result').textContent, /已保存 · revision 1/);
    assert.equal(calibration.get().params.fan_kp, 7.5);
    assert.equal(calibration.get().sensors.flow_k_ppl, 460);
    assert.equal(findButton(settings, '应用并保存').disabled, true, 'a saved form is clean');
  } finally {
    app.destroy();
  }
});

test('a refused save is shown verbatim and leaves the form and store untouched', async () => {
  const commands = makeCommands();
  const failing = {
    calls: commands.calls,
    async invoke(name, args) {
      if (name === 'set_host_auto') {
        commands.calls.push({ name, args });
        return { ok: false, error: '本机自动运行中，拒绝修改标定' };
      }
      return commands.invoke(name, args);
    },
  };
  const { app, calibration } = createHarness({ commands: failing });
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    type(settings.querySelector('#cal-pump-kp'), 12);
    click(findButton(settings, '应用并保存'));
    await flush();
    assert.match(settings.querySelector('.cal-result').textContent, /保存失败：本机自动运行中/);
    assert.equal(calibration.get().params.pump_kp, 10, 'a refused save moved the store');
    assert.equal(settings.querySelector('#cal-pump-kp').value, '12', 'the operator edit was discarded');
  } finally {
    app.destroy();
  }
});

test('reset sends the factory values and returns the form to them', async () => {
  const { app, cmd } = createHarness({
    snapshot: calibrationSnapshot({
      params: { fan_kp: 7.5, pump_kp: 12 },
      sensors: { t_in_offset_c: 0.5, flow_k_ppl: 460 },
      revision: 4,
    }),
  });
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    assert.equal(settings.querySelector('#cal-fan-kp').value, '7.5');
    click(findButton(settings, '恢复出厂标定'));
    await flush();
    const saves = cmd.calls.filter((call) => call.name === 'set_host_auto');
    assert.equal(saves.length, 1);
    assert.deepEqual(saves[0].args.params, { ...DEFAULT_AUTO_PARAMS });
    assert.deepEqual(saves[0].args.calibration, { ...DEFAULT_SENSORS });
    assert.equal(settings.querySelector('#cal-fan-kp').value, '5');
    assert.equal(settings.querySelector('#cal-flow-k-ppl').value, '450');
    assert.match(settings.querySelector('.cal-result').textContent, /已恢复出厂标定/);
    assert.equal(saves[0].args.active, undefined);
    const status = settings.querySelector('.cal-status');
    assert.equal(status.dataset.tone, 'ok');
    assert.match(settings.querySelector('.cal-revision').textContent, /revision 5/);
  } finally {
    app.destroy();
  }
});

test('a stored calibration is adopted on mount (the engine_mode read path)', async () => {
  const snapshot = calibrationSnapshot({
    params: { fan_kp: 6.5, pump_min_pct: 40 },
    sensors: { t_out_offset_c: -1, flow_k_ppl: 500 },
    revision: 9,
    notice: 'auto-params.json 无法使用（JSON：bad）；已整体退回出厂标定，未部分应用。',
    valid: false,
  });
  const { app } = createHarness({ snapshot });
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    assert.equal(settings.querySelector('#cal-fan-kp').value, '6.5');
    assert.equal(settings.querySelector('#cal-pump-min-pct').value, '40');
    assert.equal(settings.querySelector('#cal-t-out-offset-c').value, '-1');
    assert.equal(settings.querySelector('#cal-flow-k-ppl').value, '500');
    assert.match(settings.querySelector('.cal-status').textContent, /无法使用/);
    assert.equal(settings.querySelector('.cal-status').dataset.tone, 'warn');
    assert.match(settings.querySelector('.cal-revision').textContent, /revision 9/);
  } finally {
    app.destroy();
  }
});

test('a missing or gated sensor shows an em dash in both columns and never a fake value', async () => {
  const { app, store } = createHarness();
  try {
    const tick = runningTick({
      seq: 2,
      telemetry: { t_ambient_c: null, aht_ok: false },
    });
    store.ingest(tick);
    app.navigate('settings');
    env.clock.advance(20);
    await flush();
    const settings = settingsOf(app);
    const ambient = previewRow(settings, 'ambient').querySelectorAll('td');
    assert.match(ambient[0].textContent, /^—°C/, 'the raw cell must be an em dash, not a number');
    assert.match(ambient[1].textContent, /^—°C/, 'the calibrated cell must be an em dash');
    assert.match(previewRow(settings, 'ambient').textContent, /门控关闭/);
    assert.match(previewRow(settings, 'ambient').textContent, /不显示/);
  } finally {
    app.destroy();
  }
});

test('a save while auto is off persists and never arms or stops auto', async () => {
  const { app, cmd, calibration } = createHarness();
  try {
    app.navigate('settings');
    await flush();
    assert.equal(calibration.get().autoActive, false);
    const settings = settingsOf(app);
    type(settings.querySelector('#cal-pump-kp'), 14);
    click(findButton(settings, '应用并保存'));
    await flush();
    const save = cmd.calls.find((call) => call.name === 'set_host_auto');
    assert.ok(save);
    assert.equal(save.args.active, undefined, 'an off-loop save must not arm auto');
    assert.match(settings.querySelector('.cal-result').textContent, /已保存 · revision 1/);
    assert.equal(calibration.get().autoActive, false, 'the reply must not flip the switch');
    const note = settings
      .querySelectorAll('.settings-safety')
      .find((node) => node.textContent.includes('保存标定会更新'));
    assert.ok(note);
    assert.equal(note.hidden, true);
  } finally {
    app.destroy();
  }
});

test('saving after an engine abort never replays a cached enable', async () => {
  const { app, cmd, calibration } = createHarness();
  try {
    calibration.setAutoActive(true);
    const { params, sensors } = calibration.get();
    const saved = await calibration.save(params, sensors);
    assert.equal(saved.ok, true);
    const save = cmd.calls.find((call) => call.name === 'set_host_auto');
    assert.equal(Object.hasOwn(save.args, 'active'), false);
    assert.equal(calibration.get().autoActive, false);
  } finally {
    app.destroy();
  }
});

test('a save while auto is on keeps the current switch and reconfigures the live loop', async () => {
  const { app, store, cmd, calibration } = createHarness({ commands: makeCommands(calibrationSnapshot(), true) });
  try {
    calibration.setAutoActive(true);
    store.ingest(runningTick({ seq: 2 }));
    app.navigate('settings');
    env.clock.advance(20);
    await flush();
    const settings = settingsOf(app);
    assert.equal(settings.querySelector('#cal-fan-kp').disabled, false, 'a live loop no longer blocks edits');
    const note = settings
      .querySelectorAll('.settings-safety')
      .find((node) => node.textContent.includes('保存标定会更新'));
    assert.ok(note);
    assert.equal(note.hidden, false);
    type(settings.querySelector('#cal-fan-kp'), 6);
    click(findButton(settings, '应用并保存'));
    await flush();
    const save = cmd.calls.find((call) => call.name === 'set_host_auto');
    assert.ok(save);
    assert.equal(save.args.active, undefined, 'a save must leave the mode decision to the engine');
    assert.equal(save.args.params.fan_kp, 6);
    assert.equal(calibration.get().autoActive, true, 'the save must not stop auto');
    assert.match(settings.querySelector('.cal-result').textContent, /已保存/);
  } finally {
    app.destroy();
  }
});

test('an invalid reply shows its notice and revision and never claims success', async () => {
  const commands = makeCommands();
  const notice = 'auto-params.json 无法使用（JSON：bad）；已整体退回出厂标定，未部分应用。';
  const invalid = {
    calls: commands.calls,
    async invoke(name, args) {
      if (name === 'set_host_auto') {
        commands.calls.push({ name, args });
        return {
          ok: true,
          value: {
            ...autoState({ active: false }),
            revision: 7,
            valid: false,
            notice,
            params: { ...DEFAULT_AUTO_PARAMS },
            sensors: { ...DEFAULT_SENSORS },
          },
        };
      }
      return commands.invoke(name, args);
    },
  };
  const { app, calibration } = createHarness({ commands: invalid });
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    type(settings.querySelector('#cal-fan-kp'), 7.5);
    click(findButton(settings, '应用并保存'));
    await flush();
    const result = settings.querySelector('.cal-result').textContent;
    assert.match(result, /保存未被接受/);
    assert.match(result, /无法使用/);
    assert.match(result, /revision 7/);
    assert.doesNotMatch(result, /已保存/);
    assert.equal(settings.querySelector('.cal-result').dataset.tone, 'warn');
    assert.match(settings.querySelector('.cal-status').textContent, /无法使用/);
    assert.equal(calibration.get().params.fan_kp, 5, 'factory values came back in the reply');
    assert.equal(settings.querySelector('#cal-fan-kp').value, '5', 'the form follows the reply');
  } finally {
    app.destroy();
  }
});

test('a save whose disk write failed reports the error and never claims it was saved', async () => {
  // R-A8: a disable stops the engine first and saves afterwards, so a failed save still answers
  // with the stopped state and a `persist_error`. The settings page must show that error and
  // keep the operator's edit; "已保存" would be a lie the file does not support.
  const commands = makeCommands();
  const failing = {
    calls: commands.calls,
    async invoke(name, args) {
      if (name === 'set_host_auto') {
        commands.calls.push({ name, args });
        return {
          ok: true,
          value: {
            ...autoState({ active: false, phase: 'off', reason: 'operator_stop' }),
            ...calibrationSnapshot(),
            persist_error: '标定保存失败：拒绝访问（os error 5）',
          },
        };
      }
      return commands.invoke(name, args);
    },
  };
  const { app, calibration } = createHarness({ commands: failing });
  try {
    app.navigate('settings');
    await flush();
    const settings = settingsOf(app);
    type(settings.querySelector('#cal-fan-kp'), 7.5);
    click(findButton(settings, '应用并保存'));
    await flush();
    const result = settings.querySelector('.cal-result');
    assert.match(result.textContent, /保存失败/);
    assert.match(result.textContent, /拒绝访问/);
    assert.doesNotMatch(result.textContent, /已保存/);
    assert.equal(calibration.get().params.fan_kp, 5, 'a failed save moved the store');
    assert.equal(settings.querySelector('#cal-fan-kp').value, '7.5', 'the operator edit was discarded');
  } finally {
    app.destroy();
  }
});

test('the data page badges calibrated temperature and flow charts, never current', async () => {
  const { app, store } = createHarness({
    snapshot: calibrationSnapshot({
      sensors: { t_in_offset_c: 0.5, t_out_offset_c: -0.5, flow_k_ppl: 460 },
      revision: 2,
    }),
  });
  try {
    for (let seq = 2; seq <= 6; seq += 1) {
      store.ingest(runningTick({ seq }));
      env.clock.advance(50);
    }
    app.navigate('data');
    env.clock.advance(20);
    await flush();
    const temperature = app.shell.el.querySelector('.card--chart-temperature');
    const flow = app.shell.el.querySelector('.card--chart-flow');
    const current = app.shell.el.querySelector('.card--chart-current');
    assert.equal(temperature.dataset.calibrated, 'true');
    assert.equal(flow.dataset.calibrated, 'true');
    assert.equal(current.dataset.calibrated, 'false');
    const calibratedBadge = (card) => {
      const tags = card.querySelectorAll('.card-badges .tag');
      return tags.find((tag) => tag.textContent === '已校准') || null;
    };
    assert.ok(calibratedBadge(temperature), 'temperature chart has no calibrated badge');
    assert.ok(calibratedBadge(flow), 'flow chart has no calibrated badge');
    assert.equal(calibratedBadge(temperature).hidden, false);
    assert.equal(calibratedBadge(current), null);
  } finally {
    app.destroy();
  }
});

test('identity calibration draws raw values and no calibrated badge', async () => {
  const { app, store } = createHarness();
  try {
    for (let seq = 2; seq <= 4; seq += 1) {
      store.ingest(runningTick({ seq }));
      env.clock.advance(50);
    }
    app.navigate('data');
    env.clock.advance(20);
    await flush();
    const temperature = app.shell.el.querySelector('.card--chart-temperature');
    assert.equal(temperature.dataset.calibrated, 'false');
    const badge = temperature
      .querySelectorAll('.card-badges .tag')
      .find((tag) => tag.textContent === '已校准');
    assert.ok(badge);
    assert.equal(badge.hidden, true);
  } finally {
    app.destroy();
  }
});

test('the run flow tile and the data chart show one number at K=450 and K=900', () => {
  for (const [flowK, expected] of [
    [450, '1.42'],
    [900, '0.71'],
  ]) {
    const sensors = { ...DEFAULT_SENSORS, flow_k_ppl: flowK };
    const tick = runningTick({ seq: 1 });
    const model = buildRunModel(tick, { history: [tick], calibration: { sensors } });
    const flow = model.readouts.find((readout) => readout.id === 'flow');
    const trend = telemetryTrend([tick], 'flow', { calibration: { sensors } });
    assert.equal(flow.valueText, expected, `run tile at K=${flowK}`);
    assert.equal(flow.display, Number(expected), `displayed number at K=${flowK}`);
    assert.equal(flow.raw, 1.42, 'the DTO value stays raw');
    assert.equal(trend.series[0].latest, Number(expected), `chart value at K=${flowK}`);
    assert.equal(trend.calibrated, flowK !== 450);
    assert.equal(flow.calibration === null, flowK === 450, 'badge data only for a non-factory K');
  }

  // The same helper rounds both paths to 0.01 L/min.
  assert.equal(flowDisplayLpm(1.42, 460), 1.39);
  assert.equal(flowIsCalibrated({ sensors: { flow_k_ppl: 450 } }), false);
  assert.equal(flowIsCalibrated({ sensors: { flow_k_ppl: 900 } }), true);
});

test('a non-factory K badges the run tile and the settings preview prints the same value', async () => {
  const { app, store } = createHarness({
    snapshot: calibrationSnapshot({
      sensors: { ...DEFAULT_SENSORS, flow_k_ppl: 900 },
      revision: 1,
    }),
  });
  try {
    store.ingest(runningTick({ seq: 2 }));
    env.clock.advance(50);
    app.navigate('run');
    env.clock.advance(20);
    await flush();

    const tile = app.shell.el.querySelector('[data-readout="flow"]');
    assert.equal(tile.dataset.calibrated, 'true');
    assert.equal(tile.querySelector('.tile-value').textContent, '0.71');
    const badge = tile.querySelector('.tile-cal');
    assert.equal(badge.textContent, '校准');
    assert.equal(badge.hidden, false);
    assert.match(badge.title, /K=900/);
    assert.match(badge.title, /0\.71 L\/min/);
    assert.match(badge.title, /JSONL/, 'the tooltip documents that the log stays raw');

    app.navigate('settings');
    env.clock.advance(20);
    await flush();
    const flowCells = previewRow(settingsOf(app), 'flow').querySelectorAll('td');
    assert.match(flowCells[0].textContent, /1\.42L\/min/);
    assert.equal(flowCells[1].textContent, '0.71L/min');

    app.navigate('data');
    env.clock.advance(20);
    await flush();
    const flowCard = app.shell.el.querySelector('.card--chart-flow');
    assert.equal(flowCard.dataset.calibrated, 'true');
    const chartBadge = flowCard
      .querySelectorAll('.card-badges .tag')
      .find((tag) => tag.textContent === '已校准');
    assert.ok(chartBadge);
    assert.equal(chartBadge.hidden, false);
    assert.match(chartBadge.title, /K=900/);
    // A flow constant alone must not badge the temperature chart: its values are raw.
    assert.equal(app.shell.el.querySelector('.card--chart-temperature').dataset.calibrated, 'false');
  } finally {
    app.destroy();
  }
});

test('a factory K shows the raw flow with no calibration badge', async () => {
  const { app } = createHarness();
  try {
    app.navigate('run');
    env.clock.advance(20);
    await flush();
    const tile = app.shell.el.querySelector('[data-readout="flow"]');
    assert.equal(tile.querySelector('.tile-value').textContent, '1.42');
    assert.equal(tile.dataset.calibrated, 'false');
    const badge = tile.querySelector('.tile-cal');
    assert.ok(badge);
    assert.equal(badge.hidden, true);
    assert.equal(badge.title, '');
  } finally {
    app.destroy();
  }
});

test('calibration i18n keys exist in both catalogues with full parity and zh-CN default', () => {
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.ok(zh && en);
  assert.deepEqual(Object.keys(zh), Object.keys(en), 'zh-CN and en-US keep 100% key parity');
  assert.equal(getLocale(), 'zh-CN');
  assert.deepEqual([...LOCALES], ['zh-CN', 'en-US']);
  for (const key of [
    'view.settings.cal.params.title',
    'view.settings.cal.sensors.title',
    'view.settings.cal.preview.calibrated',
    'view.settings.cal.actions.save',
    'view.settings.cal.actions.reset',
    'view.settings.cal.actions.safety',
    'view.settings.cal.actions.autoActive',
    'view.settings.cal.status.invalid',
    'view.settings.cal.result.failed',
    'view.settings.cal.result.invalid',
    'view.settings.cal.result.invalidNoNotice',
    'view.data.chart.calibrated',
    'view.data.chart.flowCalibratedTitle',
    'view.data.chart.tempCalibratedTitle',
    'readout.flow.calibratedBadge',
    'readout.flow.calibratedTitle',
  ]) {
    assert.ok(hasKey(key, 'zh-CN'), `zh-CN missing ${key}`);
    assert.ok(hasKey(key, 'en-US'), `en-US missing ${key}`);
  }
});
