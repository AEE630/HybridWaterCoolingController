import assert from 'node:assert/strict';
import { test } from 'node:test';
import { boardRequestContext, createBoardClient } from '../../../crates/bypass-gui/frontend/board.js';
import { t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createDisplayPrefs } from '../../../crates/bypass-gui/frontend/prefs.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';
import { createUpdatesView } from '../../../crates/bypass-gui/frontend/views/updates.js';
import { createBoardFixture, makeBoardStatus } from '../board-fixture.js';
import { makeTick } from '../fixture.js';
import { click, findButton, flush, installDom } from './dom-stub.mjs';

const configured = {
  ok: true,
  value: { configured: true, software_installable: true, software_version: '0.1.0' },
};

async function openFirmwareConfirmation(board, variant) {
  const installs = [];
  const view = createUpdatesView({
    async invoke(name, args) {
      if (name === 'update_status') return configured;
      if (name === 'check_update') return { ok: true, value: { current: '0.2.0', available: '0.2.1', firmware_variant: variant } };
      if (name === 'install_update') installs.push(args);
      return { ok: true, value: { version: args.version } };
    },
  }, () => false, board);
  await view.refresh();
  const row = view.el.querySelector('[data-update="firmware"]');
  click(findButton(row, t('update.check')));
  await flush();
  const install = findButton(row, t('update.installVersion', { version: '0.2.1' }));
  click(install);
  const name = variant ? t('update.variant.' + variant) : t('update.firmware');
  const confirm = findButton(row, t('update.confirm', { name, version: '0.2.1' }));
  return { row, install, confirm, installs };
}

test('optional monitor has its own explicit confirmation, failure recovery and installed version', async () => {
  const env = installDom();
  const calls = [];
  try {
    const view = createUpdatesView({
      async invoke(name, args) {
        if (name === 'update_status') return configured;
        calls.push([name, args]);
        if (name === 'check_update') return { ok: true, value: { current: '', available: '0.1.1' } };
        return calls.length === 2 ? { ok: false, error: 'sidecar_running' }
          : { ok: true, value: { version: args.version } };
      },
    }, () => false);
    await view.refresh();
    const row = view.el.querySelector('[data-update="sidecar"]');
    for (const attempt of [1, 2]) {
      click(findButton(row, t('update.check')));
      await flush();
      assert.ok(row.textContent.includes(t('update.notInstalled')));
      click(findButton(row, t('update.installVersion', { version: '0.1.1' })));
      assert.deepEqual(calls.at(-1), ['check_update', { kind: 'sidecar' }]);
      assert.equal(row.querySelector('.update-confirm').hidden, false);
      click(findButton(row, t('update.confirm', { name: t('update.sidecar'), version: '0.1.1' })));
      await flush();
      assert.deepEqual(calls.at(-1), ['install_update', { kind: 'sidecar', version: '0.1.1' }]);
      assert.ok(row.textContent.includes(attempt === 1
        ? t('update.error.sidecar_running') : t('update.installed', { version: '0.1.1' })));
    }
  } finally { env.restore(); }
});

test('the firmware version and confirmation identify the selected backport channel', async () => {
  const env = installDom();
  try {
    for (const variant of [5, 6]) {
      const { row, confirm } = await openFirmwareConfirmation(null, variant);
      assert.ok(row.querySelector('.update-version').textContent.includes(t('update.variant.' + variant)));
      assert.ok(confirm);
    }
  } finally {
    env.restore();
  }
});

test('a firmware confirmation cannot authorize or install on a replacement session', async () => {
  const env = installDom();
  try {
    const fixture = createBoardFixture();
    const client = createBoardClient(fixture, { confirm: async () => true });
    await client.refresh();
    const { row, confirm, installs } = await openFirmwareConfirmation(client);
    fixture.patch({ protocol_session: '0000000000000002' });
    await client.refresh();
    click(confirm);
    await flush();
    assert.deepEqual(fixture.received, []);
    assert.deepEqual(installs, []);
    assert.equal(row.querySelector('.update-confirm').hidden, true);
    assert.ok(row.textContent.includes(t('board.error.stale_intent')));
  } finally { env.restore(); }
});

test('firmware confirmation needs an open session and accepts a fresh on-demand write grant', async () => {
  const env = installDom();
  try {
    const fixture = createBoardFixture();
    const client = createBoardClient(fixture, { confirm: async () => true });
    const { row, install, confirm, installs } = await openFirmwareConfirmation(client);
    assert.equal(row.querySelector('.update-confirm').hidden, true);
    assert.ok(row.textContent.includes(t('update.error.firmware_connect_v2')));
    await client.refresh();
    click(confirm);
    await flush();
    assert.deepEqual(fixture.received, []);
    assert.deepEqual(installs, []);

    click(install);
    const context = boardRequestContext(client.get());
    click(confirm);
    await flush();
    assert.deepEqual(fixture.received, [{ action: 'set_write_permission', enabled: true }]);
    assert.deepEqual(installs, [{ kind: 'firmware', version: '0.2.1', context }]);
  } finally { env.restore(); }
});

test('firmware confirmation expires on a transient board change and can be opened again', async () => {
  const env = installDom();
  try {
    const original = makeBoardStatus({ write_enabled: true });
    const fixture = createBoardFixture(original);
    const client = createBoardClient(fixture);
    await client.refresh();
    const { row, install, confirm, installs } = await openFirmwareConfirmation(client);
    const prompt = row.querySelector('.update-confirm');
    for (const change of [
      { device_id: '7E7DA50004030202' },
      { session_open: false },
      { telemetry: { ...original.telemetry, config_revision: 4 } },
      { intent_epoch: 1 },
      { write_enabled: false },
    ]) {
      assert.equal(prompt.hidden, false);
      fixture.patch(change);
      await client.refresh();
      fixture.patch(original);
      await client.refresh();
      assert.equal(prompt.hidden, true);
      assert.ok(row.textContent.includes(t('board.error.stale_intent')));
      click(confirm);
      await flush();
      assert.deepEqual(installs, []);
      assert.equal(install.disabled, false);
      click(install);
    }
    fixture.patch({ telemetry: { ...original.telemetry, uptime_ms: 44000 } });
    await client.refresh();
    click(confirm);
    await flush();
    assert.deepEqual(installs, [{ kind: 'firmware', version: '0.2.1', context: boardRequestContext(original) }]);
  } finally { env.restore(); }
});

test('firmware authorization checks the live session even without a status notification', async () => {
  const env = installDom();
  try {
    const status = makeBoardStatus();
    let authorizations = 0;
    const { row, confirm, installs } = await openFirmwareConfirmation({
      get: () => status,
      async authorizeFirmwareUpdate() {
        authorizations += 1;
        return boardRequestContext(status);
      },
    });
    status.protocol_session = '0000000000000002';
    click(confirm);
    await flush();
    assert.equal(authorizations, 0);
    assert.deepEqual(installs, []);
    assert.ok(row.textContent.includes(t('board.error.stale_intent')));
  } finally { env.restore(); }
});

test('firmware installation requires both the live and authorized contexts to match the prompt', async () => {
  const env = installDom();
  try {
    for (const change of ['live', 'authorized', 'transient']) {
      const status = makeBoardStatus();
      const permission = Promise.withResolvers();
      let notify;
      const { row, confirm, installs } = await openFirmwareConfirmation({
        get: () => status,
        subscribe(listener) {
          notify = listener;
          return () => { notify = null; };
        },
        authorizeFirmwareUpdate: () => permission.promise,
      });
      click(confirm);
      const authorized = boardRequestContext(status);
      if (change === 'live') status.intent_epoch += 1;
      if (change === 'authorized') authorized.config_revision += 1;
      if (change === 'transient') {
        notify({ ...status, session_open: false });
        notify(status);
      }
      permission.resolve(authorized);
      await flush();
      assert.deepEqual(installs, [], change);
      assert.equal(notify, null);
      assert.ok(row.textContent.includes(t('board.error.stale_intent')));
    }
  } finally { env.restore(); }
});

test('compact prose preserves the named firmware confirmation and checking does not install', async () => {
  const env = installDom();
  const prefs = createDisplayPrefs({ storage: null });
  const calls = [];
  const shell = createShell({
    prefs,
    updateCommands: {
      async invoke(name, args) {
        calls.push([name, args]);
        if (name === 'update_status') return configured;
        if (name === 'check_update') return { ok: true, value: { current: '0.2.0', available: '0.2.1' } };
        return { ok: false, error: 'firmware_stop_required' };
      },
    },
  });
  try {
    prefs.update({ showExplanatoryText: false });
    shell.setActive('settings');
    await flush();

    const row = shell.el.querySelector('[data-update="firmware"]');
    const confirmation = row.querySelector('.update-confirm');
    const instructions = confirmation.querySelector('p');
    assert.equal(shell.el.dataset.explanations, 'hidden');
    assert.equal(instructions.textContent, t('update.prompt.firmware'));
    assert.equal(instructions.hasAttribute('data-explain'), false);
    assert.equal(confirmation.hidden, true);

    click(findButton(row, t('update.check')));
    await flush();
    click(findButton(row, t('update.installVersion', { version: '0.2.1' })));
    assert.deepEqual(calls, [['startup_settings', { change: null }], ['update_status', undefined], ['check_update', { kind: 'firmware' }]]);
    assert.equal(confirmation.hidden, false);
    const confirm = findButton(confirmation, t('update.confirm', { name: t('update.firmware'), version: '0.2.1' }));
    assert.ok(confirm);
    assert.equal(confirm.hasAttribute('data-explain'), false);
    assert.equal(env.doc.activeElement, confirm);

    click(confirm);
    await flush();
    assert.deepEqual(calls.at(-1), ['install_update', { kind: 'firmware', version: '0.2.1' }]);
    assert.ok(row.textContent.includes(t('update.error.firmware_stop_required')));
    assert.equal(findButton(row, t('update.check')).disabled, false);
  } finally {
    shell.destroy();
    env.restore();
  }
});

test('firmware installation waits for the original device authorization and forwards its context', async () => {
  const env = installDom();
  const permission = Promise.withResolvers();
  const calls = [];
  let authorizations = 0;
  const context = { device_id: 'fixture-board', protocol_session: 'current-session', intent_epoch: 7 };
  const view = createUpdatesView({
    async invoke(name, args) {
      calls.push([name, args]);
      if (name === 'update_status') return configured;
      if (name === 'check_update') return { ok: true, value: { current: '0.2.0', available: '0.2.1' } };
      return { ok: false, error: 'stale_intent' };
    },
  }, () => false, {
    authorizeFirmwareUpdate() { authorizations += 1; return permission.promise; },
  });
  try {
    await view.refresh();
    const row = view.el.querySelector('[data-update="firmware"]');
    click(findButton(row, t('update.check')));
    await flush();
    click(findButton(row, t('update.installVersion', { version: '0.2.1' })));
    const confirm = findButton(row, t('update.confirm', { name: t('update.firmware'), version: '0.2.1' }));
    click(confirm);
    click(confirm);
    await flush();
    assert.equal(authorizations, 1);
    assert.equal(calls.filter(([name]) => name === 'install_update').length, 0);
    permission.resolve(context);
    await flush();
    assert.deepEqual(calls.at(-1), ['install_update', { kind: 'firmware', version: '0.2.1', context }]);
    assert.ok(row.textContent.includes(t('board.error.stale_intent')));
  } finally { env.restore(); }
});

test('cancelled firmware authorization discards the install operation', async () => {
  const env = installDom();
  const calls = [];
  const view = createUpdatesView({
    async invoke(name, args) {
      calls.push([name, args]);
      if (name === 'update_status') return configured;
      return { ok: true, value: { current: '0.2.0', available: '0.2.1' } };
    },
  }, () => false, { async authorizeFirmwareUpdate() { return false; } });
  try {
    await view.refresh();
    const row = view.el.querySelector('[data-update="firmware"]');
    click(findButton(row, t('update.check')));
    await flush();
    click(findButton(row, t('update.installVersion', { version: '0.2.1' })));
    click(findButton(row, t('update.confirm', { name: t('update.firmware'), version: '0.2.1' })));
    await flush();
    assert.equal(calls.filter(([name]) => name === 'install_update').length, 0);
    assert.ok(row.textContent.includes(t('board.error.permission_cancelled')));
  } finally { env.restore(); }
});

test('a status read failure preserves the error and only retries on operator action', async () => {
  const env = installDom();
  let reads = 0;
  const retryResponse = Promise.withResolvers();
  const shell = createShell({
    updateCommands: {
      async invoke(name) {
        assert.equal(name, 'update_status');
        reads += 1;
        if (reads === 1) return { ok: false, error: 'update status IPC is unavailable' };
        return retryResponse.promise;
      },
    },
  });
  try {
    shell.setActive('settings');
    await flush();
    const row = shell.el.querySelector('[data-update="software"]');
    const cardBody = row.parentNode;
    const check = findButton(row, t('update.check'));
    const retry = findButton(cardBody, t('update.retryStatus'));
    assert.match(cardBody.textContent, /update status IPC is unavailable/);
    assert.equal(cardBody.textContent.includes(t('update.unconfigured')), false);
    assert.equal(check.disabled, true);
    assert.equal(retry.hidden, false);

    const tick = makeTick();
    const model = buildRunModel(tick, { history: [tick] });
    for (let index = 0; index < 3; index += 1) shell.update(model);
    await flush();
    assert.equal(reads, 1);

    click(retry);
    click(retry);
    assert.equal(reads, 2);
    assert.equal(retry.disabled, true);
    assert.match(cardBody.textContent, /update status IPC is unavailable/);

    retryResponse.resolve(configured);
    await flush();
    assert.doesNotMatch(cardBody.textContent, /update status IPC is unavailable/);
    assert.equal(retry.hidden, true);
    assert.equal(check.disabled, false);
    assert.ok(row.textContent.includes(t('update.version', { version: '0.1.0' })));
  } finally {
    shell.destroy();
    env.restore();
  }
});
