/**
 * Sparkline geometry for the L2 tiles. Pure presentation math: it plots values
 * the snapshot actually carried and never invents a zero for a gap. If there are
 * fewer than two points, no path is produced (the tile then shows no line).
 */
import { isFiniteNumber } from './format.js';

export const SPARK_WINDOW_MS = 60_000;
export const SPARK_MAX_POINTS = 120;

/**
 * Plot area and per-series point cap shared by the data page's long-window
 * charts (the feedforward trend and the temperature / flow / current charts).
 * A 300 s window at 20 Hz is 6000 samples, so every series is decimated before
 * it becomes SVG geometry — never smoothed, averaged or interpolated.
 */
export const TREND_WIDTH = 720;
export const TREND_HEIGHT = 160;
export const TREND_MAX_POINTS = 600;
export const DEFAULT_TREND_WINDOW_MS = 60_000;

export function seriesFromHistory(history, key, options = {}) {
  if (!Array.isArray(history) || history.length === 0) return [];
  const windowMs = isFiniteNumber(options.windowMs) ? options.windowMs : SPARK_WINDOW_MS;
  const maxPoints = Number.isInteger(options.maxPoints) && options.maxPoints > 1 ? options.maxPoints : SPARK_MAX_POINTS;
  const transform = typeof options.transform === 'function' ? options.transform : null;
  const usable = [];
  for (const snapshot of history) {
    if (!snapshot || !snapshot.telemetry) continue;
    const value = snapshot.telemetry[key];
    const at = snapshot.produced_at_ms;
    // A transform is display calibration (flow's 450 / K): plot the shown value,
    // never a second scale beside the tile. A non-finite result is a gap.
    const display = transform ? transform(value) : value;
    if (isFiniteNumber(display) && isFiniteNumber(at)) usable.push({ t: at, v: display });
  }
  if (usable.length === 0) return [];
  const end = usable[usable.length - 1].t;
  const start = end - windowMs;
  const windowed = usable.filter((point) => point.t >= start);
  if (windowed.length <= maxPoints) return windowed;
  const step = Math.ceil(windowed.length / maxPoints);
  const sampled = [];
  for (let index = 0; index < windowed.length; index += step) sampled.push(windowed[index]);
  const last = windowed[windowed.length - 1];
  if (sampled[sampled.length - 1] !== last) sampled.push(last);
  return sampled;
}

/**
 * Domain padding shared by the one-series sparkline and the multi-segment trend.
 * A flat series gets a one-unit band on each side before the 12 % padding so the
 * line stays visible instead of dividing by zero.
 */
export function sparklineBounds(values) {
  let min = Math.min(...values);
  let max = Math.max(...values);
  if (min === max) {
    min -= 1;
    max += 1;
  }
  const pad = (max - min) * 0.12;
  return { min: min - pad, max: max + pad };
}

/**
 * Plot points onto an explicit `{ t0, t1, min, max }` domain. The data view's
 * trend uses this so two series and every gap-broken segment share one time and
 * value scale; a segment cannot be stretched to full width just because it is
 * short. No point is invented: an empty segment yields an empty path.
 *
 * The area is the region *under the curve*, not the polygon the line happens to
 * enclose: follow the series from its first x to its last real x, drop straight
 * down to the baseline (the bottom edge of the view box, `height`), run back
 * along the baseline to the first x, and close. It never reaches the plot edges
 * on its own, so a series whose last sample is old stops where that sample is
 * and never grows a synthetic tail. One call is one contiguous run; the caller
 * joins runs with a space, so a gap is two closed areas and never one bridge.
 */
export function sparklinePathInDomain(points, width = 120, height = 28, domain = null) {
  if (!Array.isArray(points) || points.length < 2 || !domain) {
    return { path: '', area: '', count: points ? points.length : 0, min: null, max: null };
  }
  const { t0, t1, min, max } = domain;
  const span = t1 > t0 ? t1 - t0 : 1;
  const x = (point) => ((point.t - t0) / span) * width;
  const y = (point) => height - ((point.v - min) / (max - min)) * height;
  const coords = points.map((point) => [x(point), y(point)]);
  const path = coords
    .map(([px, py], index) => `${index === 0 ? 'M' : 'L'}${px.toFixed(2)} ${py.toFixed(2)}`)
    .join(' ');
  const baseline = height.toFixed(2);
  const firstX = coords[0][0].toFixed(2);
  const lastX = coords[coords.length - 1][0].toFixed(2);
  const area = `${path} L${lastX} ${baseline} L${firstX} ${baseline} Z`;
  return { path, area, count: points.length, min, max };
}

export function sparklinePath(points, width = 120, height = 28) {
  if (!Array.isArray(points) || points.length < 2) {
    return { path: '', area: '', count: points ? points.length : 0, min: null, max: null };
  }
  const bounds = sparklineBounds(points.map((point) => point.v));
  return sparklinePathInDomain(points, width, height, {
    t0: points[0].t,
    t1: points[points.length - 1].t,
    min: bounds.min,
    max: bounds.max,
  });
}

/** Convenience for the six L2 tiles: history + telemetry key -> SVG paths. */
export function buildSparkline(history, key, width = 120, height = 28, options = undefined) {
  return sparklinePath(seriesFromHistory(history, key, options), width, height);
}

/**
 * Split a time/value list into contiguous non-null runs. `null` is a gap in the
 * source, not a zero and not a point to interpolate across, so each run is
 * drawn separately. The returned points are `{ t, v }` copies.
 */
export function runsOf(points, key) {
  const runs = [];
  let run = [];
  for (const point of points) {
    const value = point ? point[key] : null;
    if (value !== null && value !== undefined) {
      run.push({ t: point.t, v: value });
    } else if (run.length > 0) {
      runs.push(run);
      run = [];
    }
  }
  if (run.length > 0) runs.push(run);
  return runs;
}

/**
 * Min/max bucket decimation (truth-preserving, no smoothing).
 *
 * The first and last real samples of the run are always kept, so the line and
 * the under-curve fill still start and stop at real x positions. The interior
 * is split into equal buckets; each bucket contributes at most two points —
 * its minimum and its maximum, in time order. A spike therefore survives even
 * when a 300 s window holds 6000 samples, and no bucket ever contributes an
 * average or a synthetic point. When the cap is below three the run is reduced
 * to its real endpoints; a cap of zero returns no point.
 */
export function decimateMinMax(points, maxPoints = TREND_MAX_POINTS) {
  if (!Array.isArray(points) || points.length === 0) return [];
  const limit = Number.isInteger(maxPoints) && maxPoints >= 0 ? maxPoints : TREND_MAX_POINTS;
  if (limit === 0) return [];
  if (points.length <= limit) return points.slice();
  if (limit < 3) return [points[0], points[points.length - 1]].slice(0, limit);

  const head = points[0];
  const tail = points[points.length - 1];
  const interior = points.slice(1, -1);
  const bucketCount = Math.max(1, Math.floor((limit - 2) / 2));
  const bucketSize = Math.ceil(interior.length / bucketCount);
  const out = [head];
  for (let start = 0; start < interior.length; start += bucketSize) {
    const bucket = interior.slice(start, start + bucketSize);
    let lo = 0;
    let hi = 0;
    for (let index = 1; index < bucket.length; index += 1) {
      if (bucket[index].v < bucket[lo].v) lo = index;
      if (bucket[index].v > bucket[hi].v) hi = index;
    }
    if (lo === hi) {
      out.push(bucket[lo]);
    } else if (lo < hi) {
      out.push(bucket[lo], bucket[hi]);
    } else {
      out.push(bucket[hi], bucket[lo]);
    }
  }
  out.push(tail);
  return out;
}

/**
 * Share one per-series point cap across every contiguous run. The cap is
 * divided run by run (one point, then a second, then proportional to what is
 * still unmet), so a dense run cannot starve the sparse ones. Every run is
 * decimated with its own budget and gaps are preserved as separate runs; the
 * sum of the drawn points never exceeds the cap.
 */
export function decimateRuns(runs, maxPoints = TREND_MAX_POINTS) {
  const list = Array.isArray(runs) ? runs.filter((run) => Array.isArray(run) && run.length > 0) : [];
  if (list.length === 0) return [];
  const limit = Number.isInteger(maxPoints) && maxPoints >= 0 ? maxPoints : TREND_MAX_POINTS;
  const total = list.reduce((sum, run) => sum + run.length, 0);
  if (total <= limit) return list.map((run) => run.slice());
  if (limit === 0) return [];

  const budgets = new Array(list.length).fill(0);
  let remaining = limit;
  // Every run keeps one point, then a second when the cap allows; a run then
  // has enough points to draw a segment instead of a lonely dot.
  for (let index = 0; index < list.length && remaining > 0; index += 1) {
    budgets[index] = 1;
    remaining -= 1;
  }
  for (let index = 0; index < list.length && remaining > 0; index += 1) {
    if (list[index].length > 1) {
      budgets[index] += 1;
      remaining -= 1;
    }
  }
  while (remaining > 0) {
    const unmet = list.map((run, index) => Math.max(0, run.length - budgets[index]));
    const unmetTotal = unmet.reduce((sum, value) => sum + value, 0);
    if (unmetTotal === 0) break;
    let granted = 0;
    for (let index = 0; index < list.length && remaining > 0; index += 1) {
      if (unmet[index] === 0) continue;
      const share = Math.min(unmet[index], Math.max(1, Math.floor((remaining * unmet[index]) / unmetTotal)));
      budgets[index] += share;
      remaining -= share;
      granted += share;
    }
    if (granted === 0) break;
  }
  return list.map((run, index) => decimateMinMax(run, budgets[index]));
}

/**
 * Build the line and under-curve fill for every decimated run on one explicit
 * domain. This is the single geometry path for the data page's feedforward
 * trend and the temperature / flow / current charts: no chart library (D11),
 * one area per run, gaps joined by a space and never by a line.
 */
export function buildTrendSeries(runs, domain, width = TREND_WIDTH, height = TREND_HEIGHT) {
  const segments = [];
  let points = 0;
  for (const run of runs) {
    points += run.length;
    const geometry = sparklinePathInDomain(run, width, height, domain);
    if (geometry.path) segments.push(geometry);
  }
  return {
    segments,
    points,
    path: segments.map((segment) => segment.path).join(' '),
    area: segments.map((segment) => segment.area).join(' '),
  };
}
