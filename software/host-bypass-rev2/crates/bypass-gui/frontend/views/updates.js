// Version and the next action lead each row. Use the settings card, button,
// spacing and text tokens for progress and the inline installation confirmation.
import { boardRequestContext, contextMatches } from '../board.js';
import { hasKey, t } from '../i18n/index.js';
import { createCard } from './components.js';
import { h, setHidden, setText, setTone } from './dom.js';

const kinds = ['software', 'firmware', 'sidecar'];

function firmwareContextChanged(pending, current) {
  return pending.stale || !contextMatches(pending.context, boardRequestContext(current)) ||
    (pending.writeEnabled && !current.write_enabled);
}

function errorText(error) {
  const [code, ...detail] = String(error).split('\n');
  const key = 'update.error.' + code;
  const boardKey = 'board.error.' + code;
  if (hasKey(key)) return [t(key), ...detail].join('\n');
  return hasKey(boardKey) ? [t(boardKey), ...detail].join('\n') : String(error);
}

export function createUpdatesView(commands, needsSave, board = null) {
  const card = createCard(t('update.title'), { className: 'card--settings card--settings-wide' });
  card.setSub(t('update.source'));
  const rows = new Map();
  const channel = h('p', { class: 'update-status', attrs: { role: 'status' } });
  const retryStatus = h('button', {
    class: 'button', attrs: { type: 'button' }, text: t('update.retryStatus'),
    on: { click: () => void refresh() },
  });
  const activity = h('p', { class: 'update-status', attrs: { role: 'status' } });
  const progress = h('progress', { class: 'update-progress', attrs: { max: 100, 'aria-label': t('update.progress') } });
  let status = null;
  let statusError = '';
  let readingStatus = false;
  let active = null;
  let confirmation = null;

  for (const kind of kinds) {
    const name = t('update.' + kind);
    const version = h('p', { class: 'update-version' });
    const message = h('p', { class: 'update-status', attrs: { role: 'status' } });
    const check = h('button', {
      class: 'button', attrs: { type: 'button', 'aria-label': t('update.checkNamed', { name }) },
      text: t('update.check'), on: { click: () => void run(kind, 'check_update') },
    });
    const install = h('button', {
      class: 'button', attrs: { type: 'button' }, text: t('update.install'),
      on: { click: () => openConfirmation(kind) },
    });
    const confirm = h('button', {
      class: 'button button--primary', attrs: { type: 'button' },
      on: { click: () => void run(kind, 'install_update') },
    });
    const cancel = h('button', {
      class: 'button', attrs: { type: 'button' }, text: t('update.cancel'),
      on: { click: () => closeConfirmation() },
    });
    const prompt = h('div', { class: 'update-confirm' }, [
      h('p', { text: t('update.prompt.' + kind) }),
      h('div', { class: 'update-actions' }, [cancel, confirm]),
    ]);
    card.body.append(h('section', { class: 'update-row', data: { update: kind } }, [
      h('div', { class: 'update-header' }, [
        h('div', {}, [h('h3', { class: 'pref-title', text: name }), version]),
        h('div', { class: 'update-actions' }, [check, install]),
      ]),
      message, prompt,
    ]));
    rows.set(kind, { name, version, message, check, install, prompt, confirm, cancel, current: null, available: null });
  }
  card.body.append(channel, retryStatus, activity, progress);
  render();

  function openConfirmation(kind) {
    const row = rows.get(kind);
    if (active || confirmation || !row.available) return;
    const pending = { kind };
    if (kind === 'firmware' && board?.get) {
      const current = board.get();
      pending.context = boardRequestContext(current);
      if (!pending.context) {
        setText(row.message, t('update.error.firmware_connect_v2'));
        setTone(row.message, 'warn');
        return;
      }
      pending.writeEnabled = current.write_enabled;
      pending.unsubscribe = board.subscribe?.((next) => {
        if (!firmwareContextChanged(pending, next)) {
          pending.writeEnabled = next.write_enabled;
          return;
        }
        // A later refresh can restore the same values while authorization is pending.
        pending.stale = true;
        if (confirmation === pending) closeConfirmation('board.error.stale_intent');
      });
    }
    confirmation = pending;
    if (kind === 'firmware') setText(row.message, '');
    render();
    row.confirm.focus();
  }

  function closeConfirmation(error) {
    if (!confirmation) return;
    const row = rows.get(confirmation.kind);
    const focused = document.activeElement;
    confirmation.unsubscribe?.();
    confirmation = null;
    if (error) {
      setText(row.message, t(error));
      setTone(row.message, 'warn');
    }
    render();
    if (!error || focused === row.confirm || focused === row.cancel) row.install.focus();
  }

  async function refresh() {
    if (!commands || status || readingStatus) return;
    readingStatus = true;
    render();
    try {
      const response = await commands.invoke('update_status');
      if (response.ok) {
        status = response.value;
        statusError = '';
      } else {
        statusError = errorText(response.error);
      }
    } catch (error) {
      statusError = errorText(error);
    } finally {
      readingStatus = false;
      render();
    }
  }

  function render(selection = null) {
    const busy = Boolean(active);
    for (const [kind, row] of rows) {
      const current = row.current || (kind === 'software' && status?.software_version);
      const installing = kind !== 'software' || status?.software_installable;
      const absent = kind === 'sidecar' && row.current === '';
      const version = current ? t('update.version', { version: current })
        : t(absent ? 'update.notInstalled' : 'update.unknown');
      const variantKey = 'update.variant.' + row.variant;
      const name = hasKey(variantKey) ? t(variantKey) : row.name;
      setText(row.version, name === row.name ? version : version + ' · ' + name);
      row.check.disabled = !status?.configured || busy || Boolean(confirmation);
      row.install.disabled = busy || Boolean(confirmation);
      row.confirm.disabled = busy;
      setText(row.install, row.available ? t('update.installVersion', { version: row.available }) : t('update.install'));
      setText(row.confirm, row.available ? t('update.confirm', { name, version: row.available }) : '');
      setHidden(row.install, !row.available || !installing);
      setHidden(row.prompt, confirmation?.kind !== kind);
    }
    const unconfigured = !commands || status?.configured === false;
    setText(channel, statusError || (unconfigured ? t('update.unconfigured') : ''));
    setTone(channel, statusError ? 'danger' : null);
    setHidden(retryStatus, !statusError);
    retryStatus.disabled = readingStatus;
    const stage = selection?.stage ?? active?.stage;
    const percent = selection?.percent;
    setText(activity, stage ? t('update.stage.' + stage) : '');
    setHidden(activity, !stage);
    setHidden(progress, !stage);
    if (Number.isFinite(percent)) progress.setAttribute('value', String(percent));
    else progress.removeAttribute('value');
  }

  async function run(kind, command) {
    if (active || !status?.configured) return;
    const row = rows.get(kind);
    const installing = command === 'install_update';
    const pending = confirmation;
    if (!installing && pending) return;
    if (installing && (pending?.kind !== kind || !row.available)) return;
    if (pending?.context && firmwareContextChanged(pending, board.get())) {
      closeConfirmation('board.error.stale_intent');
      return;
    }
    confirmation = null;
    if (installing && kind === 'software' && needsSave()) {
      setText(row.message, t('update.saveFirst'));
      setTone(row.message, 'warn');
      render();
      row.install.focus();
      return;
    }
    if (!installing) {
      row.available = null;
      if (kind === 'firmware') {
        row.current = null;
        row.variant = null;
      }
    }
    setText(row.message, '');
    const operation = { stage: installing ? 'downloading' : 'checking' };
    active = operation;
    render();
    const timer = setInterval(async () => {
      const progressStatus = await commands.invoke('update_status');
      if (active === operation && progressStatus.ok) render(progressStatus.value.progress);
    }, 350);
    let response;
    try {
      let context;
      if (installing && kind === 'firmware' && board) {
        try {
          context = await board.authorizeFirmwareUpdate();
        } finally {
          pending.unsubscribe?.();
        }
        if (pending.context && (firmwareContextChanged(pending, board.get()) ||
            (context && !contextMatches(pending.context, context)))) {
          response = { ok: false, error: 'stale_intent' };
        } else if (!context) {
          response = { ok: false, error: 'permission_cancelled' };
        }
      }
      if (!response) {
        response = await commands.invoke(command, installing
          ? { kind, version: row.available, ...(context ? { context } : {}) } : { kind });
      }
    } catch (error) {
      response = { ok: false, error: String(error) };
    } finally {
      clearInterval(timer);
      active = null;
    }
    if (!response.ok) {
      if (kind === 'sidecar') row.available = null;
      setText(row.message, errorText(response.error));
      setTone(row.message, 'danger');
    } else if (installing) {
      row.current = response.value.version;
      row.available = null;
      setText(row.message, t('update.installed', { version: row.current }));
      setTone(row.message, 'ok');
    } else {
      row.current = response.value.current;
      row.variant = response.value.firmware_variant;
      row.available = response.value.available;
      setText(row.message, !row.available ? t('update.current')
        : kind === 'software' && !status.software_installable ? t('update.error.software_installer_required') : '');
      setTone(row.message, null);
    }
    render();
    (row.available && !row.install.hasAttribute('hidden') ? row.install : row.check).focus();
  }

  return { el: card.el, refresh };
}
