/**
 * Sidecar projection for the run-page strip (M2-CONTRACT §1.2.5).
 *
 * The strip shows exactly four fields: `source.status`, `source.age_ms`,
 * `source.detail` and `source.power_w`. The words are the publisher's words;
 * this module never rewrites `live` into `transport`, never invents a `stale`
 * status and never folds a missing number into `0`.
 *
 * Staleness is the one rule the front-end is allowed to add: `age_ms` over
 * `SOURCE_STALE_MS` marks the whole reading (including `power_w`) as 过期,
 * while the status word stays the one the publisher said.
 */
import { DASH, age, fixed, isFiniteNumber } from './format.js';

/** M2-CONTRACT §1.2.2: `FEED_INPUT_MAX_AGE_MS`, boundary inclusive = fresh. */
export const SOURCE_STALE_MS = 2500;

const STATUS_WORDS = Object.freeze([
  'live',
  'transport',
  'hardware_absent',
  'ring0_channel_missing',
  'driver_missing',
  'not_permitted',
  'never_tried',
]);

const DETAIL_WORDS = Object.freeze([
  'peer_absent',
  'peer_busy',
  'peer_died',
  'open_refused',
  'elevation_refused',
  'prompt_dismissed',
  'ring0_open_failed',
  'connect_timed_out',
  'elevation_required',
]);

function sourceOf(snapshot) {
  return snapshot && snapshot.source && typeof snapshot.source === 'object' ? snapshot.source : null;
}

function toneOf(status, stale) {
  if (status === 'live') return stale ? 'warn' : 'ok';
  if (status === 'transport') return 'warn';
  return 'unknown';
}

/**
 * `power_w` is a measured number or `null`. A measured `0.0` renders `0`;
 * missing renders the em dash, never `0` (M2-CONTRACT §1.2.1/§1.2.5).
 */
function powerTextOf(powerW) {
  if (powerW === null) return DASH;
  if (powerW === 0) return '0';
  return fixed(powerW, 1);
}

/**
 * The power cell's hint when the number is absent for a word reason rather than for
 * "not read yet": a non-`live` sample says its own status, and power only exists on a
 * `live` sample (M2-CONTRACT §1.2.1/§1.2.5). This is a wording pointer, not a new
 * field on the strip.
 */
function powerHintKeyOf(status, powerW) {
  if (status === null || status === 'live' || powerW !== null) return null;
  return 'sidecar.powerUnavailable';
}

/**
 * The strip's label key for a status word. `never_tried` is the closed set's one
 * "not determined yet" word: it is the initial state (`age_ms` null — this session
 * never asked), and it is also what a peer that answered `hello` but has sent no
 * sample yet publishes (`age_ms` counts from that handshake). The age is the
 * payload's own witness that an arrival happened, so the connected case gets its own
 * display string. A label is not a word: `source.status` stays `never_tried`.
 */
function statusKeyOf(status, ageMs) {
  if (!STATUS_WORDS.includes(status)) return 'sidecar.status.other';
  if (status === 'never_tried' && ageMs !== null) return 'sidecar.status.never_tried_connected';
  return `sidecar.status.${status}`;
}

export function sidecar(snapshot) {
  const source = sourceOf(snapshot);
  if (!source) {
    return {
      present: false,
      status: null,
      statusKey: 'sidecar.status.disconnected',
      statusParams: undefined,
      detailKey: null,
      detailParams: undefined,
      ageText: DASH,
      age_ms: null,
      powerText: DASH,
      power_w: null,
      powerUnit: 'W',
      powerHintKey: null,
      stale: false,
      tone: 'unknown',
    };
  }

  const status =
    typeof source.status === 'string' && source.status.length > 0 ? source.status : null;
  const statusKnown = status !== null && STATUS_WORDS.includes(status);
  const detail =
    typeof source.detail === 'string' && source.detail.length > 0 ? source.detail : null;
  const detailKnown = detail !== null && DETAIL_WORDS.includes(detail);
  const ageMs = isFiniteNumber(source.age_ms) ? source.age_ms : null;
  const powerW = isFiniteNumber(source.power_w) ? source.power_w : null;
  const stale = ageMs !== null && ageMs > SOURCE_STALE_MS;

  return {
    present: true,
    status,
    statusKey: statusKeyOf(status, ageMs),
    statusParams: statusKnown ? undefined : { word: status || DASH },
    detailKey: detail === null ? null : detailKnown ? `sidecar.detail.${detail}` : 'sidecar.detail.other',
    detailParams: detail !== null && !detailKnown ? { word: detail } : undefined,
    ageText: age(ageMs),
    age_ms: ageMs,
    powerText: powerTextOf(powerW),
    power_w: powerW,
    powerUnit: 'W',
    powerHintKey: powerHintKeyOf(status, powerW),
    stale,
    tone: toneOf(status, stale),
  };
}

function textOrDash(value) {
  return typeof value === 'string' && value.trim().length > 0 ? value : DASH;
}

/**
 * The data page's sidecar projection: the four strip fields plus the handshake
 * triple that stays out of the run-page strip (`proto_generation` /
 * `lib_version` / `driver_version`). A missing `source` object gets its own
 * label, "no source object", instead of borrowing the "not connected" word: the
 * page cannot know why the publisher is absent from a key that is not there.
 */
export function sourceDetail(snapshot) {
  const base = sidecar(snapshot);
  const source = sourceOf(snapshot);
  if (!source) {
    return {
      ...base,
      sourcePresent: false,
      live: false,
      current: false,
      statusKey: 'view.data.source.statusMissing',
      statusParams: undefined,
      handshake: { present: false, protoText: DASH, libText: DASH, driverText: DASH },
    };
  }
  return {
    ...base,
    sourcePresent: true,
    live: base.status === 'live',
    current: base.status === 'live' && !base.stale,
    handshake: {
      present: true,
      protoText: textOrDash(source.proto_generation),
      libText: textOrDash(source.lib_version),
      driverText: textOrDash(source.driver_version),
    },
  };
}
