/**
 * M4-S6 service panel: read-only self-test and run cancellation.
 *
 * These are UI-level regressions over the real `createServiceView`: the commands are
 * invoked with no arguments, the structured checks are rendered with honest
 * pass/fail/unsupported words, and no bench/verify entry appears (D12).
 */
import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';

import {
  click,
  findButton,
  flush,
  installDom,
} from './dom-stub.mjs';
import { catalogueFor } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createServiceView } from '../../../crates/bypass-gui/frontend/views/service.js';

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

function recordingCommands(handler) {
  const calls = [];
  return {
    calls,
    async invoke(name, args) {
      calls.push({ name, args });
      if (name === 'get_wire') return { ok: true, value: { entries: [] } };
      return handler(name, args);
    },
  };
}

const HEALTHY_REPORT = {
  run_id: 3,
  kind: 'self_test',
  state: 'completed',
  ok: false,
  complete: false,
  passes: 1,
  failures: 1,
  unsupported: 1,
  writes_emitted: 0,
  started_at_ms: 1000,
  finished_at_ms: 1010,
  checks: [
    { id: 'link_open', status: 'pass', detail: '链路打开（port=COM9 baud=115200）。' },
    { id: 'telemetry_fresh', status: 'unsupported', detail: '没有遥测帧：无法判断龄期。' },
    { id: 'latch_clear', status: 'fail', detail: 'oc_latched=1：板侧过流锁存仍在。' },
  ],
};

test('fallback calibration validates three duties and sends only the confirmed settings command', async () => {
  const fallback = { pump_a: 24, pump_b: 31, fan: 46 };
  const commands = recordingCommands((name, args) => {
    if (name === 'engine_mode') return { ok: true, value: { host_auto_fallback: fallback } };
    if (name === 'set_host_fallback') return { ok: true, value: args.duties };
    return { ok: true, value: {} };
  });
  const service = createServiceView({ commands });
  try {
    service.enter();
    await flush();
    const fields = Object.keys(fallback).map((key) => service.panelEl.querySelector(`#service-fallback-${key}`));
    const save = service.panelEl.querySelector('#service-save-fallback');
    assert.deepEqual(fields.map((input) => input.value), ['24', '31', '46']);
    fields[0].value = '101';
    fields[0].dispatchEvent({ type: 'input' });
    assert.equal(save.disabled, true);
    fields[0].value = '35';
    fields[0].dispatchEvent({ type: 'input' });
    assert.equal(save.disabled, false);

    const count = commands.calls.length;
    click(save);
    await flush();
    assert.deepEqual(commands.calls.slice(count), [{
      name: 'set_host_fallback', args: { duties: { ...fallback, pump_a: 35 }, confirm: true },
    }]);
    assert.match(service.panelEl.querySelector('#service-fallback-result').textContent, /已保存/);
  } finally {
    service.destroy();
  }
});

test('manual override changes mode without writing outputs, stays on and clears on service exit', async () => {
  let override = false;
  const modes = [];
  const commands = recordingCommands((name, args) => {
    if (name === 'set_manual_override') {
      override = args.active;
      return { ok: true, value: override };
    }
    return { ok: true, value: { manual_override: override, service: { running: [] } } };
  });
  const service = createServiceView({ commands, onOverrideChange: (mode) => modes.push(mode) });
  service.enter();
  await flush();
  const button = service.panelEl.querySelector('#service-manual-override');
  assert.equal(button.getAttribute('aria-pressed'), 'false');
  click(button);
  assert.match(button.textContent, /确认启用手动超控/);
  assert.equal(commands.calls.some((call) => call.name === 'set_manual_override'), false);
  click(button);
  await flush();
  env.clock.advance(10_000);
  await flush();
  assert.equal(button.getAttribute('aria-pressed'), 'true');
  await service.exit();
  assert.deepEqual(commands.calls.filter(({ name }) => name === 'set_manual_override').map(({ args }) => args), [
    { active: true, confirm: true },
    { active: false, confirm: false },
  ]);
  assert.ok(commands.calls.every(({ name }) => ['get_wire', 'engine_mode', 'set_manual_override'].includes(name)));
  assert.deepEqual(modes, [true, false]);
  assert.equal(service.isActive(), false);
  service.destroy();
});

test('self-test renders structured checks, sends no arguments and claims zero writes', async () => {
  const commands = recordingCommands(() => ({ ok: true, value: HEALTHY_REPORT }));
  const service = createServiceView({ commands });
  service.enter();
  await flush();

  const run = service.panelEl.querySelector('#service-self-test');
  assert.ok(run, 'the service panel has no self-test action');
  click(run);
  await flush();

  const call = commands.calls.find((entry) => entry.name === 'self_test');
  assert.ok(call, 'self_test was not invoked');
  assert.deepEqual(call.args, {}, 'self_test must take no parameter at all');

  const summary = service.panelEl.querySelector('.service-selftest-summary');
  assert.match(summary.textContent, /状态 完成/);
  assert.match(summary.textContent, /通过 1/);
  assert.match(summary.textContent, /失败 1/);
  assert.match(summary.textContent, /无法判断 1/);
  assert.match(summary.textContent, /写出 0 帧/);

  const rows = service.panelEl.querySelectorAll('.service-check-row');
  assert.equal(rows.length, 3, 'one row per check');
  assert.equal(service.panelEl.querySelectorAll('.service-check-status--pass').length, 1);
  assert.equal(service.panelEl.querySelectorAll('.service-check-status--fail').length, 1);
  assert.equal(service.panelEl.querySelectorAll('.service-check-status--unsupported').length, 1);
  assert.match(service.panelEl.textContent, /链路已打开/);
  assert.match(service.panelEl.textContent, /遥测新鲜度/);
  service.destroy();
});

test('a self-test without checks says so instead of drawing a green empty list', async () => {
  const commands = recordingCommands(() => ({
    ok: true,
    value: { state: 'cancelled', ok: false, complete: false, passes: 0, failures: 0, unsupported: 0, writes_emitted: 0, checks: [] },
  }));
  const service = createServiceView({ commands });
  service.enter();
  await flush();
  click(service.panelEl.querySelector('#service-self-test'));
  await flush();
  assert.equal(service.panelEl.querySelectorAll('.service-check-row').length, 0);
  assert.match(service.panelEl.querySelector('.service-selftest-summary').textContent, /已取消/);
  assert.match(service.panelEl.textContent, /没有检查项/);
  service.destroy();
});

test('stop-run sends no arguments and repeats the lease/fallback authority word', async () => {
  const commands = recordingCommands((name) => {
    if (name === 'stop_run') return { ok: true, value: { accepted: true, reason: 'cancelled' } };
    return { ok: true, value: 'ok' };
  });
  const service = createServiceView({ commands });
  service.enter();
  await flush();

  const stop = service.panelEl.querySelector('#service-stop-run');
  assert.ok(stop, 'the service panel has no stop-run action');
  click(stop);
  await flush();

  const call = commands.calls.find((entry) => entry.name === 'stop_run');
  assert.ok(call, 'stop_run was not invoked');
  assert.deepEqual(call.args, {}, 'stop_run must take no frame parameter');
  const summary = service.panelEl.querySelector('.service-selftest-summary');
  assert.match(summary.textContent, /已取消运行/);
  assert.match(summary.textContent, /不发送全停/);
  assert.match(summary.textContent, /租约与兜底仍是权威/);
  assert.equal(service.panelEl.querySelector('#service-stop-run').getAttribute('data-tone'), null);
  service.destroy();
});

test('exiting service mode stops a running bench first, then hides the panel', async () => {
  let running = [
    { id: 9, kind: 'run_bench', phase: 'soak', progress: 40, frames: 400, writes_emitted: 400 },
  ];
  const commands = recordingCommands((name) => {
    if (name === 'engine_mode') {
      return { ok: true, value: { service: { running, recent: [] } } };
    }
    if (name === 'stop_run') {
      const had = running.length > 0;
      running = [];
      return {
        ok: true,
        value: { accepted: true, reason: had ? 'cancelled' : 'nothing_running' },
      };
    }
    return { ok: true, value: 'ok' };
  });
  const modes = [];
  const service = createServiceView({ commands, onModeChange: (active) => modes.push(active) });
  service.enter();
  await flush();
  assert.deepEqual(
    commands.calls.map((call) => call.name),
    ['get_wire', 'engine_mode'],
    'entering reads the wire then the run status',
  );

  await service.exit();
  await flush();

  assert.deepEqual(
    commands.calls.map((call) => call.name).slice(-2),
    ['engine_mode', 'stop_run'],
    'exit must re-read the status and cancel a running job before leaving',
  );
  assert.equal(service.isActive(), false, 'the panel stayed after a successful stop');
  assert.equal(service.panelEl.hidden, true);
  assert.equal(service.el.hidden, false, 'the entry card came back');
  assert.deepEqual(modes, [true, false]);
  service.destroy();
});

test('exit is refused and the panel stays visible when stop_run fails', async () => {
  const commands = recordingCommands((name) => {
    if (name === 'engine_mode') {
      return {
        ok: true,
        value: {
          service: {
            running: [
              { id: 9, kind: 'run_bench', phase: 'soak', progress: 40, frames: 400, writes_emitted: 400 },
            ],
            recent: [],
          },
        },
      };
    }
    if (name === 'stop_run') return { ok: false, error: 'stop path unavailable' };
    return { ok: true, value: 'ok' };
  });
  const service = createServiceView({ commands });
  service.enter();
  await flush();

  await service.exit();
  await flush();

  assert.equal(service.isActive(), true, 'exit hid a panel while its run kept writing');
  assert.equal(service.panelEl.hidden, false);
  const result = service.panelEl.querySelector('.control-result');
  assert.match(result.textContent, /停止运行失败/);
  assert.match(result.textContent, /stop path unavailable/);
  assert.equal(service.panelEl.querySelector('#service-stop-run') !== null, true, 'the stop action vanished');
  service.destroy();
});

test('exit without a running job does not send stop_run', async () => {
  const commands = recordingCommands((name) => {
    if (name === 'engine_mode') return { ok: true, value: { service: { running: [], recent: [] } } };
    return { ok: true, value: 'ok' };
  });
  const service = createServiceView({ commands });
  service.enter();
  await flush();
  await service.exit();
  await flush();
  assert.equal(commands.calls.some((call) => call.name === 'stop_run'), false);
  assert.equal(service.isActive(), false);
  service.destroy();
});

test('a 400 ms poll still in flight does not block exit or the stop_run it owes (FS2-02)', async () => {
  let releasePoll;
  const slowPoll = new Promise((resolve) => {
    releasePoll = resolve;
  });
  let running = [
    { id: 9, kind: 'run_bench', phase: 'soak', progress: 40, frames: 400, writes_emitted: 400 },
  ];
  let engineReads = 0;
  const commands = recordingCommands((name) => {
    if (name === 'engine_mode') {
      engineReads += 1;
      // The second read is the background 400 ms poll: leave it unanswered
      // while the operator tries to leave the panel.
      if (engineReads === 2) return slowPoll;
      return { ok: true, value: { service: { running, recent: [] } } };
    }
    if (name === 'stop_run') {
      running = [];
      return { ok: true, value: { accepted: true, reason: 'cancelled' } };
    }
    return { ok: true, value: 'ok' };
  });
  const modes = [];
  const service = createServiceView({ commands, onModeChange: (active) => modes.push(active) });
  service.enter();
  await flush();
  env.clock.advance(400); // fire the poll the running job scheduled
  await flush();
  assert.equal(engineReads, 2, 'the 400 ms poll did not read engine_mode');
  assert.equal(running.length, 1, 'the poll answered before the exit was tried');

  await service.exit();
  await flush();

  assert.equal(
    commands.calls.some((call) => call.name === 'stop_run'),
    true,
    'exit skipped stop_run because a background poll was in flight',
  );
  assert.equal(service.isActive(), false, 'a poll in flight kept the operator in service mode');
  assert.equal(service.panelEl.hidden, true);
  assert.equal(service.el.hidden, false, 'the entry card did not come back');
  assert.deepEqual(modes, [true, false]);
  assert.doesNotMatch(
    service.panelEl.textContent,
    /还在等待应答/,
    'a background poll was reported as a busy byte operation',
  );

  releasePoll({ ok: true, value: { service: { running: [], recent: [] } } });
  await flush();
  service.destroy();
});

test('stop_run is still sent while a replay reply is awaiting its answer (FS2-02)', async () => {
  let releaseReplay;
  const slowReplay = new Promise((resolve) => {
    releaseReplay = resolve;
  });
  const commands = recordingCommands((name) => {
    if (name === 'replay') return slowReplay;
    if (name === 'stop_run') return { ok: true, value: { accepted: true, reason: 'nothing_running' } };
    return { ok: true, value: 'ok' };
  });
  const service = createServiceView({ commands });
  service.enter();
  await flush();

  service.panelEl.querySelector('#service-index').value = '3';
  const replay = findButton(service.panelEl, '重放本机 tx');
  assert.ok(replay, 'the service panel has no replay action');
  click(replay);
  await flush();
  click(findButton(service.panelEl, '再次点击确认重放'));
  await flush();
  assert.ok(commands.calls.some((call) => call.name === 'replay'), 'replay was not invoked');
  assert.equal(
    commands.calls.some((call) => call.name === 'stop_run'),
    false,
    'the stop_run assertion below needs the replay reply to still be pending',
  );

  click(service.panelEl.querySelector('#service-stop-run'));
  await flush();
  const stop = commands.calls.find((call) => call.name === 'stop_run');
  assert.ok(stop, 'stop_run was withheld because a replay reply was still in flight');
  assert.deepEqual(stop.args, {}, 'stop_run must take no frame parameter');

  releaseReplay({ ok: true, value: 'ok' });
  await flush();
  service.destroy();
});

test('bench and verify live only inside the service panel and need a second click (D12)', async () => {
  const commands = recordingCommands((name) => {
    if (name === 'run_bench') return { ok: true, value: { accepted: true, reason: 'accepted', run_id: 7 } };
    if (name === 'run_verify') return { ok: true, value: { accepted: true, reason: 'accepted', run_id: 8 } };
    return { ok: true, value: 'ok' };
  });
  const service = createServiceView({ commands });
  // The entry card (the only thing visible without service mode) has no run
  // action at all; D12 keeps the runs out of the first-level surface.
  assert.equal(findButton(service.el, '运行基准…'), null);
  assert.equal(findButton(service.el, '运行验证…'), null);
  service.enter();
  await flush();

  const bench = service.panelEl.querySelector('#service-run-bench');
  const verify = service.panelEl.querySelector('#service-run-verify');
  assert.ok(bench, 'the service panel has no bench action');
  assert.ok(verify, 'the service panel has no verify action');

  click(bench);
  await flush();
  assert.equal(
    commands.calls.some((entry) => entry.name === 'run_bench'),
    false,
    'the first bench click sent a command',
  );
  assert.match(bench.textContent, /再次点击开始基准/);
  click(bench);
  await flush();
  const benchCall = commands.calls.find((entry) => entry.name === 'run_bench');
  assert.ok(benchCall, 'the second bench click did not invoke run_bench');
  assert.deepEqual(benchCall.args, {
    duty: { pa: 50, pb: 50, fn_duty: 50 },
    duration_s: 1,
    confirm: true,
  });
  assert.match(service.panelEl.textContent, /已受理（run #7）/);

  click(verify);
  await flush();
  assert.equal(commands.calls.some((entry) => entry.name === 'run_verify'), false);
  click(verify);
  await flush();
  const verifyCall = commands.calls.find((entry) => entry.name === 'run_verify');
  assert.ok(verifyCall, 'the second verify click did not invoke run_verify');
  assert.deepEqual(verifyCall.args, { confirm: true });
  assert.match(service.panelEl.textContent, /已受理（run #8）/);
  service.destroy();
});

test('a refused run shows the stable reason word and claims no frame', async () => {
  const commands = recordingCommands((name) => {
    if (name === 'run_verify') {
      return { ok: true, value: { accepted: false, reason: 'not-armed', run_id: null } };
    }
    return { ok: true, value: 'ok' };
  });
  const service = createServiceView({ commands });
  service.enter();
  await flush();
  const verify = service.panelEl.querySelector('#service-run-verify');
  click(verify);
  click(verify);
  await flush();
  const result = service.panelEl.querySelector('.control-result');
  assert.match(result.textContent, /未启动/);
  assert.match(result.textContent, /本机尚未接管/);
  assert.match(result.textContent, /没有登记运行/);
  service.destroy();
});

test('running progress renders phase and percent without a red tone', async () => {
  let mode = 0;
  const commands = recordingCommands((name) => {
    if (name === 'engine_mode') {
      mode += 1;
      return {
        ok: true,
        value: {
          engine: 'mock',
          mock: true,
          service: {
            running: [
              {
                id: 9,
                kind: 'run_bench',
                started_at_ms: 1000,
                cancel_requested: false,
                phase: 'soak',
                progress: 42,
                frames: 420,
                writes_emitted: 420,
              },
            ],
            recent: [
              {
                id: 8,
                kind: 'run_verify',
                state: 'completed',
                started_at_ms: 900,
                finished_at_ms: 950,
                phase: 'done',
                progress: 100,
                frames: 0,
                writes_emitted: 0,
                ok: true,
                detail: '验证完成：通过 6 / 失败 0 / 无法判断 0；写出 0 帧。',
              },
              {
                id: 7,
                kind: 'run_bench',
                state: 'aborted',
                started_at_ms: 800,
                finished_at_ms: 810,
                phase: 'soak',
                progress: 33,
                frames: 330,
                writes_emitted: 330,
                ok: null,
                detail: '运行中止（latch-set）：写出 330/1000 帧后停手。',
              },
            ],
          },
        },
      };
    }
    return { ok: true, value: 'ok' };
  });
  const service = createServiceView({ commands });
  service.enter();
  await flush();
  const rows = service.panelEl.querySelectorAll('.service-run-row');
  assert.ok(rows.length >= 3, 'running and recent rows were not rendered');
  const running = service.panelEl.querySelector('.service-run-row--running');
  assert.ok(running, 'no running row');
  assert.match(running.textContent, /基准/);
  assert.match(running.textContent, /保持/);
  assert.match(running.textContent, /42%/);
  assert.notEqual(running.getAttribute('data-tone'), 'error', 'normal progress used the error colour');
  const aborted = service.panelEl
    .querySelectorAll('.service-run-row--recent')
    .find((row) => row.textContent.includes('已中止'));
  assert.ok(aborted, 'the aborted terminal row is missing');
  assert.equal(aborted.getAttribute('data-tone'), 'warn');
  service.destroy();
});

test('S7 service run i18n keys exist in both catalogues with full parity', () => {
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.deepEqual(Object.keys(zh), Object.keys(en), 'zh-CN and en-US keep key parity');
  for (const key of [
    'service.runs.title',
    'service.runs.body',
    'service.runs.benchPa',
    'service.runs.benchPb',
    'service.runs.benchFan',
    'service.runs.benchDuration',
    'service.runs.startBench',
    'service.runs.armBench',
    'service.runs.startVerify',
    'service.runs.armVerify',
    'service.runs.pending',
    'service.runs.accepted',
    'service.runs.refused',
    'service.runs.badDuty',
    'service.runs.badDuration',
    'service.runs.empty',
    'service.runs.row',
    'service.runs.recentRow',
    'service.runs.kind.run_bench',
    'service.runs.kind.run_verify',
    'service.runs.state.completed',
    'service.runs.state.cancelled',
    'service.runs.state.aborted',
    'service.runs.state.failed',
    'service.runs.reason.service-mode-required',
    'service.runs.reason.not-armed',
    'service.runs.reason.latch-set',
    'service.runs.reason.all-stop-observed',
    'service.runs.reason.write-failed',
    'service.runs.phase.ramp_up',
    'service.runs.phase.soak',
    'service.runs.phase.ramp_down',
    'service.runs.phase.done',
  ]) {
    assert.ok(Object.prototype.hasOwnProperty.call(zh, key), `zh-CN missing ${key}`);
    assert.ok(Object.prototype.hasOwnProperty.call(en, key), `en-US missing ${key}`);
  }
});

test('S6 service i18n keys exist in both catalogues with full parity', () => {
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.deepEqual(Object.keys(zh), Object.keys(en), 'zh-CN and en-US keep key parity');
  for (const key of [
    'service.selftest.title',
    'service.selftest.body',
    'service.selftest.run',
    'service.selftest.pending',
    'service.selftest.badReply',
    'service.selftest.noChecks',
    'service.selftest.summary',
    'service.selftest.state.completed',
    'service.selftest.state.cancelled',
    'service.selftest.state.unknown',
    'service.selftest.status.pass',
    'service.selftest.status.fail',
    'service.selftest.status.unsupported',
    'service.check.link_open',
    'service.check.telemetry_decoded',
    'service.check.telemetry_fresh',
    'service.check.sensors_valid',
    'service.check.latch_clear',
    'service.check.state_line',
    'service.check.frame_integrity',
    'service.check.downlink_policy',
    'service.stoprun.action',
    'service.stoprun.pending',
    'service.stoprun.result',
    'service.stoprun.reason.cancelled',
    'service.stoprun.reason.nothing_running',
    'service.stoprun.reason.already_stopping',
    'service.stoprun.reason.unknown',
  ]) {
    assert.ok(Object.prototype.hasOwnProperty.call(zh, key), `zh-CN missing ${key}`);
    assert.ok(Object.prototype.hasOwnProperty.call(en, key), `en-US missing ${key}`);
  }
});
