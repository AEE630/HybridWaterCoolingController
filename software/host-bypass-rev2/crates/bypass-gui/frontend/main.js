/**
 * Composition root. It owns the render cadence, the drawer wiring and the
 * keyboard shortcuts; the Tauri entry (`app.js`) and the browser preview both
 * mount through this function so the preview reuses the real views.
 */
import { createCalibrationStore } from './calibration.js';
import { buildDrawerModel } from './selectors/drawer.js';
import { buildRunModel } from './selectors/run.js';
import { createDisplayPrefs } from './prefs.js';
import { createAutoPresets } from './presets.js';
import { createDrawer } from './views/drawer.js';
import { createShell } from './views/shell.js';

const VIEW_BY_DIGIT = { '1': 'run', '2': 'control', '3': 'data', '4': 'diagnostics' };

function isTypingTarget(target) {
  if (!target || !(target instanceof Element)) return false;
  const tag = target.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable;
}

export function createApp({
  store,
  environment = {},
  commands = null,
  doc = document,
  win = window,
  prefs = null,
  storage = undefined,
  calibration = null,
  presets = null,
  board = null,
  updateCommands = null,
}) {
  const root = doc.getElementById('app');
  if (!root) throw new Error('missing #app root');

  // Display preferences are UI-only. When no store is injected (tests, direct
  // shell mounts) the same localStorage-backed store is still the one source.
  const preferences =
    prefs && typeof prefs.get === 'function' && typeof prefs.subscribe === 'function'
      ? prefs
      : createDisplayPrefs({ storage });

  // The calibration store is memory-only until Rust answers: `set_host_auto` is the only
  // writer, and the read path is `engine_mode.calibration` plus the flat reply to that
  // command. There is no calibration tick key. In a plain browser test the injected store
  // stands in for that backend.
  const calibrationStore =
    calibration && typeof calibration.get === 'function' && typeof calibration.subscribe === 'function'
      ? calibration
      : createCalibrationStore({
          invoke:
            commands && typeof commands.invoke === 'function'
              ? (name, args) => commands.invoke(name, args)
              : null,
        });

  const state = {
    environment: { tauri: true, preview: false, ...environment },
    engineMode: null,
    lastModel: null,
  };
  const presetStore = presets || createAutoPresets({ storage });

  let drawer = null;
  let unsubscribe = null;
  let scheduled = false;
  let destroyed = false;
  // F8 is the keyboard twin of the pointer hold. The key state survives a
  // refusal (busy / not armed): repeats and later renders retry while the key
  // is still down, and the 800 ms count starts as soon as the gate opens.
  let f8Down = false;
  let f8Consumed = false;

  const shell = createShell({
    onOpenDrawer: (trigger) => openDrawer(trigger),
    onNoticeClose: () => {},
    onExitService: () => shell.exitService(),
    commands,
    updateCommands,
    preview: state.environment.preview === true,
    prefs: preferences,
    calibration: calibrationStore,
    presets: presetStore,
    board,
    // M4-S8: the settings page's "refresh status" reuses the existing read-only
    // `engine_mode`; no 18th command and no new event. A preview with no command
    // bridge gets no callback, so the card says "no status" without a false failure.
    onRefreshLogging:
      commands && typeof commands.engineMode === 'function'
        ? async () => {
            const mode = await commands.engineMode();
            if (!mode || mode.error) {
              return { error: (mode && mode.error) || 'engine_mode failed' };
            }
            state.engineMode = mode;
            if (mode.calibration) calibrationStore.adoptSnapshot(mode.calibration);
            scheduleRender();
            return mode.logging || null;
          }
        : null,
  });

  drawer = createDrawer({ onClose: () => closeDrawer() });
  root.replaceChildren(shell.el, drawer.scrim, drawer.el);
  shell.refreshExplanations(drawer.el);

  // The record window is persisted by the prefs store but re-rendered here:
  // the model is rebuilt so every data-page chart switches window together,
  // not just the control that changed.
  let prefsWindowSeconds = preferences.get().recordWindowSeconds;
  const unsubscribePrefs = preferences.subscribe((next) => {
    if (next.recordWindowSeconds === prefsWindowSeconds) return;
    prefsWindowSeconds = next.recordWindowSeconds;
    scheduleRender();
  });
  // A saved or adopted calibration changes what the data charts plot, so the
  // model must be rebuilt with the new sensor offsets (not just the form).
  const unsubscribeCalibration = calibrationStore.subscribe(() => scheduleRender());

  const raf =
    typeof win.requestAnimationFrame === 'function'
      ? (callback) => win.requestAnimationFrame(callback)
      : (callback) => win.setTimeout(callback, 16);
  const cancelRaf =
    typeof win.cancelAnimationFrame === 'function' ? (id) => win.cancelAnimationFrame(id) : (id) => win.clearTimeout(id);

  function currentDrawerModel() {
    const { snapshot, meta } = store.getState();
    return buildDrawerModel(snapshot, { history: store.getHistory(), meta, engineMode: state.engineMode });
  }

  function render() {
    if (destroyed) return;
    const { snapshot, meta } = store.getState();
    const model = buildRunModel(snapshot, {
      meta,
      history: store.getHistory(),
      historyTimeOrdered: store.isHistoryTimeOrdered?.(),
      engineMode: state.engineMode,
      environment: state.environment,
      recordWindowSeconds: preferences.get().recordWindowSeconds,
      calibration: calibrationStore.get(),
    });
    state.lastModel = model;
    shell.update(model);
    // An F8 press that was refused (busy, not armed) keeps retrying; the first
    // model that opens the gate starts the hold without a release/re-press.
    tryF8Hold();
    if (drawer.isOpen()) drawer.update(currentDrawerModel());
  }

  function scheduleRender() {
    if (scheduled || destroyed) return;
    scheduled = true;
    let finished = false;
    let rafId = 0;
    let timerId = 0;
    const flush = () => {
      if (finished) return;
      finished = true;
      scheduled = false;
      if (rafId) cancelRaf(rafId);
      if (timerId) win.clearTimeout(timerId);
      render();
    };
    // rAF pauses in a hidden/background window. The timer is a safety net so a
    // minimized debug window or a background preview cannot freeze on an old
    // snapshot; whichever fires first wins and cancels the other.
    if (!doc.hidden) rafId = raf(flush);
    timerId = win.setTimeout(flush, doc.hidden ? 150 : 80);
  }

  function openDrawer(trigger) {
    drawer.update(currentDrawerModel());
    shell.refreshExplanations(drawer.el);
    drawer.open(trigger);
    shell.setDrawerOpen(true);
  }

  function closeDrawer() {
    if (!drawer.isOpen()) return;
    drawer.close();
    shell.setDrawerOpen(false);
  }

  function toggleDrawer(trigger) {
    if (drawer.isOpen()) closeDrawer();
    else openDrawer(trigger);
  }

  function navigate(id) {
    shell.setActive(id);
  }

  function tryF8Hold() {
    if (!f8Down || f8Consumed) return;
    if (shell.beginStopHold('f8')) f8Consumed = true;
  }

  function onKeydown(event) {
    if (event.defaultPrevented) return;
    if (event.key === 'F8') {
      // D4 all-stop: F8 is the keyboard twin of holding the pointer on the
      // control-view button. A tap does nothing; 800 ms of hold sends apply.
      // It stays live while a duty field has focus — a safety gesture must not
      // depend on where the caret is.
      event.preventDefault();
      if (!f8Down) {
        f8Down = true;
        f8Consumed = false;
      }
      tryF8Hold();
      return;
    }
    if (isTypingTarget(event.target)) return;
    if (event.altKey && !event.ctrlKey && !event.metaKey && VIEW_BY_DIGIT[event.key]) {
      event.preventDefault();
      navigate(VIEW_BY_DIGIT[event.key]);
      const button = shell.el.querySelector(`.nav-item[data-view="${VIEW_BY_DIGIT[event.key]}"]`);
      if (button) button.focus({ preventScroll: true });
      return;
    }
    if (event.ctrlKey && !event.altKey && (event.key === 'l' || event.key === 'L')) {
      event.preventDefault();
      toggleDrawer(null);
      return;
    }
    if (event.key === 'Escape') {
      if (drawer.isOpen()) {
        event.preventDefault();
        closeDrawer();
      } else {
        shell.hideNotice();
      }
    }
  }

  function onKeyup(event) {
    if (event.key === 'F8') {
      f8Down = false;
      f8Consumed = false;
      shell.cancelStopHold('f8');
    }
  }

  function onBlur() {
    f8Down = false;
    f8Consumed = false;
    shell.cancelStopHold();
  }

  function start() {
    doc.addEventListener('keydown', onKeydown);
    doc.addEventListener('keyup', onKeyup);
    doc.addEventListener('visibilitychange', scheduleRender);
    win.addEventListener('blur', onBlur);
    unsubscribe = store.subscribe(scheduleRender);
    if (board) shell.updateBoard(board.get());
    render();
    return app;
  }

  function setEngineMode(mode) {
    state.engineMode = mode;
    if (mode?.manual_override === true) shell.restoreOverride();
    scheduleRender();
  }

  function setEnvironment(patch) {
    state.environment = { ...state.environment, ...patch };
    scheduleRender();
  }

  function destroy() {
    destroyed = true;
    doc.removeEventListener('keydown', onKeydown);
    doc.removeEventListener('keyup', onKeyup);
    doc.removeEventListener('visibilitychange', scheduleRender);
    win.removeEventListener('blur', onBlur);
    if (unsubscribe) unsubscribe();
    unsubscribePrefs();
    unsubscribeCalibration();
    unsubscribeBoard?.();
    shell.destroy();
    root.replaceChildren();
  }

  const app = {
    start,
    destroy,
    navigate,
    openDrawer,
    closeDrawer,
    toggleDrawer,
    setEngineMode,
    setEnvironment,
    showNotice: (message, tone, options) => shell.showNotice(message, tone, options),
    hideNotice: () => shell.hideNotice(),
    getModel: () => state.lastModel,
    getEnvironment: () => ({ ...state.environment }),
    getActiveView: () => shell.getActive(),
    getPrefs: () => preferences.get(),
    getCalibration: () => calibrationStore.get(),
    calibration: calibrationStore,
    presets: presetStore,
    drawer,
    shell,
    refreshExplanations: (target) => shell.refreshExplanations(target),
  };

  const unsubscribeBoard = board?.subscribe((status) => shell.updateBoard(status));

  return app;
}
