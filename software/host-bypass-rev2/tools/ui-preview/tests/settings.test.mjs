import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, test } from 'node:test';

import { createBoardFixture, makeBoardStatus } from '../board-fixture.js';
import { makeState, makeTick } from '../fixture.js';
import { click, findAll, findButton, flush, installDom } from './dom-stub.mjs';
import { boardSamples, createBoardClient } from '../../../crates/bypass-gui/frontend/board.js';
import { catalogueFor, getLocale, hasKey } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createApp } from '../../../crates/bypass-gui/frontend/main.js';
import {
  createDisplayPrefs,
  DEFAULT_DISPLAY_PREFS,
  LEGACY_PREFS_STORAGE_KEY,
  PREFS_STORAGE_KEY,
  PREFS_VERSION,
  readDisplayPrefs,
} from '../../../crates/bypass-gui/frontend/prefs.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createStore } from '../../../crates/bypass-gui/frontend/store.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';
import { createBoardTuning } from '../../../crates/bypass-gui/frontend/views/board-tuning.js';
import { createHeatSettings } from '../../../crates/bypass-gui/frontend/views/heat-settings.js';

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

function memoryStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    map,
    getItem(key) {
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      map.set(key, String(value));
    },
  };
}

function runningTick(options = {}) {
  return makeTick({
    heartbeat: { expected_ms: 500, sent: 12, age_ms: 120, running: true, reason: null },
    ...options,
  });
}

function modelFor(snapshot) {
  return buildRunModel(snapshot, {
    meta: { receivedTicks: 1 },
    history: [snapshot],
    engineMode: { engine: 'mock', mock: true, tick_period_ms: 50, emit_errors: 0 },
  });
}

function commands() {
  return { async invoke() { return { ok: true, value: [] }; } };
}

function mountShell(prefs, snapshot = runningTick(), board = null) {
  const shell = createShell({
    onOpenDrawer() {},
    onNoticeClose() {},
    onExitService() {},
    commands: commands(),
    prefs,
    board,
  });
  shell.update(modelFor(snapshot));
  return shell;
}

function setSwitch(input, checked) {
  input.checked = checked;
  input.dispatchEvent({ type: 'change' });
}

function cardByTitle(root, title) {
  return root.querySelectorAll('.card').find((card) => {
    const heading = card.querySelector('.card-title');
    return heading ? heading.textContent === title : false;
  });
}

test('heat labels can arrive after binding and disappear on older sidecars without losing the ID', () => {
  const status = makeBoardStatus({ heat_names: {} });
  const view = createHeatSettings({});
  view.update(status);
  const id = status.heat.channels[0].id;
  const select = view.el.querySelector('select');
  select.value = id;
  const option = () => findAll(select, (el) => el.tagName === 'OPTION' && el.value === id)[0];
  assert.equal(option().textContent, 'intelcpu / 0 / 0 · W');
  status.heat_names[id] = '水冷 CPU · CPU Package';
  view.update(status);
  assert.equal(option().textContent, '水冷 CPU · CPU Package (intelcpu / 0 / 0) · W');
  assert.equal(select.value, id);
  delete status.heat_names;
  view.update(status);
  assert.equal(option().textContent, 'intelcpu / 0 / 0 · W');
  assert.equal(select.value, id);
});

test('heat selectors explain an unavailable catalog and a temporarily missing selection', () => {
  const status = makeBoardStatus({ heat: { seq: 0, age_ms: null, channels: [] }, heat_names: {} });
  const view = createHeatSettings({});
  view.update(status);
  const selector = view.el.querySelector('select');
  const note = findAll(view.el, (element) => element.classList?.contains('control-note'))[0];
  assert.equal(note.textContent, '侧车已连接，但没有热源候选测点。');
  view.update({ ...status, heat: { ...status.heat, source_status: 'transport' } });
  assert.equal(note.textContent, '侧车未连接，暂时没有测点目录。');
  const help = view.el.querySelector('.heat-catalog-help');
  assert.match(help.textContent, /启动侧车/);
  view.update({ ...status, heat: { ...status.heat, source_status: 'live', age_ms: 20 } });
  assert.match(help.textContent, /侧车版本/);
  view.update(makeBoardStatus());
  assert.ok(help.hasAttribute('hidden'));
  const id = 'heat/cpu_power/intelcpu/0/0';
  const config = structuredClone(status.heat_config ?? { channels: [[id, id], [null, null]], settings: {
    sources: [{ weight: 1, temperature_curve: [] }, { weight: 1, temperature_curve: [] }],
    pump_response: { rise_s: 0, fall_s: 0 }, fan_response: { rise_s: 0, fall_s: 0 },
    temperature_response: { rise_s: 0, fall_s: 0 }, flow_ml_min_per_w: 0, maximum_flow_ml_min: 0,
    boost_pct_per_w: 0, boost_max_pct: 0, boost_decay_s: 0, fan_pct_per_w: 0, fan_max_pct: 0,
  } });
  view.update({ ...status, device_id: 'new-device', heat_config: config });
  assert.equal(selector.value, id);
  assert.equal(note.textContent, '已选测点暂时离线。');
});

test('heat options show physical identity and stale selected readings are labeled', () => {
  const status = makeBoardStatus();
  const gpuPower = status.heat.channels.find((channel) => channel.id.startsWith('heat/gpu_power/'));
  gpuPower.physical_device_id = 'PCI\\VEN_10DE&DEV_28A0\\adapter-one';
  status.heat.age_ms = 3000;
  const view = createHeatSettings({});
  view.update(status);

  const gpuPowerSelect = view.el.querySelectorAll('select')[2];
  const option = findAll(gpuPowerSelect, (element) => element.tagName === 'OPTION' && element.value === gpuPower.id)[0];
  assert.ok(option.textContent.includes(gpuPower.physical_device_id));

  gpuPowerSelect.value = gpuPower.id;
  view.update(status);
  const staleLabel = catalogueFor(getLocale())['heat.stale'];
  assert.ok(findAll(view.el, (element) => element.tagName === 'SMALL').some((element) => element.textContent === staleLabel));
});

function chooseHeat(select, id) {
  select.value = id;
  select.dispatchEvent({ type: 'change' });
}

test('GPU heat preset and control keep the selected physical card when the same path is reused', async () => {
  const status = makeBoardStatus();
  const power = status.heat.channels[2];
  power.physical_device_id = 'PCI\\adapter-A';
  const saved = [];
  const applied = [];
  const view = createHeatSettings({
    get: () => status,
    async invoke(name, { config }) {
      assert.equal(name, 'heat_preset');
      if (config) saved.push(config);
      return { ok: true, value: saved[0] };
    },
    async request(action, { config }) {
      assert.equal(action, 'configure_heat');
      applied.push(config);
      return { ok: true };
    },
  });
  view.update(status);
  const button = (key) => findButton(view.el, catalogueFor(getLocale())[`heat.${key}`]);
  const [cpu, , gpu] = view.el.querySelectorAll('select');
  chooseHeat(cpu, status.heat.channels[0].id);
  chooseHeat(gpu, power.id);
  click(button('save'));
  await flush();
  click(button('apply'));
  await flush();
  assert.equal(saved[0].gpu_physical_device_id, 'PCI\\adapter-A');
  assert.deepEqual(saved[0].channels, [[cpu.value, null], [power.id, null]]);
  assert.deepEqual(applied, saved);

  power.physical_device_id = 'PCI\\adapter-B';
  power.value = 321;
  view.update(status);
  assert.equal(button('apply').disabled, true);
  assert.equal(button('save').disabled, true);
  assert.doesNotMatch(view.el.textContent, /321\.0/);
  click(button('load'));
  await flush();
  assert.equal(button('apply').disabled, true);
  assert.doesNotMatch(view.el.textContent, /321\.0/);
  assert.equal(cpu.value, status.heat.channels[0].id);
  power.physical_device_id = 'PCI\\adapter-A';
  view.update(status);
  assert.equal(button('apply').disabled, false);
  assert.equal(gpu.value, power.id);
});

test('GPU measurements must agree on the card and can be selected independently', async () => {
  const status = makeBoardStatus();
  const [, , power, temperature] = status.heat.channels;
  power.physical_device_id = null;
  temperature.physical_device_id = 'PCI\\adapter-A';
  const requests = [];
  const view = createHeatSettings({
    get: () => status,
    async request(action, args) {
      requests.push([action, args.config]);
      return { ok: true };
    },
  });
  view.update(status);
  const [, , watts, degrees] = view.el.querySelectorAll('select');
  const apply = findButton(view.el, catalogueFor(getLocale())['heat.apply']);
  chooseHeat(watts, power.id);
  assert.equal(apply.disabled, true);
  click(apply);
  assert.deepEqual(requests, []);
  power.physical_device_id = 'PCI\\adapter-B';
  view.update(status);
  assert.equal(apply.disabled, true);
  chooseHeat(watts, power.id);
  chooseHeat(degrees, temperature.id);
  assert.equal(apply.disabled, true);
  chooseHeat(watts, '');
  assert.equal(apply.disabled, false);
  click(apply);
  await flush();
  assert.equal(requests[0][1].gpu_physical_device_id, temperature.physical_device_id);
  assert.deepEqual(requests[0][1].channels[1], [null, temperature.id]);
  power.physical_device_id = temperature.physical_device_id;
  view.update(status);
  chooseHeat(watts, power.id);
  assert.equal(apply.disabled, false);
  click(apply);
  await flush();
  assert.deepEqual(requests[1][1].channels[1], [power.id, temperature.id]);
});

test('legacy GPU preset requires explicit re-selection or unbinding and preserves CPU power', async () => {
  const status = makeBoardStatus();
  const [cpu, , power] = status.heat.channels;
  power.physical_device_id = 'PCI\\adapter-A';
  const preset = { channels: [[cpu.id, null], [power.id, null]] };
  const calls = [];
  const view = createHeatSettings({
    async invoke(name, args) {
      calls.push(args);
      return { ok: true, value: preset };
    },
  });
  view.update(status);
  const button = (key) => findButton(view.el, catalogueFor(getLocale())[`heat.${key}`]);
  click(button('load'));
  await flush();
  const [cpuSelect, , gpu] = view.el.querySelectorAll('select');
  assert.equal(cpuSelect.value, cpu.id);
  assert.equal(button('save').disabled, true);
  assert.equal(button('apply').disabled, true);
  assert.ok(view.el.textContent.includes(catalogueFor(getLocale())['heat.gpu_reselect'] ?? 'heat.gpu_reselect'));
  chooseHeat(gpu, power.id);
  click(button('save'));
  await flush();
  assert.equal(calls[1].config.gpu_physical_device_id, power.physical_device_id);
  chooseHeat(gpu, '');
  click(button('save'));
  await flush();
  assert.deepEqual(calls[2].config.channels, [[cpu.id, null], [null, null]]);
  assert.equal(calls[2].config.gpu_physical_device_id ?? null, null);
});

test('a preset response from a previous device cannot overwrite the newly selected board', async () => {
  const deferred = Promise.withResolvers();
  const calls = [];
  const client = {
    async invoke(name, args) {
      calls.push([name, args]);
      if (name === 'heat_preset') return deferred.promise;
      throw new Error(`unexpected ${name}`);
    },
    get: () => null,
    async request() { throw new Error('unexpected request'); },
  };
  const view = createHeatSettings(client);
  const first = makeBoardStatus({ device_id: 'AAAAAAAAAAAAAAAA', heat_config: null });
  const second = makeBoardStatus({ device_id: 'BBBBBBBBBBBBBBBB', heat_config: null });
  view.update(first);
  click(findButton(view.el, catalogueFor(getLocale())['heat.load']));
  await flush();
  assert.deepEqual(calls, [['heat_preset', { deviceId: 'AAAAAAAAAAAAAAAA' }]]);
  view.update(second);
  deferred.resolve({ ok: true, value: {
    channels: [['heat/cpu_power/intelcpu/0/0', 'heat/cpu_temperature/intelcpu/0/0'], [null, null]],
    settings: { sources: [{ weight: 9, temperature_curve: [] }, { weight: 1, temperature_curve: [] }] },
  } });
  await flush();
  assert.equal(view.el.querySelector('select').value, '');
  assert.equal(view.el.textContent.includes(catalogueFor(getLocale())['heat.preset_loaded']), false);
});

test('board tuning keeps a draft through all-stop and shows persisted readback after save', async () => {
  const fixture = createBoardFixture(makeBoardStatus({ write_enabled: true }));
  let status = makeBoardStatus({ write_enabled: true });
  const client = {
    get: () => status,
    async request(action, args = {}) {
      const reply = await fixture.invoke('board_request', { request: { action, ...args } });
      status = (await fixture.invoke('board_status')).value;
      return reply;
    },
  };
  const view = createBoardTuning(client);
  view.update(status);
  const [target] = findAll(view.sections.fan, (element) => element.dataset?.tuningField === 'fan_target');
  const tryButton = findButton(view.actions, catalogueFor(getLocale())['tuning.try']);
  const saveButton = findButton(view.actions, catalogueFor(getLocale())['tuning.save']);
  target.value = '775';
  target.dispatchEvent({ type: 'input' });
  assert.equal(saveButton.disabled, true);
  assert.equal(tryButton.disabled, false);
  click(tryButton);
  await flush();
  assert.equal(status.tuning.effective.fan_target_centi_c, 775);
  assert.equal(status.tuning.stored.fan_target_centi_c, 700);
  await client.request('stop');
  view.update(status);
  assert.equal(target.value, '775');
  assert.equal(status.tuning.effective.fan_target_centi_c, 700);
  assert.equal(saveButton.disabled, false);
  click(saveButton);
  await flush();
  assert.equal(status.tuning.stored.fan_target_centi_c, 775);
  assert.equal(status.tuning.revision, 4);
  assert.equal(saveButton.disabled, true);
});

test('fan calibration uses the saved maximum while keeping edits made during save', async () => {
  let status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0, flags: 129 });
  const fixture = createBoardFixture(status);
  const view = createBoardTuning({
    get: () => status,
    async request(action, args) {
      const reply = await fixture.invoke('board_request', { request: { action, ...args } });
      status.pending_request = reply.value;
      return reply;
    },
  });
  view.update(status);
  const labels = catalogueFor(getLocale());
  const fan = view.sections.fan;
  const field = (name) => findAll(fan, (el) => el.dataset?.tuningField === name)[0];
  const save = findButton(view.actions, labels['tuning.save']);
  const start = findButton(fan, labels['tuning.calibration_begin']);
  const maximum = field('fan_max');
  const target = field('fan_target');
  maximum.value = '70';
  maximum.dispatchEvent({ type: 'input' });
  click(save);
  await flush();
  target.value = '701';
  target.dispatchEvent({ type: 'input' });
  status = (await fixture.invoke('board_status')).value;
  view.update(status);
  assert.equal(status.tuning.stored.maximum[1], 70);
  assert.equal(target.value, '701');
  assert.equal(save.disabled, false);

  await fixture.invoke('board_request', { request: { action: 'start' } });
  status = (await fixture.invoke('board_status')).value;
  view.update(status);
  const temperature = [...fan.querySelectorAll('input')].at(-1);
  temperature.value = '4500';
  temperature.dispatchEvent({ type: 'input' });
  assert.equal(start.disabled, false);
  click(start);
  await flush();
  const request = fixture.received.at(-1);
  assert.equal(request.action, 'fan_calibration');
  assert.equal(request.revision, status.tuning.revision);
  assert.equal(request.spec.ceiling, 70);
});

test('fan calibration keeps a custom ceiling and blocks requests above the effective maximum', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  const requests = [];
  const view = createBoardTuning({
    get: () => status,
    async request(action, args) { requests.push({ action, args }); return { ok: false }; },
  });
  view.update(status);
  const fan = view.sections.fan;
  const start = findButton(fan, catalogueFor(getLocale())['tuning.calibration_begin']);
  const [ceiling, , , temperature] = [...fan.querySelectorAll('input')].filter((input) => !input.dataset.tuningField);
  assert.equal(start.disabled, true);
  temperature.value = '4500';
  temperature.dispatchEvent({ type: 'input' });
  ceiling.value = '60';
  ceiling.dispatchEvent({ type: 'input' });
  status.config.revision = status.telemetry.config_revision = status.tuning.revision = 4;
  status.tuning.stored.maximum[1] = 80;
  status.tuning.effective.maximum[1] = 70;
  view.update(status);
  assert.equal(ceiling.value, '60');
  assert.equal(ceiling.getAttribute('max'), '70');
  assert.equal(start.disabled, false);
  ceiling.value = '71';
  click(start);
  assert.equal(requests.length, 0);
  ceiling.dispatchEvent({ type: 'input' });
  assert.equal(start.disabled, true);
  click(start);
  assert.equal(requests.length, 0);
  ceiling.value = '70';
  ceiling.dispatchEvent({ type: 'input' });
  assert.equal(start.disabled, false);
  click(start);
  await flush();
  assert.equal(requests[0].args.spec.ceiling, 70);
});

test('water chart edits and validates the exact board points and restores the saved curve', async () => {
  const status = makeBoardStatus();
  const requests = [];
  const view = createBoardTuning({
    get: () => status,
    async request(action, args) { requests.push({ action, args }); return { ok: false }; },
  });
  view.update(status);
  const card = view.sections.feedforward;
  const button = (key) => findButton(card, catalogueFor(getLocale())[`tuning.water_${key}`]);
  const trial = findButton(view.actions, catalogueFor(getLocale())['tuning.try']);
  const path = () => card.querySelectorAll('path')[0].getAttribute('d');
  const edit = (index, values) => values.forEach((value, field) => {
    const input = card.querySelectorAll('input')[index * 3 + field];
    input.value = String(value);
    input.dispatchEvent({ type: 'input' });
  });
  assert.equal(path(), '');
  click(button('add'));
  edit(0, [25.25, 35, 0]);
  assert.match(path(), /^M0 65 .* H100$/);
  click(button('add'));
  for (const invalid of [[25.25, 40, 20], [30.123, 50, 30], [30, 20, 20], [30, 50, 101]]) {
    edit(1, invalid);
    assert.equal(trial.disabled, true);
    assert.equal(path(), '');
  }
  edit(1, [40, 75, 55]);
  assert.equal(trial.disabled, false);
  assert.match(path(), / L80 25 H100$/);
  click(trial);
  await flush();
  assert.deepEqual(requests[0].args.settings.water, [
    { temperature_centi_c: 2525, floor: [35, 0] },
    { temperature_centi_c: 4000, floor: [75, 55] },
  ]);
  click(button('add'));
  click(button('add'));
  assert.equal(button('add').disabled, true);
  click(button('remove'));
  assert.equal(button('add').disabled, false);
  click(findButton(view.actions, catalogueFor(getLocale())['tuning.discard']));
  assert.equal(card.querySelectorAll('input').length, 0);
  assert.equal(path(), '');
});

test('water point removed during save stays editable against the saved revision', async () => {
  let status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const fixture = createBoardFixture(status);
  const view = createBoardTuning({
    get: () => status,
    async request(action, args) {
      const reply = await fixture.invoke('board_request', { request: { action, ...args } });
      status.pending_request = reply.value;
      return reply;
    },
  });
  view.update(status);
  const card = view.sections.feedforward;
  const labels = catalogueFor(getLocale());
  const save = findButton(view.actions, labels['tuning.save']);
  click(findButton(card, labels['tuning.water_add']));
  card.querySelectorAll('input').forEach((input, index) => {
    input.value = String([35, 50, 30][index]);
    input.dispatchEvent({ type: 'input' });
  });
  assert.equal(save.disabled, false);
  click(save);
  await flush();
  assert.equal(save.disabled, true);
  click(findButton(card, labels['tuning.water_remove']));
  assert.equal(card.querySelectorAll('input').length, 0);

  status = (await fixture.invoke('board_status')).value;
  view.update(status);
  assert.deepEqual(status.tuning.stored.water, [{ temperature_centi_c: 3500, floor: [50, 30] }]);
  assert.equal(card.querySelectorAll('input').length, 0);
  assert.equal(save.disabled, false);
  click(save);
  await flush();
  assert.equal(fixture.received[1].revision, status.tuning.revision);
  assert.deepEqual(fixture.received[1].settings.water, []);
});

test('a low flow cannot be saved with a reset to the default two-second window', () => {
  const status = makeBoardStatus({ write_enabled: true });
  status.config.flow_target_ml_min = 50;
  status.tuning.stored.flow_stop_ms = status.tuning.effective.flow_stop_ms = 3000;
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const view = createBoardTuning({});
  view.update(status);
  const [stop] = findAll(view.sections.advanced, (el) => el.dataset?.tuningField === 'flow_stop');
  const save = findButton(view.actions, catalogueFor(getLocale())['tuning.save']);
  stop.value = '0';
  stop.dispatchEvent({ type: 'input' });
  assert.equal(save.disabled, true);
  assert.ok(view.actions.textContent.includes(catalogueFor(getLocale())['board.flow_window_error']));
  stop.value = '2700';
  stop.dispatchEvent({ type: 'input' });
  assert.equal(save.disabled, false);
});

test('the displayed flow uses the reported tuning revision and its freshness limit', () => {
  const status = makeBoardStatus();
  status.telemetry.flow.age_ms = 2600;
  assert.equal(boardSamples(status)[5].quality, 5);
  status.tuning.effective.flow_stop_ms = 3000;
  assert.equal(boardSamples(status)[5].quality, 1);
  status.tuning.revision++;
  assert.equal(boardSamples(status)[5].quality, 5);
});

test('display preferences show numbers and explanations while immediate application defaults off', () => {
  assert.deepEqual(createDisplayPrefs().get(), { ...DEFAULT_DISPLAY_PREFS });
  assert.deepEqual({ ...DEFAULT_DISPLAY_PREFS }, {
    showFreshnessNumber: true,
    showLeaseNumber: true,
    showExplanatoryText: true,
    showHoverHelp: true,
    theme: 'studio-light',
    recordWindowSeconds: 60,
    rpmSmoothingSeconds: 1,
    immediateApply: false,
  });

  const prefs = createDisplayPrefs();
  const shell = mountShell(prefs);
  try {
    shell.setActive('settings');
    const settings = shell.el.querySelector('.view--settings');
    assert.equal(settings.hidden, false, 'settings page is reachable through the shell');
    assert.equal(shell.el.querySelector('#settings-fresh-number').checked, true);
    assert.equal(shell.el.querySelector('#settings-lease-number').checked, true);
    assert.equal(shell.el.querySelector('#settings-explain-text').checked, true);
    assert.equal(shell.el.querySelector('#settings-immediate-apply').checked, false);

    const fresh = shell.el.querySelector('.chip--fresh');
    assert.match(fresh.textContent, /数据新鲜 48 ms/);
    assert.ok(fresh.querySelector('.chip-value'), 'freshness age occupies its slot by default');
    const lease = shell.el.querySelector('.chip--heartbeat');
    assert.equal(lease.textContent, '续租正常 120 ms/500');

    // The fixed slot is a CSS contract, not a text side effect.
    const css = readFileSync(new URL('../../../crates/bypass-gui/frontend/styles.css', import.meta.url), 'utf8');
    for (const selector of ['.chip--fresh .chip-value', '.chip--heartbeat .chip-value']) {
      const rule = css.match(new RegExp(`${selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*\\{[^}]*\\}`));
      assert.ok(rule, `${selector} rule is present`);
      assert.match(rule[0], /min-width:\s*6ch/, `${selector} keeps its 6ch slot`);
    }
  } finally {
    shell.destroy();
  }
});

test('the settings view mounts display and manual application preferences with the calibration form', () => {
  const prefs = createDisplayPrefs();
  const shell = mountShell(prefs);
  try {
    const nav = shell.el.querySelector('.nav-item[data-view="settings"]');
    assert.ok(nav, 'settings is in the existing rail navigation');
    click(nav);
    assert.equal(shell.getActive(), 'settings');
    assert.equal(nav.getAttribute('aria-current'), 'page');

    const settings = shell.el.querySelector('.view--settings');
    assert.equal(settings.querySelector('h1').textContent, '设置');
    assert.equal(settings.querySelectorAll('.pref-switch-input').length, 8, 'five display and manual preferences plus three startup switches');
    assert.equal(settings.querySelectorAll('.cal-input').length, 13, '9 parameters + 3 offsets + flow K');
    assert.equal(settings.querySelectorAll('select').length, 0, 'no language or protocol selector');
    assert.equal(settings.querySelectorAll('.button--danger').length, 0, 'red stays reserved for alarms');
    assert.equal(settings.querySelectorAll('[data-tone="danger"]').length, 0);

    for (const [id, title] of [
      ['settings-fresh-number', '数据新鲜度数字'],
      ['settings-lease-number', '续租数字'],
      ['settings-explain-text', '显示说明文案'],
      ['settings-hover-help', '栏目悬停说明'],
      ['settings-immediate-apply', '手动目标即时应用'],
    ]) {
      const input = settings.querySelector(`#${id}`);
      assert.ok(input, `${id} is mounted`);
      assert.equal(input.tagName, 'INPUT');
      assert.equal(input.getAttribute('type'), 'checkbox');
      assert.equal(input.getAttribute('role'), 'switch');
      assert.equal(input.disabled, false);
      const label = settings.querySelector(`label[for="${id}"]`);
      assert.ok(label, `${id} has a real label`);
      assert.match(label.textContent, new RegExp(title));
    }

    // The calibration cards are part of the same settings page, not a new view.
    assert.ok(settings.querySelector('.card--calibration'));
    assert.match(settings.querySelector('.cal-safety').textContent, /5 A 跳闸/);
    assert.match(settings.querySelector('.cal-safety').textContent, /原始值/);
    assert.equal(settings.querySelector('.cal-safety').hasAttribute('data-explain'), true);
  } finally {
    shell.destroy();
  }
});

test('hiding the freshness number keeps the stale word, not just the fresh one', () => {
  const prefs = createDisplayPrefs();
  prefs.update({ showFreshnessNumber: false });
  const stale = makeTick({
    heartbeat: { expected_ms: 500, sent: 12, age_ms: 120, running: true, reason: null },
    link: { stale: true },
    telemetry: { age_ms: 4000 },
  });
  const shell = mountShell(prefs, stale);
  try {
    const fresh = shell.el.querySelector('.chip--fresh');
    assert.equal(fresh.textContent, '数据已过期');
    assert.equal(fresh.querySelector('.chip-value'), null);
    assert.equal(fresh.dataset.tone, 'warn', 'the stale tone still reaches the chip');
  } finally {
    shell.destroy();
  }
});

test('toggling a number hides the digits live but keeps the status word and state', () => {
  const prefs = createDisplayPrefs();
  const shell = mountShell(prefs);
  try {
    const fresh = shell.el.querySelector('.chip--fresh');
    const lease = shell.el.querySelector('.chip--heartbeat');
    shell.setActive('settings');

    setSwitch(shell.el.querySelector('#settings-fresh-number'), false);
    assert.equal(prefs.get().showFreshnessNumber, false);
    assert.equal(fresh.textContent, '数据新鲜', 'the status word stays without an age');
    assert.equal(fresh.querySelector('.chip-value'), null, 'no empty age slot is left behind');
    assert.equal(fresh.dataset.tone, 'ok', 'the freshness tone is untouched');

    setSwitch(shell.el.querySelector('#settings-lease-number'), false);
    assert.equal(prefs.get().showLeaseNumber, false);
    assert.equal(lease.textContent, '续租正常', 'the lease posture stays without age/expected');
    assert.equal(lease.querySelector('.chip-value'), null);

    // The switching control itself reflects the new values immediately.
    assert.equal(shell.el.querySelector('#settings-fresh-number').checked, false);
    assert.equal(shell.el.querySelector('#settings-lease-number').checked, false);

    click(findButton(shell.el, '恢复默认显示'));
    assert.deepEqual(prefs.get(), { ...DEFAULT_DISPLAY_PREFS });
    assert.equal(shell.el.querySelector('#settings-fresh-number').checked, true);
    assert.equal(shell.el.querySelector('#settings-lease-number').checked, true);
    assert.match(fresh.textContent, /数据新鲜 48 ms/);
    assert.equal(lease.textContent, '续租正常 120 ms/500');
  } finally {
    shell.destroy();
  }
});

test('the freshness preference compacts Run details and keeps readings and stale states', () => {
  const prefs = createDisplayPrefs();
  const command = { pump_a: 30, pump_b: 30, fan: 20, switches: 7, seq: 7, self_test: false };
  const snapshot = runningTick({ command, state: makeState(), authority: { effect_verdict: 'matching', last_change_age_ms: 120 } });
  const shell = mountShell(prefs, snapshot);
  const panel = shell.el.querySelector('.view--run');
  const node = (selector) => panel.querySelector(selector);
  const trust = '[data-cell="trust"]';
  const readback = '.card--readback .card-foot';
  const rpm = '.card--rpm .card-foot';
  try {
    assert.match(node(`${trust} .cell-sub`).textContent, /序号 1/);
    assert.match(node(readback).textContent, /序号 7/);
    assert.match(node(rpm).textContent, /帧 #1/);
    assert.match(node('.source-notice .notice-body').textContent, /龄期 450 ms/);
    assert.equal(node('.footer-left').hidden, false);

    shell.setActive('settings');
    setSwitch(shell.el.querySelector('#settings-fresh-number'), false);
    shell.setActive('run');
    assert.equal(node(`${trust} .cell-value-text`).textContent, '正常');
    assert.equal(node(`${trust} .cell-sub`).hidden, true);
    assert.equal(node(readback).textContent, '正常');
    assert.equal(node(rpm).textContent, '正常');
    assert.equal(node('.source-notice .notice-body').textContent, '正常');
    assert.equal(node('.heartbeat-line').textContent, '续租正常');
    assert.match(node('.verdict-title').textContent, /一致/);
    assert.doesNotMatch(node('.verdict-sub').textContent, /120 ms/);
    assert.ok(panel.querySelectorAll('.owner-age').every((element) => element.hidden));
    assert.equal(node('.footer-left').hidden, true);
    assert.equal(node('.card--readback .applied-value').textContent, '30 %');
    assert.equal(node('[data-readout="rpmPumpA"] .tile-value').textContent, '1800');
    const sidecarItems = node('.sidecar-strip').querySelectorAll('.sidecar-item');
    assert.match(sidecarItems[0].textContent, /功率42\.0W/);
    assert.equal(sidecarItems[1].hidden, true);

    shell.update(modelFor(runningTick({
      command,
      link: { stale: true },
      state: makeState({ stale: true }),
      source: { age_ms: 4000 },
      heartbeat: { running: false, reason: 'link_closed' },
    })));
    assert.equal(node(`${trust} .cell-value-text`).textContent, '已过期');
    assert.match(node(readback).textContent, /已过期/);
    assert.match(node(rpm).textContent, /已过期/);
    assert.equal(node('.sidecar-flag').hidden, false);
    assert.match(node('.source-notice .notice-body').textContent, /过期/);
    assert.doesNotMatch(node('.source-notice .notice-body').textContent, /龄期/);
    assert.match(node('.heartbeat-line').textContent, /心跳未启动.*串口未连接/);
    assert.ok(panel.querySelectorAll('.owner-age').every((element) => !element.hidden && element.textContent === '已过期'));

    shell.setActive('settings');
    setSwitch(shell.el.querySelector('#settings-fresh-number'), true);
    shell.setActive('run');
    assert.match(node(rpm).textContent, /帧 #1.*龄期/);
    assert.equal(node('.footer-left').hidden, false);
  } finally {
    shell.destroy();
  }
});

test('the freshness preference applies to the v2 board view and top bar', () => {
  const prefs = createDisplayPrefs();
  const shell = mountShell(prefs, runningTick(), createBoardClient(commands()));
  const status = makeBoardStatus();
  shell.updateBoard(status);
  const panel = shell.el.querySelector('.board-view');
  const topBar = shell.el.querySelector('.chip--fresh');
  const ageHeading = panel.querySelectorAll('thead th').find((heading) => heading.textContent === '样本时龄');
  const water = findAll(panel, (node) => node.dataset?.boardRow === 'water_a')[0].querySelectorAll('td');
  try {
    assert.equal(topBar.textContent, '遥测新鲜 · 12 ms');
    assert.equal(water[2].textContent, '172 ms');
    assert.equal(ageHeading.hidden, false);

    shell.setActive('settings');
    setSwitch(shell.el.querySelector('#settings-fresh-number'), false);
    shell.setActive('run');
    assert.equal(topBar.textContent, '遥测新鲜');
    assert.equal(panel.querySelector('.chip').textContent, '遥测新鲜');
    assert.equal(ageHeading.hidden, true);
    assert.equal(water[2].hidden, true);
    assert.equal(water[0].textContent, '28.60 °C');
    assert.equal(water[1].textContent, '有效');

    shell.updateBoard({ ...status, telemetry_age_ms: 701 });
    assert.equal(topBar.textContent, '等待新鲜遥测');
    assert.equal(panel.querySelector('.chip').textContent, '等待新鲜遥测');
    assert.equal(water[1].textContent, '已过期');
    setSwitch(shell.el.querySelector('#settings-fresh-number'), true);
    assert.equal(water[2].hidden, false);
    assert.equal(ageHeading.hidden, false);
  } finally {
    shell.destroy();
  }
});

test('the prose preference covers safety and confirmation text without changing dialog or live state', () => {
  const prefs = createDisplayPrefs();
  const shell = mountShell(prefs);
  try {
    shell.setActive('control');
    click(findButton(shell.el, '断开…'));
    const confirm = shell.el.querySelector('.control-confirm');
    const confirmBody = shell.el.querySelector('.control-confirm-body');
    assert.equal(confirm.hidden, false, 'the disconnect confirmation is open');
    assert.match(confirmBody.textContent, /兜底不是停止/);

    shell.setActive('settings');
    setSwitch(shell.el.querySelector('#settings-explain-text'), false);
    assert.equal(prefs.get().showExplanatoryText, false);

    const explainable = shell.el.querySelectorAll('[data-explain]');
    assert.equal(shell.el.dataset.explanations, 'hidden');
    assert.ok(explainable.length > 7, 'prose across all pages is covered');
    assert.equal(confirm.hidden, false);
    assert.equal(confirmBody.dataset.explain, 'true');
    assert.equal(confirmBody.hidden, false);
    assert.match(confirmBody.textContent, /兜底不是停止/);

    const stopCard = cardByTitle(shell.el, '全停与锁存');
    const stopCopy = stopCard.querySelector('.card-copy');
    assert.match(stopCopy.textContent, /按住 800 ms/);
    assert.equal(stopCopy.dataset.explain, 'true');
    assert.equal(stopCard.querySelector('.control-note').dataset.explain, 'true');

    const authorityCard = cardByTitle(shell.el, '控制权');
    const safety = authorityCard.querySelector('.control-note--safety');
    assert.match(safety.textContent, /不要相信确认/);
    assert.equal(safety.dataset.explain, 'true');

    const stopNote = shell.el.querySelector('.topbar-stop .button-note');
    assert.match(stopNote.textContent, /按住 800 ms 或按 F8/);
    assert.equal(stopNote.dataset.explain, 'true');

    const autoNote = shell.el.querySelector('.card--calibration-actions .settings-safety');
    assert.equal(autoNote.hidden, true, 'an inactive auto note has its own hidden state');
    assert.equal(shell.el.querySelector('.chip--fresh').hidden, false);
    assert.equal(findButton(confirm, '确认断开').hidden, false, 'confirmation still requires its explicit action');

    // Turning help back on removes the hidden state from the same nodes.
    setSwitch(shell.el.querySelector('#settings-explain-text'), true);
    assert.equal(shell.el.dataset.explanations, 'visible');
    assert.equal(confirm.hidden, false);
    assert.equal(autoNote.hidden, true, 'restoring prose must not resurrect dormant conditional text');
  } finally {
    shell.destroy();
  }
});

test('display preferences persist through a simulated storage round-trip', () => {
  const storage = memoryStorage();
  const first = createDisplayPrefs({ storage });
  first.update({ showFreshnessNumber: false, showLeaseNumber: false, showExplanatoryText: false, rpmSmoothingSeconds: 2, immediateApply: true });

  const written = JSON.parse(storage.getItem(PREFS_STORAGE_KEY));
  assert.equal(written.version, PREFS_VERSION);
  assert.deepEqual(written, {
    version: PREFS_VERSION,
    showFreshnessNumber: false,
    showLeaseNumber: false,
    showExplanatoryText: false,
    showHoverHelp: true,
    theme: 'studio-light',
    recordWindowSeconds: 60,
    rpmSmoothingSeconds: 2,
    immediateApply: true,
  });

  const second = createDisplayPrefs({ storage });
  assert.deepEqual(second.get(), {
    showFreshnessNumber: false,
    showLeaseNumber: false,
    showExplanatoryText: false,
    showHoverHelp: true,
    theme: 'studio-light',
    recordWindowSeconds: 60,
    rpmSmoothingSeconds: 2,
    immediateApply: true,
  });

  const shell = mountShell(second);
  try {
    shell.setActive('settings');
    assert.equal(shell.el.querySelector('#settings-fresh-number').checked, false);
    assert.equal(shell.el.querySelector('#settings-lease-number').checked, false);
    assert.equal(shell.el.querySelector('#settings-explain-text').checked, false);
    assert.equal(shell.el.querySelector('.chip--fresh').textContent, '数据新鲜');
    assert.equal(shell.el.querySelector('.chip--heartbeat').textContent, '续租正常');
  } finally {
    shell.destroy();
  }
});

test('a corrupt, missing or unavailable store falls back to defaults without throwing', () => {
  const storage = memoryStorage();
  assert.deepEqual(createDisplayPrefs({ storage }).get(), { ...DEFAULT_DISPLAY_PREFS });

  storage.setItem(PREFS_STORAGE_KEY, '{not json');
  assert.deepEqual(createDisplayPrefs({ storage }).get(), { ...DEFAULT_DISPLAY_PREFS });

  storage.setItem(
    PREFS_STORAGE_KEY,
    JSON.stringify({ version: PREFS_VERSION, showFreshnessNumber: 'no', showLeaseNumber: false, showExplanatoryText: false }),
  );
  assert.deepEqual(createDisplayPrefs({ storage }).get(), {
    ...DEFAULT_DISPLAY_PREFS,
    showLeaseNumber: false,
    showExplanatoryText: false,
  });

  storage.setItem(PREFS_STORAGE_KEY, JSON.stringify({ version: PREFS_VERSION + 1, showFreshnessNumber: false }));
  assert.deepEqual(createDisplayPrefs({ storage }).get(), { ...DEFAULT_DISPLAY_PREFS });
  assert.deepEqual(readDisplayPrefs(storage), { ...DEFAULT_DISPLAY_PREFS });

  const broken = {
    getItem() { throw new Error('storage blocked'); },
    setItem() { throw new Error('quota'); },
  };
  assert.doesNotThrow(() => {
    const prefs = createDisplayPrefs({ storage: broken });
    assert.deepEqual(prefs.get(), { ...DEFAULT_DISPLAY_PREFS });
    prefs.update({ showLeaseNumber: false });
    assert.equal(prefs.get().showLeaseNumber, false, 'the live store still works in memory');
  });
});

test('a v1 preference value migrates to v2 and keeps the three toggles', () => {
  const storage = memoryStorage();
  storage.setItem(
    LEGACY_PREFS_STORAGE_KEY,
    JSON.stringify({
      version: 1,
      showFreshnessNumber: false,
      showLeaseNumber: true,
      showExplanatoryText: false,
    }),
  );
  const prefs = createDisplayPrefs({ storage });
  assert.deepEqual(prefs.get(), {
    showFreshnessNumber: false,
    showLeaseNumber: true,
    showExplanatoryText: false,
    showHoverHelp: true,
    theme: 'studio-light',
    recordWindowSeconds: 60,
    rpmSmoothingSeconds: 1,
    immediateApply: false,
  }, 'v1 booleans survive and the new window takes its default');

  const migrated = JSON.parse(storage.getItem(PREFS_STORAGE_KEY));
  assert.equal(migrated.version, PREFS_VERSION);
  assert.equal(migrated.showFreshnessNumber, false);
  assert.equal(migrated.showLeaseNumber, true);
  assert.equal(migrated.showExplanatoryText, false);
  assert.equal(migrated.recordWindowSeconds, 60);
  assert.equal(
    JSON.parse(storage.getItem(LEGACY_PREFS_STORAGE_KEY)).version,
    1,
    'the v1 key is left untouched as an audit trail',
  );

  // A later window choice is written under v2 and survives a restart.
  prefs.update({ recordWindowSeconds: 300 });
  const restarted = createDisplayPrefs({ storage });
  assert.equal(restarted.get().recordWindowSeconds, 300);
  assert.equal(restarted.get().showFreshnessNumber, false);

  // A broken v2 value does not resurrect the old v1 toggles.
  storage.setItem(PREFS_STORAGE_KEY, '{broken');
  assert.deepEqual(createDisplayPrefs({ storage }).get(), { ...DEFAULT_DISPLAY_PREFS });

  // An unknown window in a v2 value falls back to 60 without losing booleans.
  storage.setItem(
    PREFS_STORAGE_KEY,
    JSON.stringify({ version: PREFS_VERSION, showFreshnessNumber: false, recordWindowSeconds: 45 }),
  );
  assert.deepEqual(createDisplayPrefs({ storage }).get(), {
    ...DEFAULT_DISPLAY_PREFS,
    showFreshnessNumber: false,
  });
});

test('the settings page reflects persisted values after a restart', async () => {
  const storage = memoryStorage();
  const first = createAppForStorage(storage);
  try {
    first.app.navigate('settings');
    setSwitch(first.app.shell.el.querySelector('#settings-fresh-number'), false);
    setSwitch(first.app.shell.el.querySelector('#settings-lease-number'), false);
    assert.equal(JSON.parse(storage.getItem(PREFS_STORAGE_KEY)).showFreshnessNumber, false);
  } finally {
    first.app.destroy();
  }

  const second = createAppForStorage(storage);
  try {
    assert.equal(second.app.getPrefs().showFreshnessNumber, false);
    assert.equal(second.app.getPrefs().showLeaseNumber, false);
    second.store.ingest(runningTick({ seq: 2 }));
    env.clock.advance(20);
    await flush();
    second.app.navigate('settings');
    assert.equal(second.app.shell.el.querySelector('#settings-fresh-number').checked, false);
    assert.equal(second.app.shell.el.querySelector('#settings-lease-number').checked, false);
    assert.equal(second.app.shell.el.querySelector('.chip--fresh').textContent, '数据新鲜');
    assert.equal(second.app.shell.el.querySelector('.chip--heartbeat').textContent, '续租正常');
  } finally {
    second.app.destroy();
  }
});

function createAppForStorage(storage) {
  const root = env.doc.createElement('div');
  root.id = 'app';
  env.doc.register(root);
  const store = createStore({ capacity: 16 });
  const app = createApp({
    store,
    environment: { tauri: true, preview: false },
    commands: commands(),
    doc: env.doc,
    win: env.win,
    storage,
  });
  app.start();
  store.ingest(runningTick());
  env.clock.advance(20);
  return { app, store, root };
}

test('settings i18n keys exist in both catalogues in the same order', () => {
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.ok(zh && en);
  assert.deepEqual(Object.keys(zh), Object.keys(en), 'zh-CN and en-US keep 100% key parity');
  assert.equal(getLocale(), 'zh-CN', 'the app still boots in zh-CN; no language switch is exposed');

  for (const key of [
    'nav.preferences',
    'nav.settings',
    'chip.fresh.label',
    'chip.stale.label',
    'chip.hb.running.label',
    'view.control.authority.safety',
    'view.settings.title',
    'view.settings.display.title',
    'view.settings.fresh.title',
    'view.settings.lease.title',
    'view.settings.explain.title',
    'view.settings.explain.switch',
    'view.settings.explain.safety',
    'view.settings.storage.title',
    'view.settings.storage.body',
    'view.settings.storage.lifecycle',
    'view.settings.storage.reset',
    'view.settings.storage.resetHint',
  ]) {
    assert.ok(hasKey(key, 'zh-CN'), `zh-CN missing ${key}`);
    assert.ok(hasKey(key, 'en-US'), `en-US missing ${key}`);
  }
  assert.equal(zh['view.settings.fresh.title'], '数据新鲜度数字');
  assert.equal(en['view.settings.fresh.title'], 'Freshness number');
  assert.notEqual(zh['view.settings.explain.safety'], en['view.settings.explain.safety']);
});

test('sidecar polling resumes after a binding confirmation is cancelled or loses its device', async () => {
  for (const cancel of ['operator', 'disconnect']) {
    const changes = [];
    const shell = createShell({
      prefs: createDisplayPrefs({ storage: null }),
      updateCommands: { async invoke(name, { change } = {}) {
        if (name !== 'startup_settings') return { ok: false };
        changes.push(change);
        const status = changes.length === 1 ? 'starting' : 'cancelled';
        return { ok: true, value: { sidecar: true, launch: { status } } };
      } },
    });
    try {
      await flush();
      const card = cardByTitle(shell.el, '启动与关机');
      card.isConnected = true;
      shell.updateBoard(makeBoardStatus({ power: { vbus: 3, age_ms: 100 } }));
      setSwitch(card.querySelector('#settings-startup-power'), true);
      env.clock.advance(1500);
      await flush();
      assert.deepEqual(changes, [null]);
      if (cancel === 'operator') click(findButton(card, '取消'));
      else shell.updateBoard(null);
      env.clock.advance(1500);
      await flush();
      assert.match(card.textContent, /已取消 Windows 管理员授权/);
      env.clock.advance(3000);
      await flush();
      assert.deepEqual(changes, [null, null]);
    } finally { shell.destroy(); }
  }
});

test('login and sidecar settings are independent and power binding needs confirmed VBUS', async () => {
  const stored = { login: false, sidecar: false, device: null };
  const calls = [];
  const shell = createShell({
    prefs: createDisplayPrefs({ storage: null }),
    updateCommands: { async invoke(name, args) {
      if (name !== 'startup_settings') return { ok: false };
      const change = args.change;
      if (change) {
        calls.push(change);
        if (change.key === 'power') stored.device = change.enabled ? change.device : null;
        else stored[change.key] = change.enabled;
      }
      return { ok: true, value: { ...stored } };
    } },
  });
  try {
    await flush();
    const input = (key) => shell.el.querySelector('#settings-startup-' + key);
    const toggle = async (key, checked) => {
      assert.equal(input(key).disabled, false);
      input(key).checked = checked;
      input(key).dispatchEvent({ type: 'change' });
      await flush();
    };
    assert.equal(input('power').disabled, true);
    for (const [login, sidecar] of [[false, false], [true, false], [true, true], [false, true]]) {
      await toggle('login', login);
      await toggle('sidecar', sidecar);
      assert.deepEqual([input('login').checked, input('sidecar').checked], [login, sidecar]);
    }
    const status = makeBoardStatus({ power: { vbus: 3, age_ms: 100 } });
    shell.updateBoard(status);
    await toggle('power', true);
    assert.equal(stored.device, null);
    assert.ok(shell.el.textContent.includes('主机自动需等澄流启动'));
    assert.ok(shell.el.textContent.includes('关闭联动开关可解除绑定'));
    shell.updateBoard({ ...status, power: { vbus: 1, age_ms: 100 } });
    assert.equal(input('power').disabled, true);
    shell.updateBoard(status);
    await toggle('power', true);
    click(findButton(shell.el, '已验证供电，启用联动'));
    await flush();
    assert.deepEqual(calls.at(-1), { key: 'power', enabled: true, device: status.device_id });
    assert.equal(stored.device, status.device_id);
    assert.ok(shell.el.textContent.includes('主机自动需等澄流启动'));
    assert.ok(shell.el.textContent.includes('关闭联动开关可解除绑定'));
    await toggle('login', true);
    assert.ok(!shell.el.textContent.includes('主机自动需等澄流启动'));
    await toggle('power', false);
    assert.equal(stored.device, null);
  } finally { shell.destroy(); }
});

test('a login registration error leaves sidecar and device settings available', async () => {
  const shell = createShell({
    prefs: createDisplayPrefs({ storage: null }),
    updateCommands: { async invoke(name) {
      return name === 'startup_settings'
        ? { ok: true, value: { login: false, login_error: 'invalid_executable_path' } }
        : { ok: false };
    } },
  });
  try {
    await flush();
    shell.updateBoard(makeBoardStatus({ power: { vbus: 3, age_ms: 100 } }));
    const disabled = ['login', 'sidecar', 'power'].map(key =>
      shell.el.querySelector('#settings-startup-' + key).disabled);
    assert.deepEqual(disabled, [true, false, false]);
    assert.ok(shell.el.textContent.includes('invalid_executable_path'));
  } finally { shell.destroy(); }
});
