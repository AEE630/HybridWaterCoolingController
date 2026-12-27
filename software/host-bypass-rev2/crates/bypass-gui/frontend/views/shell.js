/**
 * Application shell: rail, global status bar, the four monitoring views, the
 * display-preferences page and the L3 drawer entry. Primary navigation is
 * exactly 运行 / 控制 / 数据 / 诊断 (D12); settings sits in its own rail section.
 */
import { createCalibrationStore } from '../calibration.js';
import { hasFreshBoardTelemetry } from '../board.js';
import { t } from '../i18n/index.js';
import { createDisplayPrefs } from '../prefs.js';
import { createAutoPresets } from '../presets.js';
import { createChip, holdMeter } from './components.js';
import { h, icon, scrollInWorkarea, setHidden, setText, setTone } from './dom.js';
import { createControlView } from './control.js';
import { createBoardReadout } from './board-device.js';
import { createDataView } from './data.js';
import { createDiagnosticsView } from './diagnostics.js';
import { createRunView } from './run.js';
import { createSettingsView } from './settings.js';
import { createExplanationHelp } from './explanations.js';
import { applyTheme } from './themes.js';

const PRIMARY_VIEWS = ['run', 'control', 'data', 'diagnostics'];
const VIEW_TITLE = {
  run: 'nav.run',
  control: 'nav.control',
  data: 'nav.data',
  diagnostics: 'nav.diagnostics',
  settings: 'nav.settings',
};
const VIEW_SUB = {
  run: 'topbar.overview',
  control: 'view.control.subtitle',
  data: 'view.data.subtitle',
  diagnostics: 'view.diag.subtitle',
  settings: 'view.settings.subtitle',
};

function navIcon(name) {
  return h('span', { class: 'nav-icon', attrs: { 'aria-hidden': 'true' } }, [icon(name)]);
}

export function createShell({
  onOpenDrawer,
  onNoticeClose,
  onExitService,
  commands = null,
  updateCommands = null,
  preview = false,
  prefs = null,
  calibration = null,
  onRefreshLogging = null,
  presets = null,
  board = null,
}) {
  const prefsStore =
    prefs && typeof prefs.get === 'function' && typeof prefs.subscribe === 'function'
      ? prefs
      : createDisplayPrefs();
  let prefState = prefsStore.get();
  const calibrationStore =
    calibration && typeof calibration.get === 'function'
      ? calibration
      : createCalibrationStore();
  const presetStore = presets || createAutoPresets();
  let presetApplying = false;
  let preferredPreset = -1;
  let settingsView = null;

  // Rail -------------------------------------------------------------------
  const previewTag = h('span', { class: 'rail-preview', text: t('nav.preview') });
  setHidden(previewTag, !preview);
  const brand = h('div', { class: 'brand' }, [
    h('img', { class: 'brand-mark', attrs: { src: new URL('../assets/clearflow.svg', import.meta.url).href, alt: '', width: 40, height: 40, 'aria-hidden': 'true' } }),
    h('div', { class: 'brand-text' }, [
      h('p', { class: 'brand-name', text: t('app.title') }),
      h('p', { class: 'brand-sub', text: t('app.subtitle') }),
      previewTag,
    ]),
  ]);

  const navButtons = new Map();
  const nav = h('nav', { class: 'rail-nav', attrs: { 'aria-label': t('nav.aria') } });
  nav.appendChild(h('p', { class: 'rail-section', text: t('nav.monitor') }));
  function addNavItem(id) {
    const dot = h('span', { class: 'nav-dot', attrs: { 'aria-hidden': 'true' } });
    const button = h('button', {
      class: 'nav-item',
      attrs: { type: 'button', data: { view: id } },
      on: { click: () => setActive(id) },
    }, [navIcon(id === 'diagnostics' ? 'diagnostics' : id), h('span', { class: 'nav-label', text: t(VIEW_TITLE[id]) }), dot]);
    button.dataset.view = id;
    button.setAttribute('title', t(VIEW_TITLE[id]));
    const shortcut = PRIMARY_VIEWS.indexOf(id) + 1;
    if (shortcut > 0) {
      button.setAttribute('aria-keyshortcuts', `Alt+${shortcut}`);
      button.appendChild(h('kbd', { class: 'nav-key', text: `Alt ${shortcut}`, attrs: { title: `Alt + ${shortcut}` } }));
    }
    navButtons.set(id, { button, dot });
    nav.appendChild(button);
  }
  for (const id of PRIMARY_VIEWS) addNavItem(id);
  // Settings is a display-preferences page, not a monitoring view: it gets its
  // own rail section below the four primary views (no protocol/control rows).
  nav.appendChild(h('p', { class: 'rail-section rail-section--prefs', text: t('nav.preferences') }));
  addNavItem('settings');
  const runDot = navButtons.get('run').dot;

  const sessionLabel = h('p', { class: 'rail-section', text: t('nav.session') });
  const sessionConnection = h('p', { class: 'rail-line rail-line--strong', text: t('nav.session.disconnected') });
  const sessionBaud = h('p', { class: 'rail-line', text: t('nav.session.baud', { baud: '—' }) });
  const sessionId = h('p', { class: 'rail-line', text: t('nav.session.id', { id: '—', time: '—' }) });
  const sessionRate = h('p', { class: 'rail-line', text: t('nav.session.refreshUnknown') });
  const sessionBlock = h('section', { class: 'rail-block' }, [
    sessionLabel,
    sessionConnection,
    sessionBaud,
    sessionId,
    sessionRate,
  ]);

  const fallbackLabel = h('p', { class: 'rail-line', data: { explain: 'true' }, text: t('nav.safety.fallback') });
  const safetyBlock = h('section', { class: 'rail-block rail-safety' }, [
    h('p', { class: 'rail-section', text: t('nav.safety') }),
    h('p', { class: 'rail-line rail-line--strong', data: { explain: 'true' }, text: t('nav.safety.readonly') }),
    h('p', { class: 'rail-line', data: { explain: 'true' }, text: t('nav.safety.control') }),
    fallbackLabel,
    h('p', { class: 'rail-line', data: { explain: 'true' }, text: t('nav.safety.window') }),
  ]);

  const evidenceCard = h('button', {
    class: 'rail-evidence',
    attrs: { type: 'button', 'aria-expanded': 'false', 'aria-controls': 'evidence-drawer' },
    on: { click: (event) => onOpenDrawer(event.currentTarget) },
  }, [
    h('span', { class: 'rail-evidence-badge', text: t('drawer.eyebrow') }),
    h('span', { class: 'rail-evidence-title', text: t('nav.evidence.title') }),
    h('span', { class: 'rail-evidence-desc', text: t('nav.evidence.desc') }),
    h('span', { class: 'rail-evidence-desc', text: t('nav.evidence.desc2') }),
    h('span', { class: 'rail-evidence-shortcut' }, [
      h('span', { text: t('nav.evidence.shortcut') }),
      h('span', { class: 'rail-evidence-arrow', attrs: { 'aria-hidden': 'true' } }, [icon('arrow')]),
    ]),
  ]);
  const logNote = h('p', { class: 'rail-log', text: t('nav.log') });

  const rail = h('aside', { class: 'rail' }, [
    brand,
    nav,
    h('div', { class: 'rail-rule' }),
    sessionBlock,
    safetyBlock,
    h('div', { class: 'rail-spacer' }),
    evidenceCard,
    logNote,
  ]);

  // Top bar ----------------------------------------------------------------
  const pageTitle = h('span', { class: 'topbar-title', text: t('nav.run') });
  const pageSub = h('span', { class: 'topbar-sub', text: t('topbar.overview') });
  const updated = h('span', { class: 'topbar-updated', text: t('topbar.updatedNone') });
  const titleBlock = h('div', { class: 'topbar-heading' }, [
    pageTitle,
    pageSub,
    h('span', { class: 'topbar-divider', attrs: { 'aria-hidden': 'true' } }),
    updated,
  ]);

  const engineChip = createChip();
  const linkChip = createChip();
  const freshChip = createChip();
  const hbChip = createChip();
  const gapChip = createChip();
  engineChip.el.classList.add('chip--engine');
  linkChip.el.classList.add('chip--link');
  freshChip.el.classList.add('chip--fresh');
  hbChip.el.classList.add('chip--heartbeat');
  gapChip.el.classList.add('chip--gap');
  const chips = h('div', { class: 'topbar-chips' }, [engineChip.el, linkChip.el, freshChip.el, hbChip.el, gapChip.el]);

  const evidenceButton = h('button', {
    class: 'button button--ghost',
    attrs: { type: 'button', 'aria-expanded': 'false', 'aria-controls': 'evidence-drawer',
      'aria-keyshortcuts': 'Control+L', title: t('nav.evidence.desc') + ' · ' + t('nav.evidence.shortcut') },
    on: { click: (event) => onOpenDrawer(event.currentTarget) },
  }, [icon('evidence'), h('span', { text: t('action.evidence') })]);
  // The top-bar all-stop is the same 800 ms hold as the control-page button
  // (pointerdown starts the timer; document pointerup/cancel aborts it; Enter
  // and Space start it from the keyboard, keyup/blur abort). A tap never
  // sends. F8 stays the global keyboard twin in `main.js`. The control view
  // owns the state machine and mirrors it onto this button, so both show the
  // same pressed background and progress meter.
  const stopButton = h('button', {
    class: 'button button--danger hold-button topbar-stop',
    attrs: { type: 'button', title: t('action.stop.note') },
    data: { action: 'stop' },
    on: {
      pointerdown: (event) => {
        if (typeof event.button === 'number' && event.button !== 0) return;
        event.preventDefault();
        controlView.beginStopHold('pointer');
      },
      contextmenu: (event) => event.preventDefault(),
    },
  }, [
    icon('stop'),
    h('span', { text: t('action.stop.hold') }),
    h('span', { class: 'button-note', text: t('action.stop.note') }),
    holdMeter(),
  ]);
  const presetSelect = h('select', {
    id: 'shell-preset', class: 'preset-select',
    attrs: { 'aria-label': t('preset.select'), title: t('preset.select') },
    on: { change: (event) => void applyPreset(event.currentTarget.value) },
  });
  const actions = h('div', { class: 'topbar-actions' }, [presetSelect, evidenceButton, stopButton]);
  const topbar = h('header', { class: 'topbar' }, [titleBlock, chips, actions]);

  // Notice bar -------------------------------------------------------------
  const noticeText = h('span', { class: 'notice-bar-text' });
  const noticeClose = h('button', {
    class: 'notice-bar-close',
    attrs: { type: 'button', 'aria-label': t('notice.close') },
    on: { click: () => hideNotice() },
  }, [icon('close')]);
  const noticeBar = h('div', { class: 'notice-bar', attrs: { role: 'status' } }, [noticeText, noticeClose]);
  setHidden(noticeBar, true);
  let noticeTimer = null;
  let noticeSticky = false;

  function hideNotice() {
    setHidden(noticeBar, true);
    if (noticeTimer) {
      clearTimeout(noticeTimer);
      noticeTimer = null;
    }
    if (onNoticeClose) onNoticeClose();
  }

  function showNotice(message, tone = 'unknown', options = {}) {
    setText(noticeText, message);
    setTone(noticeBar, tone);
    setHidden(noticeBar, false);
    noticeSticky = Boolean(options.sticky);
    if (noticeTimer) clearTimeout(noticeTimer);
    noticeTimer = noticeSticky ? null : setTimeout(hideNotice, 6000);
  }

  // Service-mode banner (D3): visible the whole time service mode is on,
  // including after the operator navigates away from the diagnostics page.
  const serviceBannerText = h('span', { class: 'service-banner-text', data: { explain: 'true' }, text: t('service.banner.body') });
  const serviceExit = h('button', {
    class: 'service-banner-exit',
    attrs: { type: 'button' },
    text: t('service.banner.exit'),
    on: {
      click: () => {
        if (typeof onExitService === 'function') onExitService();
        else setServiceMode(false);
      },
    },
  });
  const serviceBanner = h(
    'div',
    { class: 'service-banner', attrs: { role: 'status' } },
    [h('span', { class: 'service-banner-tag', text: t('service.banner.tag') }), serviceBannerText, serviceExit],
  );
  setHidden(serviceBanner, true);

  // Views ------------------------------------------------------------------
  let active = 'run';
  let boardStatus = null;
  const runView = createRunView({
    onNavigate: (id, section) => setActive(id, section),
    onOpenEvidence: (event) => onOpenDrawer(event && event.currentTarget ? event.currentTarget : evidenceButton),
    onJumpToReadback: () => {
      setActive('run');
      requestAnimationFrame(() => scrollInWorkarea(runView.readbackEl));
    },
  });
  const controlView = createControlView({
    onGoSettings: () => setActive('settings', 'params'),
    onGoRun: () => setActive('run'),
    onOpenEvidence: (event) => onOpenDrawer(event && event.currentTarget ? event.currentTarget : evidenceButton),
    commands,
    onNotice: showNotice,
    holdButtons: [stopButton],
    // One calibration store for the whole app: the auto card reads the same snapshot the
    // settings page saves, so its target/gain readback cannot drift from the editor.
    calibration: calibrationStore,
    board,
  });
  const dataView = createDataView({
    onWindowChange: (seconds) => prefsStore.update({ recordWindowSeconds: seconds }),
    boardSupport: Boolean(board),
    sidecarCommands: commands,
    preview,
    onNotice: showNotice,
  });
  const boardView = board ? createBoardReadout({
    onControl: () => setActive('control'),
    onTrends: () => setActive('data'),
    trends: dataView.boardTrends,
  }) : null;
  const diagnosticsView = createDiagnosticsView({
    onOpenEvidence: (event) => onOpenDrawer(event && event.currentTarget ? event.currentTarget : evidenceButton),
    onOpenLogs: () => setActive('settings', 'logging'),
    commands,
    onServiceModeChange: (active) => setServiceMode(active),
    onOverrideChange: (active) => {
      setText(serviceBannerText, t(active ? 'service.override.banner' : 'service.banner.body'));
      if (active) delete serviceBannerText.dataset.explain;
      else serviceBannerText.dataset.explain = 'true';
      controlView.setManualOverride(active);
    },
  });
  settingsView = createSettingsView({
    commands: updateCommands,
    prefs: prefsStore,
    calibration: calibrationStore,
    onChange: (patch) => prefsStore.update(patch),
    onReset: () => prefsStore.reset(),
    onRefreshLogging,
    presets: presetStore,
    boardSettings: controlView.boardSettings,
    feedforwardSettings: controlView.feedforwardSettings,
    board,
    onDraftChange: () => { if (settingsView) updatePresetSelect(); },
  });
  const views = {
    run: runView,
    control: controlView,
    data: dataView,
    diagnostics: diagnosticsView,
    settings: settingsView,
  };
  const panels = h('main', { class: 'workarea', attrs: { id: 'main' } }, [
    runView.el,
    controlView.el,
    dataView.el,
    diagnosticsView.el,
    settingsView.el,
    boardView?.el,
  ]);

  const drawerHandle = h('button', {
    class: 'drawer-handle',
    attrs: { type: 'button', 'aria-expanded': 'false', 'aria-controls': 'evidence-drawer', 'aria-label': t('nav.evidence.title') },
    on: { click: (event) => onOpenDrawer(event.currentTarget) },
  }, [h('span', { class: 'drawer-handle-text', text: t('drawer.eyebrow') })]);

  const workspace = h('div', { class: 'workspace' }, [topbar, serviceBanner, noticeBar, panels]);
  const el = h('div', { class: 'app-shell' }, [rail, workspace, drawerHandle]);
  if (preview) el.dataset.preview = 'true';
  const explanations = createExplanationHelp({ root: el });

  let lastModel = null;
  const scrollPositions = new Map();

  function updatePresetSelect() {
    const slots = presetStore.get();
    const snapshot = calibrationStore.get();
    const ready = typeof calibrationStore.isReady !== 'function' || calibrationStore.isReady();
    const matched = ready && snapshot.valid !== false ? presetStore.match(snapshot.params, preferredPreset) : -1;
    presetSelect.replaceChildren(
      h('option', { attrs: { value: '' }, text: t(presetApplying ? 'preset.applying' : ready ? 'preset.custom' : 'preset.waiting') }),
      ...slots.map((slot, index) => h('option', {
        attrs: { value: String(index), disabled: !slot || !ready },
        text: slot ? t('preset.option', { n: index + 1, name: slot.name }) : t('preset.unused', { n: index + 1 }),
      })),
      h('option', { attrs: { value: 'manage' }, text: t('preset.manage') }),
    );
    presetSelect.value = presetApplying || matched < 0 ? '' : String(matched);
    presetSelect.disabled = presetApplying || Boolean(settingsView && settingsView.isSaving());
    presetSelect.setAttribute('aria-busy', presetApplying ? 'true' : 'false');
    presetSelect.title = matched < 0 ? t('preset.select') : t('preset.option', { n: matched + 1, name: slots[matched].name });
  }

  async function applyPreset(value) {
    if (value === 'manage') {
      setActive('settings', 'presets');
      updatePresetSelect();
      return;
    }
    const index = /^[0-3]$/.test(value) ? Number(value) : -1;
    const slot = presetStore.get()[index];
    if (!slot || presetApplying || settingsView.isSaving()) { updatePresetSelect(); return; }
    if (typeof calibrationStore.isReady === 'function' && !calibrationStore.isReady()) {
      showNotice(t('preset.notReady'), 'warn');
      updatePresetSelect();
      return;
    }
    if (settingsView.hasDraft()) {
      showNotice(t('preset.dirty'), 'warn');
      updatePresetSelect();
      return;
    }
    presetApplying = true;
    settingsView.setExternalBusy(true);
    updatePresetSelect();
    try {
      // Preserve sensor calibration and the current auto switch. The existing
      // approved command remains the only path to the backend (no auto-arm).
      const result = await calibrationStore.save(slot.params, calibrationStore.get().sensors);
      if (result.ok) {
        preferredPreset = index;
        showNotice(t('preset.applied', { name: slot.name }), 'ok');
      }
      else showNotice(t('preset.applyFailed', { message: result.error || result.notice || t('preset.invalidReply') }), 'danger', { sticky: true });
    } catch (error) {
      showNotice(t('preset.applyFailed', { message: String(error) }), 'danger', { sticky: true });
    } finally {
      presetApplying = false;
      settingsView.setExternalBusy(false);
      settingsView.update(prefState, lastModel);
      updatePresetSelect();
    }
  }

  function setActive(id, section = null) {
    if (!views[id]) return;
    const changingView = active !== id;
    explanations.close();
    if (changingView) {
      scrollPositions.set(active, panels.scrollTop || 0);
    }
    active = id;
    updateVisibleViews();
    for (const [viewId, refs] of navButtons) {
      const isActive = viewId === id;
      refs.button.classList.toggle('is-active', isActive);
      if (isActive) refs.button.setAttribute('aria-current', 'page');
      else refs.button.removeAttribute('aria-current');
    }
    setText(pageTitle, t(VIEW_TITLE[id]));
    setText(pageSub, t(VIEW_SUB[id]));
    if (lastModel && id === 'run') {
      runView.update(lastModel, prefState);
      if (boardStatus?.generation === 'v2') boardView?.update(boardStatus, prefState);
    } else if (lastModel && id !== 'settings') {
      views[id].update(lastModel);
    } else if (id === 'settings') {
      settingsView.update(prefState, lastModel);
      // Read the log/export status once on entry (an existing read-only command, no new IPC).
      if (typeof onRefreshLogging === 'function') void settingsView.refreshLogging();
    }
    if (id === 'settings') void settingsView.refreshUpdates();
    if (id === 'data' && boardStatus?.generation === 'v2') dataView.updateBoard(boardStatus, true);
    // Restore after showing/updating the destination: a shorter outgoing page
    // would otherwise clamp a taller destination's saved scroll position.
    if (changingView) panels.scrollTop = scrollPositions.get(id) || 0;
    if (section && typeof views[id].focusSection === 'function') views[id].focusSection(section);
  }

  function updateVisibleViews() {
    const v2Active = boardStatus?.generation === 'v2' && active === 'run';
    for (const [id, view] of Object.entries(views)) setHidden(view.el, id !== active || v2Active);
    if (boardView) setHidden(boardView.el, !v2Active);
  }

  function updateBoardChips() {
    if (boardStatus?.generation !== 'v2') return;
    const fresh = hasFreshBoardTelemetry(boardStatus);
    const age = Number.isFinite(boardStatus.telemetry_age_ms) ? `${boardStatus.telemetry_age_ms} ms` : '—';
    linkChip.update({ text: t('board.generation.v2'), tone: 'info' });
    const key = fresh ? 'board.fresh' : 'board.waiting_telemetry';
    freshChip.update({ text: prefState.showFreshnessNumber ? t(key, { age }) : t(`${key}.label`),
      tone: fresh ? 'ok' : 'warn', hidden: false });
    hbChip.update({ text: t(boardStatus.write_enabled ? 'board.permission_on' : 'board.permission_off'), tone: 'info' });
  }

  function updateBoard(status) {
    const generationChanged = boardStatus?.generation !== status?.generation;
    boardStatus = status;
    el.dataset.boardGeneration = status?.generation || '';
    setText(fallbackLabel, t(status?.generation === 'v2' ? 'board.link_loss' : 'nav.safety.fallback'));
    setHidden(presetSelect, status?.generation === 'v2');
    controlView.updateBoard(status, prefState);
    settingsView.updateBoard(status);
    diagnosticsView.updateBoard(status);
    dataView.updateBoard(status, active === 'data');
    boardView?.update(status, prefState, active === 'run');
    if (generationChanged) updateVisibleViews();
    updateBoardChips();
  }

  function update(model) {
    lastModel = model;
    // Global chips
    engineChip.update({
      text: t(model.chips.engine.key),
      tone: model.chips.engine.tone,
      title: model.engine.selectedBy || undefined,
    });
    linkChip.update({
      text: t(model.chips.connection.key, model.chips.connection.params),
      tone: model.chips.connection.tone,
    });
    // The age lives in a fixed-width tabular slot inside the chip. Passing the
    // rendered prefix separately keeps the slot stable while the digits change.
    // Hiding the number keeps the status word: the chip never loses its state.
    const fresh = model.chips.freshness;
    const freshAge = fresh.params && fresh.params.age !== undefined ? fresh.params.age : undefined;
    const showFreshAge = prefState.showFreshnessNumber && freshAge !== undefined;
    const freshLabelKey =
      fresh.key === 'chip.fresh'
        ? 'chip.fresh.label'
        : fresh.key === 'chip.stale'
          ? 'chip.stale.label'
          : null;
    freshChip.update({
      text: showFreshAge
        ? t(fresh.key, { ...fresh.params, age: '' })
        : freshLabelKey
          ? t(freshLabelKey)
          : t(fresh.key, fresh.params),
      value: showFreshAge ? freshAge : undefined,
      tone: fresh.tone,
      hidden: !fresh.show,
    });
    // The lease chip is `续租正常 {age}/{expected}`. Splitting the rendered
    // phrase at the age token puts the only changing part in its own 6ch
    // tabular slot (`chip.hb.running` keeps the whole phrase in the catalogue;
    // the translated prefix and the constant "/800" stay outside the slot), so
    // 0/9/99/999 digits cannot resize the top bar.
    const heartbeat = model.chips.heartbeat;
    const heartbeatText = t(heartbeat.key, heartbeat.params);
    const heartbeatAge =
      heartbeat.params && typeof heartbeat.params.age === 'string' ? heartbeat.params.age : null;
    const ageAt = heartbeatAge === null ? -1 : heartbeatText.indexOf(heartbeatAge);
    const heartbeatHidden = !heartbeat.show || model.chips.gap.show;
    const heartbeatTitle = heartbeat.reason
      ? t(`heartbeat.reason.${heartbeat.reasonKnown ? heartbeat.reason : 'unknown'}`)
      : undefined;
    if (!prefState.showLeaseNumber && heartbeat.key === 'chip.hb.running' && heartbeatAge !== null) {
      // Drop the age and the "/expected" constant together; the lease posture
      // word itself stays, so the chip still answers "is the lease running?".
      hbChip.update({
        text: t('chip.hb.running.label'),
        tone: heartbeat.tone,
        hidden: heartbeatHidden,
        title: heartbeatTitle,
      });
    } else {
      hbChip.update({
        text: ageAt < 0 ? heartbeatText : heartbeatText.slice(0, ageAt),
        value: ageAt < 0 ? undefined : heartbeatAge,
        suffix: ageAt < 0 ? undefined : heartbeatText.slice(ageAt + heartbeatAge.length),
        tone: heartbeat.tone,
        // A UI-stall chip is more actionable than the heartbeat posture; the
        // heartbeat stays visible in L2 either way.
        hidden: heartbeatHidden,
        title: heartbeatTitle,
      });
    }
    gapChip.update({
      text: t(model.chips.gap.key, model.chips.gap.params),
      tone: model.chips.gap.tone,
      hidden: !model.chips.gap.show,
    });
    updateBoardChips();
    setText(updated, t(model.updatedText.key, model.updatedText.params));
    setText(pageSub, t(VIEW_SUB[active]));

    // Rail
    setTone(runDot, model.chips.freshness.tone);
    runDot.title = t('nav.runState');
    setText(
      sessionConnection,
      model.link.open && model.link.port
        ? t('nav.session.connected', { port: model.link.port })
        : t('nav.session.disconnected'),
    );
    setText(sessionBaud, t('nav.session.baud', { baud: model.link.baud === null ? '—' : model.link.baud }));
    setText(
      sessionId,
      model.session.has
        ? t('nav.session.id', model.session.startedParams)
        : t('nav.session.id', { id: '—', time: '—' }),
    );
    setText(
      sessionRate,
      model.hz === null ? t('nav.session.refreshUnknown') : t('nav.session.refresh', { hz: model.hz }),
    );

    // Active view only; placeholders hold no live readings. The control view
    // still receives the model while hidden so the global F8 hold is current.
    controlView.setModel(model);
    runView.observeRpm(model, prefState.rpmSmoothingSeconds);
    if (active === 'settings') settingsView.update(prefState, model);
    else if (active === 'run') runView.update(model, prefState);
    else views[active].update(model);
  }

  /**
   * Prose visibility uses a CSS layer independent of each node's live hidden
   * state, so restoring prose cannot resurrect a dormant confirmation or note.
   */
  function applyPrefs(next) {
    prefState = next;
    const theme = applyTheme(next.theme);
    el.dataset.theme = theme;
    explanations.update(next);
    settingsView.update(prefState, lastModel);
    controlView.updateDisplayPrefs(next);
    if (lastModel) update(lastModel);
    else updateBoardChips();
    if (boardStatus?.generation === 'v2') boardView?.update(boardStatus, next);
    // The window select follows the persisted value immediately (the stale
    // model above still carries the previous window); the charts themselves
    // are rebuilt by the composition root with the new window.
    dataView.setWindowSeconds(next.recordWindowSeconds);
  }

  function setDrawerOpen(open, trigger) {
    for (const node of [evidenceButton, evidenceCard, drawerHandle]) node.setAttribute('aria-expanded', open ? 'true' : 'false');
    if (!open && trigger && typeof trigger.focus === 'function') trigger.focus({ preventScroll: true });
  }

  function setServiceMode(active) {
    setHidden(serviceBanner, !active);
  }

  function destroy() {
    if (noticeTimer) clearTimeout(noticeTimer);
    unsubscribePrefs();
    unsubscribePresets();
    unsubscribePresetCalibration();
    controlView.destroy();
    diagnosticsView.destroy();
    explanations.destroy();
  }

  const unsubscribePrefs = prefsStore.subscribe(applyPrefs);
  const unsubscribePresets = presetStore.subscribe(() => { settingsView.refreshPresets(); updatePresetSelect(); });
  const unsubscribePresetCalibration = calibrationStore.subscribe(updatePresetSelect);
  updatePresetSelect();
  applyPrefs(prefsStore.get());

  setActive('run');
  setHidden(controlView.el, true);
  setHidden(dataView.el, true);
  setHidden(diagnosticsView.el, true);
  setHidden(settingsView.el, true);

  return {
    el,
    update,
    updateBoard,
    setActive,
    refreshExplanations: (target) => explanations.register(target),
    getActive: () => active,
    getPrefs: () => ({ ...prefState }),
    showNotice,
    hideNotice,
    setDrawerOpen,
    setServiceMode,
    restoreOverride: () => diagnosticsView.restoreOverride(),
    beginStopHold: (source) => controlView.beginStopHold(source),
    cancelStopHold: (source) => controlView.cancelStopHold(source),
    exitService: () => diagnosticsView.exitService(),
    destroy,
    isNoticeSticky: () => noticeSticky,
  };
}
