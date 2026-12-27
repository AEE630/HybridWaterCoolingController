// The requested action leads the existing close-guard dialog. Device identity and
// session expiry use the secondary text style. One confirmation advances the request.
import { boardRequestContext } from '../board.js';
import { hasKey, t } from '../i18n/index.js';
import { h, setHidden, setText } from './dom.js';

export function createBoardConfirmation(client = null) {
  let pending = null;
  const title = h('p', { class: 'close-guard-title', id: client ? 'board-confirm-title' : 'manual-takeover-title' });
  const body = h('p', { class: 'board-confirm-body' });
  const identity = h('p', { class: 'control-note' });
  const approve = h('button', { class: 'button button--primary', attrs: { type: 'button' },
    data: { boardDialog: 'approve' }, on: { click: () => finish(true) } });
  const cancel = h('button', { class: 'button', attrs: { type: 'button' }, text: t('board.cancel'),
    data: { boardDialog: 'cancel' }, on: { click: () => finish(false) } });
  const el = h('div', { class: 'close-guard board-confirm', attrs: {
    role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': title.id,
  } }, [h('div', { class: 'close-guard-panel' }, [title, body, identity,
    h('div', { class: 'close-guard-actions' }, [cancel, approve])])]);
  setHidden(el, true);
  document.body.appendChild(el);

  function finish(accepted) {
    const previous = pending;
    pending = null;
    setHidden(el, true);
    previous?.resolve(accepted);
    previous?.focus?.focus?.();
  }

  function confirm(request) {
    finish(false);
    const { fields } = request;
    let confirmKey = request.action;
    if (request.action === 'start' && fields.confirm_uncertain) confirmKey = 'start_uncertain';
    if (request.action === 'set_tuning') confirmKey = fields.operation === 'save' ? 'save' : `tuning_${fields.operation}`;
    if (request.action === 'fan_calibration') confirmKey = fields.spec ? 'fan_begin' : 'fan_end';
    const labels = {
      set_write_permission: 'board.enable_write', set_targets: 'board.apply',
      write_config: 'board.save_config', release_control: 'board.release',
      acquire_control: fields.mode === 2 ? 'board.acquire_manual' : 'board.acquire_auto',
      start_uncertain: 'board.confirm_recovery',
      tuning_try: 'tuning.try', tuning_cancel: 'tuning.cancel', save: 'tuning.save',
      start_calibration: 'auto_calibration.start', stop_calibration: 'auto_calibration.stop',
      save_calibration: 'auto_calibration.save',
    };
    const actionKey = labels[confirmKey] || `board.${confirmKey}`;
    const action = hasKey(actionKey) ? t(actionKey) : request.action;
    setText(title, request.kind.startsWith('permission') ? t('board.permission_title') : action);
    const consequence = hasKey(`board.confirm.${confirmKey}`)
      ? t(`board.confirm.${confirmKey}`, fields) : '';
    const permission = t('board.permission_prompt', { action });
    setText(body, request.kind.startsWith('permission') ? [permission, consequence].filter(Boolean).join(' ') : consequence);
    setHidden(identity, !request.context);
    if (request.context) setText(identity, t('board.permission_identity', { device: request.context.device_id }));
    let approval = request.kind === 'permission' ? 'board.permission_approve' : 'board.confirm_action';
    if (confirmKey === 'start_uncertain') approval = 'board.confirm_recovery';
    if (confirmKey === 'manual_takeover') approval = 'board.takeover_approve';
    setText(approve, t(approval));
    setHidden(el, false);
    const focus = document.activeElement;
    cancel.focus();
    return new Promise((resolve) => {
      pending = { ...request, focus, resolve };
      request.signal?.addEventListener('abort', () => {
        if (pending?.resolve === resolve) finish(false);
      }, { once: true });
    });
  }

  client?.setConfirmation(confirm);
  const unsubscribe = client?.subscribe((status) => {
    if (!pending) return;
    const context = boardRequestContext(status);
    const previous = pending.context;
    if (!context || !previous || Object.keys(previous).some((key) => context[key] !== previous[key]) ||
        (pending.status.write_enabled && !status.write_enabled)) finish(false);
  });
  const keydown = (event) => {
    if (!pending) return;
    if (event.key === 'Escape') { event.preventDefault(); finish(false); }
    if (event.key === 'Tab') {
      event.preventDefault();
      (document.activeElement === cancel ? approve : cancel).focus();
    }
  };
  document.addEventListener('keydown', keydown);
  return { el, confirm, cancel: () => finish(false), destroy() {
    finish(false);
    unsubscribe?.();
    document.removeEventListener('keydown', keydown);
    el.parentNode?.removeChild(el);
  } };
}
