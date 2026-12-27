import assert from 'node:assert/strict';
import { test } from 'node:test';

import { createBoardClient } from '../../../crates/bypass-gui/frontend/board.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';
import { createBoardFixture } from '../board-fixture.js';
import { makeTick } from '../fixture.js';
import { createPreviewCommands } from '../preview-commands.js';
import { click, flush, installDom } from './dom-stub.mjs';

test('the launch action works without a serial board and reports a missing installation', async (ctx) => {
  const env = installDom();
  let completeLaunch;
  const calls = [];
  const commands = {
    invoke(name, args) {
      calls.push({ name, args });
      return new Promise((resolve) => { completeLaunch = resolve; });
    },
  };
  const shell = createShell({ commands });
  ctx.after(() => { shell.destroy(); env.restore(); });
  shell.update(buildRunModel({ ...makeTick({ connected: false, source: null }), engine: 'serial' }));
  shell.setActive('data');

  const button = shell.el.querySelector('[data-action="start-sidecar"]');
  assert.equal(button.hasAttribute('hidden'), false);
  click(button);
  assert.equal(button.disabled, true);
  assert.equal(button.getAttribute('aria-busy'), 'true');
  click(button);
  assert.deepEqual(calls, [{ name: 'start_sidecar', args: {} }]);

  completeLaunch({ ok: true, value: { status: 'not_installed' } });
  await flush();
  const notice = shell.el.querySelector('.notice-bar');
  assert.equal(notice.hasAttribute('hidden'), false);
  assert.equal(notice.getAttribute('role'), 'status');
  assert.match(notice.textContent, /找不到侧车程序/);
  assert.equal(button.disabled, false);
});

test('the v2 data page starts the preview sidecar and follows its next reading', async (ctx) => {
  const env = installDom();
  const commands = createPreviewCommands({
    sidecar: 'transport',
    boardFixture: createBoardFixture(),
    onSidecarStarted: () => shell.update(buildRunModel(commands.buildTick())),
  });
  const board = createBoardClient(commands);
  const shell = createShell({ commands, board, preview: true });
  ctx.after(() => { shell.destroy(); env.restore(); });
  await board.refresh();
  shell.updateBoard(board.get());
  shell.update(buildRunModel(commands.buildTick()));
  shell.setActive('data');

  assert.equal(board.get().generation, 'v2');
  const card = shell.el.querySelector('.card--data-source');
  const button = shell.el.querySelector('.view--data .page-head [data-action="start-sidecar"]');
  assert.equal(button.hasAttribute('hidden'), false);
  click(button);
  await flush();
  assert.equal(commands.getSidecarMode(), 'live');
  assert.equal(card.dataset.live, 'true');
  assert.equal(button.hasAttribute('hidden'), true);
  assert.match(shell.el.querySelector('.notice-bar').textContent, /侧车进程已启动/);
});
