import assert from 'node:assert/strict';
import { test } from 'node:test';
import { boardRequestContext, createBoardClient } from '../../../crates/bypass-gui/frontend/board.js';
import { t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createAutoCalibration } from '../../../crates/bypass-gui/frontend/views/auto-calibration.js';
import { createHeatSettings } from '../../../crates/bypass-gui/frontend/views/heat-settings.js';
import { createBoardFixture } from '../board-fixture.js';
import { createPreviewCommands } from '../preview-commands.js';
import { click, findAll, findButton, flush, installDom } from './dom-stub.mjs';

async function preview() {
  const fixture = createBoardFixture();
  const commands = createPreviewCommands({ boardFixture: fixture });
  const client = createBoardClient(commands, { confirm: async () => true });
  await client.refresh();
  async function status() {
    const reply = await client.invoke('calibration_status');
    assert.equal(reply.ok, true, reply.error);
    return reply.value;
  }
  async function advanceUntil(predicate) {
    for (let tick = 0; tick < 500; tick += 1) {
      fixture.advance();
      const { run } = await status();
      if (predicate(run)) {
        await client.refresh();
        return run;
      }
    }
    assert.fail('preview calibration did not progress');
  }
  return { fixture, client, commands, status, advanceUntil };
}

test('changing heat settings invalidates the previous request context', async () => {
  const { client } = await preview();
  const context = boardRequestContext(client.get());
  const args = { request: { action: 'configure_heat', config: null }, context };
  assert.equal((await client.invoke('board_request', args)).ok, true);
  assert.equal((await client.invoke('board_request', args)).error, 'stale_intent');
});

test('a transient protection change invalidates the original preview context', async () => {
  const { client, fixture } = await preview();
  const { telemetry } = client.get();
  const context = boardRequestContext(client.get());
  fixture.patch({ telemetry: { ...telemetry, flags: telemetry.flags | 8 } });
  fixture.patch({ telemetry });
  const reply = await client.invoke('board_request', {
    request: { action: 'set_write_permission', enabled: true }, context,
  });
  assert.equal(reply.error, 'stale_intent');
});

function cpuRequest(board) {
  const [power, temperature] = board.heat.channels;
  return {
    group: 'fan_pi', gain_pairs: [[200, 100], [250, 100]], host_candidates: [],
    cpu_power_channel: power.id, cpu_temperature_channel: temperature.id,
    trajectory: ['idle', 'pulse', 'sustained', 'unload', 'recovery'].map((name) => ({
      name, cpu_percent: ['pulse', 'sustained'].includes(name) ? 50 : 0, gpu_percent: 0, duration_ms: 3000,
    })),
  };
}

test('preview calibration view runs with synthetic GPU channels and saves only after all-stop', async (testContext) => {
  const dom = installDom();
  testContext.after(() => dom.restore());
  const { client, status, fixture, advanceUntil } = await preview();
  const initial = await status();
  assert.equal(initial.available, true);
  assert.equal(initial.run.state, 'idle');
  assert.equal(initial.board.write_enabled, false);
  const view = createAutoCalibration(client);
  client.subscribe(view.update);
  await flush();
  const fields = Object.fromEntries(findAll(view.el, (node) => node.dataset?.calibrationField)
    .map((node) => [node.dataset.calibrationField, node]));
  const button = (name) => findButton(view.el, t(`auto_calibration.${name}`));
  fields.group.value = 'pump_pi';
  fields.gpu_load.value = '50';
  fields.gpu_load.dispatchEvent({ type: 'input' });
  fields.gpu_power_channel.value = fields.gpu_power_channel.children[1].value;
  fields.gpu_temperature_channel.value = fields.gpu_temperature_channel.children[1].value;
  fields.gpu_adapter.value = fields.gpu_adapter.children[1].value;
  assert.ok(fields.gpu_adapter.value);
  assert.equal(fields.gpu_adapter.value, initial.board.heat.channels[2].physical_device_id);
  assert.equal(button('start').disabled, false);
  click(button('start'));
  await flush();
  assert.equal((await status()).run.state, 'running');
  const run = await advanceUntil((run) => run.state === 'completed');
  await flush();
  assert.equal(run.compared, 4);
  const candidate = run.trials.find((trial) => trial.id === 'candidate-0');
  assert.equal(candidate.score.scenarios.pulse.flow_error_ml, 0.3);
  assert.equal(candidate.score.scenarios.pulse.delta_error_c_s, 0.4);
  assert.deepEqual(fixture.received, [{ action: 'set_write_permission', enabled: true }]);
  assert.deepEqual(client.get().tuning, initial.board.tuning);
  assert.equal(button('save').hidden, false);
  assert.ok(view.el.querySelector('svg'));
  fields.result.value = 'candidate-1';
  fields.result.dispatchEvent({ type: 'change' });
  click(button('save'));
  await flush();
  assert.equal((await status()).run.saved, false);
  assert.equal((await client.request('stop')).ok, true);
  await flush();
  click(button('save'));
  await flush();
  const saved = await status();
  assert.equal(saved.run.saved, true);
  assert.deepEqual(saved.board.tuning.stored.gains, [100, 200, 2500, 500]);
  assert.equal(saved.board.config.revision, initial.board.config.revision + 1);
  assert.equal(button('save').disabled, true);
});

test('preview rejects unconfirmed starts, duplicate runs and stale or incomplete results', async () => {
  const { client, status, advanceUntil, commands } = await preview();
  const request = cpuRequest(client.get());
  const start = (context) => client.invoke('start_calibration', { request, context });
  assert.equal((await start(boardRequestContext(client.get()))).error, 'write_not_authorized');
  const context = await client.confirmCalibration('start_calibration', { permission: true });
  assert.equal((await start({ ...context, intent_epoch: -1 })).error, 'stale_intent');
  const started = await start(context);
  assert.equal(started.ok, true);
  assert.equal((await start(context)).error, 'calibration_already_running');
  await advanceUntil((run) => run.compared === 1);
  const stopped = await client.invoke('stop_calibration');
  assert.equal(stopped.value.state, 'stopped');
  assert.equal((await client.request('stop')).ok, true);
  const save = (experimentId, candidateId) => client.invoke('save_calibration', {
    context: boardRequestContext(client.get()), experimentId, candidateId,
  });
  const id = started.value.experiment_id;
  assert.equal((await save('other', 'candidate-0-repeat-0')).error, 'calibration_result_not_ready');
  assert.equal((await save(id, 'baseline')).error, 'baseline_already_stored');
  assert.equal((await save(id, 'candidate-1-repeat-0')).error, 'complete_evidence_candidate_required');
  assert.equal((await save(id, 'candidate-0-repeat-0')).ok, true);
  assert.deepEqual((await status()).board.tuning.stored.gains, [2000, 400, 200, 100]);
  assert.equal((await save(id, 'candidate-0-repeat-0')).error, 'calibration_result_not_ready');
  await commands.invoke('disconnect');
  assert.equal((await status()).available, false);
});

test('preview checks both GPU sensors before starting and throughout the trial', async () => {
  const { client, fixture, status } = await preview();
  const context = await client.confirmCalibration('start_calibration', { permission: true });
  const board = client.get();
  const [, , power, temperature] = board.heat.channels;
  const request = { ...cpuRequest(board), gpu_power_channel: power.id,
    gpu_temperature_channel: temperature.id, gpu_adapter_id: power.physical_device_id };
  request.trajectory[1].gpu_percent = 50;
  const changed = structuredClone(board.heat);
  changed.channels[3].physical_device_id = 'PCI-B';
  fixture.patch({ heat: changed });
  const start = () => client.invoke('start_calibration', { request, context });
  assert.equal((await start()).error, 'gpu_adapter_physical_identity_unverified');
  fixture.patch({ heat: board.heat });
  assert.ok((await start()).ok);
  changed.channels[3].physical_device_id = temperature.physical_device_id;
  changed.channels[2].physical_device_id = 'PCI-B';
  fixture.patch({ heat: changed });
  fixture.advance();
  const { run } = await status();
  assert.equal(run.state, 'interrupted');
  assert.equal(run.reason, 'gpu_adapter_physical_identity_unverified');
});

test('a disconnected preview run waits for the original board before confirming rollback', async () => {
  const { client, commands, fixture, status } = await preview();
  const context = await client.confirmCalibration('start_calibration', { permission: true });
  const started = await client.invoke('start_calibration', { context, request: cpuRequest(client.get()) });
  assert.ok(started.ok);
  await commands.invoke('disconnect');
  assert.match((await status()).run.rollback, /^pending_reconnect_verification/);
  await commands.invoke('connect', { port: 'COM6' });
  fixture.patch({ device_id: 'AAAAAAAAAAAAAAAA' });
  assert.match((await status()).run.rollback, /^pending_reconnect_verification/);
  fixture.patch({ device_id: context.device_id });
  assert.equal((await status()).run.rollback, 'confirmed_original_tuning_restored');
});

test('saved evidence from the previous session cannot authorize the replacement board', async (testContext) => {
  const dom = installDom();
  testContext.after(() => dom.restore());
  const { client, commands, fixture, advanceUntil } = await preview();
  const context = await client.confirmCalibration('start_calibration', { permission: true });
  const started = await client.invoke('start_calibration', { context, request: cpuRequest(client.get()) });
  assert.ok(started.ok);
  await advanceUntil((run) => run.state === 'completed');
  const view = createAutoCalibration(client);
  client.subscribe(view.update);
  await flush();
  const save = findButton(view.el, t('auto_calibration.save'));
  assert.equal(save.disabled, false);
  await commands.invoke('disconnect');
  await commands.invoke('connect', { port: 'COM6' });
  await client.refresh();
  await flush();
  const count = fixture.received.length;
  click(save);
  await flush();
  assert.deepEqual(fixture.received.slice(count), []);
  assert.equal(client.get().write_enabled, false);
  assert.equal(save.disabled, true);
});

test('preview heat presets are device-scoped copies and host calibration saves without applying', async (testContext) => {
  const dom = installDom();
  testContext.after(() => dom.restore());
  const { client, advanceUntil, commands } = await preview();
  const deviceId = client.get().device_id;
  const preset = (id, config) => client.invoke('heat_preset', { deviceId: id, config });
  assert.equal((await preset('bad')).ok, false);
  assert.equal((await preset(deviceId)).value, null);
  const view = createHeatSettings(client);
  view.update(client.get());
  const request = cpuRequest(client.get());
  const [power, temperature] = view.el.querySelectorAll('select');
  power.value = request.cpu_power_channel;
  temperature.value = request.cpu_temperature_channel;
  click(findButton(view.el, t('heat.apply')));
  await flush();
  const original = client.get().heat_config;
  const candidate = structuredClone(original);
  candidate.settings.fan_max_pct = 60;
  const otherDevice = 'AAAAAAAAAAAAAAAA';
  const written = await preset(otherDevice, original);
  written.value.settings.fan_max_pct = 12;
  assert.deepEqual((await preset(otherDevice)).value, original);
  const context = await client.confirmCalibration('start_calibration', { permission: true });
  const start = await client.invoke('start_calibration', {
    context, request: { ...request, group: 'host_fan', gain_pairs: [], host_candidates: [candidate] },
  });
  assert.equal(start.ok, true, start.error);
  candidate.settings.fan_max_pct = 90;
  const run = await advanceUntil((run) => run.state === 'completed');
  assert.equal((await preset(deviceId)).value, null);
  await client.request('stop');
  const saved = await client.invoke('save_calibration', {
    context: boardRequestContext(client.get()), experimentId: run.experiment_id, candidateId: 'candidate-0',
  });
  assert.equal(saved.ok, true, saved.error);
  await client.refresh();
  assert.deepEqual(client.get().heat_config, original);
  await commands.invoke('disconnect');
  await commands.invoke('connect', { port: 'COM6' });
  assert.equal((await preset(deviceId)).value.settings.fan_max_pct, 60);
  assert.deepEqual((await preset(otherDevice)).value, original);
});
