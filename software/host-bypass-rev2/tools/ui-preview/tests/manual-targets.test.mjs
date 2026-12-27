import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { createBoardClient } from '../../../crates/bypass-gui/frontend/board.js';
import { createManualTargets } from '../../../crates/bypass-gui/frontend/views/manual-targets.js';
import { createBoardFixture, makeBoardStatus } from '../board-fixture.js';
import { click, flush, installDom } from './dom-stub.mjs';

let env;
beforeEach(() => { env = installDom(); });
afterEach(() => env.restore());

function mount() {
  const status = makeBoardStatus({ write_enabled: true, protocol_session: 'one' });
  Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
  const calls = [];
  const view = createManualTargets({ send: async (action, target, options) => {
    const receipt = { session: status.protocol_session, seq: calls.length + 1 };
    calls.push({ action, target, options, receipt });
    status.pending_request = receipt;
    view.update(status, true);
    return { ok: true, value: receipt };
  } });
  view.update(status, true);
  return { status, calls, view };
}
function edit(field, value) {
  field.number.value = String(value);
  field.number.dispatchEvent({ type: 'input' });
}
function complete(fixture, index) {
  fixture.status.request_results.push({ receipt: fixture.calls[index].receipt, state: 'succeeded' });
  fixture.status.pending_request = null;
  fixture.view.update(fixture.status, true);
}

test('manual editing preserves the other board-confirmed channels and applies explicitly by default', async () => {
  const fixture = mount();
  const { view, calls } = fixture;
  assert.deepEqual(view.fields.map((field) => field.read()), [35, 35, 20]);
  edit(view.fields[0], 42);
  env.clock.advance(1000);
  assert.equal(calls.length, 0);
  click(view.apply);
  await flush();
  assert.deepEqual(calls[0].target, { duty: [42, 35, 20], switches: 7 });
  assert.equal(calls[0].options.isCurrent(), true);
  view.destroy();
});

test('instant preference is passive and edits coalesce at 200ms with the latest complete group', async () => {
  const { view, calls } = mount();
  view.updatePrefs({ immediateApply: true });
  env.clock.advance(1000);
  assert.equal(calls.length, 0);
  edit(view.fields[0], 50);
  env.clock.advance(150);
  edit(view.fields[1], 48);
  view.switches[2].input.checked = false;
  view.switches[2].input.dispatchEvent({ type: 'change' });
  env.clock.advance(199);
  assert.equal(calls.length, 0);
  env.clock.advance(1);
  await flush();
  assert.deepEqual(calls.map((call) => call.target), [{ duty: [50, 48, 20], switches: 3 }]);
  view.destroy();
});

test('slow board acknowledgement holds only the latest edit and drains once after the matching receipt', async () => {
  const fixture = mount();
  const { view, calls } = fixture;
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 40);
  click(view.apply);
  await flush();
  edit(view.fields[0], 60);
  env.clock.advance(200);
  edit(view.fields[0], 70);
  env.clock.advance(200);
  await flush();
  assert.equal(calls.length, 1);
  complete(fixture, 0);
  await flush();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].target, { duty: [70, 35, 20], switches: 7 });
  view.destroy();
});

test('disabling immediate apply clears an expired edit waiting for a slow receipt', async () => {
  const fixture = mount();
  const { view, calls } = fixture;
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 40);
  env.clock.advance(200);
  await flush();
  edit(view.fields[0], 60);
  env.clock.advance(200);
  assert.equal(calls.length, 1);
  view.updatePrefs({ immediateApply: false });
  complete(fixture, 0);
  await flush();
  env.clock.advance(500);
  assert.equal(calls.length, 1);
  assert.equal(view.fields[0].read(), 60);
  assert.equal(view.apply.disabled, false);
  click(view.apply);
  await flush();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].target, { duty: [60, 35, 20], switches: 7 });
  view.destroy();
});

test('the apply button is available as soon as its matching request completes', async () => {
  const fixture = mount();
  const { view } = fixture;
  click(view.apply);
  await flush();
  assert.equal(view.apply.disabled, true);
  complete(fixture, 0);
  assert.equal(view.apply.disabled, false);
  view.destroy();
});

test('cancellation invalidates an in-flight intent before its delayed send resolves', async () => {
  const status = makeBoardStatus({ write_enabled: true, protocol_session: 'one', intent_epoch: 1 });
  Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
  const calls = [];
  let resolveSend;
  const view = createManualTargets({ send: (action, target, options) => {
    calls.push({ action, target, options });
    return new Promise((resolve) => { resolveSend = resolve; });
  } });
  view.update(status, true);
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 40);
  env.clock.advance(200);
  assert.equal(calls[0].options.isCurrent(), true);
  edit(view.fields[0], 99);
  env.clock.advance(200);
  status.intent_epoch += 1;
  view.update(status, true);
  assert.equal(calls[0].options.isCurrent(), false);
  resolveSend({ ok: true, value: { session: 'one', seq: 1 } });
  await flush();
  env.clock.advance(500);
  assert.equal(calls.length, 1);
  assert.deepEqual(view.fields.map((field) => field.read()), [35, 35, 20]);
  view.destroy();
});

test('a receipt from another session cannot drain an edit queued after a slow request', async () => {
  const fixture = mount();
  const { view, status, calls } = fixture;
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 40);
  env.clock.advance(200);
  await flush();
  edit(view.fields[0], 60);
  env.clock.advance(200);
  status.request_results.push({ receipt: { ...calls[0].receipt, session: 'other' }, state: 'succeeded' });
  view.update(status, true);
  await flush();
  assert.equal(calls.length, 1);
  complete(fixture, 0);
  await flush();
  assert.equal(calls.length, 2);
  view.destroy();
});

test('stop, stale telemetry, grant loss, and device or session changes discard the queued group', async () => {
  for (const change of [
    (status) => { status.telemetry.output_state = 2; },
    (status) => { status.telemetry_age_ms = 501; },
    (status) => { status.write_enabled = false; },
    (status) => { status.telemetry.grant_id = 0; },
    (status) => { status.telemetry.mode = 3; },
    (status) => { status.telemetry.config_revision += 1; },
    (status) => { status.device_id = 'other'; },
    (status) => { status.protocol_session = 'two'; },
    (status) => { status.intent_epoch = 1; },
  ]) {
    const { view, status, calls } = mount();
    view.updatePrefs({ immediateApply: true });
    edit(view.fields[0], 99);
    change(status);
    view.update(status, false);
    env.clock.advance(1000);
    await flush();
    assert.equal(calls.length, 0);
    view.destroy();
  }
});

test('invalid numeric input cannot send a previous slider value and keyboard edits remain synchronized', async () => {
  const { view, calls } = mount();
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 1000);
  env.clock.advance(500);
  assert.equal(calls.length, 0);
  view.fields[0].range.dispatchEvent({ type: 'keydown', key: 'ArrowRight' });
  assert.equal(view.fields[0].read(), 36);
  env.clock.advance(200);
  await flush();
  assert.equal(calls[0].target.duty[0], 36);
  view.destroy();
});

test('the preview keeps a manual edit queued across a real heat configuration change', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
  const fixture = createBoardFixture(status);
  let release;
  const client = createBoardClient({ async invoke(name, args) {
    if (args?.request?.action === 'configure_heat') {
      await new Promise((resolve) => { release = resolve; });
    }
    return fixture.invoke(name, args);
  } });
  const view = createManualTargets({ client, send: client.request });
  client.subscribe((next) => view.update(next, true));
  await client.refresh();
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 40);
  env.clock.advance(200);
  await flush();
  edit(view.fields[0], 70);
  const heat = client.request('configure_heat', { config: null });
  env.clock.advance(200);
  release();
  await heat;
  await flush();
  const writes = fixture.received.filter((request) => request.action === 'set_targets');
  assert.deepEqual(writes.map((request) => request.duty[0]), [40, 70]);
  assert.equal(view.fields[0].read(), 70);
  view.destroy();
});

test('busy heat settings request releases the last target without another user edit', async () => {
  const status = makeBoardStatus({ write_enabled: true, protocol_session: 'one' });
  Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
  const sent = [];
  let release;
  const client = createBoardClient({ invoke: async (name, args) => {
    if (name === 'board_status') return { ok: true, value: structuredClone(status) };
    if (args.request.action === 'configure_heat') {
      await new Promise((resolve) => { release = resolve; });
      return { ok: true };
    }
    sent.push(args.request.duty[0]);
    const receipt = { session: 'one', seq: sent.length };
    status.request_results.push({ receipt, state: 'succeeded' });
    return { ok: true, value: receipt };
  } });
  const view = createManualTargets({ client, send: client.request });
  client.subscribe((next) => view.update(next, true));
  await client.refresh();
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 40);
  env.clock.advance(200);
  await flush();
  edit(view.fields[0], 70);
  const heat = client.request('configure_heat', { config: null });
  env.clock.advance(200);
  assert.deepEqual(sent, [40]);
  release();
  await heat;
  await flush();
  assert.deepEqual(sent, [40, 70]);
  view.destroy();
});

test('late busy rejection and temporarily missing receipt preserve the newest target', async () => {
  const status = makeBoardStatus({ write_enabled: true, protocol_session: 'one' });
  Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
  const sent = [];
  let rejectFirst;
  const view = createManualTargets({ send: async (_, value) => {
    sent.push(value.duty[0]);
    if (sent.length === 1) return new Promise((resolve) => { rejectFirst = resolve; });
    return { ok: true, value: { session: 'one', seq: sent.length } };
  } });
  view.update(status, true);
  view.updatePrefs({ immediateApply: true });
  for (const value of [40, 70]) {
    edit(view.fields[0], value);
    env.clock.advance(200);
  }
  rejectFirst({ ok: false, error: 'board_request_in_progress' });
  await flush();
  env.clock.advance(200);
  await flush();
  edit(view.fields[0], 80);
  env.clock.advance(200);
  assert.deepEqual(sent, [40, 70]);
  status.request_results.push({ receipt: { session: 'one', seq: 2 }, state: 'succeeded' });
  view.update(status, true);
  await flush();
  assert.deepEqual(sent, [40, 70, 80]);
  view.destroy();
});

test('timeout reads a new snapshot even when an earlier poll is still pending', async () => {
  for (const scenario of ['before', 'during', 'unknown', 'reclaimed']) {
    const status = makeBoardStatus({ write_enabled: true, protocol_session: 'one' });
    Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
    const sent = [];
    let release;
    let pause = false;
    let reads = 0;
    const client = createBoardClient({ invoke: async (name, args) => {
      if (name === 'board_status') {
        reads += 1;
        const value = structuredClone(status);
        if (pause) {
          pause = false;
          await new Promise((resolve) => { release = resolve; });
        }
        return { ok: true, value };
      }
      sent.push(args.request.duty[0]);
      const receipt = { session: 'one', seq: sent.length };
      status.pending_request = receipt;
      return { ok: true, value: receipt };
    } });
    const view = createManualTargets({ client, send: client.request });
    client.subscribe((next) => view.update(next, true));
    await client.refresh();
    view.updatePrefs({ immediateApply: true });
    edit(view.fields[0], 40);
    env.clock.advance(200);
    await flush();

    // An 800 ms snapshot is still pending when the board accepts 40% at 850 ms.
    edit(view.fields[0], 70);
    env.clock.advance(800);
    if (scenario === 'reclaimed') {
      status.request_results.push({ receipt: status.pending_request, state: 'succeeded' });
      status.pending_request = null;
    }
    pause = true;
    const pending = client.refresh();
    await flush();
    env.clock.advance(50);
    if (scenario === 'reclaimed') Object.assign(status.telemetry, { mode: 1, grant_id: 0 });
    else if (scenario !== 'unknown') {
      status.request_results.push({ receipt: status.pending_request, state: 'succeeded' });
    }
    status.pending_request = null;
    env.clock.advance(scenario === 'before' ? 249 : 250);
    await flush();
    release();
    await pending;
    await flush();
    if (scenario === 'before') env.clock.advance(1);
    await flush();
    // The only new poll must come from the receipt timer, before any manual refresh.
    assert.equal(reads, ['before', 'during'].includes(scenario) ? 5 : 4);
    if (scenario === 'reclaimed') {
      assert.deepEqual(sent, [40]);
      assert.ok(view.apply.disabled);
    } else {
      assert.equal(view.fields[0].read(), 70);
      assert.deepEqual(sent, scenario === 'unknown' ? [40] : [40, 70]);
      const note = view.el.querySelector('.board-manual-apply-status').textContent;
      if (scenario === 'unknown') {
        assert.match(note, /未收到这次请求/);
        assert.equal(view.apply.disabled, false);
      } else {
        assert.match(note, /等待本会话应答/);
        assert.ok(view.apply.disabled);
      }
    }
    view.destroy();
  }
});

test('a delayed busy response cannot revive cancelled automatic edits', async () => {
  for (const state of ['off', 'toggle', 'edit']) {
    const status = makeBoardStatus({ write_enabled: true, protocol_session: 'one' });
    Object.assign(status.telemetry, { mode: 2, grant_id: 3 });
    const calls = [];
    let rejectFirst;
    const view = createManualTargets({ send: async (_, target) => {
      calls.push(target.duty[0]);
      if (calls.length === 1) return new Promise((resolve) => { rejectFirst = resolve; });
      return { ok: true, value: { session: 'one', seq: 2 } };
    } });
    view.update(status, true);
    view.updatePrefs({ immediateApply: true });
    edit(view.fields[0], 40);
    env.clock.advance(200);
    await flush();
    view.updatePrefs({ immediateApply: false });
    if (state !== 'off') view.updatePrefs({ immediateApply: true });
    if (state === 'edit') edit(view.fields[0], 70);
    rejectFirst({ ok: false, error: 'board_request_in_progress' });
    await flush();
    env.clock.advance(200);
    await flush();
    assert.deepEqual(calls, state === 'edit' ? [40, 70] : [40]);
    view.destroy();
  }
});

test('preference toggles cancel retries but still settle a matching submitted edit', async () => {
  const fixture = mount();
  const { view, calls } = fixture;
  view.updatePrefs({ immediateApply: true });
  edit(view.fields[0], 40);
  env.clock.advance(200);
  await flush();
  view.updatePrefs({ immediateApply: false });
  view.updatePrefs({ immediateApply: true });
  complete(fixture, 0);
  await flush();
  assert.match(view.el.querySelector('.board-manual-apply-status').textContent, /设备已确认目标/);
  assert.equal(calls.length, 1);
  assert.equal(view.apply.disabled, false);
  view.destroy();
});
