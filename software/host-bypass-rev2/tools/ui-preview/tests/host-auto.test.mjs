/**
 * M4-S5 host auto panel against the real control view and the real calibration store.
 *
 * The rules pinned here:
 * - one explicit toggle = one `set_host_auto`: enabling carries the current calibration,
 *   stopping carries **only** the switch (FC2-01 — a stop never waits on a disk save);
 * - enabling needs the established link + arm gate (plus the frame gates, `ina_ok` included);
 * - a reply with `valid:false` shows its notice and is never called "enabled";
 * - a stop whose best-effort calibration save failed shows the store's error and is never
 *   called a successful switch, while the mode still reflects "auto off" (R-A8);
 * - the mode reverts to manual on disable and on the engine's own stop sentence;
 * - no tick key named `auto` / `calibration` is read (the frozen 16 keys stay frozen);
 * - the safety/arbitration copy is always present, not a data-explain paragraph;
 * - zh-CN and en-US keep full key parity.
 */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, test } from 'node:test';

import { makeTick, TICK_KEYS } from '../fixture.js';
import { click, findButton, flush, installDom } from './dom-stub.mjs';
import {
  DEFAULT_AUTO_PARAMS,
  DEFAULT_SENSORS,
  createCalibrationStore,
} from '../../../crates/bypass-gui/frontend/calibration.js';
import { catalogueFor, getLocale, hasKey, t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createControlView } from '../../../crates/bypass-gui/frontend/views/control.js';

const ARMED = Object.freeze({
  armed: true,
  released: false,
  intent: 'host_direct',
  last_change_age_ms: 120,
  effect_verdict: 'matching',
});

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

function calibrationSnapshot(overrides = {}) {
  return {
    params: { ...DEFAULT_AUTO_PARAMS, ...(overrides.params || {}) },
    sensors: { ...DEFAULT_SENSORS, ...(overrides.sensors || {}) },
    revision: overrides.revision ?? 0,
    valid: overrides.valid !== false,
    notice: overrides.notice ?? null,
  };
}

function autoReply(overrides = {}) {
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
    pump_integral: 30,
    frame_index: null,
    heartbeat_suspended: false,
    ...calibrationSnapshot(),
    ...overrides,
  };
}

function armedTick(overrides = {}) {
  return makeTick({ authority: { ...ARMED }, ...overrides });
}

function modelFor(tick) {
  return buildRunModel(tick, {
    meta: { receivedTicks: 1 },
    history: [tick],
    engineMode: { engine: 'mock', mock: true, tick_period_ms: 50, emit_errors: 0 },
  });
}

/**
 * A simulated backend: one reply factory per call. `apply` answers success without touching
 * the auto state (the view mirrors the engine's takeover itself).
 */
function makeCommands(replyFor) {
  const calls = [];
  return {
    calls,
    async invoke(name, args = {}) {
      calls.push({ name, args });
      if (name === 'set_host_auto') return replyFor(args, calls.length);
      return { ok: true, value: 'ok' };
    },
  };
}

function togglingBackend({ invalid = false, notice = null, applied = 77 } = {}) {
  return makeCommands((args, n) => {
    if (typeof args.active !== 'boolean') return { ok: false, error: 'active must be a boolean' };
    const active = args.active === true;
    return {
      ok: true,
      value: autoReply({
        active,
        phase: active ? 'running' : 'off',
        reason: active ? null : 'operator_stop',
        pump_pct: active ? 45 : 30,
        fan_pct: active ? 60 : 20,
        applied_pump_a: active ? 45 : 20,
        applied_pump_b: active ? 45 : 20,
        applied_fan: active ? 60 : 10,
        fan_integral: active ? 12.3 : 0,
        pump_integral: active ? 30.5 : 30,
        frame_index: active ? applied : null,
        heartbeat_suspended: !active,
        valid: !invalid,
        notice,
        revision: 4 + n,
        params: { ...DEFAULT_AUTO_PARAMS, fan_kp: 7.5, pump_kp: 12 },
        sensors: { ...DEFAULT_SENSORS, t_in_offset_c: 0.5, flow_k_ppl: 460 },
      }),
    };
  });
}

function mount({ tick = armedTick(), commands = togglingBackend(), snapshot = null } = {}) {
  const calibration = createCalibrationStore({
    invoke: (name, args) => commands.invoke(name, args),
  });
  calibration.adoptSnapshot(
    snapshot ||
      calibrationSnapshot({
        params: { fan_kp: 7.5, pump_kp: 12 },
        sensors: { t_in_offset_c: 0.5, flow_k_ppl: 460 },
        revision: 4,
      }),
  );
  const view = createControlView({ commands, calibration });
  view.update(modelFor(tick));
  return { view, commands, calibration };
}

function autoToggle(view) {
  return view.el.querySelector('#control-auto-toggle');
}

function autoValue(view, label) {
  const row = view.el
    .querySelectorAll('.auto-row')
    .find((node) => node.querySelector('.auto-label').textContent === label);
  assert.ok(row, `missing auto row ${label}`);
  return row.querySelector('.auto-value').textContent;
}

function modeText(view) {
  return view.el.querySelector('.auto-mode').textContent;
}

function modeTag(view) {
  return view.el.querySelector('.card-badge-slot .tag');
}

function chip(view) {
  return view.el.querySelector('.auto-mode-row .tag');
}

test('immediate edits in automatic mode require approval of the latest whole target', async () => {
  const { view, commands } = mount();
  try {
    view.updateDisplayPrefs({ immediateApply: true });
    click(autoToggle(view));
    await flush();
    const slider = view.el.querySelector('#control-duty-a-slider');
    const edit = (value) => {
      slider.value = String(value);
      slider.dispatchEvent({ type: 'input' });
    };
    edit(45);
    env.clock.advance(150);
    edit(64);
    env.clock.advance(200);
    assert.match(document.body.textContent, /64%/);
    assert.equal(commands.calls.length, 1);
    click(findButton(document.body, t('board.cancel')));
    await flush();
    assert.match(modeText(view), /^本机自动/);
    assert.equal(commands.calls.length, 1);
    edit(65);
    env.clock.advance(200);
    click(findButton(document.body, t('board.takeover_approve')));
    await flush();
    assert.deepEqual(commands.calls.map(({ name }) => name), ['set_host_auto', 'apply']);
    assert.equal(commands.calls[1].args.cmd.pump_a, 65);
    assert.match(modeText(view), /^手动/);
  } finally { view.destroy(); }
});

test('committing the number field when the dialog takes focus cannot repeat a cancelled takeover', async () => {
  const { view, commands } = mount();
  try {
    view.updateDisplayPrefs({ immediateApply: true });
    click(autoToggle(view));
    await flush();
    const field = view.el.querySelector('#control-duty-a');
    field.value = '62';
    field.dispatchEvent({ type: 'input' });
    env.clock.advance(200);
    field.dispatchEvent({ type: 'change' });
    click(findButton(document.body, t('board.cancel')));
    await flush();
    env.clock.advance(250);
    assert.equal(document.body.querySelector('.board-confirm').hidden, true);
    assert.equal(commands.calls.length, 1);
    assert.match(modeText(view), /^本机自动/);
  } finally { view.destroy(); }
});

test('explicit apply during the immediate delay cannot skip takeover confirmation', async () => {
  const { view, commands } = mount();
  try {
    view.updateDisplayPrefs({ immediateApply: true });
    click(autoToggle(view));
    await flush();
    const field = view.el.querySelector('#control-duty-a');
    field.value = '60';
    field.dispatchEvent({ type: 'input' });
    env.clock.advance(100);
    click(findButton(view.el, '应用设定'));
    await flush();
    assert.equal(commands.calls.length, 1);
    click(findButton(document.body, t('board.cancel')));
    env.clock.advance(300);
    await flush();
    assert.equal(commands.calls.length, 1);
    assert.match(modeText(view), /^本机自动/);
  } finally { view.destroy(); }
});

test('a stale session discards an outstanding immediate takeover confirmation', async () => {
  const { view, commands } = mount();
  try {
    view.updateDisplayPrefs({ immediateApply: true });
    click(autoToggle(view));
    await flush();
    const fan = view.el.querySelector('#control-sw-fan');
    fan.checked = false;
    fan.dispatchEvent({ type: 'change' });
    env.clock.advance(200);
    const approve = findButton(document.body, t('board.takeover_approve'));
    view.update(modelFor(armedTick({ link: { stale: true } })));
    click(approve);
    await flush();
    assert.equal(commands.calls.length, 1);
  } finally { view.destroy(); }
});

test('one toggle sends exactly one set_host_auto with the current calibration and switch', async () => {
  const { view, commands } = mount();
  try {
    const toggle = autoToggle(view);
    assert.equal(toggle.textContent, '启用本机自动');
    assert.equal(modeText(view), '手动 · 显式 apply 是唯一写入者');

    click(toggle);
    await flush();

    assert.equal(commands.calls.length, 1, 'one click, one command');
    const [{ name, args }] = commands.calls;
    assert.equal(name, 'set_host_auto');
    assert.equal(args.active, true);
    assert.deepEqual(args.params, { ...DEFAULT_AUTO_PARAMS, fan_kp: 7.5, pump_kp: 12 });
    assert.deepEqual(args.calibration, { ...DEFAULT_SENSORS, t_in_offset_c: 0.5, flow_k_ppl: 460 });

    assert.match(modeText(view), /^本机自动/);
    assert.equal(modeTag(view).textContent, '本机自动');
    assert.equal(modeTag(view).dataset.tone, 'ok');
    assert.equal(chip(view).hidden, false, 'the persistent "not onboard" chip shows');
    assert.match(view.el.querySelector('.auto-result').textContent, /已启用本机自动 · phase running/);
    assert.equal(autoValue(view, 'phase'), 'running');
    assert.equal(autoValue(view, '计算目标（泵 / 风扇）'), '泵 45% · 风扇 60%');
    assert.equal(autoValue(view, '板上回读（A / B / 风扇）'), 'A 45% · B 45% · 风扇 60%');
    assert.equal(autoValue(view, '积分（风扇 / 水泵）'), '12.30 / 30.50');
    assert.equal(autoValue(view, '最近自动帧'), '#77');
    assert.equal(autoValue(view, '续租'), '照常');
    assert.equal(toggle.textContent, '关闭本机自动（回到手动）');

    // The readback is the settings store's current calibration, not a second editor.
    assert.match(view.el.querySelector('.auto-cal-line').parentNode.textContent, /接近目标 8.0 °C/);
    assert.match(view.el.querySelector('.auto-cal').textContent, /风扇 Kp 7.5 \/ Ki 0.50/);
    assert.match(view.el.querySelector('.auto-cal').textContent, /revision 5 · 有效/);

    click(toggle);
    await flush();
    assert.equal(commands.calls.length, 2, 'the second click is the disable');
    assert.equal(commands.calls[1].args.active, false);
    assert.deepEqual(
      Object.keys(commands.calls[1].args),
      ['active'],
      'a stop must not carry a calibration save (FC2-01)',
    );
    assert.equal(commands.calls[1].name, 'set_host_auto');
    assert.equal(modeText(view), '手动 · 自动已停止');
    assert.equal(modeTag(view).textContent, '手动');
    assert.equal(chip(view).hidden, true);
    assert.equal(autoValue(view, '续租'), '已暂停（停止后不再续租）');
    assert.match(view.el.querySelector('.auto-result').textContent, /已关闭本机自动 · 回到手动/);
    assert.equal(toggle.textContent, '启用本机自动');
  } finally {
    view.destroy();
  }
});

test('arm and connection gating disables the enable action with the established wording', async () => {
  const disconnected = mount({
    tick: makeTick({ authority: { ...ARMED }, link: { open: false } }),
  });
  try {
    assert.equal(autoToggle(disconnected.view).disabled, true);
    assert.equal(autoToggle(disconnected.view).getAttribute('title'), '未连接：先手动连接端口。');
    assert.match(modeText(disconnected.view), /^手动/);
    click(autoToggle(disconnected.view));
    await flush();
    assert.equal(disconnected.commands.calls.length, 0, 'a closed gate is not a command');
  } finally {
    disconnected.view.destroy();
  }

  const unarmed = mount({ tick: makeTick() });
  try {
    assert.equal(autoToggle(unarmed.view).disabled, true);
    assert.equal(autoToggle(unarmed.view).getAttribute('title'), '无权限：authority.armed=false；先接管。');
    unarmed.view.update(modelFor(armedTick()));
    assert.equal(autoToggle(unarmed.view).disabled, false);
    assert.equal(autoToggle(unarmed.view).getAttribute('title'), null);

    const released = makeTick({ authority: { ...ARMED, armed: false, released: true } });
    unarmed.view.update(modelFor(released));
    assert.equal(autoToggle(unarmed.view).disabled, true);
    assert.equal(
      autoToggle(unarmed.view).getAttribute('title'),
      '无权限：authority.released=true；先重新接管。',
    );

    const latched = armedTick({ telemetry: { oc_latched: true } });
    unarmed.view.update(modelFor(latched));
    assert.equal(autoToggle(unarmed.view).disabled, true);
    assert.equal(
      autoToggle(unarmed.view).getAttribute('title'),
      '过流锁存：先全停并清除锁存，再启用自动。',
    );
  } finally {
    unarmed.view.destroy();
  }
});

test('the enable gate refuses an invalid INA sample: the 5 A trip would be unarmed', async () => {
  // DA-01: `adc_ok` / `aht_ok` alone are not enough — the firmware arms its 5 A trip only on a
  // fresh valid INA sample, so the button must stay disabled with `ina_ok=false`.
  const { view, commands } = mount({ tick: armedTick({ telemetry: { ina_ok: false } }) });
  try {
    const toggle = autoToggle(view);
    assert.equal(toggle.disabled, true, 'an INA-less frame enabled host auto');
    const title = toggle.getAttribute('title');
    assert.match(title, /adc_ok=true/);
    assert.match(title, /ina_ok=false/);
    click(toggle);
    await flush();
    assert.equal(commands.calls.length, 0, 'a closed INA gate is not a command');
  } finally {
    view.destroy();
  }

  const healthy = mount({ tick: armedTick({ telemetry: { ina_ok: true } }) });
  try {
    assert.equal(autoToggle(healthy.view).disabled, false, 'a valid INA run is unchanged');
  } finally {
    healthy.view.destroy();
  }
});

test('override opens the auto gate through warnings only while temperatures are fresh and valid', async () => {
  const warnings = { ina_ok: false, oc_latched: true, owner: 2, sw_pump_a: false, sw_pump_b: false, sw_fan: false };
  const { view, commands } = mount({ tick: armedTick({ telemetry: warnings }) });
  try {
    const toggle = autoToggle(view);
    assert.equal(toggle.disabled, true);
    view.setManualOverride(true);
    assert.equal(toggle.disabled, false);

    view.update(modelFor(armedTick({ telemetry: { ...warnings, aht_ok: false } })));
    assert.equal(toggle.disabled, true);
    assert.match(toggle.getAttribute('title'), /温度/);

    view.update(modelFor(armedTick({ telemetry: warnings })));
    click(toggle);
    await flush();
    assert.equal(commands.calls[0].name, 'set_host_auto');
    assert.equal(commands.calls[0].args.active, true);
  } finally {
    view.destroy();
  }
});

test('a stop whose calibration save failed shows the notice and still reflects auto off', async () => {
  // R-A8: the engine stops first, so the reply reports `active:false` plus `persist_error`.
  // The page must not call that a successful switch, and must not keep showing "auto on".
  const backend = makeCommands((args, n) => {
    const active = args.active === true;
    return {
      ok: true,
      value: autoReply({
        active,
        phase: active ? 'running' : 'off',
        reason: active ? null : 'operator_stop',
        heartbeat_suspended: !active,
        ...(n > 1 ? { persist_error: '标定保存失败：拒绝访问（os error 5）' } : {}),
      }),
    };
  });
  const { view } = mount({ commands: backend });
  try {
    click(autoToggle(view));
    await flush();
    assert.match(modeText(view), /^本机自动/);

    click(autoToggle(view));
    await flush();
    assert.equal(backend.calls.length, 2);
    assert.deepEqual(Object.keys(backend.calls[1].args), ['active']);
    assert.match(modeText(view), /^手动 · 自动已停止/);
    assert.equal(modeTag(view).textContent, '手动');
    assert.equal(autoToggle(view).textContent, '启用本机自动');
    const result = view.el.querySelector('.auto-result');
    assert.match(result.textContent, /标定没有保存成功/);
    assert.match(result.textContent, /拒绝访问/);
    assert.doesNotMatch(result.textContent, /已关闭本机自动/, 'a failed save claimed success');
    assert.notEqual(result.dataset.tone, 'ok');
  } finally {
    view.destroy();
  }
});

test('a valid=false reply shows its notice and never claims enabled', async () => {
  const notice = 'auto-params.json 无法使用（JSON：bad）；已整体退回出厂标定，未部分应用。';
  const { view, commands } = mount({
    commands: togglingBackend({ invalid: true, notice }),
  });
  try {
    click(autoToggle(view));
    await flush();
    assert.equal(commands.calls.length, 1);
    assert.equal(modeText(view), '状态未确认（valid=false）');
    assert.equal(modeTag(view).textContent, '未确认');
    assert.equal(modeTag(view).dataset.tone, 'warn');
    assert.equal(chip(view).hidden, true, 'no enabled chip is claimed');
    assert.equal(view.el.querySelector('.auto-notice').hidden, false);
    assert.match(view.el.querySelector('.auto-notice').textContent, /valid=false/);
    assert.match(view.el.querySelector('.auto-notice').textContent, /无法使用/);
    assert.match(view.el.querySelector('.auto-result').textContent, /不按“已启用”显示/);
    assert.equal(view.el.querySelector('.auto-result').dataset.tone, 'warn');
    assert.doesNotMatch(view.el.querySelector('.auto-result').textContent, /^已启用本机自动/);
    // The backend may be running, so the only safe action remains available.
    assert.equal(autoToggle(view).disabled, false);
    assert.equal(autoToggle(view).textContent, '关闭本机自动（回到手动）');
  } finally {
    view.destroy();
  }
});

test('a reply that does not accept the enable does not claim enabled either', async () => {
  const commands = makeCommands(() => ({
    ok: true,
    value: autoReply({ active: false, phase: 'off', reason: 'stale' }),
  }));
  const { view } = mount({ commands });
  try {
    click(autoToggle(view));
    await flush();
    assert.match(modeText(view), /^手动/);
    assert.equal(chip(view).hidden, true);
    assert.match(view.el.querySelector('.auto-result').textContent, /启用未被接受/);
    assert.match(view.el.querySelector('.auto-result').textContent, /phase=off · reason stale/);
    assert.equal(autoToggle(view).textContent, '启用本机自动');
  } finally {
    view.destroy();
  }
});

test("the engine's stop sentence is shown verbatim and flips the mode to manual", async () => {
  const { view } = mount();
  try {
    click(autoToggle(view));
    await flush();
    assert.match(modeText(view), /^本机自动/);

    const sentence =
      'host auto 已停止（stale）：最新 24 B 帧龄超过 250 ms。本机已停止自动控制并写出一帧 20/20/10 + 0x07，随后不再续租；板侧 2 s 租约会把输出留在同一兜底档。';
    const aborted = armedTick({
      link: { error: sentence },
      heartbeat: { expected_ms: 500, sent: 3, age_ms: null, running: false, reason: 'auto_aborted' },
      telemetry: { age_ms: 900 },
    });
    view.update(modelFor(aborted));

    assert.match(modeText(view), /^手动/);
    assert.equal(modeTag(view).dataset.tone, 'unknown');
    assert.equal(view.el.querySelector('.auto-abort').hidden, false);
    assert.equal(view.el.querySelector('.auto-abort').dataset.tone, 'danger');
    assert.equal(view.el.querySelector('.auto-abort-text').textContent, sentence);
    assert.equal(autoValue(view, 'phase'), 'aborted');
    assert.equal(autoValue(view, 'reason'), 'stale');
    assert.equal(autoValue(view, '续租'), '已暂停（停止后不再续租）');

    // A normal operator stop is not an alarm: no red block, no enabled claim.
    const operatorStop =
      'host auto 已停止（operator_stop）：操作员停止了自动控制。本机已写出一帧 20/20/10 + 0x07 并暂停心跳；板侧租约随后保持在兜底档。手动 apply 可立即改写。';
    const stopped = armedTick({
      link: { error: operatorStop },
      heartbeat: { expected_ms: 500, sent: 4, age_ms: null, running: false, reason: 'auto_aborted' },
    });
    view.update(modelFor(stopped));
    assert.equal(view.el.querySelector('.auto-abort').hidden, true, 'an ordinary stop is not an abort');
    assert.match(modeText(view), /^手动/);
  } finally {
    view.destroy();
  }
});

test('manual apply is the explicit takeover and mirrors the stop immediately', async () => {
  const { view, commands } = mount();
  try {
    click(autoToggle(view));
    await flush();
    assert.match(modeText(view), /^本机自动/);

    click(findButton(view.el, '应用设定'));
    await flush();
    const apply = commands.calls.find((call) => call.name === 'apply');
    assert.ok(apply, 'the manual frame went out');
    assert.equal(modeText(view), '手动 · 自动已停止');
    assert.equal(chip(view).hidden, true);
    assert.equal(autoToggle(view).textContent, '启用本机自动');
  } finally {
    view.destroy();
  }
});

test('a tick cannot carry auto or calibration: those keys are ignored', () => {
  const tick = armedTick();
  tick.auto = { active: true, phase: 'running', pump_pct: 99, fan_pct: 99 };
  tick.calibration = {
    revision: 99,
    valid: true,
    notice: null,
    params: { ...DEFAULT_AUTO_PARAMS, fan_kp: 19 },
    sensors: { ...DEFAULT_SENSORS, t_in_offset_c: 4 },
  };
  const { view, calibration } = mount({ tick });
  try {
    assert.match(modeText(view), /^手动/);
    assert.equal(chip(view).hidden, true);
    assert.equal(autoValue(view, 'phase'), '—');
    assert.match(autoValue(view, '最近应答'), /尚未调用 set_host_auto/);
    assert.equal(autoToggle(view).textContent, '启用本机自动');
    assert.equal(calibration.get().params.fan_kp, 7.5, 'a tick key moved the store');
    assert.equal(calibration.get().sensors.t_in_offset_c, 0.5);
    // The frozen payload itself keeps its sixteen keys with `feedforward` last.
    assert.equal(TICK_KEYS.length, 16);
    assert.equal(TICK_KEYS[15], 'feedforward');
    assert.equal(TICK_KEYS.includes('auto'), false);
    assert.equal(TICK_KEYS.includes('calibration'), false);
  } finally {
    view.destroy();
  }
});

test('safety copy, arbitration and the ignored-feed note are always present', () => {
  const { view } = mount({ snapshot: calibrationSnapshot() });
  try {
    const safety = view.el.querySelector('.auto-safety');
    assert.ok(safety, 'the safety paragraph is mounted');
    assert.match(safety.textContent, /只在主机算占空比/);
    assert.match(safety.textContent, /1 s 失联/);
    assert.match(safety.textContent, /2 s 租约兜底/);
    assert.match(safety.textContent, /20\/20\/10 \+ 0x07/);
    assert.match(safety.textContent, /不能覆盖/);
    assert.match(safety.textContent, /bench 只读/);

    const arbitration = view.el.querySelector('.auto-arbitration');
    assert.match(arbitration.textContent, /手动「应用设定」被自动环取代/);
    assert.match(arbitration.textContent, /关闭自动只回到手动/);
    assert.match(arbitration.textContent, /不改变板子的兜底档/);

    assert.match(view.el.querySelector('.auto-feed').textContent, /每个周期按 CPU 功率叠加前馈/);
    assert.match(view.el.querySelector('.auto-snapshot').textContent, /tick 没有 auto 键/);
    assert.equal(safety.dataset.explain, 'true', 'safety prose follows the user display preference');
    assert.equal(arbitration.dataset.explain, 'true');

    // A fresh page is manual and quiet: no red, no notice, no abort block.
    assert.equal(modeTag(view).dataset.tone, 'unknown');
    assert.equal(view.el.querySelector('.auto-notice').hidden, true);
    assert.equal(view.el.querySelector('.auto-abort').hidden, true);
    assert.match(view.el.querySelector('.auto-cal').textContent, /接近目标 8.0 °C/);
    assert.match(view.el.querySelector('.auto-cal').textContent, /风扇 Kp 5.0 \/ Ki 0.50/);
    assert.match(view.el.querySelector('.auto-cal').textContent, /revision 0 · 有效/);
  } finally {
    view.destroy();
  }
});

test('the toggle is a labelled button with describedby, a status mode and a dl readback', () => {
  const { view } = mount();
  try {
    const toggle = autoToggle(view);
    assert.equal(toggle.tagName, 'BUTTON');
    assert.equal(toggle.getAttribute('type'), 'button');
    assert.equal(toggle.disabled, false);
    assert.match(toggle.getAttribute('aria-describedby'), /control-auto-safety/);
    assert.match(toggle.getAttribute('aria-describedby'), /control-auto-feed/);
    toggle.focus();
    assert.equal(env.doc.activeElement, toggle, 'the action is focusable');

    const mode = view.el.querySelector('.auto-mode');
    assert.equal(mode.getAttribute('role'), 'status');
    assert.equal(mode.getAttribute('aria-live'), 'polite');
    assert.equal(view.el.querySelector('.auto-readback').tagName, 'DL');
    assert.equal(view.el.querySelectorAll('.auto-row').length, 8);
    assert.equal(view.el.querySelector('.auto-result').getAttribute('role'), 'status');
    assert.equal(view.el.querySelector('.auto-notice').getAttribute('role'), 'alert');
    assert.equal(view.el.querySelector('.auto-abort').getAttribute('role'), 'alert');
  } finally {
    view.destroy();
  }
});

test('host auto i18n keys exist in both catalogues with full parity', () => {
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.deepEqual(Object.keys(zh), Object.keys(en), 'zh-CN and en-US keep key parity');
  assert.equal(getLocale(), 'zh-CN');
  const keys = [
    'view.control.auto.title',
    'view.control.auto.sub',
    'view.control.auto.body',
    'view.control.auto.safety',
    'view.control.auto.arbitration',
    'view.control.auto.feed',
    'view.control.auto.snapshotOnly',
    'view.control.auto.mode.manual',
    'view.control.auto.mode.manualStopped',
    'view.control.auto.mode.auto',
    'view.control.auto.mode.unconfirmed',
    'view.control.auto.badge.manual',
    'view.control.auto.badge.auto',
    'view.control.auto.badge.unconfirmed',
    'view.control.auto.chip',
    'view.control.auto.enable',
    'view.control.auto.disable',
    'view.control.auto.phase',
    'view.control.auto.reason',
    'view.control.auto.targets',
    'view.control.auto.applied',
    'view.control.auto.integrals',
    'view.control.auto.frame',
    'view.control.auto.lease',
    'view.control.auto.reply',
    'view.control.auto.targetsValue',
    'view.control.auto.appliedValue',
    'view.control.auto.integralsValue',
    'view.control.auto.lease.running',
    'view.control.auto.lease.suspended',
    'view.control.auto.reply.none',
    'view.control.auto.reply.count',
    'view.control.auto.readback.title',
    'view.control.auto.readback.targets',
    'view.control.auto.readback.gains',
    'view.control.auto.readback.sensors',
    'view.control.auto.readback.revision',
    'view.control.auto.readback.valid',
    'view.control.auto.readback.invalid',
    'view.control.auto.readback.missing',
    'view.control.auto.readback.edit',
    'view.control.auto.notice',
    'view.control.auto.invalid',
    'view.control.auto.invalidNoNotice',
    'view.control.auto.abortLabel',
    'view.control.auto.enabled',
    'view.control.auto.enabledInvalid',
    'view.control.auto.disabled',
    'view.control.auto.disabled.noFrame',
    'view.control.auto.notRunning',
    'view.control.auto.stillRunning',
    'view.control.auto.reasonSuffix',
    'view.control.auto.invalidReply',
    'view.control.auto.persistFailed',
    'view.control.apply.inaCaveat',
    'view.control.auto.gate.calibration',
    'view.control.auto.gate.noTelemetry',
    'view.control.auto.gate.stale',
    'view.control.auto.gate.sensor',
    'view.control.auto.gate.latched',
    'view.control.auto.gate.switches',
    'view.control.auto.gate.owner',
    'heartbeat.reason.auto_aborted',
    'chip.hb.paused.auto_aborted',
  ];
  for (const key of keys) {
    assert.ok(hasKey(key, 'zh-CN'), `zh-CN missing ${key}`);
    assert.ok(hasKey(key, 'en-US'), `en-US missing ${key}`);
  }
  assert.equal(t('view.control.auto.enable'), '启用本机自动');
  assert.equal(t('view.control.auto.disable'), '关闭本机自动（回到手动）');
});

test('the auto panel uses conditional alarm styling, never red for a normal state', () => {
  const css = readFileSync(
    new URL('../../../crates/bypass-gui/frontend/styles.css', import.meta.url),
    'utf8',
  );
  assert.match(css, /\.auto-mode\[data-tone="ok"\]/);
  assert.match(css, /\.auto-mode\[data-tone="warn"\]/);
  assert.match(css, /\.auto-mode\[data-tone="danger"\]/);
  assert.match(css, /\.auto-abort\s*\{[^}]*rgba\(240, 114, 106/);
  assert.match(css, /\.auto-notice\s*\{[^}]*rgba\(227, 176, 95/);
  assert.match(css, /\.auto-abort\[data-tone="warn"\]/);
});
