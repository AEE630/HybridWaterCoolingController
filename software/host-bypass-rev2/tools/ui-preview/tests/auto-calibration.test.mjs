import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { createAutoCalibration } from '../../../crates/bypass-gui/frontend/views/auto-calibration.js';
import { catalogueFor, t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { makeBoardStatus } from '../board-fixture.js';
import { click, findAll, findButton, flush, installDom } from './dom-stub.mjs';

let env;
beforeEach(() => { env = installDom(); });
afterEach(() => env.restore());

const context = Object.freeze({ device_id: 'one', protocol_session: 'session-one', intent_epoch: 2,
  config_revision: 3, mode: 0, output_state: 1, grant_id: 0, flags: 1 });

async function mount({ run = null, firmware = null, confirm = async () => context } = {}) {
  const calls = [];
  let currentRun = run;
  const board = makeBoardStatus({ firmware, device_id: context.device_id, protocol_session: context.protocol_session });
  const client = {
    confirmCalibration: confirm,
    async invoke(name, args) {
      calls.push({ name, args });
      return name === 'calibration_status'
        ? { ok: true, value: { available: true, board, gpu_adapters: [{ id: 'PCI\\VEN_10DE&DEV_1', name: 'Preview GPU', physical_device_id: 'PCI\\VEN_10DE&DEV_1' }],
          run: currentRun && { save_target: context, ...currentRun } } }
        : { ok: true, value: {} };
    },
  };
  const view = createAutoCalibration(client);
  await flush();
  const group = view.el.querySelector('select');
  group.value = 'pump_pi';
  for (const select of view.el.querySelectorAll('select').slice(1)) {
    const option = select.children[1] || select.children[0];
    if (option) select.value = option.value;
  }
  const inputs = view.el.querySelectorAll('input[type="number"]');
  inputs[0].value = '50';
  const fields = Object.fromEntries(findAll(view.el, (node) => node.dataset?.calibrationField)
    .map((node) => [node.dataset.calibrationField, node]));
  return { view, calls, group, inputs, fields, changeRun(next) { currentRun = next; view.update(board); } };
}

function submissions(calls, name) { return calls.filter((call) => call.name === name); }
function completedRun(id = 'experiment-one') {
  const samples = ['idle', 'pulse', 'sustained', 'unload', 'recovery'].flatMap((phase, phaseIndex) => [0, 1].map((index) => ({ phase, monotonic_ms: phaseIndex * 1000 + index * 100, water_c: 30 + phaseIndex + index / 10, flow_ml_min: 1400 + index, source_c: 50 + phaseIndex, })));
  return { state: 'completed', experiment_id: id, best: ['candidate-0'], saved: false, trials: [{ id: 'candidate-0', valid: true, eligible: true, settings: {}, heat_settings: null, score: { worst_tracking: 0.1, fan_rpm_mean: 1200, duty_variation: 1, scenarios: {} }, samples }] };
}

function rawTrial(id, offset = 0) {
  const phases = ['idle', 'pulse', 'sustained', 'unload', 'recovery'];
  const pair = id === 'candidate-0-repeat-0' ? { candidate_id: 'candidate-0', baseline_id: 'baseline-0-0' } : null;
  return { id, pair, valid: true, eligible: Boolean(pair), settings: {}, heat_settings: null,
    score: { worst_tracking: 0.2, fan_rpm_mean: 1300, duty_variation: 2, scenarios: {} },
    samples: phases.flatMap((phase, phaseIndex) => [0, 1].map((index) => ({ phase, monotonic_ms: offset + phaseIndex * 1000 + index * 100, water_c: 30 + phaseIndex + index / 10, flow_ml_min: 1400 + index, source_c: 50 + phaseIndex }))) };
}

test('backport calibration identifies the board and limits the scope of its results', async () => {
  for (const variant of [5, 6]) {
    const { view } = await mount({ firmware: { variant, outputs_confirmed: true } });
    assert.ok(view.el.textContent.includes(t('auto_calibration.backport', { name: t('update.variant.' + variant) })));
  }
});

test('calibration start passes the confirmed context with a complete registered CPU trajectory', async () => {
  const { view, calls } = await mount();
  click(findButton(view.el, t('auto_calibration.start')));
  await flush();
  const [call] = submissions(calls, 'start_calibration');
  assert.ok(call);
  assert.deepEqual(call.args.context, context);
  assert.equal(call.args.request.group, 'pump_pi');
  assert.ok(call.args.request.gain_pairs.length > 0);
  assert.ok(call.args.request.cpu_power_channel.startsWith('heat/cpu_power/'));
  assert.ok(call.args.request.cpu_temperature_channel.startsWith('heat/cpu_temperature/'));
  assert.equal(call.args.request.trajectory.length, 5);
});

test('calibration rejects invalid gain grids before confirmation', async () => {
  for (const values of [
    { kp_start: '1e20', kp_end: '1e20', ki_end: '100', step: '1' },
    { ki_start: '1e20', ki_end: '1e20', kp_end: '100', step: '1' },
    { kp_start: '' }, { ki_start: ' ' },
    { kp_start: '0', kp_end: '' }, { ki_start: '0', ki_end: '' },
    { kp_start: '-1' }, { ki_start: '-1' },
    { kp_end: '65536', step: '65535' }, { ki_end: '65536', step: '65535' },
    { kp_start: '0.5' }, { ki_end: '200.5' },
    { kp_end: '99' }, { ki_end: '99' },
    { step: '' }, { step: '0' }, { step: '100.5' }, { step: '65536' },
    { kp_end: '104', ki_end: '112', step: '1' },
  ]) {
    let confirmed = false;
    const { view, fields, calls } = await mount({ confirm: async () => { confirmed = true; return context; } });
    for (const [name, value] of Object.entries(values)) fields[name].value = value;
    const start = findButton(view.el, t('auto_calibration.start'));
    // A synchronous loop on a huge gain would also block ordinary test timers.
    runInNewContext('click(start)', { click, start }, { timeout: 100 });
    await flush();
    assert.equal(confirmed, false, JSON.stringify(values));
    assert.deepEqual(submissions(calls, 'start_calibration'), []);
    assert.ok(view.el.textContent.includes(t('auto_calibration.candidate_limit')));
  }
});

test('calibration includes both gain limits with the maximum step', async () => {
  const { view, fields, calls } = await mount();
  fields.kp_start.value = fields.ki_start.value = '0';
  fields.kp_end.value = fields.ki_end.value = fields.step.value = '65535';
  click(findButton(view.el, t('auto_calibration.start')));
  await flush();
  const [call] = submissions(calls, 'start_calibration');
  assert.deepEqual(call.args.request.gain_pairs, [[0, 0], [0, 65535], [65535, 0], [65535, 65535]]);
});

test('calibration accepts exactly 64 gain pairs at unit step', async () => {
  const { view, fields, calls } = await mount();
  fields.kp_end.value = fields.ki_end.value = '107';
  fields.step.value = '1';
  click(findButton(view.el, t('auto_calibration.start')));
  await flush();
  const [call] = submissions(calls, 'start_calibration');
  const pairs = call.args.request.gain_pairs;
  assert.equal(pairs.length, 64);
  assert.deepEqual(pairs[0], [100, 100]);
  assert.deepEqual(pairs[63], [107, 107]);
});

test('calibration start confirmation applies to the request displayed when approval opened', async () => {
  let approve;
  const { view, calls, group } = await mount({ confirm: () => new Promise((resolve) => { approve = resolve; }) });
  click(findButton(view.el, t('auto_calibration.start')));
  group.value = 'fan_pi';
  approve(context);
  await flush();
  const [call] = submissions(calls, 'start_calibration');
  assert.ok(call);
  assert.equal(call.args.request.group, 'pump_pi');
});

test('a rejected calibration confirmation leaves start and persistence without submissions', async () => {
  const { view, calls } = await mount({ run: completedRun(), confirm: async () => false });
  click(findButton(view.el, t('auto_calibration.start')));
  click(findButton(view.el, t('auto_calibration.save')));
  await flush();
  assert.deepEqual(submissions(calls, 'start_calibration'), []);
  assert.deepEqual(submissions(calls, 'save_calibration'), []);
});

test('calibration save passes the approved context and the selected experiment identity', async () => {
  const { view, calls } = await mount({ run: completedRun() });
  click(findButton(view.el, t('auto_calibration.save')));
  await flush();
  const [call] = submissions(calls, 'save_calibration');
  assert.ok(call);
  assert.deepEqual(call.args.context, context);
  assert.equal(call.args.experimentId, 'experiment-one');
  assert.equal(call.args.candidateId, 'candidate-0');
});

test('calibration save cannot combine a prior candidate confirmation with a replacement experiment', async () => {
  let approve;
  const fixture = await mount({ run: completedRun(), confirm: () => new Promise((resolve) => { approve = resolve; }) });
  click(findButton(fixture.view.el, t('auto_calibration.save')));
  fixture.changeRun(completedRun('experiment-two'));
  await flush();
  approve(context);
  await flush();
  const calls = submissions(fixture.calls, 'save_calibration');
  assert.deepEqual(calls, []);
});

test('GPU adapter enumeration uses physical identity from calibration status', async () => {
  const { view } = await mount();
  const adapter = findAll(view.el, (node) => node.dataset?.calibrationField === 'gpu_adapter')[0];
  assert.equal(adapter.children[1].value, 'PCI\\VEN_10DE&DEV_1');
  assert.match(adapter.children[1].textContent, /Preview GPU.*PCI\\VEN_10DE&DEV_1/);
});

test('interrupted results expose only complete paired repetitions and do not mark them as overall best', async () => {
  const run = { state: 'interrupted', experiment_id: 'experiment-interrupted', compared: 0, total: 3, best: ['candidate-0'], saved: false,
    trials: [rawTrial('baseline-0-0'), rawTrial('candidate-0-repeat-0'), { ...rawTrial('candidate-1-repeat-0'), samples: [] }] };
  const { view } = await mount({ run });
  const selector = findAll(view.el, (node) => node.dataset?.calibrationField === 'result')[0];
  assert.deepEqual(selector.children.map((option) => option.value), ['', 'candidate-0-repeat-0']);
  assert.equal(findButton(view.el, t('auto_calibration.save')).hidden, false);
  assert.equal(findButton(view.el, t('auto_calibration.save')).disabled, false);
  assert.equal(selector.children[1].textContent.includes(t('auto_calibration.best')), false);
});

test('an unpaired interrupted candidate and a partial phase cannot be selected or saved', async () => {
  const incomplete = rawTrial('candidate-0-repeat-0');
  incomplete.samples = incomplete.samples.filter((point) => point.phase !== 'recovery');
  const run = { state: 'stopped', experiment_id: 'experiment-stopped', saved: false, trials: [rawTrial('candidate-0-repeat-0'), incomplete] };
  const { view } = await mount({ run });
  const selector = findAll(view.el, (node) => node.dataset?.calibrationField === 'result')[0];
  assert.deepEqual(selector.children.map((option) => option.value), ['']);
  assert.equal(findButton(view.el, t('auto_calibration.save')).hidden, true);
});

test('rejected or inconclusive pairs remain visible but cannot be saved after interruption', async () => {
  for (const reason of ['thermal_worse_than_paired_baseline', 'thermal_fluctuation_requires_retest']) {
    const trial = { ...rawTrial('candidate-0-repeat-0'), eligible: false, reason };
    const { view } = await mount({ run: { state: 'interrupted', trials: [rawTrial('baseline-0-0'), trial] } });
    assert.ok(view.el.textContent.includes(t('auto_calibration.reason.' + reason)));
    assert.equal(findButton(view.el, t('auto_calibration.save')).hidden, true);
  }
});

test('original baseline evidence is shown for review without a save action', async () => {
  const baseline = { ...rawTrial('baseline'), eligible: true };
  const { view } = await mount({ run: { state: 'completed', experiment_id: 'experiment-one', trials: [baseline], saved: false } });
  const selector = findAll(view.el, (node) => node.dataset?.calibrationField === 'result')[0];
  assert.equal(selector.children[1].value, 'baseline');
  assert.equal(findButton(view.el, t('auto_calibration.save')).hidden, true);
  assert.ok(view.el.textContent.includes(t('auto_calibration.baseline')));
});

test('calibration strings resolve in both supported catalogues', () => {
  for (const locale of ['zh-CN', 'en-US']) {
    const catalogue = catalogueFor(locale);
    for (const name of ['title', 'results', 'gpu_adapter', 'baseline', 'load_required', 'save_requested']) {
      assert.ok(catalogue[`auto_calibration.${name}`], `${locale}: ${name}`);
    }
  }
  assert.deepEqual(Object.keys(catalogueFor('zh-CN')), Object.keys(catalogueFor('en-US')));
});
