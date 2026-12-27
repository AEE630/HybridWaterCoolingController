import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { createBoardClient } from '../../../crates/bypass-gui/frontend/board.js';
import { createCloseGuard } from '../../../crates/bypass-gui/frontend/close.js';
import { t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { BOARD_SERIES, createBoardTrends } from '../../../crates/bypass-gui/frontend/selectors/board-trends.js';
import { createBoardConnection, createBoardControls, createBoardReadout } from '../../../crates/bypass-gui/frontend/views/board-device.js';
import { createControlView } from '../../../crates/bypass-gui/frontend/views/control.js';
import { createBoardConfirmation } from '../../../crates/bypass-gui/frontend/views/board-confirm.js';
import { createBoardFixture, makeBoardStatus } from '../board-fixture.js';
import { createPreviewCommands } from '../preview-commands.js';
import { click, findAll, flush, installDom } from './dom-stub.mjs';

let env;
beforeEach(() => { env = installDom(); });
afterEach(() => env.restore());

const action = (view, name) => findAll(view.el, (node) => node.dataset?.boardAction === name)[0];
const field = (view, name) => findAll(view.el, (node) => node.dataset?.boardField === name)[0];

async function mount(viewFactory, status) {
  const fixture = createBoardFixture(status);
  const client = createBoardClient(fixture, { confirm: async () => true });
  const view = viewFactory(client);
  client.subscribe(view.update);
  await client.refresh();
  return { fixture, client, view };
}

test('legacy confirmation is offered only when ready on this connection', async () => {
  const { fixture, client, view } = await mount(createBoardConnection, makeBoardStatus({ generation: 'legacy' }));
  const confirm = action(view, 'confirm_legacy');
  assert.ok(confirm.hasAttribute('hidden'));
  fixture.patch({ legacy_ready: true });
  await client.refresh();
  assert.equal(confirm.hasAttribute('hidden'), false);
  click(confirm);
  await flush();
  assert.deepEqual(fixture.received, [{ action: 'confirm_legacy' }]);
  assert.ok(confirm.hasAttribute('hidden'));
  fixture.patch({ generation: 'unsupported', legacy_confirmed: false });
  await client.refresh();
  assert.ok(confirm.hasAttribute('hidden'));
});

test('new-board manual targets require both write permission and a fresh manual grant', async () => {
  const { fixture, client, view } = await mount(createBoardControls, makeBoardStatus());
  const manual = action(view, 'acquire_manual');
  const apply = action(view, 'apply');
  const editor = view.manual.querySelector('.manual-editor');
  const actual = view.manual.querySelector('.manual-actual');
  assert.equal(editor.hidden, true);
  assert.match(actual.textContent, /35% · 开 · 2130 rpm/);
  assert.equal(manual.disabled, false, 'the action can request write permission when needed');
  click(action(view, 'enable_write'));
  await flush();
  assert.equal(manual.disabled, false);
  assert.equal(apply.disabled, true);
  click(manual);
  await flush();
  assert.equal(apply.disabled, false);
  assert.equal(editor.hidden, false);
  const pump = field(view, 'target.pump_a');
  pump.value = '42';
  pump.dispatchEvent({ type: 'input' });
  assert.match(actual.textContent, /35% · 开 · 2130 rpm/, 'draft must not change applied duty');
  field(view, 'switch.pump_a').checked = true;
  click(apply);
  await flush();
  assert.deepEqual(fixture.received.at(-1), { action: 'set_targets', duty: [42, 35, 20], switches: 7 });
  assert.deepEqual(client.get().output_readback[0], { relation: 'unknown', pending: true });
  for (let i = 0; i < 3; ++i) fixture.advance();
  await client.refresh();
  assert.deepEqual(client.get().output_readback[0], { relation: 'equal', pending: false });
  fixture.patch({ telemetry_age_ms: 600 });
  await client.refresh();
  assert.equal(apply.disabled, true);
  assert.equal(editor.hidden, true);
  assert.doesNotMatch(actual.textContent, /\d+%|rpm/);
  assert.equal(action(view, 'stop').disabled, false);
});

test('host modes switch directly with a new grant and discard pending manual edits', async () => {
  const { fixture, client, view } = await mount(createBoardControls, makeBoardStatus());
  click(action(view, 'acquire_manual'));
  await flush();
  const firstGrant = client.get().telemetry.grant_id;
  assert.ok(firstGrant);
  view.updateDisplayPrefs({ immediateApply: true });
  const pump = field(view, 'target.pump_a');
  pump.value = '65';
  pump.dispatchEvent({ type: 'input' });
  assert.equal(action(view, 'acquire_auto').disabled, false);
  click(action(view, 'acquire_auto'));
  await flush();
  assert.equal(client.get().telemetry.mode, 3);
  const autoGrant = client.get().telemetry.grant_id;
  assert.notEqual(autoGrant, firstGrant);
  assert.equal(action(view, 'acquire_manual').disabled, false);
  click(action(view, 'acquire_manual'));
  await flush();
  env.clock.advance(300);
  await flush();
  assert.equal(client.get().telemetry.mode, 2);
  assert.notEqual(client.get().telemetry.grant_id, autoGrant);
  assert.deepEqual(fixture.received.map((r) => r.action),
    ['set_write_permission', 'acquire_control', 'acquire_control', 'acquire_control']);
});

test('a failed STOP never drains a manual edit that expired during confirmation', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
  const fixture = createBoardFixture(status);
  let approve;
  const calls = [];
  const client = createBoardClient({ async invoke(name, args) {
    if (name === 'board_request') {
      calls.push(args.request.action);
      if (args.request.action === 'stop') return { ok: false, error: 'stop_failed' };
    }
    return fixture.invoke(name, args);
  } }, { confirm: () => new Promise((resolve) => { approve = resolve; }) });
  const view = createBoardControls(client);
  client.subscribe(view.update);
  await client.refresh();
  view.updateDisplayPrefs({ immediateApply: true });
  const pump = field(view, 'target.pump_a');
  pump.value = '77';
  pump.dispatchEvent({ type: 'input' });
  env.clock.advance(80);
  click(action(view, 'stop'));
  env.clock.advance(300);
  approve(true);
  await flush();
  env.clock.advance(1200);
  await client.refresh();
  assert.deepEqual(calls, ['stop']);
  assert.equal(client.get().telemetry.applied_duty[0], 35);
  view.manualTargets.destroy();
});

test('ordinary stop offers normal start only and sends no recovery confirmation', async () => {
  const { fixture, client, view } = await mount(createBoardControls, makeBoardStatus({ write_enabled: true }));
  click(action(view, 'stop'));
  await flush();
  assert.equal(client.get().telemetry.output_state, 2);
  assert.ok(action(view, 'recover_start').hasAttribute('hidden'));
  assert.ok(view.el.querySelector('.board-start-help').hasAttribute('hidden'));
  click(action(view, 'start'));
  await flush();
  assert.deepEqual(fixture.received.at(-1), { action: 'start', confirm_uncertain: false });
  assert.equal(client.get().telemetry.output_state, 1);
});

for (const variant of [5, 6]) {
  test(`backport variant ${variant} returns an empty probe list without raw temperatures`, async () => {
    const status = makeBoardStatus();
    status.firmware.variant = variant;
    const { view, client } = await mount(createBoardControls, status);
    click(action(view, 'list_probes'));
    await flush();
    assert.deepEqual(client.get().probes, []);
    assert.equal(client.get().probe_temperatures, null);
    assert.equal(client.get().probes_age_ms, 0);

    await client.request('stop');
    status.config.probe_rom[0] = '28020203040506C7';
    assert.ok((await client.request('write_config', { config: status.config })).ok);
    assert.deepEqual(client.get().telemetry.temperature, status.telemetry.temperature);
    click(action(view, 'list_probes'));
    await flush();
    const inlet = field(view, 'rom.water_a');
    assert.equal(inlet.value, status.config.probe_rom[0]);
    assert.ok(inlet.textContent.includes(`${t('board.probe_missing')} · ${inlet.value}`));
    assert.ok(!inlet.textContent.includes('28.60 °C'));
    assert.equal(view.el.querySelector('.board-probes').textContent, t('board.no_probes'));
  });
}

test('saved probe bindings and offsets update only the affected temperature samples', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  const { client, fixture } = await mount(createBoardControls, status);
  await client.request('stop');
  await client.request('list_probes');
  const [a, b] = client.get().probes;
  const raw = client.get().probe_temperatures;
  const config = structuredClone(client.get().config);
  config.probe_rom[0] = b;
  config.probe_rom[1] = a;
  config.temperature_offset_centi_c[0] = -25;
  assert.ok((await client.request('write_config', { config })).ok);
  fixture.advance();
  await client.refresh();
  const samples = client.get().telemetry.temperature;
  assert.deepEqual(samples.slice(0, 2).map((s) => s.value), [raw[b] - 25, raw[a]]);
  assert.deepEqual(samples.slice(2), status.telemetry.temperature.slice(2));

  const adjusted = structuredClone(client.get().config);
  adjusted.temperature_offset_centi_c[0] = 45;
  assert.ok((await client.request('write_config', { config: adjusted })).ok);
  assert.equal(client.get().telemetry.temperature[0].value, raw[b] + 45);
  await client.request('list_probes');
  assert.deepEqual(client.get().probe_temperatures, raw);

  const missing = structuredClone(client.get().config);
  missing.probe_rom[0] = '0000000000000000';
  missing.probe_rom[1] = '2805020304050642';
  assert.ok((await client.request('write_config', { config: missing })).ok);
  assert.deepEqual(client.get().telemetry.temperature.slice(0, 2).map((s) => s.quality), [2, 3]);
});

test('probe options follow ROM across refresh, preserve drafts and require unique confirmed bindings', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const { view, fixture, client } = await mount(createBoardControls, status);
  const inlet = field(view, 'rom.water_a');
  const outlet = field(view, 'rom.water_b');
  assert.equal(inlet.tagName, 'SELECT');
  click(action(view, 'list_probes'));
  await flush();
  assert.equal(client.get().probes.length, 4);
  const [a, b] = client.get().probes;
  assert.ok(inlet.textContent.includes(`28.60 °C · ${a}`));
  const select = (input, rom) => {
    input.value = rom;
    input.dispatchEvent({ type: 'input' });
  };
  select(inlet, b);
  fixture.patch({ probes: [b, a], probe_temperatures: { [a]: null, [b]: -125 } });
  await client.refresh();
  assert.equal(inlet.value, b);
  assert.ok(inlet.textContent.includes(`-1.25 °C · ${b}`));
  assert.ok(inlet.textContent.includes(`${t('board.probe_unavailable')} · ${a}`));
  const save = action(view, 'save_config');
  const confirm = field(view, 'confirm_probes');
  select(outlet, b);
  confirm.checked = true;
  confirm.dispatchEvent({ type: 'change' });
  assert.equal(save.disabled, true);
  select(outlet, a);
  assert.equal(confirm.checked, false);
  assert.equal(save.disabled, true);
  confirm.checked = true;
  confirm.dispatchEvent({ type: 'change' });
  assert.equal(save.disabled, false);
  click(save);
  await flush();
  assert.deepEqual(client.get().config.probe_rom.slice(0, 2), [b, a]);
  fixture.patch({ probes: [a], probe_temperatures: { [a]: 0 } });
  await client.refresh();
  assert.equal(inlet.value, b);
  assert.ok(inlet.textContent.includes(`${t('board.probe_missing')} · ${b}`));
  assert.ok(inlet.textContent.includes(`0.00 °C · ${a}`));
  select(inlet, '');
  assert.equal(confirm.checked, false);
});

test('first config readback fills untouched fields and keeps early edits pending binding confirmation', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const { view, fixture, client } = await mount(createBoardControls, { ...status, config: null });
  click(action(view, 'list_probes'));
  await flush();
  const [inlet, outlet] = client.get().probes;
  for (const [key, value] of [['rom.water_a', inlet], ['offset.water_a', '-25']]) {
    const input = field(view, key);
    input.value = value;
    input.dispatchEvent({ type: 'input' });
  }
  const save = action(view, 'save_config');
  assert.equal(save.disabled, true);
  const config = status.config;
  config.probe_rom[1] = outlet;
  config.temperature_offset_centi_c[1] = 45;
  fixture.patch({ config });
  await client.refresh();
  assert.equal(field(view, 'flow_target').value, String(config.flow_target_ml_min));
  assert.equal(field(view, 'rom.water_a').value, inlet);
  const confirm = field(view, 'confirm_probes');
  assert.equal(confirm.parentNode.hidden, false);
  assert.equal(save.disabled, true);
  confirm.checked = true;
  confirm.dispatchEvent({ type: 'change' });
  assert.equal(save.disabled, false);
  click(save);
  await flush();
  assert.deepEqual(fixture.received.at(-1), { action: 'write_config', config: {
    ...config, probe_rom: [inlet, ...config.probe_rom.slice(1)], temperature_offset_centi_c: [-25, 45, 0, 0, 0],
  } });
});

test('maintenance drafts survive reconnects but clear before another device reads back its config', async () => {
  const rom = '280102030405069E';
  const a = makeBoardStatus({ write_enabled: true, probes: [rom] });
  Object.assign(a.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const { view } = await mount(createBoardControls, a);
  const edits = { flow_target: '2420', flow_k: '850', ambient_preferred: '2', 'offset.water_a': '-25', 'rom.water_a': rom };
  for (const [name, value] of Object.entries(edits)) {
    const input = field(view, name);
    input.value = value;
    input.dispatchEvent({ type: 'input' });
  }
  const confirm = field(view, 'confirm_probes');
  confirm.checked = true;
  confirm.dispatchEvent({ type: 'change' });
  const save = action(view, 'save_config');
  assert.equal(save.disabled, false);

  view.update({ generation: 'disconnected' });
  view.update({ ...a, protocol_session: '0000000000000002', telemetry: { ...a.telemetry, config_revision: 4 } });
  for (const [name, value] of Object.entries(edits)) assert.equal(field(view, name).value, value);
  const feedback = view.settings.actions.querySelector('.board-result');
  assert.equal(feedback.textContent, t('board.stale_config'));

  const b = makeBoardStatus({ device_id: '1111111111111111', protocol_session: '0000000000000003',
    write_enabled: true, telemetry: a.telemetry });
  view.update({ ...b, config: null, tuning: null, temperature_calibration: null });
  for (const name of Object.keys(edits)) assert.equal(field(view, name).value, '', name);
  assert.ok(!field(view, 'rom.water_a').textContent.includes(rom));
  assert.equal(confirm.checked, false);
  assert.equal(feedback.textContent, '');
  assert.equal(save.disabled, true);

  b.config.probe_rom[0] = '28020203040506C7';
  view.update(b);
  assert.equal(field(view, 'flow_target').value, '1500');
  assert.equal(field(view, 'flow_k').value, '450');
  assert.equal(field(view, 'ambient_preferred').value, '1');
  assert.equal(field(view, 'offset.water_a').value, '0');
  assert.equal(field(view, 'rom.water_a').value, b.config.probe_rom[0]);
  assert.equal(action(view, 'discard_draft').disabled, true);
  assert.equal(save.disabled, true);
});

test('a later config revision cannot silently rebase an existing draft', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const { view, fixture, client } = await mount(createBoardControls, status);
  const flow = field(view, 'flow_target');
  flow.value = '1650';
  flow.dispatchEvent({ type: 'input' });
  assert.equal(action(view, 'save_config').disabled, false);
  fixture.patch({ config: { ...status.config, revision: 4 }, telemetry: { ...status.telemetry, config_revision: 4 } });
  await client.refresh();
  assert.equal(flow.value, '1650');
  assert.equal(action(view, 'save_config').disabled, true);
  assert.ok(view.settings.actions.textContent.includes(t('board.stale_config')));
});

test('legacy probe lists use only fresh telemetry from the confirmed matching revision', async () => {
  const status = makeBoardStatus({ probes: ['280102030405069E', '28020203040506C7'], probes_age_ms: 0 });
  status.config.probe_rom[1] = status.probes[0];
  const { view, fixture, client } = await mount(createBoardControls, status);
  const inlet = field(view, 'rom.water_a');
  assert.ok(inlet.textContent.includes('32.80 °C · 280102030405069E'));
  assert.ok(!inlet.textContent.includes('28.60 °C'));
  fixture.patch({ telemetry_age_ms: 600 });
  await client.refresh();
  assert.ok(!inlet.textContent.includes('32.80 °C'));
  fixture.patch({ telemetry_age_ms: 0, telemetry: { ...status.telemetry, config_revision: 4 } });
  await client.refresh();
  assert.ok(!inlet.textContent.includes('32.80 °C'));
});

test('fresh bound telemetry restores a missing probe only for legacy scans', async () => {
  const rom = '280102030405069E';
  const status = makeBoardStatus({ probes_age_ms: 0, probe_temperatures: null });
  status.config.probe_rom[0] = rom;
  status.telemetry.temperature[0].quality = 3;
  const { view } = await mount(createBoardControls, status);
  const inlet = field(view, 'rom.water_a');
  const summary = view.el.querySelector('.board-probes');
  assert.ok(inlet.textContent.includes(`${t('board.probe_missing')} · ${rom}`));
  assert.equal(summary.textContent, t('board.no_probes'));

  status.probes_age_ms = 10000;
  Object.assign(status.telemetry.temperature[0], { quality: 1, value: 2863 });
  view.update({ ...status, probe_telemetry_supported: false });
  assert.equal(summary.textContent, t('board.no_probes'));
  assert.ok(!inlet.textContent.includes('28.63 °C'));
  view.update(status);
  assert.ok(inlet.textContent.includes(`28.63 °C · ${rom}`));
  assert.equal(summary.textContent, t('board.probe_legacy'));
  view.update({ ...status, probes: ['28020203040506C7'] });
  assert.ok(inlet.textContent.includes(`28.63 °C · ${rom}`));

  view.update({ ...status, probe_temperatures: {} });
  assert.ok(inlet.textContent.includes(`${t('board.probe_missing')} · ${rom}`));
  assert.equal(summary.textContent, t('board.no_probes'));
});

test('flow and meter edits must fit the effective stop window, including its default', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const { view, fixture, client } = await mount(createBoardControls, status);
  const target = field(view, 'flow_target');
  target.value = '50';
  target.dispatchEvent({ type: 'input' });
  const save = action(view, 'save_config');
  assert.equal(save.disabled, true);
  assert.ok(view.el.textContent.includes(t('board.flow_window_error')));
  status.tuning.stored.flow_stop_ms = status.tuning.effective.flow_stop_ms = 3000;
  fixture.patch({ tuning: status.tuning });
  await client.refresh();
  assert.equal(save.disabled, false);
  const k = field(view, 'flow_k');
  k.value = '400';
  k.dispatchEvent({ type: 'input' });
  assert.equal(save.disabled, true, 'a period exactly equal to the window is too long');
});

test('a board without configuration shows the first-save instructions until readback', async () => {
  const status = makeBoardStatus({ config: null });
  Object.assign(status.telemetry, {
    config_revision: 0, output_state: 5, applied_duty: [0, 0, 0], switch_drives: 0,
  });
  const { fixture, client, view } = await mount(createBoardControls, status);
  const instruction = () => findAll(view.el, (node) =>
    node.textContent === t('board.initial_config') && node.className === 'control-note')[0];
  assert.ok(instruction());
  assert.equal(action(view, 'save_config').disabled, true);
  fixture.patch({ write_enabled: true, telemetry: { ...status.telemetry, output_state: 2 } });
  await client.refresh();
  assert.equal(action(view, 'save_config').disabled, false);
  click(action(view, 'save_config'));
  await flush();
  assert.equal(client.get().config.revision, 1);
  assert.ok(instruction().hasAttribute('hidden'));
});

test('first configuration keeps recovery confirmation after stopping and saving', async () => {
  const status = makeBoardStatus({ config: null, write_enabled: true });
  Object.assign(status.telemetry, {
    config_revision: 0, output_state: 5, applied_duty: [0, 0, 0], switch_drives: 0,
  });
  const { fixture, client, view } = await mount(createBoardControls, status);
  click(action(view, 'stop'));
  await flush();
  click(action(view, 'save_config'));
  await flush();
  assert.equal(client.get().config.revision, 1);
  assert.equal(client.get().telemetry.output_state, 2);
  assert.equal(action(view, 'recover_start').hasAttribute('hidden'), false);

  click(action(view, 'start'));
  await flush();
  assert.equal(client.get().telemetry.output_state, 2, 'saved configuration still requires recovery confirmation');
  assert.deepEqual(fixture.received.at(-1), { action: 'start', confirm_uncertain: false });
  assert.ok(view.result.textContent.includes(t('board.error.start_blocked')));
  const help = view.el.querySelector('.board-start-help');
  assert.ok(help);
  assert.equal(help.hasAttribute('hidden'), false);
  assert.equal(help.textContent, t('board.start_uncertain_help'));

  assert.equal(field(view, 'confirm_uncertain'), undefined);
  assert.equal(action(view, 'recover_start').hasAttribute('hidden'), false);
  click(action(view, 'recover_start'));
  await flush();
  assert.deepEqual(fixture.received.at(-1), { action: 'start', confirm_uncertain: true });
  assert.equal(client.get().telemetry.output_state, 1);
  assert.ok(help.hasAttribute('hidden'));

  click(action(view, 'stop'));
  await flush();
  click(action(view, 'start'));
  await flush();
  assert.deepEqual(fixture.received.at(-1), { action: 'start', confirm_uncertain: false });
  assert.equal(client.get().telemetry.output_state, 1);
});

test('cancelling legacy recovery keeps its entry and the current cancellation message', async () => {
  const status = makeBoardStatus({ write_enabled: true, power_unsupported: true,
    error: 'start: board_state_blocked' });
  Object.assign(status.telemetry, { output_state: 2, flags: 129, applied_duty: [0, 0, 0], switch_drives: 0 });
  const { fixture, client, view } = await mount(createBoardControls, status);
  client.setConfirmation(async () => false);
  const recover = action(view, 'recover_start');
  assert.equal(recover.disabled, false);
  click(recover);
  await flush();
  await client.refresh();
  assert.equal(view.result.textContent, t('board.error.operation_cancelled'));
  assert.equal(recover.hidden, false);
  assert.equal(recover.disabled, false);
  assert.equal(fixture.received.length, 0);
  client.setConfirmation(async () => true);
  click(recover);
  await flush();
  assert.deepEqual(fixture.received, [{ action: 'start', confirm_uncertain: true }]);
  assert.equal(recover.hidden, true);
});

test('startup rejection explains recovery for a failed board reply and a status error', async () => {
  const status = makeBoardStatus({ write_enabled: true, power_unsupported: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const fixture = createBoardFixture(status);
  const receipt = { session: '0000000000000001', seq: 8 };
  const client = createBoardClient({
    async invoke(name, args) {
      if (name === 'board_request' && args.request.action === 'start') {
        fixture.patch({ request_results: [{ receipt, state: 'failed', error: 'board_state_blocked' }] });
        return { ok: true, value: receipt };
      }
      return fixture.invoke(name, args);
    },
  }, { confirm: async () => true });
  const view = createBoardControls(client);
  client.subscribe(view.update);
  await client.refresh();
  click(action(view, 'start'));
  await flush();
  assert.equal(view.result.textContent, t('board.error.start_blocked'));
  assert.equal(action(view, 'recover_start').hasAttribute('hidden'), false);
  view.update({ ...client.get(), power: { vbus: 3, stage: 0 } });
  assert.equal(view.result.textContent, t('board.error.start_protected'));
  assert.equal(action(view, 'recover_start').hasAttribute('hidden'), true);

  const reconnected = createBoardControls(client);
  reconnected.update({ ...client.get(), error: 'start: board_state_blocked' });
  assert.equal(reconnected.result.textContent, t('board.error.start_blocked'));
  assert.equal(action(reconnected, 'recover_start').hasAttribute('hidden'), false);
  reconnected.update({ ...client.get(), error: 'start: board_state_blocked', telemetry_age_ms: 501 });
  assert.ok(action(reconnected, 'recover_start').hasAttribute('hidden'));
  reconnected.update({ ...client.get(), error: 'board_state_blocked' });
  assert.equal(reconnected.result.textContent, t('board.error.board_state_blocked'));
  assert.ok(action(reconnected, 'recover_start').hasAttribute('hidden'));
});

test('configuration saves only while stopped and reflects matching readback', async () => {
  const { fixture, client, view } = await mount(createBoardControls, makeBoardStatus({ write_enabled: true }));
  const target = field(view, 'flow_target');
  const save = action(view, 'save_config');
  target.value = '1630';
  target.dispatchEvent({ type: 'input' });
  const diff = view.settings.actions.querySelector('.draft-comparison');
  assert.equal(diff.hidden, false);
  assert.match(diff.textContent, /1500 → 1630/);
  assert.match(view.settings.actions.textContent, /请先执行全停/);
  assert.equal(save.disabled, true);
  click(action(view, 'stop'));
  assert.equal(fixture.received.length, 0);
  await flush();
  assert.equal(target.value, '1630');
  assert.equal(save.disabled, false);
  click(save);
  await flush();
  assert.equal(client.get().config.flow_target_ml_min, 1630);
  assert.equal(client.get().config.revision, 4);
  assert.match(view.el.textContent, /已保存并读回配置版本 4/);
  assert.equal(diff.hidden, true);
});

test('cup calibration gates collection and saving on the board state and shows persisted curves', async () => {
  const base = makeBoardStatus({ write_enabled: true });
  base.temperature_calibration.probes_bound = true;
  const { fixture, client, view } = await mount(createBoardControls, base);
  const begin = action(view, 'begin_temperature_calibration');
  const save = action(view, 'save_temperature_calibration');
  assert.equal(begin.disabled, true);
  fixture.patch({ telemetry: { ...base.telemetry, output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 } });
  await client.refresh();
  assert.equal(begin.disabled, false);
  click(begin);
  await flush();
  assert.deepEqual(fixture.received.at(-1), { action: 'begin_temperature_calibration', revision: 3,
    cold_target_centi_c: 2700 });
  assert.equal(action(view, 'start').disabled, true);
  assert.equal(save.disabled, true);
  assert.match(view.el.textContent, /热平衡/);
  fixture.patch({ temperature_calibration: { ...client.get().temperature_calibration, settling: false,
    ready: true, samples: 200, bins: 22, cold_bin: 30, hot_bin: 53 } });
  await client.refresh();
  assert.equal(save.disabled, false);
  click(save);
  await flush();
  assert.deepEqual(fixture.received.at(-1), { action: 'save_temperature_calibration', revision: 3 });
  assert.equal(client.get().temperature_calibration.revision, 4);
  assert.match(view.el.textContent, /已保存校准曲线/);
  click(action(view, 'reset_temperature_calibration'));
  await flush();
  assert.equal(client.get().temperature_calibration.curves, null);
  fixture.setConnected(false);
  await client.refresh();
  assert.equal(view.el.hasAttribute('hidden'), true);
});

test('host automatic waits for matching tuning or an explicit unsupported response', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  const { fixture, client, view } = await mount(createBoardControls, status);
  const auto = action(view, 'acquire_auto');
  for (const tuning of [null, { ...status.tuning, revision: 2 }]) {
    fixture.patch({ tuning });
    await client.refresh();
    assert.equal(auto.disabled, true);
    assert.equal(action(view, 'acquire_manual').disabled, false);
  }
  fixture.patch({ tuning: null, tuning_unsupported: true });
  await client.refresh();
  assert.equal(auto.disabled, false);
});

test('board verdict preserves confirmed feedback pending ACK and clears on stale telemetry', () => {
  const status = makeBoardStatus({ requested_duty: [35, 35, 20], requested_switches: 7,
    sent_duty: [42, 35, 20], sent_switches: 7,
    output_readback: [35, 35, 20].map(() => ({ relation: 'equal', pending: false })) });
  const view = createBoardReadout();
  view.update(status);
  const [row] = findAll(view.el, (node) => node.dataset?.boardRow === 'pump_a');
  const cell = row.querySelector('.board-verdict');
  assert.equal(cell.getAttribute('aria-busy'), 'true');
  assert.equal(cell.textContent, t('run.readback.relation.equal'));
  status.sent_duty = status.sent_switches = null;
  status.output_readback[0] = { relation: 'limited', pending: false };
  view.update(status);
  assert.equal(cell.getAttribute('aria-busy'), 'false');
  assert.equal(cell.textContent, t('run.readback.relation.limited'));
  view.update({ ...status, telemetry_age_ms: 800 });
  assert.equal(cell.textContent, t('run.readback.relation.unavailable'));
  status.output_readback[0].relation = 'equal';
  view.update(status);
  assert.equal(cell.textContent, t('run.readback.relation.equal'));
});

test('host automatic is available for both supported control profiles', async () => {
  const { fixture, client, view } = await mount(createBoardControls, makeBoardStatus({ write_enabled: true }));
  for (const profile of [2, 1, 3]) {
    fixture.patch({ control_profile: profile });
    await client.refresh();
    assert.equal(action(view, 'acquire_auto').disabled, profile === 3);
    assert.equal(action(view, 'acquire_manual').disabled, false);
  }
});

test('board refusal and session replacement retain the configuration draft', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { output_state: 2, applied_duty: [0, 0, 0], switch_drives: 0 });
  const fixture = createBoardFixture(status);
  const receipt = { session: '0000000000000001', seq: 15 };
  let refused = true;
  const client = createBoardClient({
    async invoke(name, args) {
      if (name === 'board_request' && args.request.action === 'write_config') {
        fixture.patch(refused
          ? { request_results: [{ receipt, state: 'failed', error: 'configuration_readback_mismatch' }] }
          : { pending: 'write_config', pending_request: receipt });
        return { ok: true, value: receipt };
      }
      return fixture.invoke(name, args);
    },
  }, { confirm: async () => true });
  const view = createBoardControls(client);
  client.subscribe(view.update);
  await client.refresh();
  const target = field(view, 'flow_target');
  const save = action(view, 'save_config');
  target.value = '1630';
  target.dispatchEvent({ type: 'input' });
  click(save);
  await flush();
  assert.equal(target.value, '1630');
  assert.match(view.el.textContent, /读回配置与候选值不一致/);
  assert.doesNotMatch(view.el.textContent, /已保存并读回/);

  refused = false;
  fixture.patch({ request_results: [] });
  await client.refresh();
  click(save);
  await flush();
  assert.match(view.el.textContent, /等待板端确认/);
  const newSessionReceipt = { ...receipt, session: '0000000000000002' };
  fixture.patch({ pending: null, pending_request: null, write_enabled: false, request_results: [
    { receipt, state: 'cancelled', error: 'board_session_changed' },
    { receipt: newSessionReceipt, state: 'succeeded', error: null },
  ] });
  await client.refresh();
  assert.equal(target.value, '1630');
  assert.match(view.el.textContent, /会话已更换，原请求未获确认/);
  assert.doesNotMatch(view.el.textContent, /板端已确认这次请求|已保存并读回/);
});

test('v2 preview connection commands share the serial link lifecycle', async () => {
  const fixture = createBoardFixture();
  const transitions = [];
  const commands = createPreviewCommands({ connected: false, boardFixture: fixture,
    onConnection: (connected) => transitions.push(connected) });
  const client = createBoardClient(commands, { confirm: async () => true });
  await client.refresh();
  assert.equal(commands.connected, false);
  assert.equal(client.get().generation, 'disconnected');
  assert.equal((await client.request('set_write_permission', { enabled: true })).ok, false);
  assert.equal((await commands.invoke('connect', { port: 'COM6' })).ok, true);
  await client.refresh();
  assert.equal(client.get().session_open, true);
  assert.equal((await client.request('set_write_permission', { enabled: true })).ok, true);
  assert.equal(client.get().write_enabled, true);
  await commands.invoke('disconnect');
  await client.refresh();
  assert.equal(client.get().telemetry, null);
  assert.equal(client.get().session_open, false);
  assert.equal(client.get().write_enabled, false);
  assert.deepEqual(transitions, [true, false]);
});

test('uncertain restart uses one confirmation dialog and sends the recovery bit only on approval', async () => {
  const base = makeBoardStatus({ write_enabled: true });
  const { fixture, view, client } = await mount(createBoardControls, {
    ...base, telemetry: { ...base.telemetry, output_state: 5, applied_duty: [0, 0, 0], switch_drives: 0 },
  });
  const dialog = createBoardConfirmation(client);
  const start = action(view, 'recover_start');
  assert.equal(start.disabled, false);
  assert.ok(start.hasAttribute('hidden') === false);
  view.update({ ...makeBoardStatus({ write_enabled: true }), telemetry: {
    ...makeBoardStatus().telemetry, output_state: 5, applied_duty: [0, 0, 0], switch_drives: 0,
  } });
  click(start);
  await flush();
  assert.deepEqual(fixture.received, []);
  assert.match(dialog.el.textContent, /三路输出可能恢复/);
  click(findAll(dialog.el, (node) => node.dataset?.boardDialog === 'approve')[0]);
  await flush();
  assert.deepEqual(fixture.received, [{ action: 'start', confirm_uncertain: true }]);
  dialog.destroy();
});

test('protection readout reports isolated channels and waits for stale self-test data', () => {
  const readout = createBoardReadout({ view: 'run' });
  const protection = readout.el.querySelector('.board-flags');
  for (const reason of ['invalid', 'stalled']) {
    const power = { passed: 5, [reason]: 2, stage: 5, age_ms: 50 };
    readout.update(makeBoardStatus({ power }));
    assert.equal(protection.textContent, t('power.isolated'));
    assert.equal(protection.dataset.tone, 'warn');
  }
  readout.update(makeBoardStatus({ power: { passed: 7, stage: 5, age_ms: 3500 } }));
  assert.notEqual(protection.dataset.tone, 'ok');
  readout.update(makeBoardStatus({ power: { passed: 7, stage: 5, age_ms: 50 } }));
  assert.equal(protection.dataset.tone, 'ok');
});

test('power-aware preview shows the manual stop and sequential self-test, preemptible with STOP', async () => {
  const power = { vbus: 3, state: 3, shutdown_id: '000000000000002A', stage: 5,
    passed: 7, stalled: 0, invalid: 0, boot_reason: 3, stop_reason: 2, delta_ma: [360, 350, 115] };
  const fixture = createBoardFixture(makeBoardStatus({ power, write_enabled: true }));
  const read = async () => (await fixture.invoke('board_status')).value;
  const request = async (action) => {
    const result = await fixture.invoke('board_request', { request: { action } });
    assert.equal(result.ok, true);
  };
  await request('stop');
  const stopped = await read();
  assert.equal(stopped.power.stop_reason, 1);
  assert.equal(stopped.power.stage, 0);
  assert.equal(stopped.power.state, 0);
  assert.equal(stopped.power.shutdown_id, '0000000000000000');
  await request('start');
  assert.equal((await read()).telemetry.switch_drives, 0);
  for (const [ticks, stage, passed, drives] of [
    [1, 1, 0, 1], [8, 2, 1, 3], [8, 3, 3, 7], [8, 4, 7, 7], [1, 5, 7, 7],
  ]) {
    for (let i = 0; i < ticks; ++i) fixture.advance();
    const s = await read();
    assert.equal(s.power.boot_reason, 4);
    assert.equal(s.power.stage, stage);
    assert.equal(s.power.passed, passed);
    assert.equal(s.telemetry.switch_drives, drives);
    assert.equal(s.telemetry.output_state, stage === 5 ? 1 : 0);
  }
  await request('stop');
  await request('start');
  fixture.advance();
  await request('stop');
  for (let i = 0; i < 32; ++i) fixture.advance();
  assert.equal((await read()).telemetry.switch_drives, 0);
  assert.equal((await read()).power.stage, 0);
});

for (const view of ['run', 'control']) {
  test(`board ${view} only clears protection with fresh, ready telemetry`, () => {
    const readout = createBoardReadout({ view });
    const protection = readout.el.querySelector('.board-flags');
    const status = makeBoardStatus({ telemetry_age_ms: 500 });
    readout.update(status);
    assert.equal(protection.textContent, t('board.protection_clear'));
    assert.equal(protection.dataset.tone, view === 'run' ? 'ok' : 'unknown');
    assert.equal(protection.hasAttribute('hidden'), view === 'control');

    for (const telemetry of [null, { ...status.telemetry, flags: undefined }, { ...status.telemetry, flags: 0 }]) {
      readout.update({ ...status, telemetry });
      assert.equal(protection.textContent, t('board.protection_unknown'));
      assert.notEqual(protection.dataset.tone, 'ok');
      assert.equal(protection.hasAttribute('hidden'), false);
    }
  });

  test(`board ${view} labels stale protection and preserves last warnings until fresh readback`, () => {
    const readout = createBoardReadout({ view });
    const protection = readout.el.querySelector('.board-flags');
    const status = makeBoardStatus({ telemetry_age_ms: 501 });
    readout.update(status);
    assert.equal(protection.textContent, t('board.protection_stale'));
    assert.notEqual(protection.dataset.tone, 'ok');
    assert.equal(protection.hasAttribute('hidden'), false);

    status.telemetry.flags = 1 | 2 | 16;
    readout.update(status);
    const warnings = [t('board.flag.ocp'), t('board.flag.no_flow')].join(' · ');
    assert.equal(protection.textContent, `${t('board.protection_stale')} · ${warnings}`);
    assert.equal(protection.dataset.tone, 'warn');
    assert.equal(protection.hasAttribute('hidden'), false);

    readout.update({ ...status, telemetry_age_ms: 12 });
    assert.equal(protection.textContent, warnings);
    assert.equal(protection.dataset.tone, 'warn');
    readout.update(makeBoardStatus());
    assert.equal(protection.textContent, t('board.protection_clear'));
    assert.equal(protection.hasAttribute('hidden'), view === 'control');
  });
}

test('board readback shows individual source, sample age and stale readings', () => {
  const status = makeBoardStatus({ telemetry_age_ms: 701 });
  status.telemetry.ambient_active = 2;
  const view = createBoardReadout();
  view.update(status);
  assert.match(view.el.textContent, /环境 DS18B20/);
  assert.match(view.el.textContent, /等待新鲜遥测/);
  const water = findAll(view.el, (node) => node.dataset?.boardRow === 'water_b')[0];
  assert.match(water.textContent, /32\.80 °C已过期861 ms/);
});

test('fresh frames age each measurement consistently in the readout and trends', () => {
  const status = makeBoardStatus({ telemetry_age_ms: 200 });
  const telemetry = status.telemetry;
  telemetry.temperature[0].age_ms = 2300;
  telemetry.flow.age_ms = 1990;
  telemetry.current_age_ms = 801;
  const view = createBoardReadout();
  view.update(status);
  const text = (key) => findAll(view.el, (node) => node.dataset?.boardRow === key)[0].textContent;
  assert.match(text('water_a'), /28\.60 °C有效2500 ms/);
  assert.match(text('flow'), /1430 mL\/min已过期2190 ms/);
  assert.match(text('current'), /935 mA已过期1001 ms/);

  const trends = createBoardTrends();
  trends.record(status, 5000);
  assert.equal(trends.chart(BOARD_SERIES[0], 30, 5000).totalPoints, 5);
  assert.equal(trends.chart(BOARD_SERIES[1], 30, 5000).totalPoints, 0);
  assert.equal(trends.chart(BOARD_SERIES[2], 30, 5000).totalPoints, 0);
});

test('host auto readout distinguishes applied host targets, fallback and recovery', () => {
  const status = makeBoardStatus();
  status.telemetry.mode = 3;
  status.telemetry.pump_loop = 2;
  status.telemetry.fan_loop = 3;
  const view = createBoardReadout();
  view.update(status);
  assert.match(view.el.textContent, /泵组环路已应用主机目标/);
  assert.match(view.el.textContent, /风扇环路兜底/);
  status.telemetry.pump_loop = 4;
  view.update(status);
  assert.match(view.el.textContent, /泵组环路恢复过渡/);
  status.telemetry.mode = 0;
  status.telemetry.pump_loop = 2;
  view.update(status);
  assert.match(view.el.textContent, /泵组环路闭环/);
});

test('run overview shows only valid samples and brings sensor problems to the top', () => {
  const status = makeBoardStatus();
  const view = createBoardReadout();
  view.update(status);
  const tiles = view.el.querySelectorAll('.overview-tile');
  assert.equal(tiles.length, 4);
  assert.match(tiles[2].textContent, /1\.430L\/min/);
  status.telemetry.flow.quality = 5;
  view.update(status);
  assert.doesNotMatch(tiles[2].textContent, /1\.430/);
  assert.match(view.el.querySelector('.overview-issues').textContent, /流量 · 已过期/);
  view.update({ ...status, telemetry_age_ms: 700 });
  assert.doesNotMatch(tiles[0].textContent, /28\.60/);
  assert.doesNotMatch(view.el.querySelector('.overview-status').textContent, /允许运行/);
});

test('board trends deduplicate samples, break on invalid flow, and clear on config change', () => {
  const trends = createBoardTrends();
  const status = makeBoardStatus();
  const flow = status.telemetry.flow;
  trends.record(status, 1000);
  trends.record(status, 1200);
  assert.equal(trends.chart(BOARD_SERIES[1], 30, 1200).totalPoints, 1);
  flow.seq += 1;
  flow.value = 1500;
  trends.record(status, 1400);
  assert.equal(trends.chart(BOARD_SERIES[1], 30, 1400).hasLine, true);
  flow.quality = 6;
  trends.record(status, 1600);
  flow.quality = 1;
  flow.seq += 1;
  trends.record(status, 1800);
  assert.equal(trends.chart(BOARD_SERIES[1], 30, 1800).totalPoints, 3);
  status.telemetry.config_revision += 1;
  trends.record(status, 2000);
  assert.equal(trends.chart(BOARD_SERIES[1], 30, 2000).totalPoints, 1);
});

test('global hold sends the v2 STOP even when telemetry is stale', async () => {
  const fixture = createBoardFixture(makeBoardStatus({ write_enabled: true, telemetry_age_ms: 800 }));
  const board = createBoardClient(fixture);
  const previousCalls = [];
  const notices = [];
  const view = createControlView({ board, onNotice: (...notice) => notices.push(notice),
    commands: { async invoke(name) { previousCalls.push(name); } } });
  board.subscribe(view.updateBoard);
  await board.refresh();
  assert.equal(view.beginStopHold('f8'), true);
  env.clock.advance(799);
  assert.deepEqual(fixture.received, []);
  env.clock.advance(1);
  await flush();
  assert.deepEqual(fixture.received, [{ action: 'stop' }]);
  assert.deepEqual(previousCalls, []);
  assert.match(notices.at(-1)[0], /板端已确认全停请求/);
  view.destroy();
});

test('global STOP reports an unconfirmed request on same-board reconnect', async () => {
  const fixture = createBoardFixture(makeBoardStatus({ write_enabled: true }));
  const receipt = { session: '0000000000000001', seq: 8 };
  const board = createBoardClient({
    async invoke(name, args) {
      if (name === 'board_request') {
        assert.equal(args.request.action, 'stop');
        fixture.patch({ pending: 'stop', pending_request: receipt });
        return { ok: true, value: receipt };
      }
      return fixture.invoke(name, args);
    },
  });
  const notices = [];
  const view = createControlView({ board, onNotice: (...notice) => notices.push(notice),
    commands: { async invoke() { throw new Error('v2 STOP should use the board command'); } } });
  board.subscribe(view.updateBoard);
  await board.refresh();
  assert.equal(view.beginStopHold('f8'), true);
  env.clock.advance(800);
  await flush();
  assert.match(notices.at(-1)[0], /等待板端确认/);
  fixture.patch({ pending: null, pending_request: null, write_enabled: false,
    request_results: [{ receipt, state: 'cancelled', error: 'board_session_changed' }] });
  await board.refresh();
  assert.match(notices.at(-1)[0], /会话已更换，原请求未获确认/);
  assert.equal(notices.at(-1)[1], 'danger');
  view.destroy();
});

test('exit confirmation follows the board generation', () => {
  let generation = 'legacy';
  const close = createCloseGuard({ document: env.doc, t, boardGeneration: () => generation, closeWindow: async () => ({ ok: true }) });
  close.handleCloseRequest();
  assert.match(close.el.textContent, /20\/20\/10/);
  close.cancel();
  generation = 'v2';
  close.handleCloseRequest();
  assert.match(close.el.textContent, /板端收回主机控制权/);
  assert.doesNotMatch(close.el.textContent, /20\/20\/10/);
});

test('startup diagnostics remain visible when the port or handshake is missing', async () => {
  const { createDiagnosticsView } = await import('../../../crates/bypass-gui/frontend/views/diagnostics.js');
  const view = createDiagnosticsView({});
  try {
    for (const reason of ['port_missing', 'port_ambiguous', 'port_open', 'port_lookup_timeout', 'port_open_timeout', 'handshake_timeout']) {
      view.updateBoard({ generation: 'disconnected', boot_result: reason });
      assert.ok(view.el.textContent.includes(t('power.restore.' + reason)));
    }
  } finally { view.destroy(); }
});

test('a permission ACK during a confirmed stop dialog does not request another grant', async () => {
  const status = makeBoardStatus({ write_enabled: false });
  const calls = [];
  let approve;
  const client = createBoardClient({
    async invoke(name, args) {
      if (name === 'board_status') return { ok: true, value: structuredClone(status) };
      calls.push(args.request.action);
      return { ok: true, value: { session: status.protocol_session, seq: 8 } };
    },
  }, { confirm: () => new Promise((resolve) => { approve = resolve; }) });
  await client.refresh();
  const stopped = client.request('stop');
  await flush();
  assert.deepEqual(calls, []);
  status.write_enabled = true;
  await client.refresh();
  approve(true);
  assert.equal((await stopped).ok, true);
  assert.deepEqual(calls, ['stop']);
});

test('startup guidance is consistent while probing, after a timeout and with power support', async () => {
  for (const power of [null, { vbus: 3, stage: 0 }]) {
    const status = makeBoardStatus({ write_enabled: true, power, power_unsupported: false,
      error: 'start: board_state_blocked' });
    status.telemetry.output_state = 2;
    const { client, view } = await mount(createBoardControls, status);
    assert.ok(action(view, 'recover_start').hasAttribute('hidden'));
    assert.equal(view.result.textContent, t('board.error.start_protected'));
    for (const card of [createBoardConnection(client), createBoardReadout()]) {
      card.update(status);
      assert.ok(card.el.textContent.includes(t('board.error.start_protected')));
      assert.ok(!card.el.textContent.includes(t('board.error.start_blocked')));
    }
    client.setConfirmation(async () => false);
    click(action(view, 'start'));
    await flush();
    assert.equal(view.result.textContent, t('board.error.operation_cancelled'));
    view.update({ ...status, power: { vbus: 3, stage: 0 } });
    assert.equal(view.result.textContent, t('board.error.operation_cancelled'));
  }
});

test('an explicit cancellation or session replacement still preempts a confirmed stop', async () => {
  for (const change of ['cancel', 'session', 'device']) {
    const status = makeBoardStatus({ write_enabled: false });
    const sent = [];
    const client = createBoardClient({ async invoke(name, args) {
      if (name === 'board_status') return { ok: true, value: structuredClone(status) };
      sent.push(args.request.action);
      const receipt = { session: status.protocol_session, seq: 9 };
      status.write_enabled = true;
      status.request_results = [{ receipt, state: 'succeeded' }];
      if (change === 'cancel') client.cancelIntent();
      if (change === 'session') status.protocol_session = 'new';
      if (change === 'device') status.device_id = 'other';
      return { ok: true, value: receipt };
    } }, { confirm: async () => true });
    await client.refresh();
    assert.equal((await client.request('stop')).ok, false);
    assert.deepEqual(sent, ['set_write_permission']);
  }
});
