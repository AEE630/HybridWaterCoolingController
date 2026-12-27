/**
 * Data view (direction A): source card, feedforward card, the record-window
 * control and four charts — temperature, flow, current and the existing
 * feedforward input-power trend.
 *
 * Everything here is a projection of the tick payload: the source card prints
 * `source.status` / `detail` / `age_ms` / `power_w` plus the handshake triple,
 * the feedforward card prints the seven `feedforward` keys, and every chart
 * plots only the values those ticks carried. The page never filters, never
 * divides, never reads `source.power_w` to fill a slot, and never invents a
 * point: an absent source, a gated telemetry channel or an all-null slot set
 * renders the em dash / stated reason / gap, not a zero and not a chart line.
 *
 * The window select writes the P1-A prefs store and the composition root
 * rebuilds the model, so 30/60/120/300 s applies to all four charts at once.
 */
import { createChartTools } from './chart-tools.js';
import { t } from '../i18n/index.js';
import { RECORD_WINDOW_OPTIONS } from '../prefs.js';
import { CHART_DEFS } from '../selectors/metrics.js';
import { BOARD_SERIES, createBoardTrends } from '../selectors/board-trends.js';
import { DASH } from '../selectors/format.js';
import { createCard, createTag } from './components.js';
import { h, setHidden, setText, setTone, svgPath } from './dom.js';

const SIDECAR_LAUNCH_TONES = Object.freeze({
  started: 'ok',
  already_running: 'info',
  pipe_in_use: 'warn',
  busy: 'info',
  unavailable: 'warn',
  invalid_path: 'warn',
  not_installed: 'warn',
  invalid_pipe: 'warn',
  cancelled: 'info',
  exited: 'warn',
  failed: 'warn',
});

function dataRow(id, labelKey) {
  const value = h('span', { class: 'data-value', text: DASH });
  const unit = h('span', { class: 'data-unit' });
  const flag = h('span', { class: 'data-flag' });
  setHidden(unit, true);
  setHidden(flag, true);
  const cell = h('td', { class: 'data-cell' }, [value, unit, flag]);
  const row = h('tr', { data: { row: id } }, [h('th', { attrs: { scope: 'row' }, text: t(labelKey) }), cell]);
  return { row, value, unit, flag };
}

function dataTable(captionKey, rows) {
  const tbody = h('tbody');
  for (const ref of rows) tbody.appendChild(ref.row);
  return h('table', { class: 'data-table' }, [
    h('caption', { class: 'sr-only', text: t(captionKey) }),
    h('thead', {}, [
      h('tr', {}, [
        h('th', { attrs: { scope: 'col' }, text: t('drawer.table.key') }),
        h('th', { class: 'num', attrs: { scope: 'col' }, text: t('drawer.table.value') }),
      ]),
    ]),
    tbody,
  ]);
}

function sourceBody(source) {
  const status = t(source.statusKey, source.statusParams);
  const power = source.powerText === DASH ? DASH : `${source.powerText} ${t('view.data.source.unitW')}`;
  const detail = source.detailKey ? t(source.detailKey, source.detailParams) : DASH;
  if (!source.sourcePresent) return t('view.data.source.body.missing');
  if (source.status === null) return t('view.data.source.body.noStatus');
  if (source.status === 'live' && source.stale) {
    return t('view.data.source.body.stale', { age: source.ageText, power });
  }
  if (source.status === 'live') {
    return t('view.data.source.body.live', { age: source.ageText, power });
  }
  if (source.status === 'transport') return t('view.data.source.body.transport', { detail });
  return t('view.data.source.body.nonLive', { status, detail });
}

function svgRoot(className) {
  // The root must be created in the SVG namespace; `createElement('svg')` is an
  // HTML-namespace element in browsers and its paths would never paint.
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('class', className);
  svg.setAttribute('viewBox', '0 0 720 160');
  svg.setAttribute('preserveAspectRatio', 'none');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  return svg;
}

/**
 * One telemetry chart card: temperature (all four channels), flow or current.
 * The legend carries the channel name and its live sample count; the unit is
 * stated once as a card tag and in the axis line. Each series has its own line
 * and under-curve fill path, painted from the shared geometry in sparkline.js.
 */
function createMetricChart(def, sync) {
  const card = createCard(t(def.titleKey), {
    sub: t(def.subKey, { window: 60 }),
    className: `card--data-chart card--chart-${def.id}`,
  });
  // Flow has no protocol quality bit, so the chart tooltip carries the same
  // upper-bound wording as the run card. It is static text, not a live state.
  if (!def.board && def.id === 'flow') card.el.title = t('view.data.chart.flowBoundTitle');
  // The unit stays the first badge; the calibrated badge appears beside it only while the
  // chart actually plots corrected values. The current chart never gets one: current is not
  // calibratable, so no hidden badge should imply it could be.
  const calBadge = def.board || def.id === 'current' ? null : createTag(t('view.data.chart.calibrated'), 'info');
  if (calBadge) setHidden(calBadge, true);
  card.setBadge(
    h('span', { class: 'card-badges' }, [createTag(t(def.unitKey), 'unknown'), calBadge].filter(Boolean)),
  );

  const legend = h('div', { class: 'trend-legend' });
  const seriesRefs = def.series.map((series) => {
    const count = h('span', { class: 'trend-count' });
    const swatch = h('span', {
      class: `trend-swatch chart-swatch--${series.id}`,
      attrs: { 'aria-hidden': 'true' },
    });
    const label = t(series.labelKey);
    const toggle = h('button', { class: 'trend-key', attrs: { type: 'button' } }, [
      swatch, h('span', { text: label }), count,
    ]);
    legend.appendChild(toggle);
    return {
      id: series.id,
      label, toggle, count,
      line: svgPath('', { class: `trend-line chart-line chart-line--${series.id}` }),
      area: svgPath('', { class: `trend-area chart-area chart-area--${series.id}` }),
    };
  });

  const svg = svgRoot('data-trend chart-trend');
  for (const refs of seriesRefs) svg.append(refs.area, refs.line);

  const axis = h('p', { class: 'chart-axis' });
  const empty = h('p', { class: 'trend-empty' });
  const sparse = h('p', { class: 'data-note trend-sparse' });
  const foot = h('p', { class: 'card-foot data-foot chart-foot' });
  const summary = h('p', { class: 'sr-only' });
  setHidden(sparse, true);
  const tools = createChartTools(svg, seriesRefs, sync);
  axis.classList.add('sr-only');
  card.body.append(axis, legend, tools.el, empty, sparse, foot, summary);

  function update(trend, windowSeconds) {
    card.setSub(t(def.subKey, { window: windowSeconds }));
    const calibrated = trend.calibrated === true;
    setHidden(calBadge, !calibrated);
    card.el.dataset.calibrated = calibrated ? 'true' : 'false';
    if (calBadge) {
      const flowK = trend.calibration && Number(trend.calibration.flow_k_ppl);
      calBadge.title =
        calibrated && def.id === 'flow' && Number.isFinite(flowK)
          ? t('view.data.chart.flowCalibratedTitle', { k: flowK })
          : calibrated
            ? t('view.data.chart.tempCalibratedTitle')
            : '';
    }
    setText(
      axis,
      t('view.data.chart.axis', { unit: t(def.unitKey), window: windowSeconds }),
    );

    const seriesById = new Map((trend.series || []).map((series) => [series.id, series]));
    for (const refs of seriesRefs) {
      const series = seriesById.get(refs.id);
      const line = series ? series.path : '';
      const area = series ? series.area : '';
      refs.line.setAttribute('d', line);
      refs.area.setAttribute('d', area);
      setText(refs.count, t('view.data.chart.count', { n: series ? series.points : 0 }));
    }

    tools.update(trend, trend.series);
    const visible = trend.hasPoints && trend.hasLine;
    setHidden(svg, !visible);
    setHidden(empty, trend.hasPoints);
    if (!trend.hasPoints) setText(empty, t(trend.emptyKey || 'view.data.chart.none'));
    else setText(empty, '');

    if (trend.hasPoints && !trend.hasLine) {
      setText(sparse, t(trend.sparseKey || 'view.data.chart.sparse', trend.sparseParams));
      setHidden(sparse, false);
    } else {
      setText(sparse, '');
      setHidden(sparse, true);
    }

    if (visible) {
      const decimated = trend.drawnPoints < trend.totalPoints;
      const base = def.board ? t('chart.samples') : t('view.data.chart.foot', { cap: trend.maxPoints });
      setText(
        foot,
        decimated
          ? `${base} · ${t('view.data.chart.decimated', { drawn: trend.drawnPoints, raw: trend.totalPoints })}`
          : base,
      );
      setText(
        summary,
        `${t(def.ariaKey)} · ${t(def.board ? 'chart.points' : 'view.data.chart.points', {
          window: windowSeconds,
          raw: trend.totalPoints,
          drawn: trend.drawnPoints,
          cap: trend.maxPoints,
        })}`,
      );
    } else {
      setText(foot, '');
      setText(
        summary,
        t(
          trend.hasPoints ? trend.sparseKey || 'view.data.chart.sparse' : trend.emptyKey || 'view.data.chart.none',
          trend.sparseParams,
        ),
      );
    }
    card.el.dataset.state = visible ? 'line' : trend.hasPoints ? 'sparse' : 'empty';
  }

  return { el: card.el, update, def, inspect: tools.inspect };
}

export function createDataView({
  onWindowChange = null,
  boardSupport = false,
  sidecarCommands = null,
  preview = false,
  onNotice = () => {},
} = {}) {
  // Header -----------------------------------------------------------------
  const headerBadge = createTag('', 'unknown');
  const heading = h('header', { class: 'page-head' }, [
    h('div', {}, [
      h('p', { class: 'page-eyebrow', text: t('app.subtitle') }),
      h('h1', { class: 'page-title', text: t('view.data.title') }),
      h('p', { class: 'page-subtitle', text: t('view.data.subtitle') }),
    ]),
    headerBadge,
  ]);

  // Record window control --------------------------------------------------
  const windowSelect = h('select', {
    id: 'data-window',
    class: 'data-window-select',
    attrs: { 'aria-label': t('view.data.window.aria'), 'aria-describedby': 'data-window-hint' },
  });
  for (const seconds of RECORD_WINDOW_OPTIONS) {
    windowSelect.appendChild(
      h('option', {
        attrs: { value: String(seconds) },
        text: t('view.data.window.option', { n: seconds }),
      }),
    );
  }
  windowSelect.addEventListener('change', () => {
    const seconds = Number(windowSelect.value);
    if (!RECORD_WINDOW_OPTIONS.includes(seconds)) return;
    if (typeof onWindowChange === 'function') onWindowChange(seconds);
  });
  const windowControl = h('div', { class: 'data-window' }, [
    h('label', { class: 'data-window-label', attrs: { for: 'data-window' }, text: t('view.data.window.label') }),
    windowSelect,
    h('span', { id: 'data-window-hint', class: 'data-window-hint', text: t('view.data.window.hint') }),
  ]);
  let paused = false;
  let session = null;
  const pause = h('button', { class: 'button chart-pause', attrs: { type: 'button' },
    on: { click: () => setPaused(!paused) } });
  const pausedNote = h('span', { class: 'pause-label', text: t('chart.paused'), attrs: { role: 'status' } });
  const toolbar = h('div', { class: 'data-toolbar' }, [pausedNote, windowControl, pause]);
  function setPaused(next) {
    paused = next;
    windowSelect.disabled = paused;
    setHidden(headerBadge, paused);
    setHidden(pausedNote, !paused);
    setText(pause, t(paused ? 'chart.resume' : 'chart.pause'));
    pause.setAttribute('aria-pressed', String(paused));
  }
  setPaused(false);

  // Source card ------------------------------------------------------------
  const sourceCard = createCard(t('view.data.source.title'), { sub: t('view.data.source.sub'), className: 'card--data-source' });
  const sourceBadge = createTag('', 'unknown');
  sourceCard.setBadge(sourceBadge);
  let canLaunchSidecar = false;
  let launchingSidecar = false;
  const launchSidecarButton = h('button', {
    class: 'button',
    attrs: { type: 'button' },
    data: { action: 'start-sidecar' },
    on: { click: launchSidecar },
  });
  if (sidecarCommands) heading.appendChild(launchSidecarButton);
  updateSidecarButton();

  function updateSidecarButton() {
    launchSidecarButton.disabled = launchingSidecar;
    launchSidecarButton.setAttribute('aria-busy', String(launchingSidecar));
    setText(launchSidecarButton, t(launchingSidecar ? 'sidecar.launch.starting' : 'sidecar.launch.button'));
    setHidden(launchSidecarButton, !canLaunchSidecar && !launchingSidecar);
  }

  async function launchSidecar() {
    if (!canLaunchSidecar || launchingSidecar) return;
    launchingSidecar = true;
    updateSidecarButton();
    try {
      const result = await sidecarCommands.invoke('start_sidecar', {});
      const value = result?.ok ? result.value : null;
      const status = Object.hasOwn(SIDECAR_LAUNCH_TONES, value?.status) ? value.status : 'failed';
      const message = status === 'failed' && Number.isInteger(value?.code)
        ? t('sidecar.launch.failed_code', { code: value.code })
        : t(`sidecar.launch.${status}`);
      onNotice(message, SIDECAR_LAUNCH_TONES[status]);
    } catch {
      onNotice(t('sidecar.launch.failed'), 'warn');
    } finally {
      launchingSidecar = false;
      updateSidecarButton();
    }
  }

  const sourceRows = {
    status: dataRow('status', 'view.data.source.status'),
    detail: dataRow('detail', 'view.data.source.detail'),
    age: dataRow('age', 'view.data.source.age'),
    power: dataRow('power', 'view.data.source.power'),
    proto: dataRow('proto', 'view.data.source.proto'),
    lib: dataRow('lib', 'view.data.source.lib'),
    driver: dataRow('driver', 'view.data.source.driver'),
  };
  const sourceTable = dataTable(
    'view.data.source.tableAria',
    Object.values(sourceRows),
  );
  const sourceNote = h('p', { class: 'data-note', text: t('view.data.source.body.missing') });
  const sourceFoot = h('p', { class: 'card-foot data-foot', text: t('view.data.source.foot') });
  sourceCard.body.append(sourceTable, sourceNote, sourceFoot);

  // Feedforward card -------------------------------------------------------
  const feedCard = createCard(t('view.data.feedforward.title'), {
    sub: t('view.data.feedforward.sub'),
    className: 'card--data-feed',
  });
  const feedBadge = createTag('', 'unknown');
  feedCard.setBadge(feedBadge);
  const feedRows = {
    active: dataRow('active', 'view.data.feedforward.active'),
    total_power_w: dataRow('total_power_w', 'view.data.feedforward.total'),
    filtered_power_w: dataRow('filtered_power_w', 'view.data.feedforward.filtered'),
    normalized: dataRow('normalized', 'view.data.feedforward.normalized'),
    ff_pump: dataRow('ff_pump', 'view.data.feedforward.pump'),
    ff_fan: dataRow('ff_fan', 'view.data.feedforward.fan'),
    max_power_w: dataRow('max_power_w', 'view.data.feedforward.max'),
  };
  const feedTable = dataTable('view.data.feedforward.tableAria', Object.values(feedRows));
  const feedNote = h('p', { class: 'data-note', text: t('view.data.feedforward.noteMissing') });
  const feedFoot = h('p', { class: 'card-foot data-foot', text: t('view.data.feedforward.foot') });
  feedCard.body.append(feedTable, feedNote, feedFoot);

  // Telemetry charts -------------------------------------------------------
  const chartViews = new Map();
  const charts = h('div', { class: 'data-charts' });
  for (const def of CHART_DEFS) {
    const view = createMetricChart(def, sync);
    chartViews.set(def.id, view);
    charts.appendChild(view.el);
  }
  const boardTrends = boardSupport ? createBoardTrends() : null;
  const boardChartDefs = [
    ...CHART_DEFS.map((def, index) => ({ ...def, titleKey: ['board.temperature_trend', 'board.flow_trend', 'board.current_trend'][index] })),
    { ...CHART_DEFS[2], id: 'heat-power', titleKey: 'heat.power_trend', unitKey: 'view.data.source.unitW' },
    { ...CHART_DEFS[0], id: 'heat-temperature', titleKey: 'heat.temperature_trend' },
    { ...CHART_DEFS[1], id: 'heat-flow', titleKey: 'heat.flow_trend' },
  ];
  const boardCharts = boardTrends ? boardChartDefs.map((def, index) => createMetricChart({
    ...def, board: true, subKey: 'chart.window', ariaKey: def.titleKey, series: BOARD_SERIES[index],
  }, sync)) : [];
  const boardChartGroup = boardTrends ? h('div', { class: 'data-charts' }, boardCharts.map(({ el }) => el)) : null;
  let boardActive = false;
  let boardWindowSeconds = RECORD_WINDOW_OPTIONS[1];
  let renderedBoardWindow = null;
  setHidden(boardChartGroup, true);

  // Trend card -------------------------------------------------------------
  const trendCard = createCard(t('view.data.trend.title'), {
    sub: t('view.data.trend.sub', { window: 60 }),
    className: 'card--data-trend',
  });
  const trendCountTotal = h('span', { class: 'trend-count' });
  const trendCountFiltered = h('span', { class: 'trend-count' });
  const totalToggle = h('button', { class: 'trend-key', attrs: { type: 'button' } }, [
    h('span', { class: 'trend-swatch trend-swatch--total', attrs: { 'aria-hidden': 'true' } }),
    h('span', { text: t('view.data.trend.total') }),
    trendCountTotal,
  ]);
  const filteredToggle = h('button', { class: 'trend-key', attrs: { type: 'button' } }, [
    h('span', { class: 'trend-swatch trend-swatch--filtered', attrs: { 'aria-hidden': 'true' } }),
    h('span', { text: t('view.data.trend.filtered') }),
    trendCountFiltered,
  ]);
  const trendLegend = h('div', { class: 'trend-legend' }, [totalToggle, filteredToggle]);
  const trendAreaTotal = svgPath('', { class: 'trend-area trend-area--total' });
  const trendLineTotal = svgPath('', { class: 'trend-line trend-line--total' });
  const trendAreaFiltered = svgPath('', { class: 'trend-area trend-area--filtered' });
  const trendLineFiltered = svgPath('', { class: 'trend-line trend-line--filtered' });
  const trendSvg = svgRoot('data-trend');
  trendSvg.append(trendAreaTotal, trendAreaFiltered, trendLineTotal, trendLineFiltered);
  const trendEmpty = h('p', { class: 'trend-empty', text: t('view.data.trend.none') });
  const trendSparse = h('p', { class: 'data-note trend-sparse' });
  const trendFoot = h('p', { class: 'card-foot data-foot trend-foot' });
  const trendSummary = h('p', { class: 'sr-only' });
  setHidden(trendSparse, true);
  const feedTools = createChartTools(trendSvg, [
    { label: t('view.data.trend.total'), toggle: totalToggle, line: trendLineTotal, area: trendAreaTotal },
    { label: t('view.data.trend.filtered'), toggle: filteredToggle, line: trendLineFiltered, area: trendAreaFiltered },
  ], sync);
  trendCard.body.append(trendLegend, feedTools.el, trendEmpty, trendSparse, trendFoot, trendSummary);
  function sync(ratio) {
    const views = boardActive ? boardCharts : [...chartViews.values(), feedTools];
    views.forEach((view) => view.inspect(ratio));
  }

  const grid = h('div', { class: 'data-grid' }, [sourceCard.el, feedCard.el, charts, boardChartGroup, trendCard.el]);
  const el = h('section', { class: 'view view--data', data: { viewPanel: 'data' } }, [heading, toolbar, grid]);

  function setWindowSeconds(seconds) {
    const next = RECORD_WINDOW_OPTIONS.includes(seconds) ? seconds : RECORD_WINDOW_OPTIONS[1];
    const text = String(next);
    if (windowSelect.value !== text) windowSelect.value = text;
    if (next !== boardWindowSeconds) setPaused(false);
    boardWindowSeconds = next;
  }
  setWindowSeconds(RECORD_WINDOW_OPTIONS[1]);

  function updateSource(source) {
    const statusText = t(source.statusKey, source.statusParams);
    setText(headerBadge, statusText);
    setTone(headerBadge, source.tone || 'unknown');
    setText(sourceBadge, statusText);
    setTone(sourceBadge, source.tone || 'unknown');
    sourceCard.el.dataset.source = source.sourcePresent ? 'present' : 'absent';
    sourceCard.el.dataset.live = source.current ? 'true' : 'false';
    setTone(sourceCard.el, source.tone || 'unknown');

    const status = sourceRows.status;
    setText(status.value, statusText);
    setTone(status.value, source.tone || 'unknown');

    const detail = sourceRows.detail;
    setText(detail.value, source.detailKey ? t(source.detailKey, source.detailParams) : DASH);

    const ageRow = sourceRows.age;
    setText(ageRow.value, source.ageText);
    if (source.stale) {
      setText(ageRow.flag, t('view.data.source.stale'));
      ageRow.flag.dataset.tone = 'warn';
      ageRow.row.title = t('view.data.source.staleHint');
      setHidden(ageRow.flag, false);
    } else {
      setText(ageRow.flag, '');
      ageRow.row.removeAttribute('title');
      setHidden(ageRow.flag, true);
    }

    const powerRow = sourceRows.power;
    setText(powerRow.value, source.powerText);
    setText(powerRow.unit, t('view.data.source.unitW'));
    setHidden(powerRow.unit, source.powerText === DASH);
    powerRow.row.title = source.powerHintKey ? t(source.powerHintKey) : t('view.data.source.powerHint');

    setText(sourceRows.proto.value, source.handshake.protoText);
    setText(sourceRows.lib.value, source.handshake.libText);
    setText(sourceRows.driver.value, source.handshake.driverText);
    sourceRows.proto.value.classList.add('data-value--mono');
    sourceRows.lib.value.classList.add('data-value--mono');
    sourceRows.driver.value.classList.add('data-value--mono');

    setText(sourceNote, sourceBody(source));
  }

  function updateFeedforward(feed) {
    setText(feedBadge, t(feed.badgeKey));
    setTone(feedBadge, feed.tone || 'unknown');
    feedCard.el.dataset.state = feed.present
      ? feed.active === true
        ? 'active'
        : feed.active === false
          ? 'inert'
          : 'unknown'
      : 'missing';
    for (const row of feed.rows) {
      const refs = feedRows[row.id];
      if (!refs) continue;
      setText(refs.value, row.valueKey ? t(row.valueKey) : row.valueText);
      setText(refs.unit, row.unitKey ? t(row.unitKey) : '');
      setHidden(refs.unit, !row.unitKey);
      if (row.id === 'active') {
        setTone(refs.value, feed.tone || 'unknown');
      } else {
        delete refs.value.dataset.tone;
      }
      if (row.flagKey) {
        setText(refs.flag, t(row.flagKey));
        refs.flag.dataset.tone = 'unknown';
        refs.row.title = row.flagKey === 'view.data.feedforward.maxUnset' ? t('view.data.feedforward.maxUnsetHint') : '';
        setHidden(refs.flag, false);
      } else if (row.held) {
        setText(refs.flag, t('view.data.feedforward.held'));
        refs.flag.dataset.tone = 'unknown';
        refs.row.title = t('view.data.feedforward.heldHint');
        setHidden(refs.flag, false);
      } else {
        setText(refs.flag, '');
        refs.row.removeAttribute('title');
        setHidden(refs.flag, true);
      }
      refs.row.dataset.present = row.present ? 'true' : 'false';
    }
    setText(feedNote, t(feed.noteKey, feed.noteParams));
  }

  function updateTrend(trend, windowSeconds) {
    trendCard.setSub(t('view.data.trend.sub', { window: windowSeconds }));
    setText(trendCountTotal, t('view.data.trend.count', { n: trend.totalPoints }));
    setText(trendCountFiltered, t('view.data.trend.count', { n: trend.filteredPoints }));

    // The area is its own path: the region under the curve down to the
    // baseline, per contiguous run. Reusing the line's `d` here would paint the
    // polygon the polyline happens to enclose (start → last → first).
    for (const [path, series, key] of [
      [trendLineTotal, trend.total, 'path'],
      [trendAreaTotal, trend.total, 'area'],
      [trendLineFiltered, trend.filtered, 'path'],
      [trendAreaFiltered, trend.filtered, 'area'],
    ]) {
      const data = series[key] || '';
      path.setAttribute('d', data);
    }

    const visible = trend.hasPoints && trend.hasLine;
    feedTools.update(trend, [trend.total, trend.filtered]);
    setHidden(trendSvg, !visible);
    setHidden(trendEmpty, trend.hasPoints);
    if (!trend.hasPoints) {
      setText(trendEmpty, t(trend.emptyKey || 'view.data.trend.none'));
    } else {
      setText(trendEmpty, '');
    }

    if (trend.hasPoints && !trend.hasLine) {
      setText(trendSparse, t(trend.sparseKey || 'view.data.trend.sparse', trend.sparseParams));
      setHidden(trendSparse, false);
    } else {
      setText(trendSparse, '');
      setHidden(trendSparse, true);
    }

    if (visible) {
      setText(
        trendFoot,
        t('view.data.trend.foot', { window: Math.round(trend.windowMs / 1000) }),
      );
      setText(
        trendSummary,
        `${t('view.data.trend.aria')} · ${t('view.data.trend.points', {
          total: trend.totalPoints,
          filtered: trend.filteredPoints,
        })}`,
      );
    } else {
      setText(trendFoot, '');
      setText(trendSummary, t(trend.hasPoints ? trend.sparseKey || 'view.data.trend.sparse' : trend.emptyKey || 'view.data.trend.none', trend.sparseParams));
    }
    trendCard.el.dataset.state = visible ? 'line' : trend.hasPoints ? 'sparse' : 'empty';
  }

  function update(model) {
    if (!model || !model.data || !model.feedforward) return;
    if (document.hidden) return;
    const windowSeconds = Number.isInteger(model.data.windowSeconds)
      ? model.data.windowSeconds
      : RECORD_WINDOW_OPTIONS[1];
    setWindowSeconds(windowSeconds);
    const source = model.data.source;
    const connected = source.status !== 'transport' && source.handshake.protoText !== DASH;
    const launchAvailable = Boolean(sidecarCommands) && (!model.mock || preview) && !connected;
    if (canLaunchSidecar !== launchAvailable) {
      canLaunchSidecar = launchAvailable;
      updateSidecarButton();
    }
    updateSource(source);
    if (boardActive) {
      if (renderedBoardWindow !== boardWindowSeconds) renderBoardCharts();
      return;
    }
    const current = model.rpm?.sessionId;
    if (session !== current || (paused && model.link?.open === false)) {
      sync(null);
      setPaused(false);
    }
    session = current;
    if (paused) return;
    updateFeedforward(model.feedforward);
    updateTrend(model.data.trend, windowSeconds);
    const chartData = Array.isArray(model.data.charts) ? model.data.charts : [];
    for (const chart of chartData) {
      const view = chartViews.get(chart.id);
      if (view) view.update(chart, windowSeconds);
    }
  }

  function renderBoardCharts(now = performance.now()) {
    if (paused) return;
    renderedBoardWindow = boardWindowSeconds;
    boardCharts.forEach((view) => view.update(boardTrends.chart(view.def.series, boardWindowSeconds, now), boardWindowSeconds));
  }

  function updateBoard(status, render, now = performance.now()) {
    if (!boardTrends) return;
    const epoch = boardTrends.epoch;
    const v2 = status?.generation === 'v2';
    boardTrends.record(status, now);
    if (epoch !== boardTrends.epoch || v2 !== boardActive) {
      sync(null);
      setPaused(false);
    }
    boardActive = v2;
    setHidden(boardChartGroup, !boardActive);
    setHidden(charts, boardActive);
    setHidden(feedCard.el, boardActive);
    setHidden(trendCard.el, boardActive);
    if (render && boardActive && !document.hidden) renderBoardCharts(now);
    else renderedBoardWindow = null;
  }

  return { el, update, updateBoard, setWindowSeconds, boardTrends };
}
