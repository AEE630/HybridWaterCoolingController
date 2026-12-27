import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, test } from 'node:test';

import { makeTick } from '../fixture.js';
import {
  click,
  findButton,
  flush,
  installDom,
  keydown,
  keyup,
  pointerDown,
  pointerUpOnDocument,
} from './dom-stub.mjs';
import { hasKey, t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createApp } from '../../../crates/bypass-gui/frontend/main.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { buildDrawerModel } from '../../../crates/bypass-gui/frontend/selectors/index.js';
import { createStore } from '../../../crates/bypass-gui/frontend/store.js';
import { createDrawer } from '../../../crates/bypass-gui/frontend/views/drawer.js';
import { createServiceView } from '../../../crates/bypass-gui/frontend/views/service.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';

const ARMED = Object.freeze({
  armed: true,
  released: false,
  intent: 'host_direct',
  last_change_age_ms: 120,
  effect_verdict: 'matching',
});

const COMMAND = Object.freeze({
  pump_a: 30,
  pump_b: 30,
  fan: 20,
  switches: 7,
  seq: 7,
  self_test: false,
});

const STATE = Object.freeze({
  owner: 'host',
  ocp: 0,
  arm: 1,
  pa: 30,
  pb: 30,
  fn_duty: 20,
  sw: 7,
  cur: 820,
  age_ms: 480,
  stale: false,
});

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

function tick(options = {}) {
  return makeTick({ command: { ...COMMAND }, authority: { ...ARMED }, ...options });
}

function modelFor(snapshot) {
  return buildRunModel(snapshot, {
    meta: { receivedTicks: 1 },
    history: [snapshot],
    engineMode: { engine: 'mock', mock: true, tick_period_ms: 50, emit_errors: 0 },
  });
}

function recordingCommands(handler = () => ({ ok: true, value: 'ok' })) {
  const calls = [];
  return {
    calls,
    async invoke(name, args) {
      const call = { name, args };
      calls.push(call);
      return handler(name, args, calls.length);
    },
  };
}

// The first ordinary apply never answers, so inFlight stays > 0 while the
// hold runs. The all-stop frame (pump_a = 0) answers immediately.
function pendingFirstApply() {
  const calls = [];
  let release = null;
  return {
    calls,
    release() {
      if (release) release({ ok: true, value: 'applied' });
      release = null;
    },
    async invoke(name, args) {
      calls.push({ name, args });
      if (name === 'apply' && args.cmd && args.cmd.pump_a === COMMAND.pump_a) {
        return new Promise((resolve) => {
          release = resolve;
        });
      }
      return { ok: true, value: 'ok' };
    },
  };
}

function mountShell(commands, snapshot = tick()) {
  const shell = createShell({
    onOpenDrawer() {},
    onNoticeClose() {},
    onExitService() {},
    commands,
  });
  shell.update(modelFor(snapshot));
  return { shell, snapshot };
}

function renderDrawer(snapshot) {
  const drawer = createDrawer({ onClose() {} });
  drawer.open(null);
  drawer.update(buildDrawerModel(snapshot, { history: [snapshot], meta: { receivedTicks: 1 } }));
  return drawer;
}

function stateSection(drawer) {
  return drawer.el
    .querySelectorAll('.drawer-section')
    .find((section) => {
      const title = section.querySelector('h3');
      return title ? title.textContent.startsWith('状态行') : false;
    });
}

function stateRows(section) {
  return section.querySelectorAll('.raw-table tbody tr').map((row) => ({
    key: row.querySelector('th').textContent,
    value: row.querySelector('td').textContent,
  }));
}

test('top-bar all-stop: a click sends nothing, a 800 ms hold sends one apply', async () => {
  const commands = recordingCommands();
  const { shell } = mountShell(commands);
  try {
    const stop = shell.el.querySelector('[data-action="stop"]');
    assert.ok(stop, 'top bar has a stop button');
    assert.equal(stop.getAttribute('aria-disabled'), null, 'the stop is no longer marked locked');
    assert.equal(stop.getAttribute('title'), t('action.stop.note'));
    assert.match(stop.textContent, /按住 800 ms 或按 F8/);

    click(stop);
    env.clock.advance(1000);
    await flush();
    assert.equal(commands.calls.length, 0, 'a single click must not send');

    pointerDown(stop);
    pointerUpOnDocument(env.doc);
    env.clock.advance(1000);
    await flush();
    assert.equal(commands.calls.length, 0, 'releasing before 800 ms cancels');

    pointerDown(stop);
    env.clock.advance(799);
    await flush();
    assert.equal(commands.calls.length, 0, 'nothing at 799 ms');
    env.clock.advance(1);
    await flush();
    assert.equal(commands.calls.length, 1, 'exactly one frame at 800 ms');
    const [{ name, args }] = commands.calls;
    assert.equal(name, 'apply');
    assert.deepEqual(
      {
        pump_a: args.cmd.pump_a,
        pump_b: args.cmd.pump_b,
        fan: args.cmd.fan,
        switches: args.cmd.switches,
      },
      { pump_a: 0, pump_b: 0, fan: 0, switches: 0 },
    );
    assert.ok(Number.isInteger(args.cmd.seq), 'the all-stop carries a seq');

    env.clock.advance(2000);
    await flush();
    assert.equal(commands.calls.length, 1, 'one hold sends one frame');
  } finally {
    shell.destroy();
  }
});

test('top-bar all-stop is refused without authority and sends nothing', async () => {
  const commands = recordingCommands();
  const { shell } = mountShell(commands, makeTick());
  try {
    const stop = shell.el.querySelector('[data-action="stop"]');
    pointerDown(stop);
    env.clock.advance(800);
    await flush();
    assert.equal(commands.calls.length, 0);
    assert.match(shell.el.textContent, /无权限：authority\.armed=false/);
  } finally {
    shell.destroy();
  }
});

test('a closing gate cancels a running hold instead of firing it', async () => {
  const commands = recordingCommands();
  const { shell, snapshot } = mountShell(commands);
  shell.setActive('control');
  try {
    pointerDown(shell.el.querySelector('[data-action="stop"]'));
    env.clock.advance(100);
    const disarmed = makeTick({
      command: snapshot.command,
      authority: { ...ARMED, armed: false },
    });
    shell.update(modelFor(disarmed));
    await flush();
    assert.match(shell.el.textContent, /已取消：不足 800 ms，没有发送。/);
    env.clock.advance(1000);
    await flush();
    assert.equal(commands.calls.length, 0);
  } finally {
    shell.destroy();
  }
});

test('a hold already counting still fires while its command is in flight', async () => {
  const commands = pendingFirstApply();
  const { shell, snapshot } = mountShell(commands);
  shell.setActive('control');
  try {
    const stop = shell.el.querySelector('[data-action="stop"]');
    assert.equal(shell.beginStopHold('f8'), true, 'the hold starts on an idle link');
    assert.equal(stop.dataset.holding, 'true', 'the top bar mirrors an F8 hold');

    click(findButton(shell.el, '应用设定'));
    await flush();
    assert.equal(commands.calls.length, 1, 'the operator command is now in flight');

    env.clock.advance(300);
    shell.update(modelFor(snapshot)); // a render while busy must not cancel
    await flush();
    assert.equal(stop.dataset.holding, 'true', 'busy does not clear the pressed state');
    assert.doesNotMatch(shell.el.textContent, /已取消/);

    env.clock.advance(500);
    await flush();
    assert.equal(commands.calls.length, 2, 'the 800 ms hold still fires while busy');
    const stopCall = commands.calls[1];
    assert.equal(stopCall.name, 'apply');
    assert.deepEqual(
      {
        pump_a: stopCall.args.cmd.pump_a,
        pump_b: stopCall.args.cmd.pump_b,
        fan: stopCall.args.cmd.fan,
        switches: stopCall.args.cmd.switches,
      },
      { pump_a: 0, pump_b: 0, fan: 0, switches: 0 },
    );
    assert.match(shell.el.textContent, /全停帧已写出/);

    env.clock.advance(2000);
    await flush();
    assert.equal(commands.calls.length, 2, 'one hold sends one frame');
    commands.release();
    await flush();
  } finally {
    shell.destroy();
  }
});

test('the top-bar hold can start while a command is in flight', async () => {
  const commands = pendingFirstApply();
  const { shell } = mountShell(commands);
  shell.setActive('control');
  try {
    click(findButton(shell.el, '应用设定'));
    await flush();
    assert.equal(commands.calls.length, 1);

    const stop = shell.el.querySelector('[data-action="stop"]');
    pointerDown(stop);
    assert.ok(stop.classList.contains('is-holding'), 'busy does not refuse the hold');
    env.clock.advance(799);
    await flush();
    assert.equal(commands.calls.length, 1, 'nothing before 800 ms');
    env.clock.advance(1);
    await flush();
    assert.equal(commands.calls.length, 2, 'the busy bypass is reachable');
    assert.equal(commands.calls[1].args.cmd.pump_a, 0);
    assert.equal(commands.calls[1].args.cmd.switches, 0);
    commands.release();
    await flush();
  } finally {
    shell.destroy();
  }
});

test('a refused all-stop prints 全停未发送 in the page and the sticky notice', async () => {
  const commands = recordingCommands((name) =>
    name === 'apply' ? { ok: false, error: 'link is not open' } : { ok: true, value: 'ok' },
  );
  const { shell } = mountShell(commands);
  shell.setActive('control');
  try {
    pointerDown(shell.el.querySelector('[data-action="stop"]'));
    env.clock.advance(800);
    await flush();
    assert.equal(commands.calls.length, 1);
    assert.match(shell.el.textContent, /全停未发送：link is not open/);
    const notice = shell.el.querySelector('.notice-bar');
    assert.equal(notice.hidden, false, 'the refusal is reported globally');
    assert.match(notice.textContent, /全停未发送：link is not open/);
    assert.equal(shell.isNoticeSticky(), true);
  } finally {
    shell.destroy();
  }
});

test('the top-bar stop holds from Enter and Space, and keyup or blur cancels', async () => {
  const commands = recordingCommands();
  const { shell } = mountShell(commands);
  try {
    const stop = shell.el.querySelector('[data-action="stop"]');
    assert.ok(stop.querySelector('.hold-meter'), 'the progress meter is mounted');

    stop.dispatchEvent({ type: 'keydown', key: 'Enter' });
    assert.equal(stop.dataset.holding, 'true', 'Enter starts the hold');
    env.clock.advance(200);
    stop.dispatchEvent({ type: 'keyup', key: 'Enter' });
    assert.equal(stop.dataset.holding, undefined, 'keyup clears the pressed state');
    env.clock.advance(1000);
    await flush();
    assert.equal(commands.calls.length, 0, 'Enter released early sends nothing');

    stop.dispatchEvent({ type: 'keydown', key: ' ' });
    env.clock.advance(800);
    await flush();
    assert.equal(commands.calls.length, 1, 'a held Space fires at 800 ms');
    assert.equal(commands.calls[0].args.cmd.switches, 0);
    stop.dispatchEvent({ type: 'keyup', key: ' ' });

    stop.dispatchEvent({ type: 'keydown', key: 'Enter' });
    env.clock.advance(100);
    stop.dispatchEvent({ type: 'blur' });
    assert.equal(stop.dataset.holding, undefined, 'blur clears the pressed state');
    env.clock.advance(1000);
    await flush();
    assert.equal(commands.calls.length, 1, 'blur cancels the hold');
  } finally {
    shell.destroy();
  }
});

test('the run view marks an out-of-domain readback and never calls it equal', async () => {
  const snapshot = tick({ telemetry: { applied_fan_duty: 255 } });
  const { shell } = mountShell(recordingCommands(), snapshot);
  try {
    const chip = shell.el.querySelector('.card--readback .chip');
    assert.ok(chip);
    assert.equal(chip.textContent, '回读域外');
    assert.equal(chip.dataset.tone, 'danger');

    const rows = shell.el.querySelectorAll('.readback-table tbody tr');
    const fanRow = rows.find((row) => row.textContent.includes('风扇'));
    assert.ok(fanRow, 'the fan row is mounted');
    assert.equal(fanRow.dataset.relation, 'out_of_domain');
    const relation = fanRow.querySelector('.relation');
    assert.equal(relation.textContent, '域外');
    assert.equal(relation.dataset.tone, 'danger');
    assert.equal(relation.hidden, false);
    assert.match(fanRow.textContent, /255 %/);
  } finally {
    shell.destroy();
  }
});

test('legacy readback retains a pending verdict and explains fallback until recovery', () => {
  const snapshot = (relation, pending, limit = null) => tick({ legacyReadback: {
    channels: Array.from({ length: 3 }, () => ({ relation, pending })), limit, write_age_ms: 240,
  } });
  const { shell } = mountShell(recordingCommands(), snapshot('equal', true));
  try {
    const row = shell.el.querySelector('.readback-table tbody tr');
    assert.equal(row.dataset.relation, 'equal');
    assert.equal(row.getAttribute('aria-busy'), 'true');
    shell.update(modelFor(snapshot('limited', false, 'fallback')));
    assert.equal(row.dataset.relation, 'limited');
    assert.equal(row.hasAttribute('aria-busy'), false);
    assert.match(shell.el.querySelector('.card--readback .card-foot').textContent, /失联兜底/);
    shell.update(modelFor(snapshot('equal', false)));
    assert.equal(row.dataset.relation, 'equal');
    assert.doesNotMatch(shell.el.querySelector('.card--readback .card-foot').textContent, /失联兜底/);
  } finally {
    shell.destroy();
  }
});

test('an expired legacy readback loses its comparison while retaining the last reported value', () => {
  const snapshot = tick({
    link: { stale: true },
    telemetry: { applied_fan_duty: 40, age_ms: 2000 },
    command: { pump_a: 40, pump_b: 40, fan: 40, switches: 7, seq: 1, self_test: false },
  });
  const { shell } = mountShell(recordingCommands(), snapshot);
  try {
    const fanRow = shell.el.querySelectorAll('.readback-table tbody tr').find((row) => row.textContent.includes('风扇'));
    assert.equal(fanRow.dataset.relation, 'unavailable');
    assert.equal(fanRow.querySelector('.relation').textContent, '不可用');
    assert.equal(fanRow.querySelector('.applied-value').textContent, '40 %');
  } finally {
    shell.destroy();
  }
});

test('the evidence drawer prints the state line applied duties and switch byte', async () => {
  const drawer = renderDrawer(tick({ state: { ...STATE } }));
  try {
    const section = stateSection(drawer);
    assert.ok(section, 'the state section is mounted');
    assert.deepEqual(stateRows(section), [
      { key: 'pa', value: '30 %' },
      { key: 'pb', value: '30 %' },
      { key: 'fn_duty', value: '20 %' },
      { key: 'sw', value: '0x07' },
    ]);
    assert.equal(section.querySelector('.drawer-section-meta').textContent, '龄期 480 ms');
  } finally {
    drawer.close();
  }
});

test('the drawer state section dashes every field when the state object is absent', async () => {
  const drawer = renderDrawer(makeTick());
  try {
    const section = stateSection(drawer);
    assert.ok(section, 'the section stays mounted');
    assert.deepEqual(stateRows(section), [
      { key: 'pa', value: '—' },
      { key: 'pb', value: '—' },
      { key: 'fn_duty', value: '—' },
      { key: 'sw', value: '—' },
    ]);
    assert.equal(section.querySelector('.drawer-section-meta'), null, 'no age is invented');
    assert.doesNotMatch(section.textContent, /0 %|0x00/);
  } finally {
    drawer.close();
  }
});

test('an out-of-domain state byte is a dash, never a clamped duty', async () => {
  const drawer = renderDrawer(tick({ state: { ...STATE, pa: 255, fn_duty: 101, sw: 256 } }));
  try {
    const section = stateSection(drawer);
    assert.ok(section);
    assert.deepEqual(stateRows(section), [
      { key: 'pa', value: '—' },
      { key: 'pb', value: '30 %' },
      { key: 'fn_duty', value: '—' },
      { key: 'sw', value: '—' },
    ]);
    assert.doesNotMatch(section.textContent, /255|101|0x100/);
  } finally {
    drawer.close();
  }
});

test('the verdict strip stays neutral when armed but the verdict is unknown', async () => {
  const snapshot = tick({ authority: { ...ARMED, effect_verdict: 'unknown' } });
  const { shell } = mountShell(recordingCommands(), snapshot);
  try {
    const strip = shell.el.querySelector('.verdict-strip');
    assert.equal(strip.dataset.tone, 'unknown', 'armed is not a verdict');
    const glyph = shell.el.querySelector('.verdict-glyph');
    const markup = glyph.children[0] ? glyph.children[0].innerHTML : '';
    assert.match(markup, /M6\.2 6\.1/, 'the unknown glyph is shown');
    assert.doesNotMatch(markup, /M3 8\.5/, 'not the green check');

    shell.setActive('control');
    const verdictItem = shell.el
      .querySelectorAll('.control-readout-item')
      .find((item) => item.textContent.startsWith('判词'));
    assert.ok(verdictItem);
    assert.equal(verdictItem.dataset.tone, 'unknown');
  } finally {
    shell.destroy();
  }
});

test('clear_latch zeroes the panel only after a successful reply', async () => {
  let outcome = 'refused';
  const commands = recordingCommands((name) =>
    name === 'clear_latch' && outcome === 'refused'
      ? { ok: false, error: 'backend refused' }
      : { ok: true, value: 'written' },
  );
  // FC2-02: clear_latch is reachable only while the board reports the latch.
  const { shell } = mountShell(commands, tick({ telemetry: { oc_latched: true } }));
  shell.setActive('control');
  try {
    const dutyA = shell.el.querySelector('#control-duty-a');
    const dutyB = shell.el.querySelector('#control-duty-b');
    const dutyFan = shell.el.querySelector('#control-duty-fan');
    const swA = shell.el.querySelector('#control-sw-a');
    dutyA.value = '42';
    dutyB.value = '43';
    dutyFan.value = '44';
    swA.checked = true;

    const clear = findButton(shell.el, '清除锁存（0/0/0 + 0x00）');
    assert.ok(clear, 'clear-latch button is mounted');

    click(clear);
    await flush();
    assert.equal(dutyA.value, '42', 'a refusal keeps the operator setting');
    assert.equal(dutyB.value, '43');
    assert.equal(dutyFan.value, '44');
    assert.equal(swA.checked, true, 'a refusal keeps the switch state');

    outcome = 'ok';
    click(clear);
    await flush();
    assert.equal(dutyA.value, '0');
    assert.equal(dutyB.value, '0');
    assert.equal(dutyFan.value, '0');
    assert.equal(swA.checked, false);
  } finally {
    shell.destroy();
  }
});

test('a clear-latch click without a reported latch sends nothing and starts no hold timer', async () => {
  const commands = recordingCommands();
  // The default fixture has oc_latched=false: the clear action must be inert.
  const { shell } = mountShell(commands);
  shell.setActive('control');
  try {
    const clear = findButton(shell.el, '清除锁存（0/0/0 + 0x00）');
    assert.ok(clear, 'clear-latch button is mounted');
    assert.equal(clear.disabled, true, 'a clear is offered without a latch');
    assert.match(clear.getAttribute('title'), /仅当板子报告过流锁存/);
    assert.equal(env.clock.pending(), 0, 'no timer exists before the click');

    click(clear);
    await flush();
    env.clock.advance(1000);
    await flush();

    assert.equal(commands.calls.length, 0, 'a non-latched click reached the backend');
    assert.equal(env.clock.pending(), 0, 'a clear click must not arm the 800 ms hold');
    assert.equal(shell.el.querySelector('#control-duty-a').value, '30', 'the panel moved on a refused clear');
  } finally {
    shell.destroy();
  }
});

test('a reported latch enables the documented clear and sends exactly one 0/0/0 + 0x00 frame', async () => {
  const commands = recordingCommands((name) =>
    name === 'clear_latch' ? { ok: true, value: 'written' } : { ok: true, value: 'ok' },
  );
  const { shell } = mountShell(commands, tick({ telemetry: { oc_latched: true } }));
  shell.setActive('control');
  try {
    const clear = findButton(shell.el, '清除锁存（0/0/0 + 0x00）');
    assert.ok(clear);
    assert.equal(clear.disabled, false, 'a latched board cannot clear its latch');
    assert.equal(clear.getAttribute('title'), null);

    click(clear);
    await flush();

    const clears = commands.calls.filter((call) => call.name === 'clear_latch');
    assert.equal(clears.length, 1);
    const cmd = clears[0].args.cmd;
    assert.deepEqual(
      { pump_a: cmd.pump_a, pump_b: cmd.pump_b, fan: cmd.fan, switches: cmd.switches },
      { pump_a: 0, pump_b: 0, fan: 0, switches: 0 },
    );
    assert.ok(Number.isInteger(cmd.seq), 'the clear carries a seq');
    assert.equal(cmd.self_test, false);
    assert.equal(commands.calls.some((call) => call.name === 'apply'), false, 'clear used a second write');
    assert.equal(env.clock.pending(), 0, 'a clear is one click, not the 800 ms hold');
    assert.equal(shell.el.querySelector('#control-duty-a').value, '0');
  } finally {
    shell.destroy();
  }
});

test('seq cursor only moves forward, so two commands in one tick differ', async () => {
  const commands = recordingCommands();
  const { shell } = mountShell(commands);
  shell.setActive('control');
  try {
    const apply = findButton(shell.el, '应用设定');
    click(apply);
    await flush();
    click(apply);
    await flush();
    const seqs = commands.calls.filter((call) => call.name === 'apply').map((call) => call.args.cmd.seq);
    assert.deepEqual(seqs, [8, 9]);
  } finally {
    shell.destroy();
  }
});

test('run view prints the backend authority verdict and the live sidecar strip', async () => {
  const snapshot = makeTick({
    command: { ...COMMAND },
    authority: { ...ARMED, effect_verdict: 'contradicted' },
  });
  const { shell } = mountShell(recordingCommands(), snapshot);
  try {
    assert.equal(shell.el.querySelector('.verdict-title').textContent, '判词：矛盾');
    const source = shell.el.querySelector('.source-notice');
    assert.ok(source, 'data-source strip is mounted');
    assert.match(source.querySelector('.notice-title').textContent, /侧车状态 · 实时/);
    assert.match(source.querySelector('.notice-body').textContent, /42\.0 W/);
    assert.doesNotMatch(source.textContent, /M3 开放/);
  } finally {
    shell.destroy();
  }
});

test('run view labels a peer non-live word as itself and a real transport failure as transport', async () => {
  const { shell: peerShell } = mountShell(
    recordingCommands(),
    makeTick({
      command: { ...COMMAND },
      authority: { ...ARMED },
      source: { status: 'ring0_channel_missing', age_ms: 450, detail: 'peer_absent', power_w: null },
    }),
  );
  try {
    const source = peerShell.el.querySelector('.source-notice');
    assert.match(source.querySelector('.notice-title').textContent, /侧车状态 · ring0 通道缺失/);
    assert.doesNotMatch(source.textContent, /侧车状态 · 传输故障/);
    assert.match(source.querySelector('.notice-body').textContent, /不是传输故障/);

    const strip = peerShell.el.querySelector('.sidecar-strip');
    assert.match(strip.textContent, /ring0 通道缺失/);
    assert.match(strip.textContent, /对端不在/);
    const powerItem = strip
      .querySelectorAll('.sidecar-item')
      .find((item) => item.textContent.includes('功率'));
    assert.equal(powerItem.title, '该状态不提供功率：功率只来自 live 样本。');
  } finally {
    peerShell.destroy();
  }

  const { shell: transportShell } = mountShell(
    recordingCommands(),
    makeTick({
      command: { ...COMMAND },
      authority: { ...ARMED },
      source: { status: 'transport', age_ms: null, detail: 'connect_timed_out', power_w: null },
    }),
  );
  try {
    const source = transportShell.el.querySelector('.source-notice');
    // `transport` is the one non-live word that may say so: the title keeps the
    // transport label (never a peer word), and the non-live hint must not be reused
    // to deny a transport failure.
    const title = source.querySelector('.notice-title').textContent;
    assert.match(title, /侧车状态 · 传输故障/);
    assert.doesNotMatch(title, /ring0 通道缺失|侧车状态 · 实时/);
    assert.doesNotMatch(source.querySelector('.notice-body').textContent, /不是传输故障/);
  } finally {
    transportShell.destroy();
  }
});

test('run view says connected-awaiting-reading for a handshake-only source, not 传输故障', async () => {
  const { shell } = mountShell(
    recordingCommands(),
    makeTick({
      command: { ...COMMAND },
      authority: { ...ARMED },
      // `never_tried` is the closed set's "not determined yet" word, and a non-null age
      // is the payload's witness that a handshake/arrival happened: the label must say
      // connected-awaiting-reading, not never-asked, and never a transport failure.
      source: { status: 'never_tried', age_ms: 12, detail: null, power_w: null },
    }),
  );
  try {
    const source = shell.el.querySelector('.source-notice');
    const title = source.querySelector('.notice-title').textContent;
    assert.match(title, /侧车状态 · 已连接 · 暂无读数/);
    assert.doesNotMatch(title, /未询问|传输故障/);
    assert.match(source.querySelector('.notice-body').textContent, /不是传输故障/);
    const strip = shell.el.querySelector('.sidecar-strip');
    assert.match(strip.textContent, /已连接 · 暂无读数/);
    assert.doesNotMatch(strip.textContent, /传输故障|未询问/);
  } finally {
    shell.destroy();
  }
});

test('the heartbeat chip substitutes its params instead of leaking braces', async () => {
  const snapshot = makeTick({
    command: { ...COMMAND },
    authority: { ...ARMED },
    heartbeat: { expected_ms: 500, sent: 12, age_ms: 120, running: true, reason: null },
  });
  const { shell } = mountShell(recordingCommands(), snapshot);
  try {
    const chip = shell.el.querySelector('.chip--heartbeat');
    assert.ok(chip);
    assert.doesNotMatch(chip.textContent, /\{/);
    assert.match(chip.textContent, /120 ms\/500/);
  } finally {
    shell.destroy();
  }
});

test('the lease chip keeps the age in one tabular slot across 0/9/99/999', async () => {
  const commands = recordingCommands();
  const running = (age) =>
    makeTick({
      command: { ...COMMAND },
      authority: { ...ARMED },
      heartbeat: { expected_ms: 500, sent: 12, age_ms: age, running: true, reason: null },
    });
  const { shell } = mountShell(commands, running(120));
  try {
    for (const [age, text] of [
      [0, '0 ms'],
      [9, '9 ms'],
      [99, '99 ms'],
      [999, '999 ms'],
    ]) {
      shell.update(modelFor(running(age)));
      const chip = shell.el.querySelector('.chip--heartbeat');
      const label = chip.querySelector('.chip-label');
      // The translated prefix and the constant denominator stay outside the
      // slot; only the age moves, so the CSS floor is the only thing that can
      // change the chip's width.
      assert.deepEqual(label.childNodes.map((node) => node.textContent), ['续租正常 ', text, '/500']);
      assert.equal(chip.querySelectorAll('.chip-value').length, 1, `${age}: exactly one age slot`);
      assert.equal(chip.textContent, `续租正常 ${text}/500`);
    }

    // A paused lease has no age; the whole word stays a plain text node.
    shell.update(modelFor(makeTick({ command: { ...COMMAND }, authority: { ...ARMED } })));
    const paused = shell.el.querySelector('.chip--heartbeat');
    assert.equal(paused.querySelector('.chip-value'), null, 'no empty slot is left behind');
    assert.equal(paused.textContent, '续租未启动');
  } finally {
    shell.destroy();
  }
});

test('the lease chip reserves three digits in css instead of sizing to the text', () => {
  const css = readFileSync(new URL('../../../crates/bypass-gui/frontend/styles.css', import.meta.url), 'utf8');
  const chip = css.match(/\.chip--heartbeat\s*\{[^}]*\}/);
  assert.ok(chip, '.chip--heartbeat rule is present');
  assert.match(chip[0], /min-width:\s*3ch/, 'the chip keeps a freshness-style floor');
  assert.match(chip[0], /font-variant-numeric:\s*tabular-nums/);
  const slot = css.match(/\.chip--heartbeat \.chip-value\s*\{[^}]*\}/);
  assert.ok(slot, '.chip--heartbeat .chip-value rule is present');
  assert.match(slot[0], /min-width:\s*6ch/, 'three digits plus the unit, mirroring .chip--fresh');
  assert.match(slot[0], /text-align:\s*right/);
  assert.match(slot[0], /font-variant-numeric:\s*tabular-nums/);
});

test('F8 refused before the gate opens still fires once after it opens', async () => {
  const commands = recordingCommands();
  const root = env.doc.createElement('div');
  root.id = 'app';
  env.doc.register(root);
  const store = createStore({ capacity: 8 });
  const app = createApp({
    store,
    environment: { tauri: true, preview: false },
    commands,
    doc: env.doc,
    win: env.win,
  });
  app.start();
  try {
    keydown(env.doc, 'F8'); // no snapshot yet: refused, key stays down
    env.clock.advance(20);
    await flush();
    assert.equal(commands.calls.length, 0);

    store.ingest(tick());
    env.clock.advance(16); // render retries and starts the 800 ms count
    await flush();
    env.clock.advance(799);
    await flush();
    assert.equal(commands.calls.length, 0);
    env.clock.advance(1);
    await flush();
    assert.equal(commands.calls.length, 1, 'the held F8 fires once the gate opens');

    env.clock.advance(2000);
    await flush();
    assert.equal(commands.calls.length, 1, 'holding F8 must not re-fire');
    keyup(env.doc, 'F8');
  } finally {
    app.destroy();
  }
});

test('service mode refuses to exit while a byte operation is in flight', async () => {
  let resolveReplay = null;
  const calls = [];
  const commands = {
    async invoke(name, args) {
      calls.push({ name, args });
      if (name === 'replay') {
        return new Promise((resolve) => {
          resolveReplay = resolve;
        });
      }
      return { ok: true, value: { capacity: 256, total: 0, entries: [] } };
    },
  };
  const service = createServiceView({ commands });
  service.enter();
  await flush();
  service.panelEl.querySelector('#service-index').value = '2';
  const replay = findButton(service.panelEl, '重放本机 tx');
  assert.ok(replay);
  click(replay); // arm
  click(replay); // execute
  await flush();
  assert.equal(calls.filter((call) => call.name === 'replay').length, 1);

  service.exit();
  assert.equal(service.isActive(), true, 'the panel stays mounted while a reply is pending');
  assert.match(service.panelEl.querySelector('.service-json').textContent, /还在等待应答/);

  resolveReplay({ ok: true, value: { ok: true, op: 'replay', n: 2 } });
  await flush();
  await service.exit();
  assert.equal(service.isActive(), false);
  service.destroy();
});

test('the run page replaces the recent-events panel with three live RPM tiles', () => {
  const snapshot = tick({ telemetry: { rpm_pump_a: 1800, rpm_pump_b: 0, rpm_fan: 780 } });
  const { shell } = mountShell(recordingCommands(), snapshot);
  try {
    assert.equal(shell.el.querySelector('.card--events'), null, 'the old events panel is gone');
    assert.ok(shell.el.querySelector('.card--rpm'), 'the RPM card is mounted in its grid slot');
    const tile = (id) => shell.el.querySelector(`[data-readout="${id}"]`);
    assert.ok(tile('rpmPumpA') && tile('rpmPumpB') && tile('rpmFan'), 'one tile per tachometer word');
    assert.equal(tile('rpmPumpA').querySelector('.tile-value').textContent, '1800');
    assert.equal(tile('rpmPumpA').querySelector('.tile-unit').textContent, 'RPM');
    assert.equal(tile('rpmPumpB').querySelector('.tile-value').textContent, '0');
    assert.equal(tile('rpmPumpB').querySelector('.tile-flag').hidden, true, 'a measured zero is not flagged');
    assert.equal(tile('rpmFan').querySelector('.tile-value').textContent, '780');
    assert.match(shell.el.querySelector('.card--rpm .card-foot').textContent, /#1/);
    assert.doesNotMatch(shell.el.querySelector('.card--rpm').textContent, /最近事件/);
  } finally {
    shell.destroy();
  }
});

test('RPM tiles show — for a missing or non-numeric word and label a stale frame', () => {
  const missing = tick({ telemetry: { rpm_pump_a: null } });
  const missingShell = mountShell(recordingCommands(), missing).shell;
  try {
    const tile = missingShell.el.querySelector('[data-readout="rpmPumpA"]');
    assert.equal(tile.querySelector('.tile-value').textContent, '—');
    assert.equal(tile.querySelector('.tile-flag').textContent, '无读数');
  } finally {
    missingShell.destroy();
  }

  const stale = tick({ link: { stale: true } });
  const staleShell = mountShell(recordingCommands(), stale).shell;
  try {
    const tile = staleShell.el.querySelector('[data-readout="rpmPumpA"]');
    assert.equal(tile.querySelector('.tile-value').textContent, '—', 'a stale reading is unavailable');
    assert.equal(tile.querySelector('.tile-flag').textContent, '已过期');
    assert.match(staleShell.el.querySelector('.card--rpm .card-foot').textContent, /已过期/);
  } finally {
    staleShell.destroy();
  }

  const absent = tick({ telemetry: null });
  const absentShell = mountShell(recordingCommands(), absent).shell;
  try {
    const tile = absentShell.el.querySelector('[data-readout="rpmFan"]');
    assert.equal(tile.querySelector('.tile-value').textContent, '—');
    assert.equal(tile.querySelector('.tile-flag').textContent, '无遥测帧');
    assert.match(absentShell.el.querySelector('.card--rpm .card-foot').textContent, /尚无遥测帧/);
  } finally {
    absentShell.destroy();
  }
});

test('i18n carries the new operator words and drops the dead stop key', () => {
  for (const key of [
    'run.readback.relation.out_of_domain',
    'drawer.state.title',
    'drawer.state.empty',
    'drawer.state.meta',
    'drawer.state.metaStale',
    'run.verdict.title',
    'run.verdict.sub',
    'run.verdict.noAuthority',
    'run.source.title',
    'run.source.detail',
    'run.source.detailStale',
    'run.source.detailNone',
    'view.control.stop.failed',
    'service.panel.exitBusy',
  ]) {
    assert.ok(hasKey(key), `missing i18n key: ${key}`);
  }
  assert.equal(hasKey('action.stop.clicked'), false);
  assert.equal(t('run.readback.relation.out_of_domain'), '域外');
  assert.equal(t('view.control.stop.failed', { reason: 'busy' }), '全停未发送：busy');
});
