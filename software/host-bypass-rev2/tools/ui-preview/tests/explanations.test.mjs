import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { makeTick } from '../fixture.js';
import { click, findButton, flush, installDom } from './dom-stub.mjs';
import { createDisplayPrefs, PREFS_STORAGE_KEY, PREFS_VERSION } from '../../../crates/bypass-gui/frontend/prefs.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';
import { createControlView } from '../../../crates/bypass-gui/frontend/views/control.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createCloseGuard, CLOSE_PHASE } from '../../../crates/bypass-gui/frontend/close.js';
import { t } from '../../../crates/bypass-gui/frontend/i18n/index.js';

let env;
beforeEach(() => { env = installDom(); });
afterEach(() => { env.restore(); });

function model(options = {}) {
  const tick = makeTick({ authority: { armed: true }, ...options });
  return buildRunModel(tick, { history: [tick] });
}

function mount() {
  const calls = [];
  const prefs = createDisplayPrefs({ storage: null });
  const shell = createShell({ prefs, onOpenDrawer() {}, commands: { async invoke(name, args) { calls.push({ name, args }); return { ok: true, value: 'ok' }; } } });
  shell.update(model());
  return { shell, prefs, calls };
}

test('existing v2 preferences default hover help on and preserve the new choice through storage', () => {
  const map = new Map([[PREFS_STORAGE_KEY, JSON.stringify({ version: PREFS_VERSION, showExplanatoryText: false })]]);
  const storage = { getItem: key => map.get(key) ?? null, setItem: (key, value) => map.set(key, value) };
  const prefs = createDisplayPrefs({ storage });
  assert.equal(prefs.get().showHoverHelp, true);
  assert.equal(prefs.get().showExplanatoryText, false);
  prefs.update({ showHoverHelp: false });
  assert.equal(createDisplayPrefs({ storage }).get().showHoverHelp, false);
  prefs.reset();
  assert.equal(prefs.get().showHoverHelp, true);
  assert.equal(prefs.get().showExplanatoryText, true);
});

test('heading hover has a delay, carries safety prose and dismisses with Escape without sending', () => {
  const { shell, prefs, calls } = mount();
  try {
    prefs.update({ showExplanatoryText: false });
    const heading = shell.el.querySelector('.card--stop .card-head');
    const tooltip = env.doc.body.querySelector('.explanation-tooltip');
    heading.dispatchEvent({ type: 'pointerenter' });
    env.clock.advance(299);
    assert.equal(tooltip.hidden, true);
    env.clock.advance(1);
    assert.equal(tooltip.hidden, false);
    assert.match(tooltip.textContent, /800 ms/);
    assert.match(tooltip.textContent, /锁存/);
    assert.equal(heading.querySelector('.explanation-help').getAttribute('aria-expanded'), 'true');
    env.doc.dispatchEvent({ type: 'keydown', key: 'Escape' });
    assert.equal(tooltip.hidden, true);
    assert.deepEqual(calls, []);
  } finally { shell.destroy(); }
});

test('help remains hoverable, supports keyboard focus and obeys both display preferences', () => {
  const { shell, prefs } = mount();
  try {
    const heading = shell.el.querySelector('.card--apply .card-head');
    const button = heading.querySelector('.explanation-help');
    const tooltip = env.doc.body.querySelector('.explanation-tooltip');
    button.dispatchEvent({ type: 'focus' });
    assert.equal(tooltip.hidden, true, 'prose is already visible');
    prefs.update({ showExplanatoryText: false });
    const confirmation = shell.el.querySelector('.control-confirm-body').textContent;
    click(shell.el.querySelector('.card--connect .explanation-help'));
    assert.equal(tooltip.textContent.includes(confirmation), false, 'closed confirmations do not leak into parent help');
    env.doc.dispatchEvent({ type: 'keydown', key: 'Escape' });
    button.dispatchEvent({ type: 'focus' });
    assert.equal(tooltip.hidden, false);
    assert.match(tooltip.textContent, /INA/);
    heading.dispatchEvent({ type: 'pointerleave' });
    env.clock.advance(100);
    tooltip.dispatchEvent({ type: 'pointerenter' });
    env.clock.advance(500);
    assert.equal(tooltip.hidden, false, 'the notes can be read while hovering the tooltip');
    tooltip.dispatchEvent({ type: 'pointerleave' });
    env.clock.advance(180);
    assert.equal(tooltip.hidden, true);
    click(button);
    assert.equal(tooltip.hidden, false);
    prefs.update({ showHoverHelp: false });
    assert.equal(tooltip.hidden, true);
    click(button);
    assert.equal(tooltip.hidden, true);
    assert.equal(shell.el.dataset.hoverHelp, 'false');
    prefs.update({ showHoverHelp: true, showExplanatoryText: true });
    assert.equal(tooltip.hidden, true);
  } finally { shell.destroy(); }
});

test('compact prose and close-dialog help preserve the confirmation state machine', async () => {
  const { shell, prefs } = mount();
  let closes = 0;
  const guard = createCloseGuard({ document: env.doc, t, closeWindow: async () => { closes += 1; return { ok: true }; } });
  shell.refreshExplanations(guard.el);
  try {
    prefs.update({ showExplanatoryText: false });
    guard.handleCloseRequest({ preventDefault() {} });
    guard.handleCloseRequest({ preventDefault() {} });
    assert.equal(guard.phase, CLOSE_PHASE.confirming);
    assert.equal(closes, 0);
    assert.equal(guard.el.querySelector('.close-guard-body').dataset.explain, 'true');
    click(guard.el.querySelector('.explanation-help'));
    assert.match(env.doc.body.querySelector('.explanation-tooltip').textContent, /兜底不是停止/);
    click(findButton(guard.el, t('close.confirmAction')));
    await flush();
    assert.equal(closes, 1);
    assert.equal(guard.phase, CLOSE_PHASE.closed);
  } finally { shell.destroy(); }
});

test('output switches expose checked state, retain operator intent across telemetry and only send on Apply', async () => {
  const calls = [];
  const view = createControlView({ commands: { async invoke(name, args) { calls.push({ name, args }); return { ok: true, value: 'ok' }; } } });
  try {
    view.update(model());
    const switches = ['a', 'b', 'fan'].map(channel => view.el.querySelector(`#control-sw-${channel}`));
    for (const input of switches) {
      assert.equal(input.getAttribute('role'), 'switch');
      assert.equal(input.getAttribute('aria-checked'), 'true');
      assert.ok(input.parentNode.querySelector('.pref-switch'));
    }
    for (const index of [0, 2]) {
      switches[index].checked = false;
      switches[index].dispatchEvent({ type: 'change' });
      assert.equal(switches[index].getAttribute('aria-checked'), 'false');
    }
    view.update(model());
    assert.deepEqual(switches.map(input => input.checked), [false, true, false]);
    assert.deepEqual(calls, [], 'switch changes and fresh telemetry never invoke a command');
    click(findButton(view.el, '应用设定'));
    await flush();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].name, 'apply');
    assert.equal(calls[0].args.cmd.switches, 2);
  } finally { view.destroy(); }
});

test('destroy cancels scheduled help and removes its global presentation state', () => {
  const { shell, prefs } = mount();
  prefs.update({ showExplanatoryText: false });
  shell.el.querySelector('.card--stop .card-head').dispatchEvent({ type: 'pointerenter' });
  shell.destroy();
  env.clock.advance(1000);
  assert.equal(env.doc.body.querySelector('.explanation-tooltip'), null);
  assert.equal(env.doc.body.dataset.explanations, undefined);
  assert.equal(env.doc.body.dataset.hoverHelp, undefined);
});

test('turning only hover help off enables the display preference reset', () => {
  const { shell, prefs, calls } = mount();
  try {
    shell.setActive('settings');
    const reset = shell.el.querySelector('.card--settings-storage .button');
    assert.equal(reset.disabled, true);
    prefs.update({ showHoverHelp: false });
    assert.equal(reset.disabled, false);
    click(reset);
    assert.equal(prefs.get().showHoverHelp, true);
    assert.equal(reset.disabled, true);
    assert.deepEqual(calls, []);
  } finally { shell.destroy(); }
});
