import assert from 'node:assert/strict';
import test from 'node:test';

import {
  AUTHORITY_KEYS,
  COUNTER_KEYS,
  FEEDFORWARD_KEYS,
  FRAME_LEN,
  HEARTBEAT_KEYS,
  LINK_KEYS,
  NOTE_KEYS,
  SOURCE_KEYS,
  STATE_KEYS,
  TELEMETRY_KEYS,
  TICK_KEYS,
  WIRE_ENTRY_KEYS,
  WIRE_KEYS,
  frameHex,
  makeAuthority,
  makeDisconnectedTick,
  makeFeedforward,
  makeSource,
  makeState,
  makeTelemetry,
  makeTick,
} from '../fixture.js';

test('fixture tick carries the frozen 16 keys in contract order', () => {
  const tick = makeTick({ seq: 7, producedAt: 1_700_000_000_000 });
  assert.equal(Object.keys(tick).length, 16);
  assert.deepEqual(Object.keys(tick), [...TICK_KEYS]);
  assert.deepEqual(Object.keys(tick.source), [...SOURCE_KEYS]);
  assert.deepEqual(Object.keys(tick.authority), [...AUTHORITY_KEYS]);
  assert.deepEqual(Object.keys(tick.feedforward), [...FEEDFORWARD_KEYS]);
});

test('fixture telemetry carries the frozen 24 keys in contract order', () => {
  const telemetry = makeTick().telemetry;
  assert.equal(Object.keys(telemetry).length, 24);
  assert.deepEqual(Object.keys(telemetry), [...TELEMETRY_KEYS]);
});

test('linked shapes keep their frozen key sets', () => {
  const tick = makeTick();
  assert.deepEqual(Object.keys(tick.link), [...LINK_KEYS]);
  assert.deepEqual(Object.keys(tick.link.heartbeat), [...HEARTBEAT_KEYS]);
  assert.deepEqual(Object.keys(tick.counters), [...COUNTER_KEYS]);
  assert.deepEqual(Object.keys(tick.wire), [...WIRE_KEYS]);
  assert.deepEqual(Object.keys(tick.wire.entries[0]), [...WIRE_ENTRY_KEYS]);
  assert.deepEqual(Object.keys(tick.note), [...NOTE_KEYS]);
  assert.equal(tick.state, null);
  assert.equal(tick.command, null);
  assert.deepEqual(tick.debug, []);
});

test('fixture values match the selected draft and M1 engine posture', () => {
  const tick = makeTick();
  const t = tick.telemetry;
  assert.equal(t.t_water_in_c, 24.8);
  assert.equal(t.t_water_out_c, 31.2);
  assert.equal(t.t_ambient_c, 23.1);
  assert.ok(Math.abs(t.delta_t_c - 6.4) < 0.001);
  assert.equal(t.flow_lpm, 1.42);
  assert.equal(t.current_ma, 820);
  assert.equal(t.owner_name, 'host');
  assert.equal(t.applied_pump_a_duty, 30);
  assert.equal(t.applied_pump_b_duty, 30);
  assert.equal(t.applied_fan_duty, 20);
  assert.equal(t.status_flags, 0x3f);
  assert.equal(tick.link.open, true);
  assert.equal(tick.link.heartbeat.running, false);
  assert.equal(tick.link.heartbeat.reason, 'no_command_yet');
  assert.equal(tick.engine, 'mock');
  assert.equal(tick.schema_version, 1);
  assert.equal(tick.source.status, 'live');
  assert.equal(tick.source.power_w, 42);
  assert.equal(tick.authority.armed, false);
  assert.equal(tick.authority.released, false);
  assert.equal(tick.authority.intent, 'host_direct');
  assert.equal(tick.feedforward.active, false);
  assert.equal(tick.feedforward.total_power_w, 42);
  assert.equal(tick.feedforward.max_power_w, 700);
});

test('fixture frame is a real 24-byte XOR-checked uplink frame', () => {
  const bytes = frameHex().split(' ').map((pair) => Number.parseInt(pair, 16));
  assert.equal(bytes.length, FRAME_LEN);
  assert.equal(bytes[0], 0x5a);
  assert.equal(bytes[1], 0xa5);
  const xor = bytes.slice(0, FRAME_LEN - 1).reduce((acc, byte) => acc ^ byte, 0);
  assert.equal(bytes[FRAME_LEN - 1], xor);
});

test('disconnected fixture keeps the same 16/24/7/5/12/4/6/7/5/7 shapes', () => {
  const tick = makeDisconnectedTick({ seq: 1 });
  assert.deepEqual(Object.keys(tick), [...TICK_KEYS]);
  assert.equal(tick.telemetry, null);
  assert.deepEqual(Object.keys(tick.link), [...LINK_KEYS]);
  assert.deepEqual(Object.keys(tick.link.heartbeat), [...HEARTBEAT_KEYS]);
  assert.deepEqual(Object.keys(tick.counters), [...COUNTER_KEYS]);
  assert.deepEqual(Object.keys(tick.wire), [...WIRE_KEYS]);
  assert.deepEqual(tick.wire.entries, []);
  assert.equal(tick.link.open, false);
  assert.deepEqual(Object.keys(tick.source), [...SOURCE_KEYS]);
  assert.deepEqual(Object.keys(tick.authority), [...AUTHORITY_KEYS]);
  assert.deepEqual(Object.keys(tick.feedforward), [...FEEDFORWARD_KEYS]);
});

test('fixture refuses to invent a telemetry, source, authority or feedforward field', () => {
  assert.throws(() => makeTelemetry({ invented_field: 1 }), /unknown telemetry key/);
  assert.throws(() => makeSource({ invented_field: 1 }), /unknown source key/);
  assert.throws(() => makeAuthority({ invented_field: 1 }), /unknown authority key/);
  assert.throws(() => makeFeedforward({ invented_field: 1 }), /unknown feedforward key/);
});

test('state fixture mirrors the frozen 10-key st line', () => {
  const state = makeState();
  assert.equal(Object.keys(state).length, 10);
  assert.deepEqual(Object.keys(state), [...STATE_KEYS]);
  assert.throws(() => makeState({ invented_field: 1 }), /unknown state key/);
});
