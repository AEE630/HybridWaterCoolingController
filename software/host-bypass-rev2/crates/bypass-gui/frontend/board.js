const READ_ACTIONS = new Set(['get_config', 'get_tuning', 'list_probes', 'confirm_legacy', 'configure_heat']);
const CONFIRM_ACTIONS = new Set(['stop', 'clear_ocp', 'start', 'write_config',
  'save_temperature_calibration', 'reset_temperature_calibration']);

export function boardRequestContext(status) {
  if (status?.generation !== 'v2' || !status.session_open) return null;
  const telemetry = status.telemetry;
  return {
    device_id: status.device_id,
    protocol_session: status.protocol_session,
    config_revision: telemetry?.config_revision ?? null,
    mode: telemetry?.mode ?? null,
    output_state: telemetry?.output_state ?? null,
    grant_id: telemetry?.grant_id ?? null,
    flags: telemetry?.flags ?? null,
    intent_epoch: status.intent_epoch ?? 0,
  };
}

export function contextMatches(left, right, action) {
  if (!left || !right) return false;
  const keys = action === 'stop' ? ['device_id', 'protocol_session'] : Object.keys(left);
  return keys.every((key) => left[key] === right[key]);
}

export function createBoardClient(commands, { confirm } = {}) {
  let current = null;
  let reading = null;
  let sending = null;
  let intentEpoch = 0;
  let cancelConfirmation = null;
  let confirmOperation = confirm;
  const listeners = new Set();
  const idle = new Set();
  function release(token) {
    if (sending !== token) return;
    sending = null;
    for (const resume of idle) resume();
  }

  function cancelIntent() {
    intentEpoch += 1;
    cancelConfirmation?.();
  }

  function publish(value) {
    if (current?.generation === 'v2' && (!contextMatches(boardRequestContext(current), boardRequestContext(value), sending?.action) ||
        (current.write_enabled && !value?.write_enabled))) cancelIntent();
    current = value;
    for (const listener of listeners) listener(current);
  }

  function refresh() {
    if (reading) return reading;
    reading = Promise.resolve().then(async () => {
      const reply = await commands.invoke('board_status', {});
      publish(reply.ok ? reply.value : { generation: 'identifying', error: reply.error });
    }).catch((error) => {
      publish({ generation: 'identifying', error: String(error) });
    }).finally(() => { reading = null; });
    return reading;
  }

  async function waitForPermission(receipt, valid) {
    const deadline = Date.now() + 1800;
    do {
      await refresh();
      if (!valid()) return false;
      const outcome = boardRequestOutcome(current, receipt);
      if (outcome?.state === 'succeeded') return current.write_enabled === true;
      if (outcome && !['pending', 'unconfirmed'].includes(outcome.state)) return false;
      await new Promise((resolve) => setTimeout(resolve, 40));
    } while (Date.now() < deadline);
    return false;
  }

  async function request(action, fields = {}, options = {}) {
    const stop = action === 'stop';
    const priority = stop || action === 'release_control' || (action === 'set_write_permission' && !fields.enabled);
    if (priority) cancelIntent();
    if (sending && !priority) return { ok: false, busy: true };
    // As in the Rust session, STOP survives a change of grant on the same device.
    // Explicit cancellation, loss of write permission and session changes still abort it.
    const token = { action };
    sending = token;
    const epoch = intentEpoch;
    const context = boardRequestContext(current);
    const valid = () => epoch === intentEpoch && (!options.isCurrent || options.isCurrent()) &&
      (current?.generation !== 'v2' || contextMatches(context, boardRequestContext(current), action));

    async function ask(kind) {
      if (!confirmOperation) return false;
      const controller = new AbortController();
      let cancel;
      const cancelled = new Promise((resolve) => { cancel = () => { controller.abort(); resolve(false); }; });
      cancelConfirmation = cancel;
      try {
        return await Promise.race([
          Promise.resolve(confirmOperation({ kind, action: options.intentAction || action, fields, context, status: current, signal: controller.signal })), cancelled,
        ]) === true && valid();
      } finally {
        if (cancelConfirmation === cancel) cancelConfirmation = null;
      }
    }

    async function invoke(name, args) {
      return commands.invoke('board_request', { request: { ...args, action: name },
        ...(context ? { context } : {}) });
    }

    try {
      if (!valid()) return { ok: false, error: 'stale_intent' };
      const enable = action === 'set_write_permission' && fields.enabled;
      const needsPermission = current?.generation === 'v2' && !READ_ACTIONS.has(action) &&
        action !== 'set_write_permission' && !current.write_enabled;
      const consequence = CONFIRM_ACTIONS.has(action) || (action === 'set_tuning' && fields.operation === 'save');
      const needsConsequence = consequence && !options.consequencesConfirmed;
      if ((enable || needsPermission) && !(await ask(needsConsequence ? 'permission_consequence' : 'permission'))) {
        return { ok: false, cancelled: true, error: 'permission_cancelled' };
      }
      // Boot authorization may have completed during the STOP confirmation.
      if (needsPermission && !(stop && current?.write_enabled)) {
        const permission = await invoke('set_write_permission', { enabled: true });
        if (!permission?.ok || !permission.value || !(await waitForPermission(permission.value, valid))) {
          return { ok: false, error: 'write_not_authorized' };
        }
      }
      if (needsConsequence && !enable && !needsPermission && !(await ask('consequence'))) {
        return { ok: false, cancelled: true, error: 'operation_cancelled' };
      }
      if (!valid()) return { ok: false, error: 'stale_intent' };
      const requestFields = action === 'start' && fields.confirm_uncertain === undefined
        ? { ...fields, confirm_uncertain: false }
        : fields;
      const response = await invoke(action, requestFields);
      if (enable && response?.ok && (!response.value || !(await waitForPermission(response.value, valid)))) {
        return { ok: false, error: 'write_not_authorized' };
      }
      if (reading) await reading;
      await refresh();
      return response;
    } catch (error) {
      return { ok: false, error: String(error) };
    } finally {
      release(token);
    }
  }

  async function confirmCalibration(action, { permission = false, isCurrent } = {}) {
    const stop = action === 'stop_calibration';
    if (stop) cancelIntent();
    if (sending && !stop) return false;
    const token = Symbol(action);
    sending = token;
    const epoch = intentEpoch;
    const context = boardRequestContext(current);
    const valid = () => epoch === intentEpoch && (!isCurrent || isCurrent()) &&
      contextMatches(context, boardRequestContext(current));
    const controller = new AbortController();
    let cancel;
    const cancelled = new Promise((resolve) => { cancel = () => { controller.abort(); resolve(false); }; });
    cancelConfirmation = cancel;
    try {
      if (!context || !confirmOperation) return false;
      const kind = permission && !current.write_enabled ? 'permission_consequence' : 'consequence';
      const accepted = await Promise.race([
        Promise.resolve(confirmOperation({ kind, action, fields: {}, context, status: current, signal: controller.signal })),
        cancelled,
      ]);
      if (accepted !== true || !valid()) return false;
      if (permission && !current.write_enabled) {
        const response = await commands.invoke('board_request', {
          request: { action: 'set_write_permission', enabled: true }, context,
        });
        if (!response?.ok || !response.value) return false;
        if (!(await waitForPermission(response.value, valid))) return false;
      }
      return valid() ? boardRequestContext(current) : false;
    } finally {
      if (cancelConfirmation === cancel) cancelConfirmation = null;
      release(token);
    }
  }

  async function authorizeFirmwareUpdate() {
    const context = boardRequestContext(current);
    if (!context) return false;
    if (!current.write_enabled) {
      const response = await request('set_write_permission', { enabled: true }, { intentAction: 'install_update' });
      if (!response?.ok) return false;
    }
    if (!contextMatches(context, boardRequestContext(current))) return false;
    return current.write_enabled ? boardRequestContext(current) : false;
  }

  return {
    get: () => current,
    busy: () => Boolean(sending),
    onIdle(resume) { idle.add(resume); return () => idle.delete(resume); },
    refresh,
    async refreshAfterPending() {
      // A poll already in progress may predate the command acknowledgement.
      if (reading) await reading;
      return refresh();
    },
    request,
    cancelIntent,
    invoke: (command, args = {}) => commands.invoke(command, args),
    confirmCalibration,
    authorizeFirmwareUpdate,
    setConfirmation(handler) { confirmOperation = handler; },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export function canUseLegacyBoard(status) {
  return status === null || status.generation === 'fixture' ||
    (status.generation === 'legacy' && status.legacy_ready && status.legacy_confirmed);
}

export function hasFreshBoardTelemetry(status) {
  return Boolean(status?.session_open && status.telemetry &&
    Number.isFinite(status.telemetry_age_ms) && status.telemetry_age_ms <= 500);
}

const DEFAULT_FLOW_AGE_MS = 2000;

export function flowWindowValid(config, stopMs) {
  // One pulse must arrive strictly before the sample expires, including the default window.
  return config.flow_target_ml_min * config.flow_k_ppl * (stopMs || DEFAULT_FLOW_AGE_MS) > 60000000;
}

export function boardSamples(status) {
  const telemetry = status?.telemetry;
  if (!telemetry) return [];
  const frameFresh = hasFreshBoardTelemetry(status);
  const frameAge = status.telemetry_age_ms ?? 0;
  const aged = (sample, maxAge) => {
    const age_ms = sample.age_ms + frameAge;
    const quality = sample.quality === 1 && (!frameFresh || age_ms > maxAge) ? 5 : sample.quality;
    return { ...sample, age_ms, quality };
  };
  const current = {
    value: telemetry.current_ma, quality: telemetry.current_quality, age_ms: telemetry.current_age_ms,
    seq: (telemetry.uptime_ms - telemetry.current_age_ms) >>> 0,
  };
  const tuning = status.tuning;
  const flowAge = tuning && tuning.revision === telemetry.config_revision
    ? tuning.effective.flow_stop_ms || DEFAULT_FLOW_AGE_MS : DEFAULT_FLOW_AGE_MS;
  return [...telemetry.temperature.map((sample) => aged(sample, 2500)), aged(telemetry.flow, flowAge),
    aged(current, 1000)];
}

export function canStopBoard(status) {
  return status?.generation === 'v2' && Boolean(status.session_open);
}

export function boardRequestOutcome(status, receipt) {
  if (!receipt) return null;
  const matches = (value) => value?.session === receipt.session && value?.seq === receipt.seq;
  return status?.request_results?.find((result) => matches(result.receipt)) ||
    { state: matches(status?.pending_request) ? 'pending' : 'unconfirmed' };
}
