import { getLocale, t } from '../i18n/index.js';
import { TREND_HEIGHT, TREND_WIDTH } from '../selectors/sparkline.js';
import { h, setAttr, setHidden, setText, svgPath } from './dom.js';

const number = new Intl.NumberFormat(getLocale(), { maximumFractionDigits: 3 });
const format = (value) => Number.isFinite(value) ? number.format(value) : '—';

// Never interpolate over a break or carry a last sample beyond the end of a run.
export function sampleAt({ samples, field = 'v' }, time) {
  if (!samples?.length || time < samples[0].t || time > samples.at(-1).t) return null;
  let lo = 0;
  let hi = samples.length - 1;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (samples[mid].t < time) lo = mid + 1;
    else hi = mid;
  }
  const right = samples[lo];
  if (right.t === time) return right[field];
  const left = samples[lo - 1];
  if (left[field] === null || right[field] === null) return null;
  return time - left.t <= right.t - time ? left[field] : right[field];
}

function statistics({ samples, field = 'v' }) {
  let min = Infinity;
  let max = -Infinity;
  let sum = 0;
  let count = 0;
  for (const sample of samples || []) {
    const value = sample[field];
    if (!Number.isFinite(value)) continue;
    min = Math.min(min, value);
    max = Math.max(max, value);
    sum += value;
    count++;
  }
  return count ? [min, sum / count, max].map(format).join(' / ') : '—';
}

export function createChartTools(svg, refs, sync) {
  const ticks = () => Array.from({ length: 3 }, () => h('span'));
  const x = ticks();
  const y = ticks();
  const cursor = svgPath('', { class: 'chart-cursor' });
  svg.appendChild(cursor);
  const plot = h('div', { class: 'chart-plot' }, [
    h('div', { class: 'chart-y' }, y), svg, h('div', { class: 'chart-x' }, x),
  ]);
  const summary = h('summary', { text: t('chart.stats') });
  const stats = h('details', { class: 'chart-stats' }, [summary]);
  const readout = h('div', { class: 'chart-readout' });
  const el = h('div', {}, [plot, readout, stats]);
  let series = [];
  let domain = null;
  let ratio = null;
  let hovered = false;
  for (const ref of refs) {
    ref.stat = h('span');
    ref.row = h('div', {}, [h('span', { text: ref.label }), ref.stat]);
    stats.appendChild(ref.row);
    ref.toggle.setAttribute('aria-pressed', 'true');
    ref.toggle.addEventListener('click', () => {
      ref.muted = !ref.muted;
      ref.toggle.setAttribute('aria-pressed', String(!ref.muted));
      showSeries(ref);
      inspect(ratio);
    });
  }
  function showSeries(ref) {
    setHidden(ref.line, ref.muted || !ref.line.getAttribute('d'));
    setHidden(ref.area, ref.muted || !ref.area.getAttribute('d'));
    setHidden(ref.row, ref.muted);
  }
  function inspect(next) {
    ratio = next;
    setHidden(readout, !domain || ratio === null);
    setHidden(summary, Boolean(domain) && ratio !== null && !stats.open);
    if (!domain || ratio === null) {
      setAttr(cursor, 'd', '');
      return;
    }
    const time = domain.t0 + ratio * (domain.t1 - domain.t0);
    setAttr(cursor, 'd', `M${TREND_WIDTH * ratio} 0v${TREND_HEIGHT}`);
    const values = refs.flatMap((ref, index) => ref.muted ? [] :
      [ref.label + ' ' + format(sampleAt(series[index], time))]);
    setText(readout, [t('chart.hover', { time: ((domain.t1 - time) / 1000).toFixed(1) }), ...values].join('　'));
  }
  svg.addEventListener('pointermove', (event) => {
    hovered = true;
    const box = svg.getBoundingClientRect();
    if (box.width) sync(Math.min(1, Math.max(0, (event.clientX - box.left) / box.width)));
  });
  svg.addEventListener('pointerleave', () => {
    hovered = false;
    sync(null);
  });
  function refreshStats() {
    if (stats.open) refs.forEach((ref, index) => setText(ref.stat, statistics(series[index])));
  }
  stats.addEventListener('toggle', refreshStats);
  function update(trend, lines) {
    domain = trend.hasLine ? trend.domain : null;
    series = lines;
    setHidden(el, !trend.hasPoints);
    setHidden(plot, !domain);
    refs.forEach(showSeries);
    if (trend.hasPoints) refreshStats();
    if (!domain) {
      inspect(null);
      if (hovered) {
        hovered = false;
        sync(null);
      }
      return;
    }
    for (let i = 0; i < 3; i++) {
      setText(y[i], format(domain.max - i * (domain.max - domain.min) / 2));
      const seconds = (domain.t1 - domain.t0) * (i / 2 - 1) / 1000;
      setText(x[i], Number(seconds.toFixed(1)) + ' s');
    }
    inspect(ratio);
  }
  return { el, update, inspect };
}
