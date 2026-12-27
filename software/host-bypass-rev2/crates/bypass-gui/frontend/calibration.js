/**
 * Host-auto calibration, frontend half (M4-S3).
 *
 * The Rust store (`src/calibration.rs`, `auto-params.json`) is authoritative. This module
 * mirrors its bounds and defaults for the settings form, validates exactly the same fields,
 * and applies the sensor corrections to **display** values only. It is not a second
 * persistence layer: nothing here writes localStorage, and `save` sends the whole calibration
 * through `set_host_auto` with the switch omitted so the backend preserves its current phase. The reply is one flat object
 * (`active`, `phase`, ... plus `revision`/`valid`/`notice`/`params`/`sensors`); only a reply
 * with `valid === true` is reported as success, and an invalid reply surfaces its notice and
 * revision. A refused save changes nothing.
 *
 * The bounds below are pinned against `crates/bypass-auto/src/calibration.rs` by
 * `tools/ui-preview/tests/calibration.test.mjs`, so a Rust-side change cannot silently drift
 * the form. Temperature offsets are 0.1 °C steps; the flow constant is 10 p/L steps. There is
 * no current or RPM calibration: the 5 A trip stays a raw firmware fact.
 */

/** Fan proportional gain bounds [% per °C]. */
export const FAN_KP_MIN = 1;
export const FAN_KP_MAX = 20;
/** Fan integral gain bounds [% per °C per second]. */
export const FAN_KI_MIN = 0.05;
export const FAN_KI_MAX = 5;
/** Pump proportional gain bounds [% per °C]. */
export const PUMP_KP_MIN = 2;
export const PUMP_KP_MAX = 40;
/** Pump integral gain bounds [% per °C per second]. */
export const PUMP_KI_MIN = 0.1;
export const PUMP_KI_MAX = 10;
/** Target bounds [°C]. */
export const APPROACH_TARGET_MIN_C = 4;
export const APPROACH_TARGET_MAX_C = 12;
export const DELTA_RAD_TARGET_MIN_C = 1;
export const DELTA_RAD_TARGET_MAX_C = 6;
/** Dead-band bounds [°C]. */
export const DEADBAND_MIN_C = 0;
export const DEADBAND_MAX_C = 1;
/** Pump floor bounds [%]. */
export const PUMP_MIN_PCT_MIN = 20;
export const PUMP_MIN_PCT_MAX = 50;
/** Sensor bounds. */
export const TEMPERATURE_OFFSET_LIMIT_C = 5;
export const TEMPERATURE_OFFSET_STEP_C = 0.1;
export const FLOW_K_FACTORY_PPL = 450;
export const FLOW_K_MIN_PPL = 100;
export const FLOW_K_MAX_PPL = 2000;
export const FLOW_K_STEP_PPL = 10;

/** The firmware's own values (`config.h:322-358`). */
export const DEFAULT_AUTO_PARAMS = Object.freeze({
  fan_kp: 5,
  fan_ki_per_s: 0.5,
  pump_kp: 10,
  pump_ki_per_s: 1,
  approach_target_c: 8,
  delta_rad_target_c: 3,
  fan_deadband_c: 0.3,
  pump_deadband_c: 0.5,
  pump_min_pct: 30,
});

/** The identity calibration: zero offsets, firmware 450 p/L. */
export const DEFAULT_SENSORS = Object.freeze({
  t_in_offset_c: 0,
  t_out_offset_c: 0,
  t_amb_offset_c: 0,
  flow_k_ppl: FLOW_K_FACTORY_PPL,
});

/** The form's field order and units. Labels are i18n keys resolved by the view. */
export const AUTO_PARAM_DEFS = Object.freeze([
  { id: 'fan_kp', labelKey: 'view.settings.cal.fanKp', unitKey: 'view.settings.cal.unit.pctPerC', min: FAN_KP_MIN, max: FAN_KP_MAX, step: 0.1 },
  { id: 'fan_ki_per_s', labelKey: 'view.settings.cal.fanKi', unitKey: 'view.settings.cal.unit.pctPerCPerS', min: FAN_KI_MIN, max: FAN_KI_MAX, step: 0.01 },
  { id: 'pump_kp', labelKey: 'view.settings.cal.pumpKp', unitKey: 'view.settings.cal.unit.pctPerC', min: PUMP_KP_MIN, max: PUMP_KP_MAX, step: 0.1 },
  { id: 'pump_ki_per_s', labelKey: 'view.settings.cal.pumpKi', unitKey: 'view.settings.cal.unit.pctPerCPerS', min: PUMP_KI_MIN, max: PUMP_KI_MAX, step: 0.01 },
  { id: 'approach_target_c', labelKey: 'view.settings.cal.approach', unitKey: 'view.settings.cal.unit.c', min: APPROACH_TARGET_MIN_C, max: APPROACH_TARGET_MAX_C, step: 0.1 },
  { id: 'delta_rad_target_c', labelKey: 'view.settings.cal.delta', unitKey: 'view.settings.cal.unit.c', min: DELTA_RAD_TARGET_MIN_C, max: DELTA_RAD_TARGET_MAX_C, step: 0.1 },
  { id: 'fan_deadband_c', labelKey: 'view.settings.cal.fanDeadband', unitKey: 'view.settings.cal.unit.c', min: DEADBAND_MIN_C, max: DEADBAND_MAX_C, step: 0.05 },
  { id: 'pump_deadband_c', labelKey: 'view.settings.cal.pumpDeadband', unitKey: 'view.settings.cal.unit.c', min: DEADBAND_MIN_C, max: DEADBAND_MAX_C, step: 0.05 },
  { id: 'pump_min_pct', labelKey: 'view.settings.cal.pumpMin', unitKey: 'view.settings.cal.unit.pct', min: PUMP_MIN_PCT_MIN, max: PUMP_MIN_PCT_MAX, step: 1 },
]);

export const SENSOR_OFFSET_DEFS = Object.freeze([
  { id: 't_in_offset_c', labelKey: 'view.settings.cal.tIn', min: -TEMPERATURE_OFFSET_LIMIT_C, max: TEMPERATURE_OFFSET_LIMIT_C, step: TEMPERATURE_OFFSET_STEP_C, enforceStep: true },
  { id: 't_out_offset_c', labelKey: 'view.settings.cal.tOut', min: -TEMPERATURE_OFFSET_LIMIT_C, max: TEMPERATURE_OFFSET_LIMIT_C, step: TEMPERATURE_OFFSET_STEP_C, enforceStep: true },
  { id: 't_amb_offset_c', labelKey: 'view.settings.cal.tAmb', min: -TEMPERATURE_OFFSET_LIMIT_C, max: TEMPERATURE_OFFSET_LIMIT_C, step: TEMPERATURE_OFFSET_STEP_C, enforceStep: true },
]);

export const FLOW_K_DEF = Object.freeze({
  id: 'flow_k_ppl',
  labelKey: 'view.settings.cal.flowK',
  min: FLOW_K_MIN_PPL,
  max: FLOW_K_MAX_PPL,
  step: FLOW_K_STEP_PPL,
  enforceStep: true,
});

const PARAM_IDS = Object.freeze(AUTO_PARAM_DEFS.map((def) => def.id));
const SENSOR_IDS = Object.freeze([...SENSOR_OFFSET_DEFS.map((def) => def.id), FLOW_K_DEF.id]);

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function defaultSnapshot() {
  return {
    params: { ...DEFAULT_AUTO_PARAMS },
    sensors: { ...DEFAULT_SENSORS },
    revision: 0,
    valid: true,
    notice: null,
  };
}

function toNumber(value) {
  if (typeof value === 'number') return value;
  if (typeof value === 'string' && value.trim() !== '') return Number(value);
  return Number.NaN;
}

/**
 * The `set_host_auto` reply's best-effort save error (R-A8), or null. A disable stops the
 * engine first and saves afterwards, so a non-null value means "auto is off, the calibration
 * did not reach the disk" — never a successful save.
 */
function persistErrorOf(reply) {
  return isPlainObject(reply) &&
    typeof reply.persist_error === 'string' &&
    reply.persist_error !== ''
    ? reply.persist_error
    : null;
}

/**
 * One field's error, or null. Codes are stable and rendered by the view:
 * `required` (not a number), `range` (outside min..max), `step` (not on the grid).
 */
export function validateField(def, raw) {
  const value = toNumber(raw);
  if (!Number.isFinite(value)) return { code: 'required' };
  if (value < def.min || value > def.max) return { code: 'range' };
  // Only the fields whose Rust model documents a step grid enforce it. Auto parameters accept
  // any finite value inside their bounds; the HTML `step` is an input affordance there.
  if (def.step && def.enforceStep) {
    const units = value / def.step;
    if (Math.abs(units - Math.round(units)) > 1e-6) return { code: 'step' };
  }
  return null;
}

function validateInto(defs, source) {
  const values = {};
  const errors = {};
  for (const def of defs) {
    const error = validateField(def, source ? source[def.id] : undefined);
    if (error) errors[def.id] = error;
    else values[def.id] = Number(toNumber(source[def.id]).toFixed(6));
  }
  return { values, errors };
}

export function validateParams(source) {
  return validateInto(AUTO_PARAM_DEFS, source);
}

export function validateSensors(source) {
  const offsets = validateInto(SENSOR_OFFSET_DEFS, source);
  const flow = validateInto([FLOW_K_DEF], source);
  const values = { ...offsets.values, ...flow.values };
  const errors = { ...offsets.errors, ...flow.errors };
  if (!errors.flow_k_ppl && !Number.isInteger(values.flow_k_ppl)) {
    // The flow constant is an integer count; a fractional value is not a pulse constant even
    // when it sits inside the range and on the 10 p/L grid.
    errors.flow_k_ppl = { code: 'step' };
  }
  return { values, errors };
}

export function validateCalibration(params, sensors) {
  const checkedParams = validateParams(params);
  const checkedSensors = validateSensors(sensors);
  const errors = { params: checkedParams.errors, sensors: checkedSensors.errors };
  return {
    ok: Object.keys(errors.params).length === 0 && Object.keys(errors.sensors).length === 0,
    values: { params: checkedParams.values, sensors: checkedSensors.values },
    errors,
  };
}

/**
 * A whole snapshot from `engine_mode.calibration` / a `set_host_auto` reply, or null. There is
 * no tick key to read: the frozen `bypass://tick` payload keeps its sixteen keys, so every
 * calibration read goes through one of those two IPC answers.
 */
export function sanitizeSnapshot(value) {
  if (!isPlainObject(value)) return null;
  const checked = validateCalibration(value.params, value.sensors);
  if (!checked.ok) return null;
  return {
    params: checked.values.params,
    sensors: checked.values.sensors,
    revision: Number.isInteger(value.revision) && value.revision >= 0 ? value.revision : 0,
    valid: value.valid !== false,
    notice: typeof value.notice === 'string' && value.notice !== '' ? value.notice : null,
  };
}

export function paramsAreFactory(params) {
  return PARAM_IDS.every((id) => Number(params && params[id]) === DEFAULT_AUTO_PARAMS[id]);
}

export function sensorsAreIdentity(sensors) {
  return SENSOR_IDS.every((id) => Number(sensors && sensors[id]) === DEFAULT_SENSORS[id]);
}

export function calibrationIsIdentity(calibration) {
  return paramsAreFactory(calibration && calibration.params) && sensorsAreIdentity(calibration && calibration.sensors);
}

/** Offset a raw temperature [°C]. A non-finite reading stays non-finite. */
export function calibrateTemperature(rawC, offsetC) {
  return Number.isFinite(rawC) ? rawC + Number(offsetC || 0) : rawC;
}

/** Scale a firmware flow reading [L/min] by the pulse constant (450 / K). */
export function calibrateFlow(rawLpm, flowK) {
  const k = Number(flowK);
  if (!Number.isFinite(rawLpm) || !Number.isFinite(k) || k <= 0) return rawLpm;
  return (rawLpm * FLOW_K_FACTORY_PPL) / k;
}

/**
 * The operator-facing flow resolution: 0.01 L/min, the same grid the 24 B frame
 * uses. Every display path (run tile, data chart, settings preview) rounds here
 * so the same sample cannot show two different numbers.
 */
export function flowDisplayLpm(rawLpm, flowK) {
  const scaled = calibrateFlow(rawLpm, flowK);
  if (!Number.isFinite(scaled)) return scaled;
  return Number(scaled.toFixed(2));
}

/**
 * The pulse constant behind a calibration snapshot, a bare sensors object or
 * null. A missing/invalid value means the firmware identity (450 p/L), never a
 * zero divisor.
 */
export function flowKOf(calibration) {
  const sensors =
    calibration && typeof calibration === 'object' && calibration.sensors && typeof calibration.sensors === 'object'
      ? calibration.sensors
      : calibration;
  const k = Number(sensors && sensors.flow_k_ppl);
  return Number.isFinite(k) && k > 0 ? k : FLOW_K_FACTORY_PPL;
}

/** Whether displayed flow needs the "calibrated" badge (K ≠ 450 p/L). */
export function flowIsCalibrated(calibration) {
  return flowKOf(calibration) !== FLOW_K_FACTORY_PPL;
}

/**
 * Delta temperature follows both offsets. The payload's `delta_t_c` is the library's
 * `out - in`, so calibrated = `raw + off_out - off_in` (not the reverse).
 */
// The host-auto PI's `t_in - t_out` is the radiator delta, a different metric; this display fix does not flip it.
export function calibrateDelta(rawDeltaC, tInOffsetC, tOutOffsetC) {
  if (!Number.isFinite(rawDeltaC)) return rawDeltaC;
  return rawDeltaC + Number(tOutOffsetC || 0) - Number(tInOffsetC || 0);
}

/**
 * The frontend's copy of the last known calibration and of this session's host-auto switch.
 * `save` is the only writer and it goes through `set_host_auto`; `adoptSnapshot` is the read
 * path (`engine_mode.calibration` answer at boot, `set_host_auto` reply after a save). Auto
 * is never persisted (D5), so a fresh window starts with it off until a reply says otherwise.
 */
export function createCalibrationStore({ invoke = null, initial = null } = {}) {
  let ready = Boolean(sanitizeSnapshot(initial));
  let current = sanitizeSnapshot(initial) || defaultSnapshot();
  // Session-only belief: the tick carries no auto key, so this starts `false` (active never
  // persists) and moves only when a `set_host_auto` reply reports the state it left behind.
  let autoActive = false;
  const listeners = new Set();

  function get() {
    return {
      params: { ...current.params },
      sensors: { ...current.sensors },
      revision: current.revision,
      valid: current.valid,
      notice: current.notice,
      autoActive,
    };
  }

  function same(a, b) {
    return (
      a.revision === b.revision &&
      a.valid === b.valid &&
      a.notice === b.notice &&
      PARAM_IDS.every((id) => a.params[id] === b.params[id]) &&
      SENSOR_IDS.every((id) => a.sensors[id] === b.sensors[id])
    );
  }

  function notify() {
    for (const listener of [...listeners]) {
      try {
        listener(get());
      } catch {
        // One broken subscriber must not stop the others.
      }
    }
  }

  function commit(next, { authoritative = false } = {}) {
    const changedReady = authoritative && !ready;
    if (authoritative) ready = true;
    const changedAuto = typeof next.autoActive === 'boolean' && next.autoActive !== autoActive;
    if (typeof next.autoActive === 'boolean') autoActive = next.autoActive;
    const calibration = { ...next };
    delete calibration.autoActive;
    if (!calibration.params || same(current, calibration)) {
      if (changedAuto || changedReady) notify();
      return get();
    }
    current = calibration;
    notify();
    return get();
  }

  function adoptSnapshot(snapshot, { auto = undefined } = {}) {
    const next = sanitizeSnapshot(snapshot);
    if (!next) return get();
    // A late reply carrying an older revision must not undo a just-saved calibration.
    if (next.revision < current.revision) return get();
    return commit({ ...next, autoActive: typeof auto === 'boolean' ? auto : autoActive }, { authoritative: true });
  }

  async function save(params, sensors) {
    const checked = validateCalibration(params, sensors);
    if (!checked.ok) return { ok: false, errors: checked.errors };
    if (typeof invoke !== 'function') {
      return { ok: false, error: 'no command channel' };
    }
    let result;
    try {
      result = await invoke('set_host_auto', {
        params: checked.values.params,
        calibration: checked.values.sensors,
      });
    } catch (error) {
      return { ok: false, error: String(error) };
    }
    if (!result || result.ok !== true) {
      return { ok: false, error: (result && result.error) || 'set_host_auto failed' };
    }
    const reply = result.value;
    const applied = sanitizeSnapshot(reply);
    if (!applied) {
      return { ok: false, invalid: true, notice: null, revision: current.revision, value: get() };
    }
    commit({ ...applied, autoActive: reply.active }, { authoritative: true });
    // A disable stops the engine first and saves afterwards; a failed save is reported, never
    // claimed as success, and never re-opens the loop that was just stopped (R-A8).
    const persistError = persistErrorOf(reply);
    if (persistError) {
      return {
        ok: false,
        persistError,
        error: persistError,
        invalid: false,
        notice: applied.notice,
        revision: applied.revision,
        value: get(),
      };
    }
    // The contract's success condition is the reply's own `valid: true`. A `false` reply
    // still means the store fell back to factory values: adopt them, but show the notice.
    if (reply.valid !== true) {
      return {
        ok: false,
        invalid: true,
        notice: applied.notice,
        revision: applied.revision,
        value: get(),
      };
    }
    return { ok: true, value: get() };
  }

  /**
   * The control page's explicit enable/disable. One IPC call, one switch: **enabling** carries
   * the current calibration so the backend's loop starts with what the settings page shows;
   * **disabling carries only the switch** (FC2-01), so a stop never waits on a calibration
   * save. Neither half is edited here. The reply is the only auto snapshot this window gets —
   * there is no auto tick key, and `active` is never persisted (D5). A reply whose `valid` is
   * false is adopted as the factory fallback but is not reported as a successful switch.
   *
   * The result separates the request completing (`auto` present), the switch matching the
   * request (`accepted`), the calibration being valid (`invalid`) and a failed best-effort save
   * of a stop (`persistError`). The caller renders the snapshot either way; only
   * `accepted && !invalid && !persistError` may be called "enabled"/"disabled and saved".
   */
  async function requestAuto(active) {
    if (typeof active !== 'boolean') return { ok: false, error: 'active must be a boolean' };
    if (typeof invoke !== 'function') return { ok: false, error: 'no command channel' };
    let result;
    try {
      result = await invoke(
        'set_host_auto',
        active
          ? {
              active,
              params: { ...current.params },
              calibration: { ...current.sensors },
            }
          : { active },
      );
    } catch (error) {
      return { ok: false, error: String(error) };
    }
    if (!result || result.ok !== true) {
      return { ok: false, error: (result && result.error) || 'set_host_auto failed' };
    }
    const reply = result.value;
    const applied = sanitizeSnapshot(reply);
    if (!applied) {
      return {
        ok: false,
        invalid: true,
        accepted: false,
        notice: null,
        revision: current.revision,
        auto: null,
        value: get(),
      };
    }
    if (!isPlainObject(reply) || typeof reply.active !== 'boolean') {
      commit({ ...applied }, { authoritative: true });
      return {
        ok: false,
        invalid: true,
        accepted: false,
        notice: applied.notice,
        revision: applied.revision,
        auto: null,
        value: get(),
      };
    }
    const replyAuto = reply.active;
    // `valid:false` means the store fell back to factory values; never let that reply
    // establish a session "auto is on" belief the control card then has to disown.
    commit({ ...applied, autoActive: applied.valid === false ? false : replyAuto }, { authoritative: true });
    const accepted = replyAuto === active;
    // A stop stops the engine first and saves afterwards (R-A8). A failed save is reported as
    // such with the (already stopped) snapshot — the caller must not claim success, but the
    // mode does go back to manual because the engine's state is what the reply carries.
    const persistError = persistErrorOf(reply);
    if (persistError) {
      return {
        ok: false,
        persistError,
        error: persistError,
        invalid: applied.valid === false,
        accepted,
        notice: applied.notice,
        revision: applied.revision,
        auto: reply,
        value: get(),
      };
    }
    if (applied.valid === false) {
      return {
        ok: false,
        invalid: true,
        accepted,
        notice: applied.notice,
        revision: applied.revision,
        auto: reply,
        value: get(),
      };
    }
    return {
      ok: accepted,
      invalid: false,
      accepted,
      notice: applied.notice,
      revision: applied.revision,
      auto: reply,
      value: get(),
    };
  }

  function reset() {
    return save(DEFAULT_AUTO_PARAMS, DEFAULT_SENSORS);
  }

  function subscribe(listener) {
    if (typeof listener !== 'function') return () => {};
    listeners.add(listener);
    return () => listeners.delete(listener);
  }

  return {
    get,
    isReady: () => ready,
    save,
    reset,
    requestAuto,
    adoptSnapshot,
    /** Session-only, used by the control page's live test doubles and by tests. */
    setAutoActive(active) {
      return commit({ ...current, autoActive: Boolean(active) });
    },
    subscribe,
    isFactory: () => paramsAreFactory(current.params) && sensorsAreIdentity(current.sensors),
  };
}
