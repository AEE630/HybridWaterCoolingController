import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { makeTick } from '../fixture.js';
import { click, findButton, flush, installDom } from './dom-stub.mjs';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { operatorGuide } from '../../../crates/bypass-gui/frontend/selectors/workflow.js';
import { createControlView } from '../../../crates/bypass-gui/frontend/views/control.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';

let env;
beforeEach(() => { env = installDom(); });
afterEach(() => { env.restore(); });

function model(options = {}) {
  const tick = makeTick(options);
  return buildRunModel(tick, { history: [tick] });
}

function commandsWith(handler = () => ({ ok: true, value: 'ok' })) {
  const calls = [];
  return { calls, async invoke(name, args) { calls.push({ name, args }); return handler(name, args); } };
}

test('the overview offers connection, protection and diagnostics before output adjustment', () => {
  assert.equal(operatorGuide(null), 'connect');
  assert.equal(operatorGuide(model({ connected: false })), 'connect');
  assert.equal(operatorGuide(model({ telemetry: { oc_latched: true } })), 'stop');
  assert.equal(operatorGuide(model({ link: { stale: true }, telemetry: { age_ms: 3000 } })), 'inspect');
  assert.equal(operatorGuide(model({ telemetry: null })), 'inspect');
  assert.equal(operatorGuide(model({ authority: { armed: true, effect_verdict: 'contradicted' } })), 'inspect');
  assert.equal(operatorGuide(model()), 'authority');
  assert.equal(operatorGuide(model({ authority: { armed: true, released: true } })), 'authority');
  assert.equal(operatorGuide(model({ authority: { armed: true } })), 'adjust');
});

test('overview and workflow actions navigate and focus without sending commands', () => {
  const commands = commandsWith();
  const shell = createShell({ commands, onOpenDrawer() {} });
  try {
    shell.update(model({ connected: false }));
    click(shell.el.querySelector('[data-action="guide"]'));
    assert.equal(shell.getActive(), 'control');
    assert.equal(env.doc.activeElement.id, 'control-section-connect');
    click(shell.el.querySelector('[data-step="apply"]'));
    assert.equal(env.doc.activeElement.id, 'control-section-apply');
    shell.setActive('run');
    shell.update(model({ telemetry: { oc_latched: true } }));
    click(shell.el.querySelector('[data-action="guide"]'));
    assert.equal(env.doc.activeElement.id, 'control-section-stop');
    shell.setActive('run');
    click(findButton(shell.el, '查看趋势'));
    assert.equal(shell.getActive(), 'data');
    shell.setActive('control');
    click(findButton(shell.el, '调整参数 ↗'));
    assert.equal(shell.getActive(), 'settings');
    assert.equal(env.doc.activeElement.id, 'settings-auto-params');
    assert.deepEqual(commands.calls, [], 'guidance must never connect, arm or apply');
  } finally { shell.destroy(); }
});

test('each page restores its own scroll position and targeted navigation still focuses its destination', () => {
  const shell = createShell({ commands: commandsWith(), onOpenDrawer() {} });
  try {
    shell.update(model());
    const scroller = shell.el.querySelector('.workarea');
    scroller.scrollTop = 340;
    shell.setActive('control');
    assert.equal(scroller.scrollTop, 0);
    scroller.scrollTop = 620;
    shell.setActive('run');
    assert.equal(scroller.scrollTop, 340);
    shell.setActive('control');
    assert.equal(scroller.scrollTop, 620);
    shell.setActive('control', 'authority');
    assert.equal(env.doc.activeElement.id, 'control-section-authority');
  } finally { shell.destroy(); }
});

test('manual tabs retain drafts on the same connection and adopt the confirmed value on another port', () => {
  const commands = commandsWith();
  const shell = createShell({ commands, onOpenDrawer() {} });
  try {
    shell.update(model({ link: { port: 'COM6' }, authority: { armed: true } }));
    shell.setActive('control');
    const manual = shell.el.querySelector('#control-tab-manual');
    const operation = shell.el.querySelector('#control-tab-operation');
    click(manual);
    assert.equal(manual.getAttribute('aria-selected'), 'true');
    const pump = shell.el.querySelector('#control-duty-a');
    pump.value = '55';
    pump.dispatchEvent({ type: 'input' });
    click(operation);
    assert.equal(shell.el.querySelector('#control-panel-manual').hidden, true);
    click(manual);
    assert.equal(pump.value, '55');
    shell.update(model({
      link: { port: 'COM7' }, authority: { armed: true },
      command: { pump_a: 30, pump_b: 30, fan: 20, switches: 7, seq: 1, self_test: false },
      telemetry: { applied_pump_a_duty: 30, applied_pump_b_duty: 30, applied_fan_duty: 20,
        sw_pump_a: true, sw_pump_b: true, sw_fan: true },
    }));
    assert.equal(pump.value, '30');
    assert.equal(shell.el.querySelector('#control-sw-a').checked, true);
    assert.deepEqual(commands.calls, []);
  } finally { shell.destroy(); }
});

test('choosing an enumerated port only fills the form; Enter connects once with explicit parameters', async () => {
  const commands = commandsWith(name => ({ ok: true, value: name === 'list_ports' ? ['COM7', 'COM9'] : 'ok' }));
  const view = createControlView({ commands });
  try {
    view.update(model({ connected: false }));
    assert.deepEqual(commands.calls, [], 'mounting does not enumerate or connect');
    click(findButton(view.el, '枚举端口'));
    await flush();
    const choice = view.el.querySelector('[data-port="COM9"]');
    assert.ok(choice);
    click(choice);
    assert.equal(view.el.querySelector('#control-port').value, 'COM9');
    assert.equal(choice.getAttribute('aria-pressed'), 'true');
    assert.deepEqual(commands.calls.map(call => call.name), ['list_ports']);
    view.el.querySelector('#control-port').dispatchEvent({ type: 'keydown', key: 'Enter' });
    await flush();
    assert.deepEqual(commands.calls[1], { name: 'connect', args: { port: 'COM9', baud: 115200 } });
    view.update(model());
    assert.equal(view.el.querySelector('#control-port').disabled, true);
    assert.equal(choice.disabled, true);
  } finally { view.destroy(); }
});

test('typing validates immediately, and invalid baud or composing Enter cannot connect', async () => {
  const commands = commandsWith();
  const view = createControlView({ commands });
  try {
    view.update(model({ connected: false }));
    const port = view.el.querySelector('#control-port');
    const baud = view.el.querySelector('#control-baud');
    const connect = findButton(view.el, '连接');
    assert.equal(connect.disabled, true);
    port.value = 'COM4';
    port.dispatchEvent({ type: 'input' });
    assert.equal(connect.disabled, false);
    baud.value = '-1';
    baud.dispatchEvent({ type: 'input' });
    assert.equal(connect.disabled, true);
    port.dispatchEvent({ type: 'keydown', key: 'Enter' });
    baud.value = '115200';
    baud.dispatchEvent({ type: 'input' });
    port.dispatchEvent({ type: 'keydown', key: 'Enter', isComposing: true });
    port.dispatchEvent({ type: 'keydown', key: 'Enter', repeat: true });
    await flush();
    assert.deepEqual(commands.calls, []);
  } finally { view.destroy(); }
});

test('enumeration errors clear obsolete choices and a pending enumeration locks the form', async () => {
  let resolvePorts;
  let round = 0;
  const commands = commandsWith(() => ++round === 1
    ? { ok: true, value: ['COM7'] }
    : new Promise(resolve => { resolvePorts = resolve; }));
  const view = createControlView({ commands });
  try {
    view.update(model({ connected: false }));
    const refresh = findButton(view.el, '枚举端口');
    click(refresh);
    await flush();
    assert.equal(view.el.querySelector('.port-choices').hidden, false);
    click(refresh);
    assert.equal(view.el.querySelector('#control-port').disabled, true);
    assert.equal(view.el.querySelector('[data-port="COM7"]').disabled, true);
    resolvePorts({ ok: false, error: 'enumeration unavailable' });
    await flush();
    assert.equal(view.el.querySelector('.port-choices').hidden, true);
    assert.equal(view.el.querySelector('[data-port="COM7"]'), null);
    assert.equal(view.el.querySelector('#control-port').disabled, false);
    assert.match(view.el.textContent, /enumeration unavailable/);
  } finally { view.destroy(); }
});

test('connection disclosure follows link transitions while ticks preserve an explicit disclosure choice', () => {
  const view = createControlView({ commands: commandsWith() });
  try {
    view.update(model({ connected: false }));
    const details = view.el.querySelector('.connection-details');
    assert.equal(details.open, true);
    view.update(model());
    assert.equal(details.open, false);
    details.open = true;
    view.update(model());
    assert.equal(details.open, true);
    assert.equal(view.el.querySelector('[data-step="authority"]').getAttribute('aria-current'), 'step');
    view.update(model({ authority: { armed: true } }));
    assert.equal(view.el.querySelector('[data-step="apply"]').getAttribute('aria-current'), 'step');
    view.update(model({ connected: false }));
    assert.equal(details.open, true);
  } finally { view.destroy(); }
});
