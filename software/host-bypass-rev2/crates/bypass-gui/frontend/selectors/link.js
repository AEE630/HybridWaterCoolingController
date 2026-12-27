/**
 * Link-state vocabulary. Every decision here is a one-to-one read of backend
 * fields from M1-CONTRACT §4.1: `link.open`, `link.alive`, `telemetry === null`,
 * `link.stale`. Freshness is never derived from an age threshold by the UI.
 */

export const LINK_CODES = Object.freeze({
  NO_SNAPSHOT: 'no_snapshot',
  DISCONNECTED: 'disconnected',
  WAITING: 'waiting',
  STALE: 'stale',
  FRESH: 'fresh',
  LINK_STALLED: 'link_stalled',
});

export const HEARTBEAT_REASONS = Object.freeze([
  'link_closed',
  'no_command_yet',
  'handed_over',
  'not_armed',
  'latched',
  'auto_aborted',
  'suspended_selftest',
]);

const HEARTBEAT_TONE = Object.freeze({
  link_closed: 'warn',
  no_command_yet: 'unknown',
  handed_over: 'unknown',
  not_armed: 'unknown',
  latched: 'warn',
  // M4-S4's auto stop deliberately suspends the 500 ms re-send; the board's own
  // lease/fallback takes over. It is a held lease, not a running one.
  auto_aborted: 'warn',
  suspended_selftest: 'unknown',
});

function linkOf(snapshot) {
  return snapshot && snapshot.link && typeof snapshot.link === 'object' ? snapshot.link : null;
}

export function connection(snapshot) {
  const link = linkOf(snapshot);
  if (!link) {
    return { code: LINK_CODES.NO_SNAPSHOT, tone: 'unknown', open: false, alive: false, port: null, baud: null, stale: false, error: null };
  }
  const base = {
    open: link.open === true,
    alive: link.alive === true,
    port: typeof link.port === 'string' && link.port.length > 0 ? link.port : null,
    baud: typeof link.baud === 'number' ? link.baud : null,
    stale: link.stale === true,
    error: typeof link.error === 'string' ? link.error : null,
  };
  if (!base.open) return { ...base, code: LINK_CODES.DISCONNECTED, tone: 'unknown' };
  if (!base.alive) return { ...base, code: LINK_CODES.LINK_STALLED, tone: 'warn' };
  if (!snapshot.telemetry) return { ...base, code: LINK_CODES.WAITING, tone: 'unknown' };
  if (base.stale) return { ...base, code: LINK_CODES.STALE, tone: 'warn' };
  return { ...base, code: LINK_CODES.FRESH, tone: 'ok' };
}

export function freshness(snapshot) {
  const link = linkOf(snapshot);
  if (!link) return { code: LINK_CODES.NO_SNAPSHOT, tone: 'unknown', age_ms: null };
  if (link.open !== true) return { code: LINK_CODES.DISCONNECTED, tone: 'unknown', age_ms: null };
  if (!snapshot.telemetry) return { code: LINK_CODES.WAITING, tone: 'unknown', age_ms: null };
  const age = typeof snapshot.telemetry.age_ms === 'number' ? snapshot.telemetry.age_ms : null;
  if (link.stale === true) return { code: LINK_CODES.STALE, tone: 'warn', age_ms: age };
  return { code: LINK_CODES.FRESH, tone: 'ok', age_ms: age };
}

export function heartbeat(snapshot) {
  const link = linkOf(snapshot);
  const hb = link && link.heartbeat && typeof link.heartbeat === 'object' ? link.heartbeat : null;
  if (!hb) {
    return {
      code: 'unknown',
      tone: 'unknown',
      running: null,
      sent: null,
      age_ms: null,
      expected_ms: null,
      reason: null,
      reasonKnown: false,
    };
  }
  const reason = typeof hb.reason === 'string' ? hb.reason : null;
  const expected = typeof hb.expected_ms === 'number' ? hb.expected_ms : null;
  if (hb.running === true) {
    return {
      code: 'running',
      tone: 'ok',
      running: true,
      sent: typeof hb.sent === 'number' ? hb.sent : null,
      age_ms: typeof hb.age_ms === 'number' ? hb.age_ms : null,
      expected_ms: expected,
      reason: null,
      reasonKnown: true,
    };
  }
  const reasonKnown = reason !== null && HEARTBEAT_REASONS.includes(reason);
  return {
    code: reasonKnown ? `paused.${reason}` : 'paused.unknown_reason',
    tone: reasonKnown ? HEARTBEAT_TONE[reason] : 'unknown',
    running: false,
    sent: typeof hb.sent === 'number' ? hb.sent : null,
    age_ms: typeof hb.age_ms === 'number' ? hb.age_ms : null,
    expected_ms: expected,
    reason,
    reasonKnown,
  };
}

export const OWNER_CODES = Object.freeze({
  host: 'host',
  idle: 'idle',
  fs: 'fs',
  unknown: 'unknown',
});

export function ownerCode(telemetry) {
  if (!telemetry) return null;
  const name = typeof telemetry.owner_name === 'string' ? telemetry.owner_name : '';
  return Object.prototype.hasOwnProperty.call(OWNER_CODES, name) ? name : 'unknown';
}

export function ownership(snapshot) {
  const telemetry = snapshot && snapshot.telemetry ? snapshot.telemetry : null;
  const state = snapshot && snapshot.state && typeof snapshot.state === 'object' ? snapshot.state : null;
  const code = ownerCode(telemetry);
  const token = telemetry
    ? {
        raw: typeof telemetry.owner === 'number' ? telemetry.owner : null,
        name: typeof telemetry.owner_name === 'string' ? telemetry.owner_name : null,
        code: code || 'unknown',
        age_ms: typeof telemetry.age_ms === 'number' ? telemetry.age_ms : null,
      }
    : null;
  const stateLine = state
    ? {
        owner: typeof state.owner === 'string' ? state.owner : null,
        age_ms: typeof state.age_ms === 'number' ? state.age_ms : null,
        stale: state.stale === true,
      }
    : null;
  let agreement = 'unknown';
  if (token && stateLine && token.name && stateLine.owner) {
    agreement = token.name === stateLine.owner ? 'matching' : 'contradicted';
  }
  return { token, state: stateLine, agreement };
}
