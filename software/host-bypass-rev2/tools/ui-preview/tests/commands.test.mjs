import assert from 'node:assert/strict';
import test from 'node:test';

import { TICK_KEYS } from '../fixture.js';
import { createPreviewCommands, PREVIEW_SIDECAR_MODES } from '../preview-commands.js';
import {
  authority,
  sidecar,
} from '../../../crates/bypass-gui/frontend/selectors/index.js';

function make(now = () => 1_000) {
  const clock = { value: 1_000 };
  const commands = createPreviewCommands({ now: () => (typeof now === 'function' ? now(clock) : clock.value) });
  return { commands, clock };
}

async function arm(commands) {
  const response = await commands.invoke('set_authority', { armed: true, released: false });
  assert.equal(response.ok, true);
}

test('preview refuses connect with a blank port', async () => {
  const { commands } = make();
  const response = await commands.invoke('connect', { port: '   ' });
  assert.equal(response.ok, false);
  assert.match(response.error, /connect 需要非空 port/);
});

test('preview apply is refused until armed and after disconnect', async () => {
  const { commands } = make();
  const frame = { pump_a: 30, pump_b: 30, fan: 20, switches: 7, seq: 1, self_test: false };

  const unarmed = await commands.invoke('apply', { cmd: frame });
  assert.equal(unarmed.ok, false);
  assert.match(unarmed.error, /authority\.armed=false/);

  await arm(commands);
  const applied = await commands.invoke('apply', { cmd: frame });
  assert.equal(applied.ok, true);
  assert.equal(commands.session.applied.pump_a, 30);
  assert.equal(commands.session.command.seq, 1);

  await commands.invoke('disconnect');
  const closed = await commands.invoke('apply', { cmd: frame });
  assert.equal(closed.ok, false);
  assert.equal(closed.error, 'link is not open');
});

test('preview refuses self_test and an undefined switch bit', async () => {
  const { commands } = make();
  await arm(commands);
  const selfTest = await commands.invoke('apply', {
    cmd: { pump_a: 0, pump_b: 0, fan: 0, switches: 8, seq: 1, self_test: true },
  });
  assert.equal(selfTest.ok, false);
  assert.match(selfTest.error, /self_test=true/);

  const bit4 = await commands.invoke('apply', {
    cmd: { pump_a: 10, pump_b: 10, fan: 10, switches: 0x10, seq: 2, self_test: false },
  });
  assert.equal(bit4.ok, false);
  assert.match(bit4.error, /bit4\.\.7/);
});

test('preview authority refuses armed+released and projects the stored belief', async () => {
  const { commands } = make();
  const contradictory = await commands.invoke('set_authority', { armed: true, released: true });
  assert.equal(contradictory.ok, false);
  assert.match(contradictory.error, /自相矛盾的登记/);

  await arm(commands);
  const tick = commands.buildTick();
  assert.deepEqual(Object.keys(tick), [...TICK_KEYS]);
  assert.equal(tick.authority.armed, true);
  assert.equal(tick.authority.released, false);
  assert.equal(authority(tick).allowWrite, true);

  const handedOver = await commands.invoke('set_authority', { armed: false, released: true });
  assert.equal(handedOver.ok, true);
  assert.equal(commands.session.owner, 2);
  assert.equal(authority(commands.buildTick()).allowWrite, false);
});

test('preview clear_latch needs the exact all-zero frame', async () => {
  const { commands } = make();
  await arm(commands);
  const missing = await commands.invoke('clear_latch', {});
  assert.equal(missing.ok, false);
  assert.match(missing.error, /缺少参数 pump_a/);

  const dirty = await commands.invoke('clear_latch', {
    cmd: { pump_a: 1, pump_b: 0, fan: 0, switches: 0, seq: 1, self_test: false },
  });
  assert.equal(dirty.ok, false);
  assert.match(dirty.error, /整字节全为 0|清除过流锁存/);

  const clean = await commands.invoke('clear_latch', {
    cmd: { pump_a: 0, pump_b: 0, fan: 0, switches: 0, seq: 2, self_test: false },
  });
  assert.equal(clean.ok, true);
  assert.equal(commands.session.command.switches, 0);
  assert.equal(commands.session.applied.pump_a, 0);
});

test('preview set_feedforward stores a number or a stated absence', async () => {
  const { commands } = make();
  const absent = await commands.invoke('set_feedforward', { active: true, maxPowerW: null });
  assert.equal(absent.ok, true);
  assert.deepEqual(commands.session.feedforward, { active: true, max_power_w: null });

  const numbered = await commands.invoke('set_feedforward', { active: true, maxPowerW: 640 });
  assert.equal(numbered.ok, true);
  assert.deepEqual(commands.session.feedforward, { active: true, max_power_w: 640 });
});

test('preview sidecar modes cover live, stale and unavailable without a fake zero', () => {
  for (const mode of PREVIEW_SIDECAR_MODES) {
    const commands = createPreviewCommands({ sidecar: mode, now: () => 1_300 });
    const tick = commands.buildTick();
    const strip = sidecar(tick);

    if (mode === 'live') {
      assert.equal(strip.status, 'live');
      assert.equal(strip.powerText, '42.0');
      assert.equal(strip.stale, false);
      assert.equal(strip.powerHintKey, null);
    } else if (mode === 'stale') {
      assert.equal(strip.status, 'live');
      assert.equal(strip.stale, true);
      assert.equal(strip.powerText, '42.0');
      assert.equal(strip.ageText, '4.0 s');
      assert.equal(strip.powerHintKey, null);
    } else if (mode === 'transport') {
      assert.equal(strip.status, 'transport');
      assert.equal(strip.detailKey, 'sidecar.detail.connect_timed_out');
      assert.equal(strip.powerText, '—');
      assert.equal(strip.ageText, '—');
      assert.equal(strip.powerHintKey, 'sidecar.powerUnavailable');
    } else {
      assert.equal(strip.powerText, '—');
      assert.equal(strip.statusKey, `sidecar.status.${mode}`);
      assert.equal(strip.powerHintKey, 'sidecar.powerUnavailable');
    }
  }
});

test('preview heartbeat ladder puts no_command_yet before not_armed', async () => {
  const { commands } = make();
  // Fresh link, no command written, desk unregistered: the backend calls this
  // no_command_yet, not not_armed (link_closed > no_command_yet > handed_over >
  // not_armed).
  assert.equal(commands.buildTick().link.heartbeat.reason, 'no_command_yet');

  await arm(commands);
  assert.equal(commands.buildTick().link.heartbeat.reason, 'no_command_yet');

  const applied = await commands.invoke('apply', {
    cmd: { pump_a: 20, pump_b: 20, fan: 10, switches: 7, seq: 3, self_test: false },
  });
  assert.equal(applied.ok, true);
  assert.equal(commands.buildTick().link.heartbeat.running, true);
  const confirmed = commands.buildTick().note.legacy_readback;
  assert.ok(confirmed.channels.every((channel) => channel.relation === 'equal' && !channel.pending));

  await commands.invoke('set_authority', { armed: false, released: true });
  assert.equal(commands.buildTick().link.heartbeat.reason, 'handed_over');
  const fallback = commands.buildTick().note.legacy_readback;
  assert.equal(fallback.limit, 'fallback');
  assert.ok(fallback.channels.every((channel) => channel.relation === 'limited'));
});

test('preview get_wire lists a read-only unit and the three byte ops answer', async () => {
  const { commands } = make();
  await arm(commands);
  await commands.invoke('apply', {
    cmd: { pump_a: 20, pump_b: 20, fan: 10, switches: 7, seq: 5, self_test: false },
  });

  const wire = await commands.invoke('get_wire', { limit: 8 });
  assert.equal(wire.ok, true);
  assert.ok(wire.value.entries.some((entry) => entry.dir === 'tx'));

  const dissect = await commands.invoke('dissect', { index: 2 });
  assert.equal(dissect.ok, true);
  assert.equal(dissect.value.op, 'dissect');

  const replay = await commands.invoke('replay', { index: 2 });
  assert.equal(replay.ok, true);
  assert.equal(replay.value.op, 'replay');

  const inject = await commands.invoke('inject_bad_ctrl', {});
  assert.equal(inject.ok, true);
  assert.equal(inject.value.op, 'inject_bad_ctrl');
  assert.notEqual(inject.value.xor_sent, inject.value.xor_correct);
});
