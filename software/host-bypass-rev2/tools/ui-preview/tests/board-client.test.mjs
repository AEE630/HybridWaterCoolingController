import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { boardRequestContext, createBoardClient } from '../../../crates/bypass-gui/frontend/board.js';
import { createBoardConfirmation } from '../../../crates/bypass-gui/frontend/views/board-confirm.js';
import { createBoardFixture, makeBoardStatus } from '../board-fixture.js';
import { click, findAll, flush, installDom } from './dom-stub.mjs';

let env;
beforeEach(() => { env = installDom(); });
afterEach(() => env.restore());

const dialogButton = (dialog, name) => findAll(dialog.el, (node) => node.dataset?.boardDialog === name)[0];

async function mount(status = makeBoardStatus()) {
  const fixture = createBoardFixture(status);
  const client = createBoardClient(fixture);
  const dialog = createBoardConfirmation(client);
  await client.refresh();
  return { fixture, client, dialog };
}

test('a read-only operation asks once, explains the original consequence, then waits for permission', async () => {
  const { fixture, client, dialog } = await mount();
  const operation = client.request('stop');
  await flush();
  assert.match(dialog.el.textContent, /全停/);
  assert.match(dialog.el.textContent, /关闭三路输出/);
  assert.match(dialog.el.textContent, /7E7DA50004030201/);
  assert.deepEqual(fixture.received, []);
  click(dialogButton(dialog, 'approve'));
  assert.equal((await operation).ok, true);
  assert.deepEqual(fixture.received, [
    { action: 'set_write_permission', enabled: true }, { action: 'stop' },
  ]);
  assert.equal(dialog.el.hidden, true);
  dialog.destroy();
});

test('cancel, duplicate clicks and a late permission ACK cannot replay an old operation', async () => {
  const { fixture, client, dialog } = await mount();
  let operation = client.request('acquire_control', { mode: 2 });
  await flush();
  assert.equal((await client.request('acquire_control', { mode: 2 })).busy, true);
  click(dialogButton(dialog, 'cancel'));
  assert.equal((await operation).cancelled, true);
  assert.deepEqual(fixture.received, []);

  operation = client.request('acquire_control', { mode: 2 });
  await flush();
  fixture.patch({ protocol_session: '0000000000000002', write_enabled: true });
  await client.refresh();
  click(dialogButton(dialog, 'approve'));
  assert.equal((await operation).cancelled, true);
  assert.deepEqual(fixture.received, []);
  dialog.destroy();
});

test('permission success on the wrong session is discarded before the original action', async () => {
  const fixture = createBoardFixture();
  const client = createBoardClient({
    async invoke(name, args) {
      const reply = await fixture.invoke(name, args);
      if (name === 'board_request' && args.request.action === 'set_write_permission') {
        fixture.patch({ protocol_session: '0000000000000002' });
      }
      return reply;
    },
  }, { confirm: async () => true });
  await client.refresh();
  assert.equal((await client.request('acquire_control', { mode: 2 })).ok, false);
  assert.deepEqual(fixture.received, [{ action: 'set_write_permission', enabled: true }]);
});

test('priority all-stop cancels a pending confirmation and the old approval remains inert', async () => {
  const { fixture, client, dialog } = await mount(makeBoardStatus({ write_enabled: true }));
  const original = client.request('start', { confirm_uncertain: true });
  await flush();
  const stop = client.request('stop', {}, { consequencesConfirmed: true });
  assert.equal((await stop).ok, true);
  click(dialogButton(dialog, 'approve'));
  assert.equal((await original).cancelled, true);
  assert.deepEqual(fixture.received, [{ action: 'stop' }]);
  dialog.destroy();
});

test('revocation or a stop epoch invalidates open calibration and startup confirmations', async () => {
  for (const mutation of [{ write_enabled: false }, { intent_epoch: 1 }]) {
    const { fixture, client, dialog } = await mount(makeBoardStatus({ write_enabled: true }));
    const operation = client.confirmCalibration('start_calibration');
    await flush();
    fixture.patch(mutation);
    await client.refresh();
    assert.equal(await operation, false);
    assert.equal(dialog.el.hidden, true);
    assert.deepEqual(fixture.received, []);
    dialog.destroy();
  }
});

test('calibration confirmation describes the actual operation and temporary tuning', async () => {
  const { client, dialog, fixture } = await mount();
  try {
    for (const [operation, expected] of [
      ['start_calibration', /CPU.*GPU.*负载/],
      ['stop_calibration', /停止实验负载/],
      ['save_calibration', /所选候选/],
    ]) {
      const pending = client.confirmCalibration(operation, { permission: operation === 'start_calibration' });
      await flush();
      assert.match(dialog.el.textContent, expected);
      assert.ok(!dialog.el.textContent.includes(operation));
      click(dialogButton(dialog, 'cancel'));
      assert.equal(await pending, false);
    }
    for (const [operation, expected] of [['try', /开始试调/], ['cancel', /撤销试调/], ['save', /保存板端参数/]]) {
      const pending = client.request('set_tuning', { operation });
      await flush();
      assert.match(dialog.el.textContent, expected);
      click(dialogButton(dialog, 'cancel'));
      assert.equal((await pending).cancelled, true);
    }
    assert.deepEqual(fixture.received, []);
  } finally { dialog.destroy(); }
});

test('confirmation context is returned only for the same calibration session', async () => {
  const { client, dialog } = await mount(makeBoardStatus({ write_enabled: true }));
  const operation = client.confirmCalibration('save_calibration');
  await flush();
  click(dialogButton(dialog, 'approve'));
  assert.deepEqual(await operation, boardRequestContext(client.get()));
  dialog.destroy();
});

test('an explicit enable and firmware authorization wait for their permission receipt', async () => {
  const fixture = createBoardFixture();
  const receipt = { session: '0000000000000001', seq: 20 };
  let acknowledge = false;
  const client = createBoardClient({
    async invoke(name, args) {
      if (name === 'board_request') {
        assert.equal(args.request.action, 'set_write_permission');
        acknowledge = true;
        fixture.patch({ pending_request: receipt });
        return { ok: true, value: receipt };
      }
      if (acknowledge) {
        acknowledge = false;
        fixture.patch({ write_enabled: true, pending_request: null,
          request_results: [{ receipt, state: 'succeeded', error: null }] });
      }
      return fixture.invoke(name, args);
    },
  }, { confirm: async () => true });
  await client.refresh();
  const context = await client.authorizeFirmwareUpdate();
  assert.equal(client.get().write_enabled, true);
  assert.deepEqual(context, boardRequestContext(client.get()));
});

test('startup defaults to an ordinary request and never retries a refusal with recovery enabled', async () => {
  const status = makeBoardStatus({ write_enabled: true });
  status.telemetry.output_state = 5;
  const fixture = createBoardFixture(status);
  const client = createBoardClient(fixture, { confirm: async () => true });
  await client.refresh();
  assert.equal((await client.request('start')).ok, false);
  assert.deepEqual(fixture.received, [{ action: 'start', confirm_uncertain: false }]);
});
