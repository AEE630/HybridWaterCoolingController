/**
 * Feedforward projection for the data view (M3-S1's appended 16th tick key).
 *
 * The payload is the only source: seven keys in this order — `active`,
 * `total_power_w`, `filtered_power_w`, `normalized`, `ff_pump`, `ff_fan`,
 * `max_power_w`. This module never filters, never divides, never clamps and
 * never reads `source.power_w` to fill a slot. A present `0` is a measurement
 * and renders `0`; an absent value is an em dash, never `0` and never the
 * frozen 700 W default.
 *
 * The trend is fed by the tick ring itself (50 ms / 20 Hz). A tick without a
 * usable value becomes a break, not an interpolated point: short runs may not
 * produce a line at all, and that is the honest result.
 */
import { DASH, fixed, isFiniteNumber } from './format.js';
import {
  DEFAULT_TREND_WINDOW_MS,
  TREND_MAX_POINTS,
  buildTrendSeries,
  decimateRuns,
  runsOf,
  sparklineBounds,
} from './sparkline.js';

/** The frozen order of the `feedforward` object (M3 plan §3). */
export const FEEDFORWARD_KEYS = Object.freeze([
  'active',
  'total_power_w',
  'filtered_power_w',
  'normalized',
  'ff_pump',
  'ff_fan',
  'max_power_w',
]);

export const TREND_WINDOW_MS = DEFAULT_TREND_WINDOW_MS;

function feedforwardOf(snapshot) {
  const object =
    snapshot && snapshot.feedforward && typeof snapshot.feedforward === 'object' && !Array.isArray(snapshot.feedforward)
      ? snapshot.feedforward
      : null;
  return object;
}

function numberRow(id, labelKey, raw, scale = 1, unitKey = null) {
  const present = isFiniteNumber(raw);
  return {
    id,
    key: id,
    labelKey,
    present,
    valueText: present ? fixed(raw * scale, 1) : DASH,
    valueKey: null,
    unitKey: present ? unitKey : null,
    flagKey: null,
    held: false,
  };
}

function emptyRows() {
  return [
    { id: 'active', key: 'active', labelKey: 'view.data.feedforward.active', present: false, valueText: DASH, valueKey: null, unitKey: null, flagKey: null, held: false },
    numberRow('total_power_w', 'view.data.feedforward.total', null, 1, 'view.data.feedforward.unitW'),
    numberRow('filtered_power_w', 'view.data.feedforward.filtered', null, 1, 'view.data.feedforward.unitW'),
    numberRow('normalized', 'view.data.feedforward.normalized', null, 100, 'view.data.feedforward.unitPct'),
    numberRow('ff_pump', 'view.data.feedforward.pump', null, 100, 'view.data.feedforward.unitPoints'),
    numberRow('ff_fan', 'view.data.feedforward.fan', null, 100, 'view.data.feedforward.unitPoints'),
    numberRow('max_power_w', 'view.data.feedforward.max', null, 1, 'view.data.feedforward.unitW'),
  ];
}

function missingNote() {
  return {
    present: false,
    active: null,
    activeKey: 'view.data.feedforward.activeMissing',
    badgeKey: 'view.data.feedforward.badgeMissing',
    tone: 'unknown',
    rows: emptyRows(),
    missingKeys: [...FEEDFORWARD_KEYS],
    inputPresent: false,
    held: false,
    anyComputed: false,
    noteKey: 'view.data.feedforward.noteMissing',
    noteParams: undefined,
  };
}

/**
 * Project the payload's seven keys. `present` is false only when the object is
 * missing/invalid; an object with a missing key keeps `missingKeys` so the view
 * can say which slot is a dash instead of showing a zero.
 */
export function feedforward(snapshot) {
  const raw = feedforwardOf(snapshot);
  if (!raw) return missingNote();

  const missingKeys = FEEDFORWARD_KEYS.filter((key) => !Object.prototype.hasOwnProperty.call(raw, key));
  const activePresent = typeof raw.active === 'boolean';
  const active = activePresent ? raw.active : null;
  const activeKey = !activePresent
    ? 'view.data.feedforward.activeUnknown'
    : active
      ? 'view.data.feedforward.activeOn'
      : 'view.data.feedforward.activeOff';

  const total = numberRow('total_power_w', 'view.data.feedforward.total', raw.total_power_w, 1, 'view.data.feedforward.unitW');
  const filtered = numberRow(
    'filtered_power_w',
    'view.data.feedforward.filtered',
    raw.filtered_power_w,
    1,
    'view.data.feedforward.unitW',
  );
  const normalized = numberRow(
    'normalized',
    'view.data.feedforward.normalized',
    raw.normalized,
    100,
    'view.data.feedforward.unitPct',
  );
  const pump = numberRow('ff_pump', 'view.data.feedforward.pump', raw.ff_pump, 100, 'view.data.feedforward.unitPoints');
  const fan = numberRow('ff_fan', 'view.data.feedforward.fan', raw.ff_fan, 100, 'view.data.feedforward.unitPoints');
  const max = numberRow('max_power_w', 'view.data.feedforward.max', raw.max_power_w, 1, 'view.data.feedforward.unitW');
  if (!max.present) max.flagKey = 'view.data.feedforward.maxUnset';

  // The filter may hold its old value while the input is absent; the three
  // derived slots must not, so the tag says "held" rather than "current".
  filtered.held = filtered.present && !total.present;

  const rows = [
    {
      id: 'active',
      key: 'active',
      labelKey: 'view.data.feedforward.active',
      present: activePresent,
      valueText: DASH,
      valueKey: activeKey,
      unitKey: null,
      flagKey: null,
      held: false,
    },
    total,
    filtered,
    normalized,
    pump,
    fan,
    max,
  ];

  const inputPresent = total.present;
  const anyComputed = [total, filtered, normalized, pump, fan].some((row) => row.present);
  let noteKey;
  let noteParams;
  if (missingKeys.length > 0) {
    noteKey = 'view.data.feedforward.notePartial';
    noteParams = { keys: missingKeys.join(', ') };
  } else if (!activePresent) {
    noteKey = 'view.data.feedforward.noteUnknownActive';
    noteParams = undefined;
  } else if (!inputPresent) {
    noteKey = 'view.data.feedforward.noteNoInput';
    noteParams = undefined;
  } else if (active) {
    noteKey = 'view.data.feedforward.noteOn';
    noteParams = undefined;
  } else {
    noteKey = 'view.data.feedforward.noteOff';
    noteParams = undefined;
  }

  return {
    present: true,
    active,
    activeKey,
    badgeKey: !activePresent
      ? 'view.data.feedforward.badgeUnknown'
      : active
        ? 'view.data.feedforward.badgeOn'
        : 'view.data.feedforward.badgeOff',
    tone: activePresent && active ? 'ok' : 'unknown',
    rows,
    missingKeys,
    inputPresent,
    held: filtered.held,
    anyComputed,
    noteKey,
    noteParams,
  };
}

function emptyTrend(emptyKey, windowMs = TREND_WINDOW_MS) {
  return {
    windowMs,
    total: { segments: [], points: 0, path: '', area: '' },
    filtered: { segments: [], points: 0, path: '', area: '' },
    totalPoints: 0,
    filteredPoints: 0,
    hasPoints: false,
    hasLine: false,
    emptyKey,
    sparseKey: null,
    sparseParams: undefined,
  };
}

/**
 * Trend from the tick ring. Null `total_power_w` / `filtered_power_w` values are
 * gaps in the source, so runs are drawn separately and never bridged. The series
 * share one time and value domain; decimation keeps each bucket's minimum and
 * maximum (and the real endpoints) — it never smooths or fills a point. The
 * window is the caller's (30/60/120/300 s), so the control can re-render every
 * chart on the data page from the same history.
 */
export function feedforwardTrend(history, options = {}) {
  const snapshots = Array.isArray(history) ? history : [];
  const windowMs = isFiniteNumber(options.windowMs) && options.windowMs > 0 ? options.windowMs : TREND_WINDOW_MS;
  const maxPoints =
    Number.isInteger(options.maxPoints) && options.maxPoints > 1 ? options.maxPoints : TREND_MAX_POINTS;

  const timed = [];
  for (const snapshot of snapshots) {
    if (!snapshot || !isFiniteNumber(snapshot.produced_at_ms)) continue;
    const object = feedforwardOf(snapshot);
    const total = object && isFiniteNumber(object.total_power_w) ? object.total_power_w : null;
    // `filtered_power_w` is the one slot the ladder can *hold*: an absent input
    // keeps the low-pass at its old value (bypass-feed ruling ⑭), and the card
    // labels that value 保持. A held value is state, not a new sample, so the
    // trend records a gap instead — otherwise every tick after the source dies
    // would extend the last real point into a flat tail. The hold itself is
    // fixed on the Rust side (P0-A); this selector only refuses to turn one
    // sample into many.
    const filtered =
      total !== null && object && isFiniteNumber(object.filtered_power_w) ? object.filtered_power_w : null;
    timed.push({ t: snapshot.produced_at_ms, ff: object, total, filtered });
  }
  if (timed.length === 0) return emptyTrend('view.data.trend.none', windowMs);
  if (!options.timeOrdered) timed.sort((left, right) => left.t - right.t);

  const end = timed[timed.length - 1].t;
  const start = end - windowMs;
  const windowed = timed.filter((point) => point.t >= start);
  if (windowed.length === 0) return emptyTrend('view.data.trend.none', windowMs);

  const totalPoints = windowed.reduce((count, point) => count + (point.total !== null ? 1 : 0), 0);
  const filteredPoints = windowed.reduce((count, point) => count + (point.filtered !== null ? 1 : 0), 0);
  if (totalPoints + filteredPoints === 0) {
    return emptyTrend(
      windowed.some((point) => point.ff) ? 'view.data.trend.empty' : 'view.data.trend.missingKey',
      windowMs,
    );
  }

  const values = [];
  for (const point of windowed) {
    if (point.total !== null) values.push(point.total);
    if (point.filtered !== null) values.push(point.filtered);
  }
  const bounds = sparklineBounds(values);
  const domain = { t0: windowed[0].t, t1: end, min: bounds.min, max: bounds.max };
  const totalBuilt = buildTrendSeries(decimateRuns(runsOf(windowed, 'total'), maxPoints), domain);
  const filteredBuilt = buildTrendSeries(decimateRuns(runsOf(windowed, 'filtered'), maxPoints), domain);
  const total = { ...totalBuilt, points: totalPoints, samples: windowed, field: 'total' };
  const filtered = { ...filteredBuilt, points: filteredPoints, samples: windowed, field: 'filtered' };
  const hasLine = total.segments.length > 0 || filtered.segments.length > 0;

  return {
    windowMs,
    domain,
    total,
    filtered,
    totalPoints,
    filteredPoints,
    hasPoints: true,
    hasLine,
    emptyKey: null,
    sparseKey: hasLine ? null : 'view.data.trend.sparse',
    sparseParams: hasLine ? undefined : { n: Math.max(totalPoints, filteredPoints) },
  };
}
