/**
 * Explicit application-exit guard: one tray Exit request opens a confirmation.
 *
 * Why this file exists
 * --------------------
 * Native window X is owned by Rust (`tray.rs`): prevent close, hide to tray,
 * keep the engine alive. It never enters this guard. The explicit native tray
 * Exit item restores the window and emits `bypass://exit-requested`, which
 * the composition root routes here. Repeated requests never bypass consent.
 *
 * The window must then be closed through the Tauri handle, not through the DOM:
 * `window.close()` is a no-op for a top-level window the host created
 * (Chromium's script-closability rule), so the first X click would unguard the
 * window. `bridge.closeWindow()` uses the handle's
 * `destroy()` instead, which needs `core:window:allow-destroy`.
 *
 * The decision state machine stays independently testable. Actual exit still
 * explains "兜底不是停止"; merely hiding the window releases no connection.
 */

export const CLOSE_PHASE = Object.freeze({
  idle: 'idle',
  confirming: 'confirming',
  closing: 'closing',
  closed: 'closed',
});

/**
 * One explicit Exit request → what the page must do.
 *
 * `confirm` shows (or re-shows) the D4 overlay and never closes by itself, so a
 * second X click while the confirmation is open cannot become a silent close.
 * `close` is only for a close that was already confirmed or finished — the
 * native close is never a way around the confirmation.
 */
export function decideCloseRequest(phase) {
  return phase === CLOSE_PHASE.closing || phase === CLOSE_PHASE.closed ? 'close' : 'confirm';
}

/**
 * Build the overlay and the state machine.
 *
 * @param {object}   options
 * @param {Document} options.document       injected for the node tests
 * @param {Function} options.t              i18n lookup (`close.*` keys)
 * @param {Function} options.closeWindow    async () => ({ ok, error? }); the
 *                                          Tauri handle's destroy(), not
 *                                          window.close()
 * @returns {{ el: Element, handleCloseRequest: Function, confirm: Function,
 *             cancel: Function, phase: string }}
 */
export function createCloseGuard({ document, t, closeWindow, boardGeneration = () => null }) {
  const el = document.createElement('div');
  el.className = 'close-guard';
  el.hidden = true;
  el.setAttribute('role', 'dialog');
  el.setAttribute('aria-modal', 'true');
  const title = document.createElement('p');
  title.className = 'close-guard-title';
  title.textContent = t('close.title');
  const body = document.createElement('p');
  body.className = 'close-guard-body';
  body.dataset.explain = 'true';
  body.textContent = t('close.confirm');
  const error = document.createElement('p');
  error.className = 'close-guard-error';
  error.hidden = true;
  const confirmButton = document.createElement('button');
  confirmButton.className = 'button button--danger';
  confirmButton.type = 'button';
  confirmButton.textContent = t('close.confirmAction');
  const cancelButton = document.createElement('button');
  cancelButton.className = 'button';
  cancelButton.type = 'button';
  cancelButton.textContent = t('close.cancel');
  const panel = document.createElement('div');
  panel.className = 'close-guard-panel';
  const actions = document.createElement('div');
  actions.className = 'close-guard-actions';
  actions.append(confirmButton, cancelButton);
  panel.append(title, body, error, actions);
  el.appendChild(panel);
  document.body.appendChild(el);

  let phase = CLOSE_PHASE.idle;

  function show() {
    phase = CLOSE_PHASE.confirming;
    const v2 = boardGeneration() === 'v2';
    body.textContent = t(v2 ? 'board.exit_rule' : 'close.confirm');
    confirmButton.textContent = t(v2 ? 'board.confirm_exit' : 'close.confirmAction');
    el.hidden = false;
    confirmButton.focus({ preventScroll: true });
  }

  function hide() {
    el.hidden = true;
  }

  function cancel() {
    if (phase !== CLOSE_PHASE.confirming) return;
    phase = CLOSE_PHASE.idle;
    hide();
    error.hidden = true;
    error.textContent = '';
  }

  async function close() {
    if (phase === CLOSE_PHASE.closing || phase === CLOSE_PHASE.closed) return;
    phase = CLOSE_PHASE.closing;
    hide();
    let result;
    try {
      result = await closeWindow();
    } catch (failure) {
      result = { ok: false, error: String(failure) };
    }
    if (result && result.ok) {
      phase = CLOSE_PHASE.closed;
      return;
    }
    // The window is still here: put the confirmation (and the reason) back in
    // front of the operator instead of leaving a dead confirm button behind.
    phase = CLOSE_PHASE.confirming;
    error.textContent = t('close.failed', { message: (result && result.error) || '—' });
    error.hidden = false;
    show();
  }

  function handleCloseRequest(event) {
    if (event && typeof event.preventDefault === 'function') event.preventDefault();
    if (decideCloseRequest(phase) === 'close') {
      void close();
      return;
    }
    show();
  }

  confirmButton.addEventListener('click', () => {
    void close();
  });
  cancelButton.addEventListener('click', cancel);
  // Escape belongs to the document: the focused control is inside the overlay,
  // and a repeated Exit request re-focuses the confirm button, not a wrapper.
  document.addEventListener('keydown', (event) => {
    if (phase !== CLOSE_PHASE.confirming) return;
    if (event.key !== 'Escape') return;
    event.preventDefault();
    cancel();
  });

  return {
    el,
    handleCloseRequest,
    confirm: close,
    cancel,
    get phase() {
      return phase;
    },
  };
}
