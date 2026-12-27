import assert from 'node:assert/strict';
import test from 'node:test';

import { makeDisconnectedTick, makeTick } from '../fixture.js';
import {
  authority,
  buildDrawerModel,
  buildRunModel,
  conclusion,
  connection,
  freshness,
  heartbeat,
  ownership,
  readback,
  readouts,
  rpmTelemetry,
  safety,
  seriesFromHistory,
  sidecar,
  sparklinePath,
  stateApplied,
  switchEcho,
  verdict,
} from '../../../crates/bypass-gui/frontend/selectors/index.js';
import { age, fixed, shortSession } from '../../../crates/bypass-gui/frontend/selectors/format.js';
import { hasKey, t } from '../../../crates/bypass-gui/frontend/i18n/index.js';

function withTelemetry(patch) {
  const tick = makeTick();
  return { ...tick, telemetry: { ...tick.telemetry, ...patch } };
}

function withSource(patch) {
  const tick = makeTick();
  return { ...tick, source: { ...tick.source, ...patch } };
}

function withLink(patch) {
  const tick = makeTick();
  return { ...tick, link: { ...tick.link, ...patch } };
}

function parts(tick) {
  return {
    link: connection(tick),
    freshness: freshness(tick),
    safety: safety(tick),
    ownership: ownership(tick),
  };
}

test('formatting: absent is an em dash, never zero', () => {
  assert.equal(fixed(null, 1), '—');
  assert.equal(fixed(25, 1), '25.0');
  assert.equal(fixed(6.4000015, 1), '6.4');
  assert.equal(age(0), '0 ms');
  assert.equal(age(1400), '1.4 s');
  assert.equal(age(null), '—');
  assert.equal(shortSession(0x1234abcd), 'abcd');
});

test('sidecar strip keeps the four contract fields and never fakes a zero', () => {
  const live = sidecar(makeTick());
  assert.equal(live.present, true);
  assert.equal(live.status, 'live');
  assert.equal(live.statusKey, 'sidecar.status.live');
  assert.equal(live.powerText, '42.0');
  assert.equal(live.ageText, '450 ms');
  assert.equal(live.stale, false);
  assert.equal(live.detailKey, null);
  assert.equal(live.tone, 'ok');

  const stale = sidecar(withSource({ age_ms: 4000 }));
  assert.equal(stale.status, 'live');
  assert.equal(stale.stale, true);
  assert.equal(stale.powerText, '42.0');
  assert.equal(stale.tone, 'warn');

  const boundary = sidecar(withSource({ age_ms: 2500 }));
  assert.equal(boundary.stale, false, 'the 2500 ms boundary is fresh');

  const transport = sidecar(
    withSource({ status: 'transport', age_ms: null, detail: 'connect_timed_out', power_w: null }),
  );
  assert.equal(transport.statusKey, 'sidecar.status.transport');
  assert.equal(transport.detailKey, 'sidecar.detail.connect_timed_out');
  assert.equal(transport.powerText, '—');
  assert.equal(transport.ageText, '—');
  assert.equal(transport.powerHintKey, 'sidecar.powerUnavailable');

  const measuredZero = sidecar(withSource({ power_w: 0 }));
  assert.equal(measuredZero.powerText, '0');

  const missing = sidecar({ ...makeTick(), source: null });
  assert.equal(missing.present, false);
  assert.equal(missing.statusKey, 'sidecar.status.disconnected');
  assert.equal(missing.powerText, '—');
  assert.equal(missing.ageText, '—');
  assert.equal(missing.powerHintKey, null);

  const unknown = sidecar(withSource({ status: 'future_word', power_w: null }));
  assert.equal(unknown.statusKey, 'sidecar.status.other');
  assert.equal(unknown.statusParams.word, 'future_word');
});

test('sidecar strip keeps every non-live peer word and explains why power is absent', () => {
  // The peer's own non-live word reaches the strip as itself, never as transport.
  for (const status of [
    'never_tried',
    'hardware_absent',
    'ring0_channel_missing',
    'driver_missing',
    'not_permitted',
    'transport',
  ]) {
    // `never_tried` with no age is the initial state (this session never asked), which
    // is the one case that labels itself as such; the connected case is asserted below.
    const strip = sidecar(withSource({ status, detail: null, power_w: null, age_ms: null }));
    assert.equal(strip.status, status);
    assert.equal(strip.statusKey, `sidecar.status.${status}`);
    assert.notEqual(strip.statusKey, 'sidecar.status.other');
    assert.equal(strip.powerText, '—');
    assert.equal(strip.powerHintKey, 'sidecar.powerUnavailable');
    assert.ok(hasKey(strip.powerHintKey), `missing i18n key for ${status}`);
  }

  // `never_tried` is the closed set's one "not determined yet" word: once a handshake
  // has stamped an age, the strip says connected-awaiting-reading instead of
  // never-asked. The payload word is still `never_tried`; only the label changes.
  const awaiting = sidecar(
    withSource({ status: 'never_tried', age_ms: 0, detail: null, power_w: null }),
  );
  assert.equal(awaiting.status, 'never_tried', 'a label is not a word');
  assert.equal(awaiting.statusKey, 'sidecar.status.never_tried_connected');
  assert.notEqual(awaiting.statusKey, 'sidecar.status.transport');
  assert.ok(hasKey(awaiting.statusKey), 'missing connected-awaiting-reading label');
  const neverAsked = sidecar(
    withSource({ status: 'never_tried', age_ms: null, detail: null, power_w: null }),
  );
  assert.equal(neverAsked.statusKey, 'sidecar.status.never_tried');
  assert.notEqual(neverAsked.statusKey, awaiting.statusKey);

  const detailed = sidecar(
    withSource({ status: 'ring0_channel_missing', detail: 'peer_absent', power_w: null }),
  );
  assert.equal(detailed.detailKey, 'sidecar.detail.peer_absent');

  // A live sample with no usable channel is a different absence: its power cell says
  // the dash, but it must not borrow the non-live explanation.
  const liveWithoutPower = sidecar(withSource({ status: 'live', power_w: null }));
  assert.equal(liveWithoutPower.powerHintKey, null);
  assert.equal(sidecar(makeTick()).powerHintKey, null);
});

test('authority projection fails closed without the key', () => {
  const fresh = authority(makeTick());
  assert.equal(fresh.present, true);
  assert.equal(fresh.armed, false);
  assert.equal(fresh.released, false);
  assert.equal(fresh.intentKey, 'authority.intent.host_direct');
  assert.equal(fresh.verdictKey, 'authority.verdict.unknown');
  assert.equal(fresh.allowWrite, false);

  const armed = authority({
    ...makeTick(),
    authority: {
      armed: true,
      released: false,
      intent: 'host_direct',
      last_change_age_ms: 120,
      effect_verdict: 'matching',
    },
  });
  assert.equal(armed.allowWrite, true);
  assert.equal(armed.tone, 'ok');

  const armedUnknown = authority({
    ...makeTick(),
    authority: {
      armed: true,
      released: false,
      intent: 'host_direct',
      last_change_age_ms: 120,
      effect_verdict: 'unknown',
    },
  });
  assert.equal(armedUnknown.allowWrite, true);
  assert.equal(
    armedUnknown.tone,
    'unknown',
    'armed is a gate fact, not a verdict: an unknown comparison stays neutral',
  );

  const both = authority({
    ...makeTick(),
    authority: {
      armed: true,
      released: true,
      intent: 'handed_over',
      last_change_age_ms: 0,
      effect_verdict: 'contradicted',
    },
  });
  assert.equal(both.allowWrite, false);
  assert.equal(both.tone, 'danger');

  const missing = authority({ ...makeTick(), authority: undefined });
  assert.equal(missing.present, false);
  assert.equal(missing.allowWrite, false);
  assert.equal(missing.intentKey, 'authority.intent.unknown');
});

test('link state reads only backend fields', () => {
  const fresh = makeTick();
  assert.equal(connection(fresh).code, 'fresh');
  assert.equal(freshness(fresh).code, 'fresh');
  const stale = withLink({ stale: true });
  assert.equal(connection(stale).code, 'stale');
  assert.equal(freshness(stale).code, 'stale');
  const waiting = { ...makeTick(), telemetry: null };
  assert.equal(connection(waiting).code, 'waiting');
  const disconnected = makeDisconnectedTick();
  assert.equal(connection(disconnected).code, 'disconnected');
  // A large age does not make the UI invent staleness: only link.stale does.
  const oldButBackendFresh = withTelemetry({ age_ms: 99_999 });
  assert.equal(freshness(oldButBackendFresh).code, 'fresh');
});

test('heartbeat vocabulary is the closed seven-word set, including the auto hold', () => {
  const paused = heartbeat(makeTick());
  assert.equal(paused.code, 'paused.no_command_yet');
  assert.equal(paused.reasonKnown, true);
  assert.equal(paused.tone, 'unknown');
  const tick = withLink({
    heartbeat: { expected_ms: 500, sent: 1234, age_ms: 210, running: true, reason: null },
  });
  const running = heartbeat(tick);
  assert.equal(running.code, 'running');
  assert.equal(running.tone, 'ok');
  // M4-S4 appends `auto_aborted`: the lease is held after an auto stop, so the board's
  // own fallback takes over. It is a known reason, not an unknown one.
  const aborted = withLink({
    heartbeat: { expected_ms: 500, sent: 1, age_ms: null, running: false, reason: 'auto_aborted' },
  });
  assert.equal(heartbeat(aborted).reasonKnown, true);
  assert.equal(heartbeat(aborted).code, 'paused.auto_aborted');
  assert.equal(heartbeat(aborted).tone, 'warn');
  const odd = withLink({
    heartbeat: { expected_ms: 500, sent: 1, age_ms: null, running: false, reason: 'made_up' },
  });
  assert.equal(heartbeat(odd).reasonKnown, false);
  assert.equal(heartbeat(odd).code, 'paused.unknown_reason');
});

test('readouts format values and gate the right channels', () => {
  const values = readouts(makeTick());
  const byId = Object.fromEntries(values.map((item) => [item.id, item]));
  assert.equal(values.length, 6);
  assert.equal(byId.waterIn.valueText, '24.8');
  assert.equal(byId.deltaT.valueText, '6.4');
  assert.equal(byId.flow.valueText, '1.42');
  assert.equal(byId.current.valueText, '820');
  assert.equal(byId.current.flagCode, null);

  const gated = readouts(withTelemetry({ ina_ok: false }));
  const current = gated.find((item) => item.id === 'current');
  assert.equal(current.gated, true);
  assert.equal(current.valueText, '820');
  assert.equal(current.flagCode, 'gated');

  const noFrame = readouts({ ...makeTick(), telemetry: null });
  assert.ok(noFrame.every((item) => item.valueText === '—' && item.flagCode === 'absent'));

  const stale = readouts(withLink({ stale: true }));
  assert.ok(stale.every((item) => item.flagCode === 'stale'));
});

test('readouts keep raw flow in the DTO and calibrate only the displayed value', () => {
  const identity = readouts(makeTick());
  const rawFlow = identity.find((item) => item.id === 'flow');
  assert.equal(rawFlow.valueText, '1.42');
  assert.equal(rawFlow.raw, 1.42);
  assert.equal(rawFlow.calibration, null, 'factory K needs no badge');

  const sensors = { t_in_offset_c: 0, t_out_offset_c: 0, t_amb_offset_c: 0, flow_k_ppl: 900 };
  const calibrated = readouts(withTelemetry({ flow_lpm: 1.42 }), { calibration: { sensors } });
  const flow = calibrated.find((item) => item.id === 'flow');
  assert.equal(flow.raw, 1.42, 'raw stays available for the evidence drawer and preview');
  assert.equal(flow.display, 0.71);
  assert.equal(flow.valueText, '0.71');
  assert.deepEqual(flow.calibration, { k: 900, raw: 1.42, shown: 0.71 });
  // Only flow is calibrated; the other readouts keep their raw number.
  const current = calibrated.find((item) => item.id === 'current');
  assert.equal(current.valueText, '820');
  assert.equal(current.calibration, null);
});

test('readback never clamps a duty and never claims a comparison it lacks', () => {
  const recon = readback(makeTick());
  assert.equal(recon.reported, 3);
  assert.equal(recon.summary, 'no_command');
  assert.equal(recon.rows[0].applied, 30);
  assert.equal(recon.rows[0].written, null);
  assert.equal(recon.rows[0].relation, 'unknown');
  assert.ok(recon.rows.every((row) => row.setpoint === null));

  const outOfDomain = readback(withTelemetry({ applied_fan_duty: 255 }));
  assert.equal(outOfDomain.summary, 'out_of_domain');
  assert.equal(outOfDomain.rows[2].applied, 255);
  assert.equal(outOfDomain.rows[2].relation, 'out_of_domain');

  const withCommand = readback({
    ...makeTick(),
    command: { pump_a: 30, pump_b: 30, fan: 20, switches: 7, seq: 1234, self_test: false },
  });
  assert.equal(withCommand.summary, 'all_equal');
  assert.equal(withCommand.equal, 3);
});

test('state applied readout reads pa/pb/fn_duty/sw and never fakes a zero', () => {
  const present = stateApplied({
    ...makeTick(),
    state: { owner: 'host', ocp: 0, arm: 1, pa: 30, pb: 30, fn_duty: 20, sw: 7, cur: 820, age_ms: 480, stale: false },
  });
  assert.equal(present.present, true);
  assert.deepEqual(present.rows.map((row) => row.key), ['pa', 'pb', 'fn_duty']);
  assert.deepEqual(present.rows.map((row) => row.text), ['30 %', '30 %', '20 %']);
  assert.equal(present.switchesText, '0x07');
  assert.equal(present.switchesPresent, true);

  // A measured zero is a reading, not an absence.
  const measuredZero = stateApplied({
    ...makeTick(),
    state: { owner: 'host', ocp: 0, arm: 1, pa: 0, pb: 0, fn_duty: 0, sw: 0, cur: 820, age_ms: 480, stale: false },
  });
  assert.deepEqual(measuredZero.rows.map((row) => row.text), ['0 %', '0 %', '0 %']);
  assert.equal(measuredZero.switchesText, '0x00');

  // No state line at all: every value is an em dash, never a zero.
  const absent = stateApplied(makeTick());
  assert.equal(absent.present, false);
  assert.ok(absent.rows.every((row) => row.text === '—' && row.present === false));
  assert.equal(absent.switchesText, '—');
  assert.equal(absent.switchesPresent, false);

  // A present line with a missing key is still an em dash.
  const missingField = stateApplied({
    ...makeTick(),
    state: { owner: 'host', ocp: 0, arm: 1, sw: 7, cur: 820, age_ms: 480, stale: false },
  });
  assert.deepEqual(missingField.rows.map((row) => row.text), ['—', '—', '—']);
  assert.equal(missingField.switchesText, '0x07');

  // The wire can carry bytes outside the firmware duty domain; they stay
  // dashes rather than being clamped to 100 or folded to 0.
  const outOfDomain = stateApplied({
    ...makeTick(),
    state: { owner: 'host', ocp: 0, arm: 1, pa: 255, pb: 101, fn_duty: -1, sw: 256, cur: 820, age_ms: 480, stale: false },
  });
  assert.ok(outOfDomain.rows.every((row) => row.text === '—' && row.present === true && row.inDomain === false));
  assert.equal(outOfDomain.switchesText, '—');
  assert.equal(outOfDomain.switchesPresent, true);
});

test('verdict stays unknown: the shell has no producer', () => {
  const state = verdict();
  assert.equal(state.code, 'unknown');
  assert.equal(state.hasProducer, false);
  // Even a command in the payload does not let the UI manufacture `matching`.
  const odd = verdict({
    command: { pump_a: 30, pump_b: 30, fan: 20, switches: 7, seq: 1, self_test: false },
  });
  assert.equal(odd.code, 'unknown');
  assert.equal(odd.hasProducer, false);
});

test('safety uses the latch and the three gates', () => {
  assert.equal(safety(makeTick()).code, 'clear');
  assert.equal(safety(withTelemetry({ oc_latched: true })).code, 'latched');
  assert.equal(safety(withTelemetry({ aht_ok: false })).code, 'degraded');
  assert.equal(safety({ ...makeTick(), telemetry: null }).code, 'unknown');
});

test('ownership keeps the two paths independent', () => {
  const owned = ownership(makeTick());
  assert.equal(owned.token.code, 'host');
  assert.equal(owned.state, null);
  assert.equal(owned.agreement, 'unknown');

  const both = ownership({
    ...makeTick(),
    state: { owner: 'host', ocp: 0, arm: 1, pa: 30, pb: 30, fn_duty: 20, sw: 15, cur: 820, age_ms: 486, stale: false },
  });
  assert.equal(both.agreement, 'matching');

  const contradict = ownership({
    ...makeTick(),
    state: { owner: 'fs', ocp: 0, arm: 0, pa: 20, pb: 20, fn_duty: 10, sw: 7, cur: 820, age_ms: 486, stale: false },
  });
  assert.equal(contradict.agreement, 'contradicted');
});

test('conclusion order: latch outranks stale, latch never outranks disconnect', () => {
  assert.equal(conclusion(makeTick(), parts(makeTick())).code, 'normal');
  const stale = withLink({ stale: true });
  assert.equal(conclusion(stale, parts(stale)).code, 'stale');
  const latchedStale = withTelemetry({ oc_latched: true });
  latchedStale.link = { ...latchedStale.link, stale: true };
  assert.equal(conclusion(latchedStale, parts(latchedStale)).code, 'latched');
  const disconnected = makeDisconnectedTick();
  assert.equal(conclusion(disconnected, parts(disconnected)).code, 'disconnected');
  const waiting = { ...makeTick(), telemetry: null };
  assert.equal(conclusion(waiting, parts(waiting)).code, 'waiting');

  const handover = withTelemetry({ owner_name: 'fs' });
  assert.equal(conclusion(handover, parts(handover)).code, 'handover');
  const unknownOwner = withTelemetry({ owner_name: 'fsx' });
  assert.equal(conclusion(unknownOwner, parts(unknownOwner)).code, 'authorityUnknown');
  const contradicted = {
    ...makeTick(),
    state: { owner: 'fs', ocp: 0, arm: 0, pa: 20, pb: 20, fn_duty: 10, sw: 7, cur: 820, age_ms: 486, stale: false },
  };
  assert.equal(conclusion(contradicted, parts(contradicted)).code, 'contradicted');
});

test('run model composes L1/L2 without derived verdict text', () => {
  const tick = makeTick();
  const model = buildRunModel(tick, { meta: { receivedTicks: 5, gap: 1 }, history: [tick] });
  assert.equal(model.conclusion.code, 'normal');
  assert.equal(model.conclusion.titleKey, 'run.title.normal');
  assert.equal(model.conclusion.badge, 'none');
  assert.equal(model.cells.ownership.primaryKey, 'run.owner.host');
  assert.equal(model.cells.ownership.secondaryKey, 'run.owner.tokenOnly');
  assert.equal(model.cells.trust.primaryKey, 'run.trust.fresh');
  assert.equal(model.cells.safety.primaryKey, 'run.safety.clear');
  assert.equal(model.chips.engine.tone, 'mock');
  assert.equal(model.chips.heartbeat.key, 'chip.hb.paused');
  assert.equal(model.chips.gap.show, true);
  assert.equal(model.chips.gap.params.n, 1);
  assert.equal(model.meta.receivedTicks, 5);
  assert.equal(model.mock, true);
  assert.equal(model.readback.summary, 'no_command');

  const browser = buildRunModel(null, { environment: { tauri: false } });
  assert.equal(browser.conclusion.code, 'browser');
  assert.equal(browser.conclusion.titleKey, 'run.title.browser');
  assert.equal(browser.browser, true);
  assert.equal(browser.cells.ownership.primaryKey, 'run.owner.none');
  assert.equal(browser.cells.ownership.secondaryKey, 'run.owner.noToken');
});

test('run model hands the sparkline geometry to the view', () => {
  const first = makeTick({ seq: 1, producedAt: 1_000 });
  const second = makeTick({ seq: 2, producedAt: 1_050 });
  const model = buildRunModel(second, { history: [first, second] });
  const tile = model.readouts[0];
  assert.equal(tile.sparkline.count, 2);
  assert.match(tile.sparkline.path, /^M/);
  assert.equal(seriesFromHistory([first, second], 't_water_in_c').length, 2);
  assert.match(sparklinePath([{ t: 0, v: 1 }, { t: 50, v: 1 }]).path, /^M/);
  assert.equal(sparklinePath([]).path, '');
});

test('RPM readouts print the three tachometer words, never a duty projection', () => {
  const model = buildRunModel(
    withTelemetry({ rpm_pump_a: 1800, rpm_pump_b: 0, rpm_fan: 780 }),
    { meta: { receivedTicks: 1 } },
  );
  assert.deepEqual(model.rpm.readings.map((reading) => reading.valueText), ['1800', '0', '780']);
  assert.deepEqual(model.rpm.readings.map((reading) => reading.unit), ['RPM', 'RPM', 'RPM']);
  assert.equal(model.rpm.readings[1].present, true, 'a measured zero is a reading, not an absence');
  assert.equal(model.rpm.readings[1].flagCode, null, 'zero gets no stale/missing flag');
  assert.equal(model.rpm.readings[1].tone, 'neutral');
  assert.equal(model.rpm.present, true);
  assert.equal(model.rpm.age_ms, 48);
  assert.equal(model.rpm.frameIndex, 1);

  // Nothing is derived from the applied duty: bytes 20–22 are kept out of the RPM card.
  const dutyOnly = buildRunModel(
    withTelemetry({
      rpm_pump_a: null,
      rpm_pump_b: null,
      rpm_fan: null,
      applied_pump_a_duty: 100,
      applied_fan_duty: 100,
    }),
    { meta: { receivedTicks: 1 } },
  );
  assert.deepEqual(dutyOnly.rpm.readings.map((reading) => reading.valueText), ['—', '—', '—']);
  assert.deepEqual(dutyOnly.rpm.readings.map((reading) => reading.flagCode), ['missing', 'missing', 'missing']);

  for (const bad of ['1800', NaN, 1.5, -1]) {
    const broken = buildRunModel(withTelemetry({ rpm_pump_a: bad }), { meta: { receivedTicks: 1 } });
    assert.equal(broken.rpm.readings[0].valueText, '—', `${String(bad)} is not an RPM integer`);
    assert.equal(broken.rpm.readings[0].flagCode, 'missing');
  }

  const noFrame = buildRunModel({ ...makeTick(), telemetry: null }, { meta: { receivedTicks: 1 } });
  assert.deepEqual(noFrame.rpm.readings.map((reading) => reading.valueText), ['—', '—', '—']);
  assert.deepEqual(noFrame.rpm.readings.map((reading) => reading.flagCode), ['absent', 'absent', 'absent']);
  assert.equal(noFrame.rpm.present, false);
  assert.equal(noFrame.rpm.age_ms, null);
});

test('RPM readouts keep the last integer but label a stale frame', () => {
  const stale = buildRunModel(withLink({ stale: true }), { meta: { receivedTicks: 1 } });
  assert.equal(stale.rpm.readings[0].valueText, '1800');
  assert.equal(stale.rpm.readings[0].stale, true);
  assert.equal(stale.rpm.readings[0].flagCode, 'stale');
  assert.equal(stale.rpm.readings[0].tone, 'muted');
  assert.equal(stale.rpm.stale, true);
  assert.equal(rpmTelemetry(withLink({ stale: true })).stale, true);
});

test('switch echo reads status flags and the last written switches byte, never a checkbox', () => {
  const command = { pump_a: 0, pump_b: 0, fan: 0, switches: 0, seq: 9, self_test: false };
  const tick = makeTick({
    command,
    telemetry: { sw_pump_a: true, sw_pump_b: false, sw_fan: false },
  });
  const echo = switchEcho(tick);
  assert.deepEqual(echo.channels.map((channel) => channel.echo), [true, false, false]);
  assert.deepEqual(echo.channels.map((channel) => channel.known), [true, true, true]);
  assert.equal(echo.echoByte, 0x01);
  assert.equal(echo.echoText, '0x01');
  assert.equal(echo.lastCommand, 0);
  assert.equal(echo.lastCommandText, '0x00');
  assert.equal(echo.lastCommandOff, true);
  assert.equal(echo.mismatch, true, '0x01 echo vs 0x00 last command is a mismatch');
  assert.equal(echo.stale, false);

  const missing = switchEcho(withTelemetry({ sw_fan: null }));
  assert.equal(missing.channels[2].known, false);
  assert.equal(missing.channels[2].echo, null, 'a missing boolean is unknown, never false');
  assert.equal(missing.echoByte, null);
  assert.equal(missing.echoText, '—');

  const noFrame = switchEcho({ ...makeTick(), telemetry: null });
  assert.equal(noFrame.present, false);
  assert.deepEqual(noFrame.channels.map((channel) => channel.echo), [null, null, null]);
  assert.equal(noFrame.echoText, '—');
  assert.equal(noFrame.lastCommandOff, false, 'no command is not a zero command');
});

test('drawer model keeps raw key counts and orders wire rows', () => {
  const first = makeTick({ seq: 1, producedAt: 1_000 });
  const second = makeTick({ seq: 2, producedAt: 1_050 });
  const model = buildDrawerModel(second, { history: [first, second], meta: { receivedTicks: 2 } });
  assert.equal(model.telemetryRows.length, 24);
  assert.equal(model.telemetryRows[0].key, 'frame_index');
  assert.equal(model.telemetryRows[23].key, 'applied_fan_duty');
  assert.equal(model.counterRows.length, 12);
  assert.equal(model.linkRows.length, 11);
  assert.equal(model.noteRows.length, 3);
  assert.equal(model.wire.rows.length, 2);
  assert.deepEqual(model.wire.rows.map((row) => row.n), [1, 2]);
  assert.equal(model.snapshotRows.find((row) => row.key === 'schema_version').value, '1');
  assert.equal(model.pending.length, 5);
});

test('every i18n key the model can emit exists in zh-CN', () => {
  const tick = makeTick();
  const model = buildRunModel(tick, { meta: { receivedTicks: 1 } });
  const keys = [
    model.conclusion.titleKey,
    model.conclusion.subKey,
    model.cells.ownership.primaryKey,
    model.cells.ownership.secondaryKey,
    'run.owner.noToken',
    'run.badge.contradiction',
    'run.title.handover',
    'run.sub.handover',
    'run.title.authorityUnknown',
    'run.sub.authorityUnknown',
    'run.title.contradicted',
    'run.sub.contradicted',
    model.cells.trust.primaryKey,
    model.cells.trust.secondaryKey,
    model.cells.safety.primaryKey,
    model.cells.safety.secondaryKey,
    model.chips.engine.key,
    model.chips.connection.key,
    model.chips.freshness.key,
    model.chips.heartbeat.key,
    model.footer.left.key,
    'run.readback.foot',
    'run.readback.relation.out_of_domain',
    'run.owner.tokenTitle',
    'run.verdict.title',
    'run.verdict.noAuthority',
    'run.rpm.title',
    'run.rpm.sub',
    'run.rpm.badge',
    'run.rpm.foot',
    'run.rpm.footStale',
    'run.rpm.footNone',
    'readout.rpmPumpA.label',
    'readout.rpmPumpB.label',
    'readout.rpmFan.label',
    'readout.rpmPumpA.source',
    'readout.rpmPumpB.source',
    'readout.rpmFan.source',
    'readout.flag.missing',
    'nav.preview',
  ];
  for (const key of keys) assert.ok(hasKey(key), `missing i18n key: ${key}`);
  assert.equal(t('run.title.normal'), '系统正常');
  assert.equal(t('run.readback.relation.out_of_domain'), '域外');

  for (const word of [
    'live',
    'transport',
    'hardware_absent',
    'ring0_channel_missing',
    'driver_missing',
    'not_permitted',
    'never_tried',
    'disconnected',
    'other',
  ]) {
    assert.ok(hasKey(`sidecar.status.${word}`), `missing sidecar status word: ${word}`);
  }
  // The connected-awaiting-reading label is a display string for the same closed word
  // `never_tried`, never a new word: its text is pinned here like the other labels.
  assert.ok(hasKey('sidecar.status.never_tried_connected'), 'missing connected-awaiting-reading label');
  assert.equal(t('sidecar.status.never_tried_connected'), '已连接 · 暂无读数');
  for (const word of [
    'peer_absent',
    'peer_busy',
    'peer_died',
    'open_refused',
    'elevation_refused',
    'prompt_dismissed',
    'ring0_open_failed',
    'connect_timed_out',
    'elevation_required',
    'other',
  ]) {
    assert.ok(hasKey(`sidecar.detail.${word}`), `missing sidecar detail word: ${word}`);
  }
  for (const key of [
    'authority.intent.host_direct',
    'authority.intent.handed_over',
    'authority.intent.unknown',
    'authority.verdict.matching',
    'authority.verdict.contradicted',
    'authority.verdict.unknown',
    'view.control.connect.confirmBody',
    'view.control.stop.clear',
    'view.control.feedforward.note',
    'service.entry.title',
    'service.banner.tag',
    'service.panel.title',
    'close.title',
    'close.confirm',
    'close.confirmAction',
    'close.cancel',
  ]) {
    assert.ok(hasKey(key), `missing i18n key: ${key}`);
  }
});
