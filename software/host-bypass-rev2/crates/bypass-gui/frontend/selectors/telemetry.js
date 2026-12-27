/**
 * Telemetry projections. Values are formatted here; the view only places text.
 * Gating follows 67 §2.6.1 ST4: adc_ok gates the two water channels (and the
 * library-computed delta), aht_ok gates ambient, ina_ok gates current. A gated
 * channel keeps its last value and is labelled, never zeroed.
 */
import {
  flowDisplayLpm,
  flowIsCalibrated,
  flowKOf,
} from '../calibration.js';
import { DASH, duty, fixed, hexFlags, integer, isFiniteNumber, rawNumber } from './format.js';

export const TONE = Object.freeze({ OK: 'ok', WARN: 'warn', DANGER: 'danger', UNKNOWN: 'unknown', INFO: 'info' });

export const READOUT_DEFS = Object.freeze([
  { id: 'waterIn', key: 't_water_in_c', digits: 1, unit: '°C', gate: 'adc' },
  { id: 'waterOut', key: 't_water_out_c', digits: 1, unit: '°C', gate: 'adc' },
  { id: 'deltaT', key: 'delta_t_c', digits: 1, unit: '°C', gate: 'adc' },
  { id: 'flow', key: 'flow_lpm', digits: 2, unit: 'L/min', gate: null },
  { id: 'current', key: 'current_ma', digits: 0, unit: 'mA', gate: 'ina' },
  { id: 'ambient', key: 't_ambient_c', digits: 1, unit: '°C', gate: 'aht' },
]);

function telemetryOf(snapshot) {
  return snapshot && snapshot.telemetry && typeof snapshot.telemetry === 'object' ? snapshot.telemetry : null;
}

function gateOpen(telemetry, gate) {
  if (!gate) return true;
  if (gate === 'adc') return telemetry.adc_ok === true;
  if (gate === 'aht') return telemetry.aht_ok === true;
  if (gate === 'ina') return telemetry.ina_ok === true;
  return true;
}

/**
 * The six L2 readouts. `raw` is always the telemetry value (the settings
 * preview and the evidence drawer keep using it); `valueText` is what the
 * operator sees. Flow alone is display-calibrated: firmware `flow_lpm` is
 * multiplied by 450 / `flow_k_ppl` and rounded to 0.01 L/min, matching the
 * data-page chart. A non-factory K also carries a calibration descriptor so
 * the tile can show the "校准" badge and its tooltip.
 */
export function readouts(snapshot, options = {}) {
  const telemetry = telemetryOf(snapshot);
  const stale = Boolean(snapshot && snapshot.link && snapshot.link.stale);
  const calibration = options && options.calibration ? options.calibration : null;
  const flowK = flowKOf(calibration);
  const flowCalibrated = flowIsCalibrated(calibration);
  return READOUT_DEFS.map((definition) => {
    const raw = telemetry ? telemetry[definition.key] : undefined;
    const present = isFiniteNumber(raw);
    const gated = Boolean(telemetry && definition.gate && !gateOpen(telemetry, definition.gate));
    const display =
      present && definition.id === 'flow' ? flowDisplayLpm(raw, flowK) : present ? raw : null;
    const valueText = present
      ? definition.digits === 0
        ? integer(display)
        : fixed(display, definition.digits)
      : DASH;
    return {
      id: definition.id,
      key: definition.key,
      unit: definition.unit,
      present,
      gated,
      stale: stale && present,
      absent: telemetry === null,
      valueText,
      raw: present ? raw : null,
      display,
      calibration:
        definition.id === 'flow' && present && flowCalibrated
          ? { k: flowK, raw, shown: display }
          : null,
      flagCode: telemetry === null ? 'absent' : gated ? 'gated' : stale ? 'stale' : null,
      tone: present && !stale && !gated ? 'neutral' : 'muted',
    };
  });
}

/**
 * The three tachometer words of the 24 B frame (bytes 8–9 / 10–11 / 12–13).
 * These are measured integers, not a duty projection: a missing, non-integer or
 * negative field is an em dash, while a measured zero is `0 RPM`. Nothing in
 * this module multiplies a duty into a speed.
 */
export const RPM_DEFS = Object.freeze([
  { id: 'rpmPumpA', key: 'rpm_pump_a' },
  { id: 'rpmPumpB', key: 'rpm_pump_b' },
  { id: 'rpmFan', key: 'rpm_fan' },
]);

function rpmValue(raw) {
  return Number.isInteger(raw) && raw >= 0 ? raw : null;
}

export function rpmReadouts(snapshot) {
  const telemetry = telemetryOf(snapshot);
  const stale = Boolean(snapshot && snapshot.link && snapshot.link.stale);
  return RPM_DEFS.map((definition) => {
    const raw = telemetry ? telemetry[definition.key] : undefined;
    const value = rpmValue(raw);
    const present = value !== null;
    return {
      id: definition.id,
      key: definition.key,
      unit: 'RPM',
      present,
      valueText: present ? integer(value) : DASH,
      raw: value,
      stale: stale && present,
      absent: telemetry === null,
      // `absent` means no frame at all; `missing` means the frame arrived but
      // this field was not a usable integer. Both print an em dash.
      flagCode: telemetry === null ? 'absent' : !present ? 'missing' : stale ? 'stale' : null,
      tone: present && !stale ? 'neutral' : 'muted',
    };
  });
}

export function rpmTelemetry(snapshot) {
  const telemetry = telemetryOf(snapshot);
  const sampledAtMs = Number.isFinite(snapshot?.produced_at_ms) && Number.isFinite(telemetry?.age_ms)
    ? snapshot.produced_at_ms - telemetry.age_ms
    : null;
  return {
    readings: rpmReadouts(snapshot),
    present: telemetry !== null,
    stale: Boolean(snapshot && snapshot.link && snapshot.link.stale),
    age_ms: telemetry && isFiniteNumber(telemetry.age_ms) ? telemetry.age_ms : null,
    frameIndex: telemetry && Number.isInteger(telemetry.frame_index) ? telemetry.frame_index : null,
    sessionId: snapshot?.session_id ?? null,
    sampledAtMs,
  };
}

/**
 * The board's switch echo is status-flag bits 3–5 (`sw_pump_a` / `sw_pump_b` /
 * `sw_fan`) — the board echoing the latched host command byte, not a local
 * checkbox and not a measured energisation. Missing/non-boolean fields are
 * unknown (null), never `false`.
 */
export const SWITCH_DEFS = Object.freeze([
  { id: 'pumpA', bit: 0x01, key: 'sw_pump_a' },
  { id: 'pumpB', bit: 0x02, key: 'sw_pump_b' },
  { id: 'fan', bit: 0x04, key: 'sw_fan' },
]);

export function switchEcho(snapshot) {
  const telemetry = telemetryOf(snapshot);
  const command = snapshot && snapshot.command && typeof snapshot.command === 'object' ? snapshot.command : null;
  const stale = Boolean(snapshot && snapshot.link && snapshot.link.stale);
  const channels = SWITCH_DEFS.map((definition) => {
    const raw = telemetry ? telemetry[definition.key] : undefined;
    const known = typeof raw === 'boolean';
    return { id: definition.id, bit: definition.bit, known, echo: known ? raw : null };
  });
  const allKnown = channels.every((channel) => channel.known);
  const echoByte = allKnown
    ? channels.reduce((acc, channel) => (channel.echo ? acc | channel.bit : acc), 0)
    : null;
  const lastCommand = command && Number.isInteger(command.switches) ? switchByte(command.switches) : null;
  return {
    channels,
    present: telemetry !== null,
    stale,
    echoByte,
    echoText: echoByte === null ? DASH : hexFlags(echoByte),
    lastCommand,
    lastCommandText: lastCommand === null ? DASH : hexFlags(lastCommand),
    lastCommandOff: lastCommand === 0,
    mismatch: echoByte !== null && lastCommand !== null && echoByte !== lastCommand,
  };
}

export const READBACK_ROWS = Object.freeze([
  { id: 'pumpA', writtenKey: 'pump_a', appliedKey: 'applied_pump_a_duty' },
  { id: 'pumpB', writtenKey: 'pump_b', appliedKey: 'applied_pump_b_duty' },
  { id: 'fan', writtenKey: 'fan', appliedKey: 'applied_fan_duty' },
]);

function dutyOrNull(value) {
  return Number.isInteger(value) ? value : null;
}

function relationFor(written, applied) {
  if (!Number.isInteger(applied)) return 'unavailable';
  if (applied < 0 || applied > 100) return 'out_of_domain';
  if (!Number.isInteger(written)) return 'unknown';
  return written === applied ? 'equal' : 'diff';
}

export function readback(snapshot) {
  const telemetry = telemetryOf(snapshot);
  const command = snapshot && snapshot.command && typeof snapshot.command === 'object' ? snapshot.command : null;
  const rows = READBACK_ROWS.map((definition) => {
    const applied = telemetry ? dutyOrNull(telemetry[definition.appliedKey]) : null;
    const written = command ? dutyOrNull(command[definition.writtenKey]) : null;
    return {
      id: definition.id,
      setpoint: null, // M1 has no control input state
      written,
      applied,
      relation: relationFor(written, applied),
    };
  });
  const reported = rows.filter((row) => Number.isInteger(row.applied)).length;
  const outOfDomain = rows.some((row) => row.relation === 'out_of_domain');
  const comparable = rows.filter((row) => Number.isInteger(row.written) && Number.isInteger(row.applied));
  const equal = comparable.filter((row) => row.relation === 'equal').length;
  let summary = 'no_telemetry';
  if (telemetry) {
    if (outOfDomain) summary = 'out_of_domain';
    else if (reported === 0) summary = 'none';
    else if (!command) summary = 'no_command';
    else if (equal === rows.length) summary = 'all_equal';
    else summary = 'diff';
  }
  return {
    rows,
    comparison: snapshot?.note?.legacy_readback ?? null,
    timed: snapshot?.engine === 'serial',
    reported,
    total: rows.length,
    outOfDomain,
    comparable: comparable.length,
    equal,
    summary,
    seq: command && Number.isInteger(command.seq) ? command.seq : null,
    age_ms: telemetry && isFiniteNumber(telemetry.age_ms) ? telemetry.age_ms : null,
    rawApplied: rows.map((row) => (row.applied === null ? DASH : rawNumber(row.applied))),
  };
}

/**
 * The 1 Hz `st` line's applied state (`state` DTO): `pa` / `pb` / `fn_duty`
 * are the board's own duty domain (0..100) and `sw` is the whole switch byte.
 * A missing key, a non-integer or an out-of-domain byte renders as an em dash;
 * a measured zero stays `0 %` / `0x00`. Nothing here clamps or substitutes 0.
 */
export const STATE_APPLIED_ROWS = Object.freeze([
  { key: 'pa' },
  { key: 'pb' },
  { key: 'fn_duty' },
]);

function dutyInDomain(value) {
  return Number.isInteger(value) && value >= 0 && value <= 100 ? value : null;
}

function switchByte(value) {
  return Number.isInteger(value) && value >= 0 && value <= 255 ? value : null;
}

export function stateApplied(snapshot) {
  const state = snapshot && snapshot.state && typeof snapshot.state === 'object' ? snapshot.state : null;
  const rows = STATE_APPLIED_ROWS.map(({ key }) => {
    const raw = state ? state[key] : undefined;
    const value = dutyInDomain(raw);
    return {
      key,
      present: Number.isInteger(raw),
      inDomain: value !== null,
      value,
      text: value === null ? DASH : duty(value),
    };
  });
  const switches = switchByte(state ? state.sw : undefined);
  return {
    present: Boolean(state),
    rows,
    switches,
    switchesPresent: Boolean(state && Number.isInteger(state.sw)),
    switchesText: switches === null ? DASH : hexFlags(switches),
    age_ms: state && isFiniteNumber(state.age_ms) ? state.age_ms : null,
    stale: Boolean(state && state.stale === true),
  };
}

export function safety(snapshot) {
  const telemetry = telemetryOf(snapshot);
  if (!telemetry) {
    return {
      code: 'unknown',
      tone: TONE.UNKNOWN,
      ocLatched: null,
      gates: null,
      currentMa: null,
    };
  }
  const gates = { adc: telemetry.adc_ok === true, aht: telemetry.aht_ok === true, ina: telemetry.ina_ok === true };
  const currentMa = isFiniteNumber(telemetry.current_ma) ? telemetry.current_ma : null;
  if (telemetry.oc_latched === true) {
    return { code: 'latched', tone: TONE.DANGER, ocLatched: true, gates, currentMa };
  }
  if (!gates.adc || !gates.aht || !gates.ina) {
    return { code: 'degraded', tone: TONE.WARN, ocLatched: false, gates, currentMa };
  }
  return { code: 'clear', tone: TONE.OK, ocLatched: false, gates, currentMa };
}

/**
 * The 13-key tick has no verdict field and M1 has no comparison producer.
 * Returning `unknown` here is the point: the shell must not manufacture
 * `matching` out of two numbers.
 */
export function verdict() {
  return { code: 'unknown', hasProducer: false, word: null };
}

export const CONCLUSION_CODES = Object.freeze([
  'normal',
  'latched',
  'degraded',
  'stale',
  'waiting',
  'disconnected',
  'linkStalled',
  'handover',
  'authorityUnknown',
  'contradicted',
  'unknown',
]);

export function conclusion(snapshot, parts) {
  const { link, freshness: fresh, safety: secure, ownership: owned } = parts;
  if (!snapshot) {
    return { code: 'unknown', tone: TONE.UNKNOWN, badge: 'unknown' };
  }
  if (!link.open) {
    return { code: 'disconnected', tone: TONE.UNKNOWN, badge: 'unknown' };
  }
  if (!snapshot.telemetry) {
    return { code: 'waiting', tone: TONE.UNKNOWN, badge: 'unknown' };
  }
  if (!link.alive) {
    return { code: 'linkStalled', tone: TONE.WARN, badge: 'degraded' };
  }
  if (secure.code === 'latched') {
    return { code: 'latched', tone: TONE.DANGER, badge: 'latched' };
  }
  if (secure.code === 'degraded') {
    return { code: 'degraded', tone: TONE.WARN, badge: 'degraded' };
  }
  if (owned && owned.agreement === 'contradicted') {
    return { code: 'contradicted', tone: TONE.DANGER, badge: 'contradiction' };
  }
  if (owned && owned.token && owned.token.code === 'unknown') {
    return { code: 'authorityUnknown', tone: TONE.UNKNOWN, badge: 'unknown' };
  }
  if (owned && owned.token && owned.token.code === 'fs') {
    return { code: 'handover', tone: TONE.WARN, badge: 'degraded' };
  }
  if (fresh.code === 'stale') {
    return { code: 'stale', tone: TONE.WARN, badge: 'degraded' };
  }
  return { code: 'normal', tone: TONE.OK, badge: 'none' };
}
