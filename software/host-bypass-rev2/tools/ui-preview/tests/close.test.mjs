/**
 * D4 exit guard: the explicit tray exit request path exercised without a
 * display. The real WebView2 destruction is out of reach here (that is
 * what the capability test in `src/close_capability.rs` and the manual WM_CLOSE
 * reproduction cover), but the page-side state machine is not: one request
 * shows the confirmation, a repeated exit request never closes silently, confirm
 * closes once, cancel keeps the app open, and a failed native close puts a
 * visible, actionable overlay back instead of a dead button.
 */
import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';

import { click, findButton, flush, installDom } from './dom-stub.mjs';
import { CLOSE_PHASE, createCloseGuard, decideCloseRequest } from '../../../crates/bypass-gui/frontend/close.js';
import { t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { EXIT_REQUESTED_EVENT } from '../../../crates/bypass-gui/frontend/bridge.js';

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

function closeRequest() {
  const event = {
    type: EXIT_REQUESTED_EVENT,
    defaultPrevented: false,
    preventDefault() {
      this.defaultPrevented = true;
    },
  };
  return event;
}

function setup(closeWindow) {
  const guard = createCloseGuard({ document: env.doc, t, closeWindow });
  return {
    guard,
    confirmButton: findButton(guard.el, t('close.confirmAction')),
    cancelButton: findButton(guard.el, t('close.cancel')),
  };
}

test('the close decision table cannot turn an open confirmation into a silent close', () => {
  assert.equal(decideCloseRequest(CLOSE_PHASE.idle), 'confirm');
  assert.equal(decideCloseRequest(CLOSE_PHASE.confirming), 'confirm');
  // Only a close already confirmed (or finished) may close again; this arm is
  // what a stray native request during destroy() could hit.
  assert.equal(decideCloseRequest(CLOSE_PHASE.closing), 'close');
  assert.equal(decideCloseRequest(CLOSE_PHASE.closed), 'close');
});

test('an explicit exit request shows confirmation and a repeated request cannot bypass it', async () => {
  const calls = [];
  const { guard, confirmButton } = setup(async () => {
    calls.push('close');
    return { ok: true };
  });

  const first = closeRequest();
  guard.handleCloseRequest(first);
  assert.equal(first.defaultPrevented, true, 'the page owns the close from here');
  assert.equal(guard.phase, CLOSE_PHASE.confirming);
  assert.equal(guard.el.hidden, false, 'the confirmation is visible after one click');
  assert.equal(env.doc.activeElement, confirmButton, 'the confirm action has focus');
  assert.deepEqual(calls, [], 'nothing closes before the operator confirms');

  const second = closeRequest();
  guard.handleCloseRequest(second);
  assert.equal(second.defaultPrevented, true);
  assert.equal(guard.phase, CLOSE_PHASE.confirming);
  assert.equal(guard.el.hidden, false, 'the second X click leaves the confirmation up');
  assert.equal(env.doc.activeElement, confirmButton);
  assert.deepEqual(calls, [], 'the second X click must not become a silent close');
});

test('confirming closes immediately exactly once', async () => {
  const calls = [];
  const { guard, confirmButton } = setup(async () => {
    calls.push('close');
    return { ok: true };
  });
  guard.handleCloseRequest(closeRequest());
  click(confirmButton);
  await flush();
  assert.deepEqual(calls, ['close']);
  assert.equal(guard.phase, CLOSE_PHASE.closed);
  assert.equal(guard.el.hidden, true);

  // A request that raced the destroy must not start a second close.
  guard.handleCloseRequest(closeRequest());
  await flush();
  assert.deepEqual(calls, ['close']);
});

test('cancelling leaves the app open and the guard can be opened again', async () => {
  const calls = [];
  const { guard, cancelButton } = setup(async () => {
    calls.push('close');
    return { ok: true };
  });
  guard.handleCloseRequest(closeRequest());
  click(cancelButton);
  await flush();
  assert.deepEqual(calls, []);
  assert.equal(guard.phase, CLOSE_PHASE.idle);
  assert.equal(guard.el.hidden, true);

  guard.handleCloseRequest(closeRequest());
  assert.equal(guard.phase, CLOSE_PHASE.confirming);
  assert.equal(guard.el.hidden, false, 'the next X click asks again');
});

test('Escape cancels the open confirmation and closes nothing', async () => {
  const calls = [];
  const { guard } = setup(async () => {
    calls.push('close');
    return { ok: true };
  });
  guard.handleCloseRequest(closeRequest());
  env.doc.dispatchEvent({ type: 'keydown', key: 'Escape' });
  await flush();
  assert.deepEqual(calls, []);
  assert.equal(guard.phase, CLOSE_PHASE.idle);
  assert.equal(guard.el.hidden, true);
});

test('a failed native close keeps a visible, actionable confirmation', async () => {
  let attempt = 0;
  const { guard, confirmButton } = setup(async () => {
    attempt += 1;
    return attempt === 1 ? { ok: false, error: 'destroy denied' } : { ok: true };
  });
  guard.handleCloseRequest(closeRequest());
  click(confirmButton);
  await flush();
  assert.equal(guard.phase, CLOSE_PHASE.confirming, 'the window is still here, so the guard is too');
  assert.equal(guard.el.hidden, false);
  assert.match(guard.el.textContent, /退出失败：destroy denied/);

  click(confirmButton);
  await flush();
  assert.equal(guard.phase, CLOSE_PHASE.closed);
  assert.equal(attempt, 2);
});

test('the D4 fallback wording stays in the confirmation verbatim', () => {
  const { guard } = setup(async () => ({ ok: true }));
  assert.match(guard.el.textContent, /失联兜底 20\/20\/10/);
  assert.match(guard.el.textContent, /兜底不是停止/);
  assert.match(guard.el.textContent, /按住全停 800 ms/);
  // The other D4 confirmation (disconnect) keeps the same ruling; the close
  // fix must not borrow or weaken it.
  const disconnect = t('view.control.connect.confirmBody');
  assert.match(disconnect, /失联兜底 20\/20\/10/);
  assert.match(disconnect, /兜底不是停止/);
});
