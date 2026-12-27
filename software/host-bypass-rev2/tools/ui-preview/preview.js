/**
 * Browser preview harness (TEST-ONLY). It mounts the REAL store, selectors and
 * views with a contract-shaped fixture and a simulated command surface — not a
 * second implementation of the product. The Tauri entry (`frontend/app.js`) is
 * the only production entry; this file is outside `frontendDist` and is never
 * bundled or shipped.
 */
import { createStore } from '../../crates/bypass-gui/frontend/store.js';
import { createApp } from '../../crates/bypass-gui/frontend/main.js';
import { createBoardClient } from '../../crates/bypass-gui/frontend/board.js';
import { createBoardConfirmation } from '../../crates/bypass-gui/frontend/views/board-confirm.js';
import { createPreviewCommands, PREVIEW_SIDECAR_MODES } from './preview-commands.js';
import { createBoardFixture, makeBoardStatus } from './board-fixture.js';

const params = new URLSearchParams(window.location.search);
const startDisconnected = params.get('state') === 'disconnected';
const startView = params.get('view');
const startSidecar = params.get('sidecar');
// TEST-ONLY: `?flow_k=900` applies a non-factory pulse constant so a screenshot can
// show the calibrated flow readout and its badge without touching auto-params.json.
const startFlowK = Number(params.get('flow_k'));

const boardFixture = params.get('board') === 'v2' ? createBoardFixture(makeBoardStatus({
  power: { vbus: 3, edge_ms: 500, last_low_ms: 6200, age_ms: 50, state: 3,
    shutdown_id: '000000000000002A', stage: 5,
    passed: 7, invalid: 0, stalled: 0, boot_reason: 3, stop_reason: 2, delta_ma: [360, 350, 115] },
  boot_result: 'onboard',
})) : null;
const startup = { login: false, sidecar: false, device: null };
const commands = createPreviewCommands({ connected: !startDisconnected, boardFixture, onConnection, onSidecarStarted });
const board = boardFixture && createBoardClient(commands);
if (board) createBoardConfirmation(board);
if (startSidecar && PREVIEW_SIDECAR_MODES.includes(startSidecar)) commands.setSidecarMode(startSidecar);
// TEST-ONLY: `?switches=0x00` pins the simulated board echo so a screenshot can
// show "command on / board off" without touching a checkbox.
const boardSwitches = params.get('switches');
if (boardSwitches !== null) commands.setBoardSwitches(boardSwitches);
const store = createStore({ capacity: 6001 });
const app = createApp({
  store,
  environment: { tauri: true, preview: true },
  commands,
  board,
  updateCommands: {
    async invoke(name, { kind, change } = {}) {
      if (name === 'startup_settings') {
        if (change?.key === 'power') startup.device = change.enabled ? change.device : null;
        else if (change) startup[change.key] = change.enabled;
        return { ok: true, value: { ...startup } };
      }
      if (name === 'update_status') {
        return { ok: true, value: { configured: true, software_version: '0.1.0', software_installable: true } };
      }
      if (name === 'check_update') {
        if (kind === 'sidecar') return { ok: true, value: { current: '', available: '0.1.1' } };
        return { ok: true, value: kind === 'software'
          ? { current: '0.1.0', available: '0.2.0' }
          : { current: '0.2.0', available: '0.2.1' } };
      }
      return { ok: false, error: 'update_preview' };
    },
  },
});
app.start();
// The same boot-time read the Tauri entry performs: engine_mode carries the stored
// calibration snapshot. The preview adapter answers the factory snapshot.
commands.invoke('engine_mode', {}).then(async (mode) => {
  if (mode && mode.ok && mode.value && mode.value.calibration) {
    app.calibration.adoptSnapshot(mode.value.calibration);
    if (Number.isInteger(startFlowK) && startFlowK !== 450) {
      const current = mode.value.calibration;
      const saved = await commands.invoke('set_host_auto', {
        params: current.params,
        calibration: { ...current.sensors, flow_k_ppl: startFlowK },
      });
      if (saved && saved.ok && saved.value) app.calibration.adoptSnapshot(saved.value);
    }
  }
});
app.setEngineMode({
  engine: 'mock',
  mock: true,
  selected_by: 'UI 预览夹具（浏览器）：test-only，合成数据，不是板卡证据',
  tick_period_ms: 50,
  emit_errors: 0,
});
if (startView && ['run', 'control', 'data', 'diagnostics', 'settings'].includes(startView)) {
  app.navigate(startView);
}

const pauseButton = document.getElementById('preview-pause');
const disconnectButton = document.getElementById('preview-disconnect');
const resetButton = document.getElementById('preview-reset');
const sidecarSelect = document.getElementById('preview-sidecar');
const output = document.getElementById('preview-output');

let timer = null;
let paused = startDisconnected;

const toolbar = document.querySelector('.preview-toolbar');
if (params.get('chrome') === 'off' && toolbar) toolbar.hidden = true;

const SIDECAR_LABELS = {
  live: '侧车 live',
  stale: '侧车 过期（age 4 s）',
  transport: '侧车 transport',
  never_tried: '侧车 未尝试',
  driver_missing: '侧车 驱动缺失',
  not_permitted: '侧车 无权限',
};

if (sidecarSelect) {
  sidecarSelect.replaceChildren(
    ...PREVIEW_SIDECAR_MODES.map((mode) => {
      const option = document.createElement('option');
      option.value = mode;
      option.textContent = SIDECAR_LABELS[mode] || mode;
      return option;
    }),
  );
  sidecarSelect.value = commands.getSidecarMode();
  sidecarSelect.addEventListener('change', () => {
    commands.setSidecarMode(sidecarSelect.value);
    tickOnce();
  });
}

function tickOnce() {
  store.ingest(commands.buildTick({ producedAt: Date.now() }));
  if (board) {
    boardFixture.advance();
    void board.refresh();
  }
}

function onSidecarStarted() {
  if (sidecarSelect) sidecarSelect.value = commands.getSidecarMode();
  tickOnce();
}

function startTimer() {
  if (timer !== null) return;
  timer = window.setInterval(tickOnce, 50);
}

function stopTimer() {
  if (timer === null) return;
  window.clearInterval(timer);
  timer = null;
}

function updateToolbar() {
  pauseButton.textContent = paused ? '继续' : '暂停';
  pauseButton.setAttribute('aria-pressed', paused ? 'true' : 'false');
  disconnectButton.textContent = commands.connected ? '断开夹具' : '恢复连接';
  disconnectButton.setAttribute('aria-pressed', commands.connected ? 'false' : 'true');
}

function pause() {
  paused = true;
  stopTimer();
  updateToolbar();
}

function resume() {
  if (!commands.connected) {
    resetSession();
    return;
  }
  paused = false;
  startTimer();
  updateToolbar();
}

async function disconnect() {
  if (commands.connected) {
    await commands.invoke('disconnect');
  } else pause();
}

async function resetSession() {
  const port = commands.session.port || 'COM6';
  await commands.invoke('connect', { port, baud: commands.session.baud || 115200 });
}

function onConnection(connected) {
  tickOnce();
  if (!connected) { pause(); return; }
  paused = false;
  startTimer();
  updateToolbar();
}

pauseButton.addEventListener('click', () => (paused ? resume() : pause()));
disconnectButton.addEventListener('click', () => {
  if (commands.connected) disconnect();
  else resetSession();
});
resetButton.addEventListener('click', () => resetSession());

function updateOutput() {
  const { meta } = store.getState();
  output.textContent = `${window.innerWidth}×${window.innerHeight} · 已接收 ${meta.receivedTicks} 拍 · ${meta.gap} 拍缺口`;
}

window.setInterval(updateOutput, 500);

tickOnce();
if (!startDisconnected) startTimer();
updateToolbar();
updateOutput();

// Test hook for the preview only (not shipped in the Tauri frontend).
window.__bypassPreview = {
  store,
  app,
  commands,
  tickOnce,
  pause,
  resume,
  disconnect,
  resetSession,
  calibration: app.calibration,
  get mode() {
    return {
      connected: commands.connected,
      paused,
      sidecar: commands.getSidecarMode(),
      authority: { ...commands.session.authority },
      command: commands.session.command ? { ...commands.session.command } : null,
      feedforward: { ...commands.session.feedforward },
      calibration: { ...commands.session.calibration },
      hostAuto: { ...commands.session.hostAuto },
      autoError: commands.session.autoError,
    };
  },
};
