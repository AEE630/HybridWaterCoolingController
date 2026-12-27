/**
 * Evidence-drawer model. Raw keys and raw values only: this is the one place
 * machine words are allowed (67 §2.5.1 CR10). No field is renamed or added.
 */
import { DASH, age, clock, clockSeconds, rawText, shortSession } from './format.js';
import { stateApplied } from './telemetry.js';

export const TELEMETRY_KEYS = Object.freeze([
  'frame_index',
  'age_ms',
  't_water_in_c',
  't_water_out_c',
  't_ambient_c',
  'delta_t_c',
  'rpm_pump_a',
  'rpm_pump_b',
  'rpm_fan',
  'flow_lpm',
  'current_ma',
  'adc_ok',
  'aht_ok',
  'ina_ok',
  'oc_latched',
  'sw_pump_a',
  'sw_pump_b',
  'sw_fan',
  'status_flags',
  'owner',
  'owner_name',
  'applied_pump_a_duty',
  'applied_pump_b_duty',
  'applied_fan_duty',
]);

export const LINK_KEYS = Object.freeze(['open', 'port', 'baud', 'alive', 'stale', 'error', 'heartbeat']);
export const HEARTBEAT_KEYS = Object.freeze(['expected_ms', 'sent', 'age_ms', 'running', 'reason']);
export const COUNTER_KEYS = Object.freeze([
  'tx_frames',
  'rx_frames',
  'rx_checksum_errors',
  'rx_debug_frames',
  'rx_debug_dropped',
  'rx_state_lines',
  'state_line_fragments',
  'tx_bytes',
  'rx_bytes',
  'rx_debug_line_violations',
  'debug_lines_evicted',
  'wire_units_none',
]);
export const NOTE_KEYS = Object.freeze(['status_unknown', 'state_domain', 'state_strict_ok']);
export const WIRE_KEYS = Object.freeze(['capacity', 'total', 'missed', 'entries']);
export const WIRE_ENTRY_KEYS = Object.freeze(['n', 't', 'dir', 'tag', 'len', 'hex']);
export const STATE_KEYS = Object.freeze(['owner', 'ocp', 'arm', 'pa', 'pb', 'fn_duty', 'sw', 'cur', 'age_ms', 'stale']);
export const COMMAND_KEYS = Object.freeze(['pump_a', 'pump_b', 'fan', 'switches', 'seq', 'self_test']);

const WIRE_LIMIT = 160;

function rowsOf(object, keys, prefix = '') {
  if (!object || typeof object !== 'object') return [];
  return keys.map((key) => ({
    key: prefix ? `${prefix}.${key}` : key,
    value: rawText(object[key]),
  }));
}

function wireRows(history) {
  if (!Array.isArray(history) || history.length === 0) {
    return { rows: [], total: 0, missed: 0, capacity: 0, truncated: false };
  }
  const seen = new Set();
  const picked = [];
  let total = 0;
  let missed = 0;
  let capacity = 0;
  for (let index = history.length - 1; index >= 0; index -= 1) {
    const snapshot = history[index];
    const wire = snapshot && snapshot.wire;
    if (!wire || typeof wire !== 'object') continue;
    if (capacity === 0 && Number.isInteger(wire.capacity)) capacity = wire.capacity;
    if (total === 0 && typeof wire.total === 'number') total = wire.total;
    if (missed === 0 && typeof wire.missed === 'number') missed = wire.missed;
    const entries = Array.isArray(wire.entries) ? wire.entries : [];
    for (let entryIndex = entries.length - 1; entryIndex >= 0; entryIndex -= 1) {
      const entry = entries[entryIndex];
      if (!entry || seen.has(entry.n)) continue;
      seen.add(entry.n);
      picked.push({
        key: String(entry.n),
        n: entry.n,
        t: entry.t,
        dir: entry.dir,
        tag: entry.tag,
        len: entry.len,
        hex: entry.hex,
      });
      if (picked.length >= WIRE_LIMIT) break;
    }
    if (picked.length >= WIRE_LIMIT) break;
  }
  picked.reverse();
  return {
    rows: picked,
    total,
    missed,
    capacity,
    // The ring may hold more unique entries than the drawer shows; the flag is
    // only a hint, never a claim about the backend total.
    truncated: picked.length >= WIRE_LIMIT,
  };
}

function pendingList() {
  return [
    { key: 'drawer.pending.state', tag: 'M2' },
    { key: 'drawer.pending.command', tag: 'M2' },
    { key: 'drawer.pending.source', tag: 'M3' },
    { key: 'drawer.pending.debug', tag: 'M4' },
    { key: 'drawer.pending.note', tag: 'M2' },
  ];
}

export function buildDrawerModel(snapshot, options = {}) {
  const history = Array.isArray(options.history) ? options.history : [];
  const meta = options.meta || {};
  const telemetryRows = snapshot && snapshot.telemetry ? rowsOf(snapshot.telemetry, TELEMETRY_KEYS) : [];
  const linkRows = snapshot && snapshot.link
    ? [
        ...rowsOf(snapshot.link, LINK_KEYS.filter((key) => key !== 'heartbeat')),
        ...rowsOf(snapshot.link.heartbeat, HEARTBEAT_KEYS, 'heartbeat'),
      ]
    : [];
  const counterRows = snapshot && snapshot.counters ? rowsOf(snapshot.counters, COUNTER_KEYS) : [];
  const noteRows = snapshot && snapshot.note ? rowsOf(snapshot.note, NOTE_KEYS) : [];
  // The 1 Hz `state` line's applied duties and switch byte, as raw DTO keys.
  // `stateApplied` keeps a measured zero and turns a missing/out-of-domain
  // byte into an em dash instead of clamping it or inventing 0.
  const applied = stateApplied(snapshot);
  const stateRows = [
    ...applied.rows.map((row) => ({ key: row.key, value: row.text })),
    { key: 'sw', value: applied.switchesText },
  ];
  const stateAge = age(applied.age_ms);
  const stateMeta = stateAge === DASH
    ? null
    : { key: applied.stale ? 'drawer.state.metaStale' : 'drawer.state.meta', params: { age: stateAge } };
  const wire = wireRows(history);
  const snapshotRows = snapshot
    ? [
        { key: 'engine', value: rawText(snapshot.engine) },
        { key: 'schema_version', value: rawText(snapshot.schema_version) },
        { key: 'seq', value: rawText(snapshot.seq) },
        { key: 'produced_at_ms', value: rawText(snapshot.produced_at_ms) },
        { key: 'session_id', value: rawText(snapshot.session_id) },
        { key: 'telemetry', value: snapshot.telemetry ? 'object' : 'null' },
        { key: 'state', value: snapshot.state ? 'object' : 'null' },
        { key: 'command', value: snapshot.command ? 'object' : 'null' },
        { key: 'debug', value: Array.isArray(snapshot.debug) ? `${snapshot.debug.length}` : 'null' },
        { key: 'wire.total', value: rawText(snapshot.wire && snapshot.wire.total) },
        { key: 'wire.missed', value: rawText(snapshot.wire && snapshot.wire.missed) },
      ]
    : [];
  const metaRows = [
    { key: 'receivedTicks', value: String(meta.receivedTicks || 0) },
    { key: 'gap', value: String(meta.gap || 0) },
    { key: 'invalid', value: String(meta.invalid || 0) },
    { key: 'outOfOrder', value: String(meta.outOfOrder || 0) },
    { key: 'schemaWarning', value: meta.schemaWarning ? 'true' : 'false' },
  ];
  return {
    hasSnapshot: Boolean(snapshot),
    telemetryRows,
    stateRows,
    stateMeta,
    linkRows,
    counterRows,
    noteRows,
    snapshotRows,
    metaRows,
    wire,
    pending: pendingList(),
    startedText: snapshot ? clockSeconds(snapshot.session_id) : DASH,
    producedText: snapshot ? clock(snapshot.produced_at_ms) : DASH,
    sessionText: snapshot ? shortSession(snapshot.session_id) : DASH,
    schemaText: snapshot ? String(snapshot.schema_version) : DASH,
  };
}
