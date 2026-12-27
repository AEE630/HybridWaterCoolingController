/**
 * Display formatting only. No thresholds, no verdicts: a missing value is
 * always an em dash, never a zero (67 §2.6.3 / CR6).
 */

export const DASH = '—';

export function isFiniteNumber(value) {
  return typeof value === 'number' && Number.isFinite(value);
}

export function dashIf(value, formatter) {
  return isFiniteNumber(value) ? formatter(value) : DASH;
}

export function fixed(value, digits = 1) {
  return dashIf(value, (number) => {
    const text = number.toFixed(digits);
    return text === '-0' || /^-0\.0+$/.test(text) ? text.slice(1) : text;
  });
}

export function integer(value) {
  return dashIf(value, (number) => String(Math.trunc(number)));
}

/** Reserved for raw byte/duty fields: no rounding, no clamping (ST6). */
export function rawNumber(value) {
  return dashIf(value, (number) => String(number));
}

export function duty(value) {
  return dashIf(value, (number) => `${number} %`);
}

export function withUnit(valueText, unit) {
  if (valueText === DASH || valueText === null || valueText === undefined || valueText === '') {
    return DASH;
  }
  return unit ? `${valueText} ${unit}` : valueText;
}

export function age(value) {
  if (!isFiniteNumber(value) || value < 0) return DASH;
  if (value < 1000) return `${Math.round(value)} ms`;
  return `${(value / 1000).toFixed(1)} s`;
}

export function seconds(value) {
  if (!isFiniteNumber(value) || value < 0) return DASH;
  return `${(value / 1000).toFixed(1)} s`;
}

export function periodToHz(periodMs) {
  if (!isFiniteNumber(periodMs) || periodMs <= 0) return null;
  return Math.round(1000 / periodMs);
}

function pad(value, width = 2) {
  return String(value).padStart(width, '0');
}

/** Local wall clock with milliseconds, from an epoch-ms number. */
export function clock(epochMs) {
  if (!isFiniteNumber(epochMs)) return DASH;
  const date = new Date(epochMs);
  if (Number.isNaN(date.getTime())) return DASH;
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(
    date.getMilliseconds(),
    3,
  )}`;
}

export function clockSeconds(epochMs) {
  if (!isFiniteNumber(epochMs)) return DASH;
  const date = new Date(epochMs);
  if (Number.isNaN(date.getTime())) return DASH;
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** Short session label (last 4 hex digits of the epoch-ms session id). */
export function shortSession(sessionId) {
  if (!isFiniteNumber(sessionId)) return DASH;
  const hex = Math.trunc(sessionId).toString(16);
  return hex.slice(-4);
}

export function hexFlags(value) {
  if (!isFiniteNumber(value)) return DASH;
  return `0x${value.toString(16).toUpperCase().padStart(2, '0')}`;
}

export function joinParts(parts, separator = ' · ') {
  return parts.filter((part) => part !== null && part !== undefined && part !== '' && part !== DASH).join(separator);
}

/** Raw value rendering for the evidence drawer; strings are not quoted. */
export function rawText(value) {
  if (value === null || value === undefined) return 'null';
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}
