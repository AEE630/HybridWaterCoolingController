/**
 * M4-S1 control sliders against the real control view.
 *
 * The rules pinned here: a drag/typing only changes this page, the explicit
 * Apply is the single writer, a closed authority/link gate disables the
 * controls with the established wording, values clamp 0..100, the keyboard
 * steps the slider, and the readout keeps a fixed tabular slot.
 */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, test } from 'node:test';

import { makeTick } from '../fixture.js';
import { click, findButton, flush, installDom } from './dom-stub.mjs';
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

function snapshot(options = {}) {
  return makeTick({ authority: { ...ARMED }, ...options });
}

function modelFor(tick) {
  return buildRunModel(tick, {
    meta: { receivedTicks: 1 },
    history: [tick],
    engineMode: { engine: 'mock', mock: true, tick_period_ms: 50, emit_errors: 0 },
  });
}

function recordingCommands(handler = () => ({ ok: true, value: 'ok' })) {
  const calls = [];
  return {
    calls,
    async invoke(name, args) {
      calls.push({ name, args });
      return handler(name, args, calls.length);
    },
  };
}

function mount(options = {}) {
  const commands = options.commands || recordingCommands();
  const view = createControlView({ commands });
  view.update(modelFor(options.tick || snapshot()));
  return { view, commands };
}

function sliderOf(view, channel) {
  return view.el.querySelector(`#control-duty-${channel}-slider`);
}

function numberOf(view, channel) {
  return view.el.querySelector(`#control-duty-${channel}`);
}

function rowOf(view, channel) {
  return sliderOf(view, channel).parentNode;
}

function dragTo(slider, value) {
  slider.dispatchEvent({ type: 'pointerdown', button: 0 });
  slider.value = String(value);
  slider.dispatchEvent({ type: 'input' });
}

function commitDrag(slider, value) {
  dragTo(slider, value);
  slider.dispatchEvent({ type: 'change' });
  slider.dispatchEvent({ type: 'pointerup', button: 0 });
}

test('the three duty controls are labelled ranges with a fixed numeric readout', () => {
  const { view } = mount();
  try {
    const rows = view.el.querySelectorAll('.control-duty');
    assert.equal(rows.length, 3, 'one row per channel');
    const expected = [
      ['a', '泵 A', '30'],
      ['b', '泵 B', '30'],
      ['fan', '风扇', '20'],
    ];
    for (const [channel, label, value] of expected) {
      const slider = sliderOf(view, channel);
      assert.ok(slider, `${channel}: range is mounted`);
      assert.equal(slider.getAttribute('type'), 'range');
      assert.equal(slider.getAttribute('min'), '0');
      assert.equal(slider.getAttribute('max'), '100');
      assert.equal(slider.getAttribute('step'), '1');
      assert.equal(slider.getAttribute('aria-labelledby'), `control-duty-${channel}-label`);
      assert.equal(slider.getAttribute('aria-valuetext'), `${label} ${value}%`);
      assert.equal(view.el.querySelector(`#control-duty-${channel}-label`).textContent, label);
      assert.equal(numberOf(view, channel).getAttribute('type'), 'number');
      assert.equal(numberOf(view, channel).value, value);
      assert.equal(rowOf(view, channel).querySelector('.control-duty-unit').textContent, '%');
      assert.equal(rowOf(view, channel).querySelector('.control-duty-dirty').hidden, true);
    }
    assert.ok(view.el.querySelector('#control-duty-help'), 'the keyboard/send hint is mounted');
  } finally {
    view.destroy();
  }
});

test('dragging and releasing a slider never invokes a command', async () => {
  const { view, commands } = mount();
  try {
    const slider = sliderOf(view, 'a');
    dragTo(slider, 31);
    dragTo(slider, 45);
    dragTo(slider, 73);
    slider.dispatchEvent({ type: 'change' });
    slider.dispatchEvent({ type: 'pointerup', button: 0 });
    env.clock.advance(2000);
    await flush();

    assert.equal(commands.calls.length, 0, 'a drag is not a write');
    assert.equal(numberOf(view, 'a').value, '73', 'the readout follows the drag');
    assert.equal(slider.getAttribute('aria-valuetext'), '泵 A 73%');
    assert.equal(rowOf(view, 'a').querySelector('.control-duty-dirty').hidden, false, '未下发 shows');
    assert.equal(rowOf(view, 'b').querySelector('.control-duty-dirty').hidden, true, 'other rows stay clean');

    dragTo(slider, 30);
    assert.equal(rowOf(view, 'a').querySelector('.control-duty-dirty').hidden, true, 'back at the sent value, nothing is pending');
    assert.equal(commands.calls.length, 0);
  } finally {
    view.destroy();
  }
});

test('typing in the readout neither sends nor resizes the slot', async () => {
  const { view, commands } = mount();
  try {
    const number = numberOf(view, 'b');
    number.value = '47';
    number.dispatchEvent({ type: 'input' });
    await flush();

    assert.equal(commands.calls.length, 0);
    assert.equal(sliderOf(view, 'b').value, '47');
    assert.equal(sliderOf(view, 'b').getAttribute('aria-valuetext'), '泵 B 47%');
    assert.equal(rowOf(view, 'b').querySelector('.control-duty-dirty').hidden, false);
  } finally {
    view.destroy();
  }
});

test('the explicit Apply sends exactly one frame with the final slider values', async () => {
  const { view, commands } = mount();
  try {
    commitDrag(sliderOf(view, 'a'), 73);
    commitDrag(sliderOf(view, 'b'), 41);
    commitDrag(sliderOf(view, 'fan'), 88);
    await flush();
    assert.equal(commands.calls.length, 0, 'nothing was sent during the drags');

    const apply = findButton(view.el, '应用设定');
    assert.ok(apply, 'Apply is mounted');
    assert.equal(apply.disabled, false);
    click(apply);
    await flush();

    assert.equal(commands.calls.length, 1, 'one operator action, one apply');
    const [{ name, args }] = commands.calls;
    assert.equal(name, 'apply');
    assert.deepEqual(
      { pump_a: args.cmd.pump_a, pump_b: args.cmd.pump_b, fan: args.cmd.fan },
      { pump_a: 73, pump_b: 41, fan: 88 },
    );
    assert.equal(args.cmd.switches, 7);
    assert.equal(args.cmd.self_test, false);
    assert.ok(Number.isInteger(args.cmd.seq), 'the frame carries a seq');

    for (const channel of ['a', 'b', 'fan']) {
      assert.equal(rowOf(view, channel).querySelector('.control-duty-dirty').hidden, true, `${channel}: sent`);
    }
    assert.equal(rowOf(view, 'fan').querySelector('.control-duty-high').hidden, false, '>80% is flagged');
    await flush();
    assert.equal(commands.calls.length, 1, 'no debounce timer sends a second frame');
  } finally {
    view.destroy();
  }
});

test('arm and connection gating disables the sliders with the established wording', () => {
  const disconnected = mount({
    tick: makeTick({ authority: { ...ARMED }, link: { open: false } }),
  });
  try {
    for (const channel of ['a', 'b', 'fan']) {
      assert.equal(sliderOf(disconnected.view, channel).disabled, true);
      assert.equal(numberOf(disconnected.view, channel).disabled, true);
      assert.equal(
        sliderOf(disconnected.view, channel).getAttribute('title'),
        '未连接：先手动连接端口。',
      );
    }
    assert.equal(findButton(disconnected.view.el, '应用设定').disabled, true);
    const reasons = disconnected.view.el.querySelectorAll('.control-reason').map((node) => node.textContent);
    assert.ok(reasons.includes('未连接：先手动连接端口。'), 'the reason line keeps the wording');
  } finally {
    disconnected.view.destroy();
  }

  const unarmed = mount({ tick: makeTick() });
  try {
    for (const channel of ['a', 'b', 'fan']) {
      assert.equal(sliderOf(unarmed.view, channel).disabled, true);
      assert.equal(sliderOf(unarmed.view, channel).getAttribute('title'), '无权限：authority.armed=false；先接管。');
    }
    unarmed.view.update(modelFor(snapshot()));
    for (const channel of ['a', 'b', 'fan']) {
      assert.equal(sliderOf(unarmed.view, channel).disabled, false, `${channel}: armed re-enables`);
      assert.equal(sliderOf(unarmed.view, channel).getAttribute('title'), null);
    }
    assert.equal(findButton(unarmed.view.el, '应用设定').disabled, false);
  } finally {
    unarmed.view.destroy();
  }
});

test('a disabled slider ignores the keyboard and sends nothing', async () => {
  const commands = recordingCommands();
  const { view } = mount({ tick: makeTick(), commands });
  try {
    const slider = sliderOf(view, 'a');
    assert.equal(slider.disabled, true);
    slider.value = '30';
    slider.dispatchEvent({ type: 'keydown', key: 'ArrowUp' });
    await flush();
    assert.equal(slider.value, '30', 'a closed gate freezes the value');
    assert.equal(commands.calls.length, 0);
  } finally {
    view.destroy();
  }
});

test('the sliders clamp at both ends, including typed values', async () => {
  const { view, commands } = mount();
  try {
    const slider = sliderOf(view, 'fan');
    slider.value = '100';
    slider.dispatchEvent({ type: 'input' });
    assert.equal(slider.dispatchEvent({ type: 'keydown', key: 'ArrowRight' }), false, 'the key is handled');
    assert.equal(slider.value, '100', '100 is the ceiling');
    slider.dispatchEvent({ type: 'keydown', key: 'End' });
    assert.equal(slider.value, '100');
    assert.equal(slider.getAttribute('aria-valuetext'), '风扇 100%');

    slider.value = '0';
    slider.dispatchEvent({ type: 'input' });
    slider.dispatchEvent({ type: 'keydown', key: 'ArrowLeft' });
    assert.equal(slider.value, '0', '0 is the floor');
    slider.dispatchEvent({ type: 'keydown', key: 'Home' });
    assert.equal(slider.value, '0');

    const number = numberOf(view, 'fan');
    number.value = '140';
    number.dispatchEvent({ type: 'change' });
    assert.equal(number.value, '100', 'a typed 140 is clamped down');
    assert.equal(slider.value, '100');
    number.value = '-5';
    number.dispatchEvent({ type: 'change' });
    assert.equal(number.value, '0', 'a typed -5 is clamped up');
    assert.equal(slider.value, '0');

    click(findButton(view.el, '应用设定'));
    await flush();
    assert.equal(commands.calls.length, 1);
    assert.deepEqual(
      {
        pump_a: commands.calls[0].args.cmd.pump_a,
        pump_b: commands.calls[0].args.cmd.pump_b,
        fan: commands.calls[0].args.cmd.fan,
      },
      { pump_a: 30, pump_b: 30, fan: 0 },
    );
  } finally {
    view.destroy();
  }
});

test('keyboard arrows step ±1, page keys ±10, Home/End jump to the limits', () => {
  const { view } = mount();
  try {
    const slider = sliderOf(view, 'a');
    slider.value = '30';
    slider.dispatchEvent({ type: 'keydown', key: 'ArrowUp' });
    assert.equal(slider.value, '31');
    assert.equal(slider.getAttribute('aria-valuetext'), '泵 A 31%');
    slider.dispatchEvent({ type: 'keydown', key: 'PageUp' });
    assert.equal(slider.value, '41');
    slider.dispatchEvent({ type: 'keydown', key: 'ArrowDown' });
    assert.equal(slider.value, '40');
    slider.dispatchEvent({ type: 'keydown', key: 'PageDown' });
    assert.equal(slider.value, '30');
    slider.dispatchEvent({ type: 'keydown', key: 'Home' });
    assert.equal(slider.value, '0');
    assert.equal(numberOf(view, 'a').value, '0', 'the readout follows the keyboard');
    slider.dispatchEvent({ type: 'keydown', key: 'End' });
    assert.equal(slider.value, '100');
    assert.equal(numberOf(view, 'a').value, '100');
    assert.equal(rowOf(view, 'a').querySelector('.control-duty-high').hidden, false);
  } finally {
    view.destroy();
  }
});

test('an unclamped typed duty is refused, never silently folded', async () => {
  const { view, commands } = mount();
  try {
    numberOf(view, 'a').value = '140';
    click(findButton(view.el, '应用设定'));
    await flush();
    assert.equal(commands.calls.length, 0, 'the out-of-range value is not written');
    assert.match(view.el.textContent, /占空比必须是 0–100 的整数；没有替你折成 0，本次未调用 apply。/);
  } finally {
    view.destroy();
  }
});

test('the high-duty note starts above 80% and never blocks the apply', async () => {
  const { view, commands } = mount();
  try {
    const slider = sliderOf(view, 'b');
    slider.value = '80';
    slider.dispatchEvent({ type: 'input' });
    assert.equal(rowOf(view, 'b').querySelector('.control-duty-high').hidden, true, '80 is not high');
    slider.value = '81';
    slider.dispatchEvent({ type: 'input' });
    assert.equal(rowOf(view, 'b').querySelector('.control-duty-high').hidden, false, '81 is high');
    assert.equal(rowOf(view, 'b').querySelector('.control-duty-high').textContent, '高占空比');

    click(findButton(view.el, '应用设定'));
    await flush();
    assert.equal(commands.calls.length, 1);
    assert.equal(commands.calls[0].args.cmd.pump_b, 81);
  } finally {
    view.destroy();
  }
});

test('the readout keeps a fixed tabular slot, so dragging cannot move the row', () => {
  const css = readFileSync(new URL('../../../crates/bypass-gui/frontend/styles.css', import.meta.url), 'utf8');
  const slot = css.match(/\.control-duty-value\s*\{[^}]*\}/);
  assert.ok(slot, '.control-duty-value rule is present');
  assert.match(slot[0], /width:\s*\d+px/, 'the slot has an explicit width');
  assert.match(slot[0], /text-align:\s*right/);
  assert.match(slot[0], /font-variant-numeric:\s*tabular-nums/);
  const range = css.match(/\.control-range\s*\{[^}]*\}/);
  assert.ok(range, '.control-range rule is present');
  assert.match(range[0], /touch-action:\s*pan-y/, 'touch drags the slider without eating vertical scroll');
  assert.match(range[0], /appearance:\s*none/, 'the range is styled, not left at the platform default');
});

test('a switch row shows command intent beside the board echo; a board ON is never rendered as OFF', async () => {
  const { view, commands } = mount();
  try {
    const fan = view.el.querySelector('#control-sw-fan');
    const echo = view.el.querySelector('#control-sw-fan-echo');
    assert.ok(echo, 'the fan row carries a board-echo slot');
    assert.equal(echo.textContent, '命令：开 / 板端：开');
    assert.equal(fan.getAttribute('aria-describedby'), 'control-sw-fan-echo');
    assert.equal(view.el.querySelector('#control-switches-label').textContent, '开关位（命令意图）');

    // The checkbox is local intent: unchecking it must not claim the board is off.
    fan.checked = false;
    fan.dispatchEvent({ type: 'change' });
    assert.equal(echo.textContent, '命令：关 / 板端：开');
    assert.equal(echo.dataset.echo, 'on', 'the board bit stays ON');
    assert.equal(fan.checked, false, 'intent stays local');
    assert.equal(commands.calls.length, 0, 'changing intent sends nothing');
    assert.equal(view.el.querySelector('#control-sw-a-echo').textContent, '命令：开 / 板端：开');
  } finally {
    view.destroy();
  }
});

test('the first editable draft adopts the last confirmed off target and explains its echo', () => {
  const { view } = mount({
    tick: snapshot({
      command: { pump_a: 0, pump_b: 0, fan: 0, switches: 0, seq: 4, self_test: false },
      telemetry: { sw_pump_a: false, sw_pump_b: false, sw_fan: false },
    }),
  });
  try {
    assert.equal(view.el.querySelector('#control-sw-fan-echo').textContent, '命令：关 / 板端：关');
    assert.equal(view.el.querySelector('#control-sw-a-echo').dataset.echo, 'off');
    assert.equal(view.el.querySelector('.control-switch-board').textContent, '板端回显 switches 0x00');
    const note = view.el.querySelector('.control-switch-note');
    assert.equal(note.hidden, false);
    assert.match(note.textContent, /switches=0x00/);
    assert.match(note.textContent, /不会自动/);
    for (const id of ['a', 'b', 'fan']) {
      assert.equal(view.el.querySelector(`#control-sw-${id}`).checked, false, `${id}: the draft starts at the confirmed target`);
    }
  } finally {
    view.destroy();
  }
});

test('legacy immediate application waits 200ms and sends a complete target after combined edits', async () => {
  const { view, commands } = mount();
  try {
    view.updateDisplayPrefs({ immediateApply: true });
    env.clock.advance(500);
    assert.equal(commands.calls.length, 0);
    dragTo(sliderOf(view, 'a'), 44);
    env.clock.advance(150);
    const fan = view.el.querySelector('#control-sw-fan');
    fan.checked = false;
    fan.dispatchEvent({ type: 'change' });
    env.clock.advance(199);
    assert.equal(commands.calls.length, 0);
    env.clock.advance(1);
    await flush();
    assert.equal(commands.calls.length, 1);
    assert.equal(commands.calls[0].name, 'apply');
    assert.deepEqual(commands.calls[0].args.cmd, {
      pump_a: 44, pump_b: 30, fan: 20, switches: 3,
      seq: commands.calls[0].args.cmd.seq, self_test: false,
    });
  } finally { view.destroy(); }
});

test('legacy slow writes retain the newest group and all-stop clears it before the reply', async () => {
  let finish;
  const commands = recordingCommands(() => new Promise((resolve) => { finish = resolve; }));
  const { view } = mount({ commands });
  try {
    view.updateDisplayPrefs({ immediateApply: true });
    dragTo(sliderOf(view, 'a'), 41);
    env.clock.advance(200);
    assert.equal(commands.calls.length, 1);
    assert.equal(sliderOf(view, 'a').disabled, false);
    dragTo(sliderOf(view, 'a'), 66);
    env.clock.advance(200);
    assert.equal(commands.calls.length, 1);
    view.beginStopHold('test');
    env.clock.advance(800);
    assert.equal(commands.calls.length, 2);
    assert.deepEqual(commands.calls[1].args.cmd, {
      pump_a: 0, pump_b: 0, fan: 0, switches: 0,
      seq: commands.calls[1].args.cmd.seq, self_test: false,
    });
    finish({ ok: true, value: 'ok' });
    await flush();
    env.clock.advance(500);
    assert.equal(commands.calls.length, 2);
  } finally { view.destroy(); }
});

test('missing telemetry and a stale link never turn a switch echo into OFF', () => {
  const noTelemetry = mount({ tick: makeTick({ authority: { ...ARMED }, telemetry: null }) });
  try {
    assert.equal(noTelemetry.view.el.querySelector('#control-sw-fan-echo').textContent, '命令：开 / 板端：—');
    assert.equal(noTelemetry.view.el.querySelector('#control-sw-fan-echo').dataset.echo, 'unknown');
    assert.match(noTelemetry.view.el.querySelector('.control-switch-note').textContent, /无遥测帧/);
  } finally {
    noTelemetry.view.destroy();
  }

  const stale = mount({ tick: snapshot({ link: { stale: true } }) });
  try {
    assert.equal(
      stale.view.el.querySelector('#control-sw-fan-echo').textContent,
      '命令：开 / 板端：开 · 过期',
    );
    assert.match(stale.view.el.querySelector('#control-sw-fan-echo').getAttribute('title'), /链路已过期/);
  } finally {
    stale.view.destroy();
  }
});

for (const ok of [true, false]) {
  test(`legacy immediate apply requires a fresh edit after a slow latch clear ${ok ? 'succeeds' : 'fails'}`, async () => {
    let finishClear;
    const commands = recordingCommands((name) => {
      if (name === 'clear_latch') return new Promise((resolve) => { finishClear = resolve; });
      return { ok: true, value: 'written' };
    });
    const { view } = mount({ commands, tick: snapshot({ telemetry: { oc_latched: true } }) });
    try {
      view.updateDisplayPrefs({ immediateApply: true });
      const slider = sliderOf(view, 'a');
      const pumpSwitch = view.el.querySelector('#control-sw-a');
      dragTo(slider, 64);
      env.clock.advance(180);
      click(findButton(view.el, '清除锁存（0/0/0 + 0x00）'));
      env.clock.advance(20);
      assert.deepEqual(commands.calls.map(({ name }) => name), ['clear_latch']);
      assert.equal(slider.disabled, true);
      assert.equal(numberOf(view, 'a').disabled, true);
      assert.equal(pumpSwitch.disabled, true);

      // Let the reply arrive on either side of the attempted edit's 200 ms deadline.
      slider.dispatchEvent({ type: 'keydown', key: 'ArrowUp' });
      env.clock.advance(ok ? 200 : 50);
      finishClear(ok ? { ok: true, value: 'written' } : { ok: false, error: 'refused' });
      await flush();
      env.clock.advance(500);
      assert.deepEqual(commands.calls.map(({ name }) => name), ['clear_latch'], 'no replay after the reply');
      assert.equal(numberOf(view, 'a').value, ok ? '0' : '64');
      assert.equal(pumpSwitch.checked, !ok);
      assert.equal(pumpSwitch.disabled, false);

      dragTo(slider, 37);
      env.clock.advance(199);
      assert.equal(commands.calls.length, 1);
      env.clock.advance(1);
      await flush();
      assert.deepEqual(commands.calls.map(({ name }) => name), ['clear_latch', 'apply']);
      assert.equal(commands.calls[1].args.cmd.pump_a, 37);
      assert.equal(commands.calls[1].args.cmd.switches, ok ? 0 : 7);
    } finally { view.destroy(); }
  });
}

test('clear-latch leaves the switches off and never re-enables them from the board echo', async () => {
  const commands = recordingCommands((name) => ({
    ok: true,
    value: name === 'clear_latch' ? 'written' : 'ok',
  }));
  const { view } = mount({ commands, tick: snapshot({ telemetry: { oc_latched: true } }) });
  try {
    const clear = findButton(view.el, '清除锁存（0/0/0 + 0x00）');
    assert.equal(clear.disabled, false, 'a reported latch enables the clear');
    click(clear);
    await flush();

    assert.equal(commands.calls.length, 1, 'one clear, one frame');
    assert.equal(commands.calls[0].name, 'clear_latch');
    assert.equal(commands.calls[0].args.cmd.switches, 0, 'the clear frame is 0x00');
    for (const id of ['a', 'b', 'fan']) {
      assert.equal(view.el.querySelector(`#control-sw-${id}`).checked, false, `${id}: command intent is off`);
    }
    assert.equal(
      view.el.querySelector('#control-sw-fan-echo').textContent,
      '命令：关 / 板端：开',
      'the echo still reports what the board last said; it is not copied into intent',
    );

    // A later tick that reports the board ON must not re-tick any box.
    view.update(
      modelFor(
        snapshot({
          command: { pump_a: 0, pump_b: 0, fan: 0, switches: 0, seq: 5, self_test: false },
          telemetry: { oc_latched: false, sw_pump_a: true, sw_pump_b: true, sw_fan: true },
        }),
      ),
    );
    for (const id of ['a', 'b', 'fan']) {
      assert.equal(view.el.querySelector(`#control-sw-${id}`).checked, false, `${id}: no auto re-enable`);
    }
    assert.equal(commands.calls.length, 1, 'no hidden second write');
  } finally {
    view.destroy();
  }
});

test('port enumeration never automatically clears the latch or replays a pre-trip edit', async () => {
  for (const [latch, duty, alreadyLatched = false] of [
    [false, 0], [true, 0], [true, 40], [false, 40], [true, 40, true],
  ]) {
    let finish;
    const commands = recordingCommands((name) => name === 'list_ports'
      ? new Promise((resolve) => { finish = resolve; })
      : { ok: true, value: 'written' });
    const { view } = mount({ commands });
    try {
      view.updateBoard({ generation: 'legacy', legacy_ready: true, legacy_confirmed: true });
      view.update(modelFor(snapshot({ telemetry: { oc_latched: alreadyLatched } })));
      view.updateDisplayPrefs({ immediateApply: true });
      const refresh = findButton(view.el, '枚举端口');
      assert.equal(refresh.disabled, false);
      click(refresh);
      for (const id of ['a', 'b', 'fan']) {
        const slider = sliderOf(view, id);
        assert.equal(slider.disabled, false);
        dragTo(slider, duty);
        const sw = view.el.querySelector('#control-sw-' + id);
        sw.checked = false;
        sw.dispatchEvent({ type: 'change' });
      }
      env.clock.advance(200);
      await flush();
      view.update(modelFor(snapshot({ telemetry: { oc_latched: latch } })));
      assert.deepEqual(commands.calls.map((call) => call.name), ['list_ports']);
      finish({ ok: true, value: [] });
      await flush();
      const writes = commands.calls.filter((call) => call.name === 'apply');
      assert.deepEqual(writes.map((call) => call.args.cmd.pump_a), !latch && duty ? [40] : []);
    } finally { view.destroy(); }
  }
});
