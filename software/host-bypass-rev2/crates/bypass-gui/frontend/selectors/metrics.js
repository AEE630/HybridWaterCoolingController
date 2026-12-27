/**
 * Temperature / flow / current charts for the data page (P1-B).
 *
 * The payload is the only source. Every temperature channel that the telemetry
 * object carries is a series (water in, water out, ambient, the library's
 * water-side delta), with the unit stated once per chart. A value is plotted
 * only when it is a finite number *and* its channel gate is open (`adc_ok` for
 * the water channels and the delta, `aht_ok` for ambient, `ina_ok` for
 * current): a closed gate is a gap, not a held or zeroed line.
 *
 * Missing samples stay gaps. Runs are drawn separately, never bridged and never
 * extended with a synthetic tail; 20 Hz volume is handled by the shared
 * min/max bucket decimation in `sparkline.js`, which keeps each bucket's
 * extremes and the real run endpoints.
 */
import { isFiniteNumber } from './format.js';
import {
  calibrateDelta,
  calibrateTemperature,
  flowDisplayLpm,
  flowIsCalibrated,
} from '../calibration.js';
import {
  DEFAULT_TREND_WINDOW_MS,
  TREND_MAX_POINTS,
  buildTrendSeries,
  decimateRuns,
  runsOf,
  sparklineBounds,
} from './sparkline.js';

export const TEMPERATURE_SERIES = Object.freeze([
  {
    id: 'water-in',
    key: 't_water_in_c',
    gateKey: 'adc_ok',
    labelKey: 'view.data.chart.tempIn',
  },
  {
    id: 'water-out',
    key: 't_water_out_c',
    gateKey: 'adc_ok',
    labelKey: 'view.data.chart.tempOut',
  },
  {
    id: 'ambient',
    key: 't_ambient_c',
    gateKey: 'aht_ok',
    labelKey: 'view.data.chart.ambient',
  },
  {
    id: 'delta-t',
    key: 'delta_t_c',
    gateKey: 'adc_ok',
    labelKey: 'view.data.chart.deltaT',
  },
]);

export const CHART_DEFS = Object.freeze([
  {
    id: 'temperature',
    titleKey: 'view.data.chart.temp.title',
    subKey: 'view.data.chart.temp.sub',
    ariaKey: 'view.data.chart.temp.aria',
    unitKey: 'view.data.chart.unitC',
    series: TEMPERATURE_SERIES,
  },
  {
    id: 'flow',
    titleKey: 'view.data.chart.flow.title',
    subKey: 'view.data.chart.flow.sub',
    ariaKey: 'view.data.chart.flow.aria',
    unitKey: 'view.data.chart.unitLpm',
    series: [
      {
        id: 'flow',
        key: 'flow_lpm',
        gateKey: null,
        labelKey: 'view.data.chart.flow',
      },
    ],
  },
  {
    id: 'current',
    titleKey: 'view.data.chart.current.title',
    subKey: 'view.data.chart.current.sub',
    ariaKey: 'view.data.chart.current.aria',
    unitKey: 'view.data.chart.unitMa',
    series: [
      {
        id: 'current',
        key: 'current_ma',
        gateKey: 'ina_ok',
        labelKey: 'view.data.chart.current',
      },
    ],
  },
]);

function telemetryOf(snapshot) {
  return snapshot && snapshot.telemetry && typeof snapshot.telemetry === 'object' && !Array.isArray(snapshot.telemetry)
    ? snapshot.telemetry
    : null;
}

function gateOpen(telemetry, gateKey) {
  if (!gateKey) return true;
  return Boolean(telemetry && telemetry[gateKey] === true);
}

/**
 * The sensor calibration object from a snapshot-shaped `{params, sensors, ...}` (or the
 * sensors object itself). Charts apply it to display values only; the current chart is never
 * calibrated (the 5 A trip is raw firmware).
 */
function sensorsOf(calibration) {
  if (!calibration || typeof calibration !== 'object') return null;
  const sensors = calibration.sensors && typeof calibration.sensors === 'object'
    ? calibration.sensors
    : calibration;
  return sensors && typeof sensors === 'object' ? sensors : null;
}

/** Whether a chart draws calibrated values and therefore carries the badge. */
export function chartCalibrationActive(chartId, calibration) {
  const sensors = sensorsOf(calibration);
  if (!sensors) return false;
  if (chartId === 'flow') return flowIsCalibrated(sensors);
  if (chartId === 'temperature') {
    // Only a non-zero offset changes a plotted temperature; an unrelated flow K must
    // not badge a chart whose values are still raw. A missing offset is identity.
    const offsetCalibrated = (value) => {
      const offset = Number(value);
      return Number.isFinite(offset) && offset !== 0;
    };
    return [sensors.t_in_offset_c, sensors.t_out_offset_c, sensors.t_amb_offset_c].some(offsetCalibrated);
  }
  return false;
}

/** Tooltip params for a chart's badge; flow states the constant it divides by. */
function chartCalibration(chartId, sensors) {
  if (chartId === 'flow') return { flow_k_ppl: Number(sensors.flow_k_ppl) };
  return {};
}

function calibratedValue(def, series, raw, sensors) {
  if (!sensors) return raw;
  if (def.id === 'temperature') {
    if (series.id === 'water-in') return calibrateTemperature(raw, sensors.t_in_offset_c);
    if (series.id === 'water-out') return calibrateTemperature(raw, sensors.t_out_offset_c);
    if (series.id === 'ambient') return calibrateTemperature(raw, sensors.t_amb_offset_c);
    if (series.id === 'delta-t') {
      return calibrateDelta(raw, sensors.t_in_offset_c, sensors.t_out_offset_c);
    }
  }
  // The data chart must show the same 0.01 L/min value as the run tile: the shared
  // display helper does the 450 / K scaling and the rounding.
  if (def.id === 'flow') return flowDisplayLpm(raw, sensors.flow_k_ppl);
  return raw;
}

function emptyResult(def, windowMs, emptyKey, maxPoints, calibrated = false, calibration = null) {
  return {
    id: def.id,
    windowMs,
    maxPoints,
    calibrated,
    calibration,
    series: def.series.map((series) => ({
      id: series.id,
      key: series.key,
      labelKey: series.labelKey,
      points: 0,
      drawnPoints: 0,
      latest: null,
      segments: [],
      path: '',
      area: '',
    })),
    totalPoints: 0,
    drawnPoints: 0,
    hasPoints: false,
    hasLine: false,
    emptyKey,
    sparseKey: null,
    sparseParams: undefined,
  };
}

function seriesPoints(rows, def, series, sensors) {
  const points = [];
  for (const row of rows) {
    const telemetry = row.telemetry;
    const raw =
      telemetry && gateOpen(telemetry, series.gateKey) ? telemetry[series.key] : null;
    points.push({
      t: row.t,
      v: isFiniteNumber(raw) ? calibratedValue(def, series, raw, sensors) : null,
    });
  }
  return points;
}

/**
 * Sort the ring once; `telemetryCharts` reuses the same rows for all three
 * charts instead of sorting the 20 Hz history three times per render.
 */
function timedRows(history, timeOrdered = false) {
  const snapshots = Array.isArray(history) ? history : [];
  const timed = [];
  for (const snapshot of snapshots) {
    if (!snapshot || !isFiniteNumber(snapshot.produced_at_ms)) continue;
    timed.push({ t: snapshot.produced_at_ms, telemetry: telemetryOf(snapshot) });
  }
  if (!timeOrdered) timed.sort((left, right) => left.t - right.t);
  return timed;
}

function trendOf(def, timed, options = {}) {
  const windowMs =
    isFiniteNumber(options.windowMs) && options.windowMs > 0 ? options.windowMs : DEFAULT_TREND_WINDOW_MS;
  const maxPoints =
    Number.isInteger(options.maxPoints) && options.maxPoints > 1 ? options.maxPoints : TREND_MAX_POINTS;
  const calibrated = chartCalibrationActive(def.id, options.calibration);
  const sensors = calibrated ? sensorsOf(options.calibration) : null;
  const calibration = calibrated && sensors ? chartCalibration(def.id, sensors) : null;

  if (timed.length === 0) {
    return emptyResult(def, windowMs, 'view.data.chart.none', maxPoints, calibrated, calibration);
  }
  const end = timed[timed.length - 1].t;
  const start = end - windowMs;
  const windowed = timed.filter((point) => point.t >= start);
  if (windowed.length === 0) {
    return emptyResult(def, windowMs, 'view.data.chart.none', maxPoints, calibrated, calibration);
  }

  const pointsBySeries = def.series.map((series) => seriesPoints(windowed, def, series, sensors));
  const values = [];
  let totalPoints = 0;
  for (const points of pointsBySeries) {
    for (const point of points) {
      if (point.v !== null) {
        values.push(point.v);
        totalPoints += 1;
      }
    }
  }
  if (totalPoints === 0) {
    return emptyResult(def, windowMs, 'view.data.chart.empty', maxPoints, calibrated, calibration);
  }

  // One value domain per chart: temperature channels share °C, flow and current
  // each have their own. Bounds are taken before decimation so the scale still
  // covers a spike that decimation keeps.
  const bounds = sparklineBounds(values);
  const domain = { t0: windowed[0].t, t1: end, min: bounds.min, max: bounds.max };
  const series = def.series.map((definition, index) => {
    const points = pointsBySeries[index];
    const rawPoints = points.reduce((count, point) => count + (point.v !== null ? 1 : 0), 0);
    // The last plotted value, after calibration and its 0.01 L/min rounding. Tests
    // compare it with the run tile so one sample cannot show two numbers.
    const lastPoint = [...points].reverse().find((point) => point.v !== null) || null;
    const built = buildTrendSeries(decimateRuns(runsOf(points, 'v'), maxPoints), domain);
    return {
      id: definition.id,
      key: definition.key,
      labelKey: definition.labelKey,
      points: rawPoints,
      samples: points,
      drawnPoints: built.points,
      latest: lastPoint ? lastPoint.v : null,
      segments: built.segments,
      path: built.path,
      area: built.area,
    };
  });
  const hasLine = series.some((entry) => entry.segments.length > 0);
  const drawnPoints = series.reduce((count, entry) => count + entry.drawnPoints, 0);
  const widestSeries = series.reduce((max, entry) => Math.max(max, entry.points), 0);

  return {
    id: def.id,
    windowMs,
    maxPoints,
    calibrated,
    calibration,
    series,
    domain,
    totalPoints,
    drawnPoints,
    hasPoints: true,
    hasLine,
    emptyKey: null,
    sparseKey: hasLine ? null : 'view.data.chart.sparse',
    sparseParams: hasLine ? undefined : { n: widestSeries },
  };
}

/**
 * One chart over the tick ring. `windowMs` is the record window selected on the
 * data page; `maxPoints` is the per-series cap after decimation.
 */
export function telemetryTrend(history, chartId, options = {}) {
  const def = CHART_DEFS.find((candidate) => candidate.id === chartId);
  if (!def) throw new Error(`unknown telemetry chart: ${chartId}`);
  return trendOf(def, timedRows(history), options);
}

/** All three charts, in the order the data page lays them out. */
export function telemetryCharts(history, options = {}) {
  const timed = timedRows(history, options.timeOrdered);
  return CHART_DEFS.map((def) => trendOf(def, timed, options));
}
