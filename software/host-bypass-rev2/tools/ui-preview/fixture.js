/**
 * Browser fixture for the UI preview. It mirrors the frozen payload shapes:
 * 16 top-level keys, 24 telemetry keys, 7 link keys, 5 heartbeat keys, 12
 * counters, 4 wire keys, 6 keys per wire entry, 7 source keys, 5 authority
 * keys and 7 feedforward keys. `tests/fixture.test.mjs` asserts those lists
 * against this generator, so a field cannot be invented here without a red
 * test.
 *
 * TEST-ONLY: this file lives in `tools/ui-preview/`, outside the Tauri
 * `frontendDist`, and is never part of a release package.
 *
 * Values follow the selected draft's demo fixture (24.8 / 31.2 / 23.1 °C,
 * 1.42 L/min, 820 mA, applied 30/30/20). The default authority is unregistered
 * and the sidecar is a live 42 W sample, matching the debug fixture. The
 * default feedforward is an inactive ladder with computed slots, so the data
 * view can show "computed but not composed"; a test may override or delete it.
 */
export const TICK_KEYS = Object.freeze([
  'engine',
  'link',
  'telemetry',
  'state',
  'counters',
  'debug',
  'command',
  'wire',
  'note',
  'schema_version',
  'seq',
  'produced_at_ms',
  'session_id',
  'source',
  'authority',
  'feedforward',
]);

export const FEEDFORWARD_KEYS = Object.freeze([
  'active',
  'total_power_w',
  'filtered_power_w',
  'normalized',
  'ff_pump',
  'ff_fan',
  'max_power_w',
]);

export const SOURCE_KEYS = Object.freeze([
  'status',
  'age_ms',
  'detail',
  'proto_generation',
  'lib_version',
  'driver_version',
  'power_w',
]);

export const AUTHORITY_KEYS = Object.freeze([
  'armed',
  'released',
  'intent',
  'last_change_age_ms',
  'effect_verdict',
]);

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
export const WIRE_KEYS = Object.freeze(['capacity', 'total', 'missed', 'entries']);
export const WIRE_ENTRY_KEYS = Object.freeze(['n', 't', 'dir', 'tag', 'len', 'hex']);
export const NOTE_KEYS = Object.freeze(['status_unknown', 'state_domain', 'state_strict_ok']);
export const STATE_KEYS = Object.freeze([
  'owner',
  'ocp',
  'arm',
  'pa',
  'pb',
  'fn_duty',
  'sw',
  'cur',
  'age_ms',
  'stale',
]);

export const SESSION_ID = 1_758_000_000_000; // fixed so the preview is reproducible
export const FRAME_LEN = 24;

function assertKeys(source, allowed, label) {
  for (const key of Object.keys(source)) {
    if (!allowed.includes(key)) throw new Error(`fixture: unknown ${label} key "${key}"`);
  }
}

export function makeTelemetry(overrides = {}) {
  assertKeys(overrides, TELEMETRY_KEYS, 'telemetry');
  return {
    frame_index: 1,
    age_ms: 48,
    t_water_in_c: 24.8,
    t_water_out_c: 31.2,
    t_ambient_c: 23.1,
    delta_t_c: 6.4000015,
    rpm_pump_a: 1800,
    rpm_pump_b: 1800,
    rpm_fan: 780,
    flow_lpm: 1.42,
    current_ma: 820,
    adc_ok: true,
    aht_ok: true,
    ina_ok: true,
    oc_latched: false,
    sw_pump_a: true,
    sw_pump_b: true,
    sw_fan: true,
    status_flags: 0x3f,
    owner: 1,
    owner_name: 'host',
    applied_pump_a_duty: 30,
    applied_pump_b_duty: 30,
    applied_fan_duty: 20,
    ...overrides,
  };
}

export function makeLink(connected = true) {
  if (!connected) {
    return {
      open: false,
      port: '',
      baud: 115200,
      alive: false,
      stale: false,
      error: null,
      heartbeat: {
        expected_ms: 500,
        sent: 0,
        age_ms: null,
        running: false,
        reason: 'no_command_yet',
      },
    };
  }
  return {
    open: true,
    port: 'COM6',
    baud: 115200,
    alive: true,
    stale: false,
    error: null,
    heartbeat: {
      expected_ms: 500,
      sent: 0,
      age_ms: null,
      running: false,
      reason: 'no_command_yet',
    },
  };
}

function frameBytes() {
  const bytes = [
    0x5a,
    0xa5,
    0xf8,
    0x00, // 24.8 °C
    0x38,
    0x01, // 31.2 °C
    0xe7,
    0x00, // 23.1 °C
    0x08,
    0x07, // 1800 rpm
    0x08,
    0x07, // 1800 rpm
    0x0c,
    0x03, // 780 rpm
    0x8e,
    0x00, // 1.42 L/min
    0x34,
    0x03, // 820 mA
    0x3f, // status flags
    0x01, // owner host
    30, // applied pump A
    30, // applied pump B
    20, // applied fan
    0, // checksum placeholder
  ];
  bytes[FRAME_LEN - 1] = bytes.slice(0, FRAME_LEN - 1).reduce((acc, byte) => acc ^ byte, 0);
  return bytes;
}

export function frameHex() {
  return frameBytes()
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join(' ');
}

export function makeCounters(seq, connected = true) {
  const counters = {
    tx_frames: 0,
    rx_frames: connected ? seq : 0,
    rx_checksum_errors: 0,
    rx_debug_frames: 0,
    rx_debug_dropped: 0,
    rx_state_lines: 0,
    state_line_fragments: 0,
    tx_bytes: 0,
    rx_bytes: connected ? seq * FRAME_LEN : 0,
    rx_debug_line_violations: 0,
    debug_lines_evicted: 0,
    wire_units_none: 0,
  };
  return counters;
}

export function makeState(overrides = {}) {
  assertKeys(overrides, STATE_KEYS, 'state');
  return {
    owner: 'host',
    ocp: 0,
    arm: 1,
    pa: 30,
    pb: 30,
    fn_duty: 20,
    sw: 0x07,
    cur: 820,
    age_ms: 480,
    stale: false,
    ...overrides,
  };
}

export function makeAuthority(overrides = {}) {
  assertKeys(overrides, AUTHORITY_KEYS, 'authority');
  return {
    armed: false,
    released: false,
    intent: 'host_direct',
    last_change_age_ms: null,
    effect_verdict: 'unknown',
    ...overrides,
  };
}

export function makeSource(overrides = {}) {
  assertKeys(overrides, SOURCE_KEYS, 'source');
  return {
    status: 'live',
    age_ms: 450,
    detail: null,
    proto_generation: '1',
    lib_version: '0.0.0-preview',
    driver_version: '0.0.0-preview',
    power_w: 42,
    ...overrides,
  };
}

export function makeFeedforward(overrides = {}) {
  assertKeys(overrides, FEEDFORWARD_KEYS, 'feedforward');
  return {
    active: false,
    total_power_w: 42,
    filtered_power_w: 41.2,
    normalized: 0.06,
    ff_pump: 0.009,
    ff_fan: 0.024,
    max_power_w: 700,
    ...overrides,
  };
}

export function makeTick(options = {}) {
  const seq = Number.isInteger(options.seq) ? options.seq : 1;
  const connected = options.connected !== false;
  const sessionId = Number.isFinite(options.sessionId) ? options.sessionId : SESSION_ID;
  const producedAt = Number.isFinite(options.producedAt) ? options.producedAt : Date.now();
  const telemetry =
    options.telemetry === null ? null : connected ? makeTelemetry(options.telemetry) : null;
  const link = makeLink(connected);
  if (options.link && typeof options.link === 'object') Object.assign(link, options.link);
  if (options.heartbeat && typeof options.heartbeat === 'object') Object.assign(link.heartbeat, options.heartbeat);
  return {
    engine: 'mock',
    link,
    telemetry,
    state: options.state === undefined ? null : options.state,
    counters: makeCounters(seq, connected),
    debug: Array.isArray(options.debug) ? options.debug : [],
    command: options.command === undefined ? null : options.command,
    wire: connected
      ? {
          capacity: 256,
          total: seq,
          missed: 0,
          entries: [{ n: seq, t: seq * 50, dir: 'rx', tag: 'telem', len: FRAME_LEN, hex: frameHex() }],
        }
      : { capacity: 256, total: 0, missed: 0, entries: [] },
    note: options.note === undefined ? {
      status_unknown: null, state_domain: [], state_strict_ok: null,
      ...(options.legacyReadback && { legacy_readback: options.legacyReadback }),
    } : options.note,
    schema_version: 1,
    seq,
    produced_at_ms: producedAt,
    session_id: sessionId,
    source: options.source === null ? null : makeSource(options.source),
    authority: makeAuthority(options.authority),
    feedforward: options.feedforward === null ? null : makeFeedforward(options.feedforward),
  };
}

export function makeDisconnectedTick(options = {}) {
  return makeTick({ ...options, connected: false });
}
