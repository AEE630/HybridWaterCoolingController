/**
 * Tauri entry. `bypass://tick` is the only telemetry event; the tray Exit request
 * is UI lifecycle only. Commands go through the one
 * bridge (`bridge.invoke`). In a plain browser `available` is false, no command
 * object is handed to the shell, and the page draws no synthetic data.
 */
import { createTauriBridge } from './bridge.js';
import { createBoardClient } from './board.js';
import { createBoardConfirmation } from './views/board-confirm.js';
import { createCalibrationStore } from './calibration.js';
import { createCloseGuard } from './close.js';
import { t } from './i18n/index.js';
import { createApp } from './main.js';
import { loadProgramSettings } from './program-settings.js';
import { createStore } from './store.js';

const store = createStore();
const bridge = createTauriBridge();
let app;
let settingsError;
const storage = bridge.available ? await loadProgramSettings(bridge, (error) => {
  settingsError = error;
  app?.showNotice(t('view.settings.storage.error', { error }), 'warn', { sticky: true });
}) : undefined;
const board = bridge.available ? createBoardClient(bridge) : null;
if (board) createBoardConfirmation(board);
// The calibration read path is the existing read-only `engine_mode` payload at boot and the
// flat `set_host_auto` reply after a save; the write path is the approved 17th command
// `set_host_auto`. There is no calibration tick key and no separate calibration command.
const calibration = createCalibrationStore({
  invoke: bridge.available ? (name, args) => bridge.invoke(name, args) : null,
});
app = createApp({
  store,
  environment: { tauri: bridge.available, preview: false },
  commands: bridge.available ? bridge : null,
  updateCommands: bridge.available ? bridge : null,
  calibration,
  board,
  storage,
});
app.start();
if (settingsError) app.showNotice(t('view.settings.storage.error', { error: settingsError }), 'warn', { sticky: true });
if (board) {
  void board.refresh();
  const statusTimer = window.setInterval(board.refresh, 200);
  window.addEventListener('pagehide', () => window.clearInterval(statusTimer), { once: true });
}

// Window X is handled natively: hide to tray, keep all Rust work running.
// Only the explicit tray Exit action opens this guard. Confirmed Exit still
// destroys the host window and lets the existing logger/engine cleanup run.
let exitingConfirmed = false;
const closeGuard =
  bridge.available && bridge.windowApi
    ? createCloseGuard({
        document,
        t,
        boardGeneration: () => board?.get()?.generation,
        closeWindow: async () => {
          const updating = await bridge.invoke('update_status');
          if (updating.ok && updating.value?.progress) {
            app.showNotice(t('update.busyExit'), 'warn');
            return { ok: false, error: t('update.busyExit') };
          }
          await storage?.flush();
          exitingConfirmed = true;
          const result = await bridge.closeWindow();
          if (!result || !result.ok) exitingConfirmed = false;
          return result;
        },
      })
    : null;

if (closeGuard) {
  app.refreshExplanations(closeGuard.el);
  bridge.onExitRequested((event) => closeGuard.handleCloseRequest(event)).then((unlisten) => {
    if (typeof unlisten !== 'function') {
      app.showNotice(t('tray.unavailable'), 'warn', { sticky: true });
    }
  });
}

// Keep the existing reload protection while connected. Native window X hides
// without unloading the page; a page reload can discard frontend edits but
// does not quit the Rust controller. Let Chromium show its standard warning.
window.addEventListener('beforeunload', (event) => {
  if (exitingConfirmed || !bridge.available) return;
  const { snapshot } = store.getState();
  if (snapshot && snapshot.link && snapshot.link.open === true) {
    event.preventDefault();
    event.returnValue = '';
  }
});

async function boot() {
  if (!bridge.available) {
    app.showNotice(t('env.browser.body'), 'warn', { sticky: true });
    return;
  }

  const mode = await bridge.engineMode();
  if (mode && !mode.error) {
    app.setEngineMode(mode);
    // `engine_mode.calibration` is the boot-time read path. There is no calibration/tick
    // key: later changes arrive only in the flat `set_host_auto` reply.
    if (mode.calibration) calibration.adoptSnapshot(mode.calibration);
  } else {
    app.showNotice(t('env.engineError', { message: (mode && mode.error) || bridge.lastError || '—' }), 'warn', {
      sticky: true,
    });
  }

  const unlisten = await bridge.subscribeTicks((payload) => {
    // The sixteen-key tick carries no calibration and no auto state; calibration is read
    // from `engine_mode`/`set_host_auto` only.
    store.ingest(payload);
  });
  if (typeof unlisten !== 'function') {
    app.showNotice(t('env.listenError', { message: bridge.lastError || '—' }), 'warn', { sticky: true });
  } else {
    app.setEnvironment({ listening: true });
  }
}

boot().catch((error) => {
  // Never an unhandled rejection / console error: the shell states the failure.
  app.showNotice(t('env.engineError', { message: String(error) }), 'warn', { sticky: true });
});
