import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';

import { FEEDFORWARD_KEYS, makeDisconnectedTick, makeFeedforward, makeSource, makeTick } from '../fixture.js';
import { sampleAt } from '../../../crates/bypass-gui/frontend/views/chart-tools.js';
import { createDataView } from '../../../crates/bypass-gui/frontend/views/data.js';
import { makeBoardStatus } from '../board-fixture.js';
import { click, flush, installDom } from './dom-stub.mjs';
import { catalogueFor, getLocale, hasKey, LOCALES, t } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createApp } from '../../../crates/bypass-gui/frontend/main.js';
import { feedforward, feedforwardTrend } from '../../../crates/bypass-gui/frontend/selectors/feedforward.js';
import { BOARD_SERIES, createBoardTrends } from '../../../crates/bypass-gui/frontend/selectors/board-trends.js';
import { CHART_DEFS, telemetryCharts, telemetryTrend } from '../../../crates/bypass-gui/frontend/selectors/metrics.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { sourceDetail } from '../../../crates/bypass-gui/frontend/selectors/sidecar.js';
import { decimateMinMax } from '../../../crates/bypass-gui/frontend/selectors/sparkline.js';
import { PREFS_STORAGE_KEY } from '../../../crates/bypass-gui/frontend/prefs.js';
import { createStore } from '../../../crates/bypass-gui/frontend/store.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

function modelFor(snapshot, history = [snapshot]) {
  return buildRunModel(snapshot, {
    meta: { receivedTicks: history.length },
    history,
    engineMode: { engine: 'mock', mock: true, tick_period_ms: 50, emit_errors: 0 },
  });
}

function mount(snapshot, history = [snapshot]) {
  const shell = createShell({
    onOpenDrawer() {},
    onNoticeClose() {},
    onExitService() {},
    commands: null,
  });
  shell.update(modelFor(snapshot, history));
  shell.setActive('data');
  return shell;
}

function panelOf(shell) {
  return shell.el.querySelector('.view--data');
}

function cardOf(panel, selector) {
  return panel.querySelector(selector);
}

function rowsOf(card) {
  const rows = {};
  for (const tr of card.querySelectorAll('.data-table tbody tr')) {
    rows[tr.dataset.row] = {
      row: tr,
      label: tr.querySelector('th').textContent,
      value: tr.querySelector('.data-value').textContent,
      unit: tr.querySelector('.data-unit').textContent,
      unitHidden: tr.querySelector('.data-unit').hidden,
      flag: tr.querySelector('.data-flag').textContent,
      flagHidden: tr.querySelector('.data-flag').hidden,
    };
  }
  return rows;
}

function sourceCard(panel) {
  return cardOf(panel, '.card--data-source');
}

function feedCard(panel) {
  return cardOf(panel, '.card--data-feed');
}

function trendCard(panel) {
  return cardOf(panel, '.card--data-trend');
}

function noRed(panel) {
  assert.equal(panel.querySelectorAll('[data-tone="danger"]').length, 0, 'normal data states never use red');
}

function at(seq, producedAt, feedforwardValue) {
  return makeTick({ seq, producedAt, feedforward: feedforwardValue });
}

function telemetryTick(seq, producedAt, telemetry) {
  return makeTick({ seq, producedAt, telemetry });
}

function memoryStorage() {
  const map = new Map();
  return {
    map,
    getItem(key) {
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      map.set(key, String(value));
    },
  };
}

function mountApp(storage, history = [], capacity = 64) {
  const root = env.doc.createElement('div');
  root.id = 'app';
  env.doc.register(root);
  const store = createStore({ capacity });
  const app = createApp({
    store,
    environment: { tauri: true, preview: false },
    commands: null,
    doc: env.doc,
    win: env.win,
    storage,
  });
  app.start();
  for (const snapshot of history) store.ingest(snapshot);
  env.clock.advance(20);
  return { app, store, root };
}

test('historical chart samples are read on data-page entry and reused for the same tick', () => {
  const { app, store } = mountApp(memoryStorage());
  try {
    app.navigate('settings');
    const first = makeTick({ seq: 1, producedAt: 1000 });
    const telemetry = first.telemetry;
    let historicalReads = 0;
    Object.defineProperty(first, 'telemetry', {
      get() { historicalReads++; return telemetry; },
    });
    store.ingest(first);
    store.ingest(makeTick({ seq: 2, producedAt: 1050 }));
    env.clock.advance(20);
    assert.equal(historicalReads, 0, 'settings should only read current values');
    app.navigate('data');
    assert.ok(historicalReads > 0);
    const readsAfterEntry = historicalReads;
    const model = app.getModel();
    assert.equal(model.data.charts, model.data.charts);
    app.navigate('settings');
    app.navigate('data');
    assert.equal(historicalReads, readsAfterEntry);
  } finally {
    app.destroy();
  }
});

test('data view: source card shows live fields and the handshake triple verbatim', () => {
  const snapshot = makeTick({
    source: makeSource({
      status: 'live',
      age_ms: 120,
      detail: null,
      proto_generation: '1',
      lib_version: '0.0.0-test',
      driver_version: '0.9.1-test',
      power_w: 42,
    }),
  });
  const shell = mount(snapshot);
  try {
    const panel = panelOf(shell);
    assert.ok(panel, 'data panel is mounted');
    assert.equal(panel.querySelector('.page-title').textContent, '数据');
    assert.equal(shell.getActive(), 'data');
    assert.match(panel.querySelector('.page-subtitle').textContent, /温度/);
    assert.match(panel.querySelector('.page-subtitle').textContent, /电流/);

    const rows = rowsOf(sourceCard(panel));
    assert.deepEqual(Object.keys(rows), ['status', 'detail', 'age', 'power', 'proto', 'lib', 'driver']);
    assert.equal(rows.status.value, '实时');
    assert.equal(rows.detail.value, '—');
    assert.equal(rows.age.value, '120 ms');
    assert.equal(rows.power.value, '42.0');
    assert.equal(rows.power.unit, 'W');
    assert.equal(rows.power.unitHidden, false);
    assert.equal(rows.proto.value, '1');
    assert.equal(rows.lib.value, '0.0.0-test');
    assert.equal(rows.driver.value, '0.9.1-test');

    assert.match(sourceCard(panel).querySelector('.data-note').textContent, /状态 live · 龄期 120 ms/);
    assert.equal(sourceCard(panel).querySelector('.tag').dataset.tone, 'ok');
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: non-live words stay themselves and never become transport', () => {
  for (const [status, label, detail, detailLabel] of [
    ['ring0_channel_missing', 'ring0 通道缺失', 'peer_absent', '对端不在'],
    ['hardware_absent', '无测点硬件', null, '—'],
    ['driver_missing', '驱动缺失', null, '—'],
    ['not_permitted', '无权限', null, '—'],
  ]) {
    const snapshot = makeTick({
      source: makeSource({ status, age_ms: 450, detail, power_w: null }),
    });
    assert.equal(sourceDetail(snapshot).status, status, 'the payload word stays itself');
    const shell = mount(snapshot);
    try {
      const panel = panelOf(shell);
      const rows = rowsOf(sourceCard(panel));
      assert.equal(rows.status.value, label, status);
      assert.equal(rows.detail.value, detailLabel);
      assert.equal(rows.power.value, '—', `${status} has no power to show`);
      assert.equal(rows.power.unitHidden, true);
      assert.match(sourceCard(panel).querySelector('.data-note').textContent, /不是传输故障/);
      assert.doesNotMatch(rows.status.value, /传输故障/);
      noRed(panel);
    } finally {
      shell.destroy();
    }
  }
});

test('data view: transport says transport, keeps its detail, and still shows no zero', () => {
  const snapshot = makeTick({
    source: makeSource({ status: 'transport', age_ms: null, detail: 'connect_timed_out', power_w: null }),
  });
  assert.equal(sourceDetail(snapshot).status, 'transport');
  const shell = mount(snapshot);
  try {
    const panel = panelOf(shell);
    const rows = rowsOf(sourceCard(panel));
    assert.equal(rows.status.value, '传输故障');
    assert.equal(rows.detail.value, '连接超时');
    assert.equal(rows.age.value, '—');
    assert.equal(rows.power.value, '—');
    const body = sourceCard(panel).querySelector('.data-note').textContent;
    assert.match(body, /传输失败/);
    assert.doesNotMatch(body, /不是传输故障/);
    assert.doesNotMatch(sourceCard(panel).textContent, /0(?:\.0)?\s*W/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: an absent source object names its absence instead of inventing a state', () => {
  const shell = mount(makeTick({ source: null }));
  try {
    const panel = panelOf(shell);
    const card = sourceCard(panel);
    const rows = rowsOf(card);
    assert.equal(rows.status.value, '无 source 对象');
    assert.equal(rows.detail.value, '—');
    assert.equal(rows.age.value, '—');
    assert.equal(rows.power.value, '—');
    assert.equal(rows.proto.value, '—');
    assert.equal(rows.lib.value, '—');
    assert.equal(rows.driver.value, '—');
    assert.match(card.querySelector('.data-note').textContent, /没有 source 对象/);
    assert.doesNotMatch(card.textContent, /传输故障|未连接|0(?:\.0)?\s*W/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: a stale live reading keeps the word and only adds 过期', () => {
  const shell = mount(
    makeTick({ source: makeSource({ status: 'live', age_ms: 4000, detail: null, power_w: 42 }) }),
  );
  try {
    const panel = panelOf(shell);
    const card = sourceCard(panel);
    const rows = rowsOf(card);
    assert.equal(rows.status.value, '实时', 'the status word is the publisher’s live');
    assert.equal(rows.age.value, '4.0 s');
    assert.equal(rows.age.flag, '过期');
    assert.equal(rows.age.flagHidden, false);
    assert.equal(rows.power.value, '42.0', 'the raw number stays visible');
    assert.match(card.querySelector('.data-note').textContent, /不是当前值/);
    assert.equal(card.querySelector('.tag').dataset.tone, 'warn');
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: never_tried has two display strings for the same closed word', () => {
  const neverAskedSnapshot = makeTick({
    source: makeSource({
      status: 'never_tried',
      age_ms: null,
      detail: null,
      power_w: null,
      proto_generation: null,
      lib_version: null,
      driver_version: null,
    }),
  });
  assert.equal(sourceDetail(neverAskedSnapshot).status, 'never_tried');
  const neverAsked = mount(neverAskedSnapshot);
  try {
    const panel = panelOf(neverAsked);
    const rows = rowsOf(sourceCard(panel));
    assert.equal(rows.status.value, '未询问');
    assert.equal(rows.proto.value, '—');
  } finally {
    neverAsked.destroy();
  }

  const awaitingSnapshot = makeTick({
    source: makeSource({
      status: 'never_tried',
      age_ms: 12,
      detail: null,
      power_w: null,
      proto_generation: '1',
      lib_version: '0.0.0-test',
      driver_version: '0.9.1-test',
    }),
  });
  assert.equal(sourceDetail(awaitingSnapshot).status, 'never_tried', 'a label is not a word');
  const awaiting = mount(awaitingSnapshot);
  try {
    const panel = panelOf(awaiting);
    const rows = rowsOf(sourceCard(panel));
    assert.equal(rows.status.value, '已连接 · 暂无读数');
    assert.equal(rows.proto.value, '1');
    assert.equal(rows.lib.value, '0.0.0-test');
  } finally {
    awaiting.destroy();
  }
});

test('data view: the feedforward card renders the seven keys in contract order', () => {
  const snapshot = makeTick({ feedforward: makeFeedforward({ active: true }) });
  const shell = mount(snapshot);
  try {
    const panel = panelOf(shell);
    const card = feedCard(panel);
    const rows = rowsOf(card);
    assert.deepEqual(Object.keys(rows), [...FEEDFORWARD_KEYS]);
    assert.equal(rows.active.value, '已启用');
    assert.equal(rows.total_power_w.value, '42.0');
    assert.equal(rows.total_power_w.unit, 'W');
    assert.equal(rows.filtered_power_w.value, '41.2');
    assert.equal(rows.normalized.value, '6.0');
    assert.equal(rows.normalized.unit, '%');
    assert.equal(rows.ff_pump.value, '0.9');
    assert.equal(rows.ff_pump.unit, '点');
    assert.equal(rows.ff_fan.value, '2.4');
    assert.equal(rows.max_power_w.value, '700.0');
    assert.equal(card.querySelector('.tag').textContent, '合成中');
    assert.equal(card.dataset.state, 'active');
    assert.match(card.querySelector('.data-note').textContent, /active=true/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: active=false still shows every computed slot but marks them 未合成', () => {
  const shell = mount(makeTick());
  try {
    const panel = panelOf(shell);
    const card = feedCard(panel);
    const rows = rowsOf(card);
    assert.equal(rows.active.value, '未启用');
    assert.equal(rows.total_power_w.value, '42.0');
    assert.equal(rows.normalized.value, '6.0');
    assert.equal(rows.ff_pump.value, '0.9');
    assert.equal(card.querySelector('.tag').textContent, '未合成');
    assert.equal(card.dataset.state, 'inert');
    assert.match(card.querySelector('.data-note').textContent, /不叠加/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: a missing feedforward object is all dashes, never 700 or 0', () => {
  const shell = mount(makeTick({ feedforward: null }));
  try {
    const panel = panelOf(shell);
    const card = feedCard(panel);
    const rows = rowsOf(card);
    for (const key of FEEDFORWARD_KEYS) {
      assert.equal(rows[key].value, '—', `${key} is absent`);
    }
    assert.equal(card.querySelector('.tag').textContent, '无 feedforward');
    assert.equal(card.dataset.state, 'missing');
    const text = card.textContent;
    assert.match(text, /没有 feedforward 键/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: a missing individual key is a dash and never borrows a default', () => {
  const snapshot = makeTick();
  delete snapshot.feedforward.ff_fan;
  const shell = mount(snapshot);
  try {
    const panel = panelOf(shell);
    const card = feedCard(panel);
    const rows = rowsOf(card);
    assert.equal(rows.ff_fan.value, '—');
    assert.equal(rows.ff_fan.unitHidden, true);
    assert.equal(rows.ff_pump.value, '0.9', 'the other slots keep their payload values');
    assert.match(card.querySelector('.data-note').textContent, /缺少 ff_fan/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: a measured zero stays zero and a missing value stays a dash', () => {
  const zero = mount(
    makeTick({
      feedforward: makeFeedforward({
        active: true,
        total_power_w: 0,
        filtered_power_w: 0,
        normalized: 0,
        ff_pump: 0,
        ff_fan: 0,
        max_power_w: 700,
      }),
    }),
  );
  try {
    const rows = rowsOf(feedCard(panelOf(zero)));
    assert.equal(rows.total_power_w.value, '0.0');
    assert.equal(rows.filtered_power_w.value, '0.0');
    assert.equal(rows.normalized.value, '0.0');
    assert.equal(rows.ff_pump.value, '0.0');
    assert.equal(rows.ff_fan.value, '0.0');
  } finally {
    zero.destroy();
  }

  const absent = mount(
    makeTick({
      feedforward: makeFeedforward({
        total_power_w: null,
        filtered_power_w: 41.2,
        normalized: null,
        ff_pump: null,
        ff_fan: null,
      }),
    }),
  );
  try {
    const card = feedCard(panelOf(absent));
    const rows = rowsOf(card);
    assert.equal(rows.total_power_w.value, '—');
    assert.equal(rows.filtered_power_w.value, '41.2');
    assert.equal(rows.filtered_power_w.flag, '保持', 'the held filter value is labelled, not hidden');
    assert.equal(rows.normalized.value, '—');
    assert.equal(rows.ff_pump.value, '—');
    assert.match(card.querySelector('.data-note').textContent, /total_power_w 为 null/);
  } finally {
    absent.destroy();
  }
});

test('data view: an unset denominator is a dash with 未设定, not the 700 W default', () => {
  const shell = mount(makeTick({ feedforward: makeFeedforward({ max_power_w: null }) }));
  try {
    const panel = panelOf(shell);
    const card = feedCard(panel);
    const rows = rowsOf(card);
    assert.equal(rows.max_power_w.value, '—');
    assert.equal(rows.max_power_w.flag, '未设定');
    assert.equal(rows.max_power_w.flagHidden, false);
    assert.doesNotMatch(card.textContent, /700/);
  } finally {
    shell.destroy();
  }
});

test('data view: source power and total_power_w stay separate lanes', () => {
  const shell = mount(
    makeTick({
      source: makeSource({ status: 'live', age_ms: 120, power_w: 0 }),
      feedforward: makeFeedforward({
        total_power_w: null,
        filtered_power_w: null,
        normalized: null,
        ff_pump: null,
        ff_fan: null,
      }),
    }),
  );
  try {
    const panel = panelOf(shell);
    assert.equal(rowsOf(sourceCard(panel)).power.value, '0', 'a measured source zero stays 0');
    assert.equal(rowsOf(feedCard(panel)).total_power_w.value, '—', 'the feedforward gate did not get an input');
    assert.equal(trendCard(panel).dataset.state, 'empty');
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: the trend plots only payload values and breaks at a gap', () => {
  const history = [
    at(1, 1_000, makeFeedforward({ total_power_w: 40, filtered_power_w: 39 })),
    at(2, 1_050, makeFeedforward({ total_power_w: 42, filtered_power_w: 40 })),
    at(3, 1_100, makeFeedforward({ total_power_w: null, filtered_power_w: null })),
    at(4, 1_150, makeFeedforward({ total_power_w: 50, filtered_power_w: 44 })),
    at(5, 1_200, makeFeedforward({ total_power_w: 52, filtered_power_w: 46 })),
  ];
  const shell = mount(history[4], history);
  try {
    const panel = panelOf(shell);
    const card = trendCard(panel);
    const total = card.querySelector('.trend-line--total');
    const filtered = card.querySelector('.trend-line--filtered');
    const totalPath = total.getAttribute('d');
    const filteredPath = filtered.getAttribute('d');
    assert.match(totalPath, /^M/);
    assert.match(filteredPath, /^M/);
    assert.equal((totalPath.match(/M/g) || []).length, 2, 'the null tick breaks the line into two segments');
    assert.equal((filteredPath.match(/M/g) || []).length, 2);
    assert.doesNotMatch(totalPath, /NaN|Infinity/);
    assert.equal(card.dataset.state, 'line');
    assert.equal(card.querySelector('.data-trend').hidden, false);
    assert.equal(card.querySelector('.trend-empty').hidden, true);
    assert.match(card.querySelector('.trend-foot').textContent, /60 s 窗口/);
    const counts = card.querySelectorAll('.trend-count');
    assert.equal(counts[0].textContent, '4 点');
    assert.equal(counts[1].textContent, '4 点');
    assert.match(card.querySelector('.sr-only').textContent, /4 个输入点/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: an all-null history draws no line and says why', () => {
  const history = [
    at(1, 1_000, makeFeedforward({ total_power_w: null, filtered_power_w: null })),
    at(2, 1_050, makeFeedforward({ total_power_w: null, filtered_power_w: null })),
  ];
  const shell = mount(history[1], history);
  try {
    const panel = panelOf(shell);
    const card = trendCard(panel);
    assert.equal(card.dataset.state, 'empty');
    assert.equal(card.querySelector('.data-trend').hidden, true);
    assert.equal(card.querySelector('.trend-line--total').getAttribute('d'), '');
    assert.equal(card.querySelector('.trend-line--filtered').getAttribute('d'), '');
    assert.equal(card.querySelector('.trend-empty').hidden, false);
    assert.match(card.querySelector('.trend-empty').textContent, /不补 0/);
    assert.doesNotMatch(card.textContent, /0 W/);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: a history without the feedforward key is not replaced by a curve', () => {
  const history = [at(1, 1_000, null), at(2, 1_050, null)];
  const shell = mount(history[1], history);
  try {
    const panel = panelOf(shell);
    const card = trendCard(panel);
    assert.equal(card.dataset.state, 'empty');
    assert.match(card.querySelector('.trend-empty').textContent, /没有趋势可画/);
    assert.equal(card.querySelector('.trend-line--total').getAttribute('d'), '');
  } finally {
    shell.destroy();
  }
});

test('data view: one usable point is a stated sparse result, never a fabricated line', () => {
  const history = [at(1, 1_000, makeFeedforward({ total_power_w: 42, filtered_power_w: null }))];
  const shell = mount(history[0], history);
  try {
    const panel = panelOf(shell);
    const card = trendCard(panel);
    assert.equal(card.dataset.state, 'sparse');
    assert.equal(card.querySelector('.data-trend').hidden, true);
    assert.equal(card.querySelector('.trend-sparse').hidden, false);
    assert.match(card.querySelector('.trend-sparse').textContent, /不足以成线/);
    assert.match(card.querySelector('.sr-only').textContent, /不足以成线/);
  } finally {
    shell.destroy();
  }
});

test('feedforward trend uses the 60 s window and ignores older ticks', () => {
  const history = [
    at(1, 0, makeFeedforward({ total_power_w: 10, filtered_power_w: 10 })),
    at(2, 70_000, makeFeedforward({ total_power_w: 20, filtered_power_w: 18 })),
    at(3, 70_050, makeFeedforward({ total_power_w: 22, filtered_power_w: 19 })),
  ];
  const trend = feedforwardTrend(history);
  assert.equal(trend.windowMs, 60_000);
  assert.equal(trend.totalPoints, 2, 'the tick before 10 000 ms is outside the window');
  assert.equal(trend.filteredPoints, 2);
  assert.equal(trend.hasLine, true);

  const drawn = feedforwardTrend(history, { windowMs: 1_000 });
  assert.equal(drawn.totalPoints, 2);
  const none = feedforwardTrend([], {});
  assert.equal(none.hasPoints, false);
  assert.equal(none.emptyKey, 'view.data.trend.none');
});

test('telemetry charts: every temperature channel is a series and a null tick is a gap', () => {
  const history = [
    telemetryTick(1, 1_000, { t_water_in_c: 25, t_water_out_c: 30, t_ambient_c: 23, delta_t_c: 5 }),
    telemetryTick(2, 1_050, { t_water_in_c: 26, t_water_out_c: 31, t_ambient_c: 23.2, delta_t_c: 5 }),
    telemetryTick(3, 1_100, { t_water_in_c: null, t_water_out_c: null, t_ambient_c: null, delta_t_c: null }),
    telemetryTick(4, 1_150, { t_water_in_c: 27, t_water_out_c: 32, t_ambient_c: 23.4, delta_t_c: 5 }),
    telemetryTick(5, 1_200, { t_water_in_c: 28, t_water_out_c: 33, t_ambient_c: 23.6, delta_t_c: 5 }),
  ];
  const trend = telemetryTrend(history, 'temperature');
  assert.deepEqual(
    trend.series.map((series) => series.key),
    ['t_water_in_c', 't_water_out_c', 't_ambient_c', 'delta_t_c'],
    'all four temperature channels present in the payload are charted',
  );
  assert.equal(trend.totalPoints, 16);
  for (const series of trend.series) {
    assert.equal(series.points, 4, `${series.id} has four real samples`);
    assert.equal((series.path.match(/M/g) || []).length, 2, `${series.id} is split by the null tick`);
    assert.equal((series.area.match(/M/g) || []).length, 2);
    assert.doesNotMatch(series.path, /NaN|Infinity/);
    assert.doesNotMatch(series.path, /360\.00/, 'the gap tick contributes no coordinate');
  }

  const shell = mount(history[4], history);
  try {
    const panel = panelOf(shell);
    const card = cardOf(panel, '.card--chart-temperature');
    assert.equal(card.querySelectorAll('.chart-line').length, 4, 'one line per temperature channel');
    assert.equal(card.querySelectorAll('.chart-area').length, 4, 'each line has its under-curve fill');
    assert.equal(card.querySelector('.tag').textContent, '°C');
    assert.match(card.querySelector('.chart-axis').textContent, /y 轴 °C/);
    assert.match(card.querySelector('.chart-axis').textContent, /60 s/);
    assert.equal(card.dataset.state, 'line');
    const counts = [...card.querySelectorAll('.trend-count')].map((node) => node.textContent);
    assert.deepEqual(counts, ['4 点', '4 点', '4 点', '4 点']);
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('telemetry charts: a closed gate is a gap, never a held or zeroed sample', () => {
  const history = [
    telemetryTick(1, 1_000, { adc_ok: true, aht_ok: false, ina_ok: false, t_water_in_c: 25, current_ma: 820 }),
    telemetryTick(2, 1_050, { adc_ok: false, aht_ok: false, ina_ok: false, t_water_in_c: -77.4, current_ma: 0 }),
    telemetryTick(3, 1_100, { adc_ok: false, aht_ok: false, ina_ok: false, t_water_in_c: -77.4, current_ma: 0 }),
  ];
  const temp = telemetryTrend(history, 'temperature');
  const waterIn = temp.series.find((series) => series.key === 't_water_in_c');
  assert.equal(waterIn.points, 1, 'the closed adc gate contributes no sample');
  assert.equal(waterIn.path, '', 'one surviving point is not stretched into a line');
  assert.equal(temp.hasLine, false);
  assert.equal(temp.sparseKey, 'view.data.chart.sparse');

  const current = telemetryTrend(history, 'current');
  assert.equal(current.hasPoints, false, 'ina_ok=false makes current absent, not 0 mA');
  assert.equal(current.emptyKey, 'view.data.chart.empty');
  assert.equal(current.series[0].path, '');
  assert.equal(current.series[0].points, 0);

  const shell = mount(history[2], history);
  try {
    const panel = panelOf(shell);
    assert.equal(cardOf(panel, '.card--chart-temperature').dataset.state, 'sparse');
    assert.match(cardOf(panel, '.card--chart-temperature').querySelector('.trend-sparse').textContent, /不足以成线/);
    assert.equal(cardOf(panel, '.card--chart-current').dataset.state, 'empty');
    assert.match(cardOf(panel, '.card--chart-current').querySelector('.trend-empty').textContent, /门控关闭/);
    assert.equal(cardOf(panel, '.card--chart-current').querySelector('.chart-line--current').getAttribute('d'), '');
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('telemetry charts: the line and fill stop at the last real sample instead of growing a tail', () => {
  const history = [
    telemetryTick(1, 0, { flow_lpm: 1.4 }),
    telemetryTick(2, 10_000, { flow_lpm: 1.42 }),
    telemetryTick(3, 20_000, { flow_lpm: null }),
    telemetryTick(4, 30_000, { flow_lpm: null }),
    telemetryTick(5, 40_000, { flow_lpm: null }),
  ];
  const trend = telemetryTrend(history, 'flow');
  const flow = trend.series[0];
  assert.equal(flow.points, 2, 'no point is fabricated for the null ticks');
  assert.match(flow.path, / L180\.00 [\d.]+$/, 'the line ends at the last real x');
  assert.match(flow.area, / L180\.00 160\.00 L0\.00 160\.00 Z$/);
  assert.doesNotMatch(flow.path, /360\.00|540\.00|720\.00/);
  const shell = mount(history[4], history);
  try {
    const card = cardOf(panelOf(shell), '.card--chart-flow');
    assert.equal(card.dataset.state, 'line');
    assert.match(card.querySelector('.chart-area--flow').getAttribute('d'), /L180\.00 160\.00 L0\.00 160\.00 Z$/);
  } finally {
    shell.destroy();
  }
});

test('telemetry charts: min/max bucket decimation keeps the extremes and the cap', () => {
  const points = [0, 5, -5, 1, 2, 100, -100, 3, 4, 5].map((v, index) => ({ t: index * 50, v }));
  const decimated = decimateMinMax(points, 6);
  assert.ok(decimated.length <= 6, 'the cap is a hard limit');
  assert.deepEqual(
    decimated.map((point) => point.v),
    [0, 5, -5, 100, -100, 5],
    'each bucket keeps its own minimum and maximum (in time order)',
  );
  assert.equal(decimated[0].t, 0, 'the real first sample survives');
  assert.equal(decimated[decimated.length - 1].t, 450, 'the real last sample survives');

  const history = [];
  for (let index = 0; index < 2000; index += 1) {
    history.push(
      telemetryTick(index + 1, index * 50, {
        flow_lpm: index >= 800 && index < 900 ? null : 1.4 + (index % 10) * 0.01,
      }),
    );
  }
  const trend = telemetryTrend(history, 'flow', { windowMs: 120_000, maxPoints: 50 });
  assert.equal(trend.series[0].points, 1900, 'the raw count is stated');
  assert.ok(trend.series[0].drawnPoints <= 50, 'the drawn series stays under the cap');
  assert.equal((trend.series[0].path.match(/M/g) || []).length, 2, 'the gap survives decimation');
  assert.doesNotMatch(trend.series[0].path, /NaN|Infinity/);

  const all = telemetryCharts(history, { windowMs: 120_000, maxPoints: 50 });
  assert.deepEqual(all.map((chart) => chart.id), ['temperature', 'flow', 'current']);
  for (const chart of all) {
    for (const series of chart.series) assert.ok(series.drawnPoints <= 50, `${chart.id}/${series.id} cap`);
  }
});

test('data view: the record window switches all charts live and persists in the prefs store', async () => {
  const storage = memoryStorage();
  const history = [0, 10_000, 20_000, 30_000, 70_000].map((producedAt, index) =>
    telemetryTick(index + 1, producedAt, { flow_lpm: 1.4 + index * 0.01 }),
  );
  const { app } = mountApp(storage, history);
  try {
    app.navigate('data');
    const panel = app.shell.el.querySelector('.view--data');
    const select = panel.querySelector('#data-window');
    assert.equal(select.value, '60', 'the default window is 60 s');
    assert.equal(app.getModel().data.windowSeconds, 60);
    assert.equal(app.getModel().data.trend.windowMs, 60_000);
    assert.equal(app.getModel().data.charts[0].windowMs, 60_000);
    assert.equal(app.getModel().data.trend.totalPoints, 4, '60 s keeps ticks from 10 s on');

    select.value = '120';
    select.dispatchEvent({ type: 'change' });
    env.clock.advance(20);
    await flush();

    assert.equal(app.getPrefs().recordWindowSeconds, 120, 'the change is persisted');
    assert.equal(JSON.parse(storage.getItem(PREFS_STORAGE_KEY)).recordWindowSeconds, 120);
    const model = app.getModel();
    assert.equal(model.data.windowSeconds, 120);
    assert.equal(model.data.trend.windowMs, 120_000, 'the feedforward trend follows the window');
    assert.deepEqual(
      model.data.charts.map((chart) => chart.windowMs),
      [120_000, 120_000, 120_000],
      'temperature, flow and current follow the window',
    );
    assert.equal(model.data.trend.totalPoints, 5, '120 s keeps every tick');
    assert.match(panel.querySelector('.trend-foot').textContent, /120 s 窗口/);
    assert.match(panel.querySelector('.card--chart-temperature .chart-axis').textContent, /120 s/);
    assert.equal(panel.querySelector('#data-window').value, '120');
    noRed(panel);
  } finally {
    app.destroy();
  }

  const restarted = mountApp(storage, []);
  try {
    assert.equal(restarted.app.getPrefs().recordWindowSeconds, 120, 'the window survives a restart');
    restarted.store.ingest(telemetryTick(1, 0, {}));
    env.clock.advance(20);
    await flush();
    restarted.app.navigate('data');
    assert.equal(
      restarted.app.shell.el.querySelector('#data-window').value,
      '120',
      'the control reflects the persisted window',
    );
  } finally {
    restarted.app.destroy();
  }
});

test('data view: an empty source and disconnected ticks draw no fabricated series', () => {
  const history = [
    makeDisconnectedTick({ seq: 1, producedAt: 1_000, source: null, feedforward: null }),
    makeDisconnectedTick({ seq: 2, producedAt: 1_050, source: null, feedforward: null }),
  ];
  const shell = mount(history[1], history);
  try {
    const panel = panelOf(shell);
    assert.equal(rowsOf(sourceCard(panel)).status.value, '无 source 对象', 'the honest source state stays');
    for (const id of ['temperature', 'flow', 'current']) {
      const card = cardOf(panel, `.card--chart-${id}`);
      assert.equal(card.dataset.state, 'empty', `${id} has no sample`);
      assert.equal(card.querySelector('.data-trend').hidden, true);
      for (const path of card.querySelectorAll('.trend-line, .trend-area')) {
        assert.equal(path.getAttribute('d'), '', 'no path is painted');
      }
      assert.match(card.querySelector('.trend-empty').textContent, /没有可画的遥测读数/);
    }
    assert.equal(trendCard(panel).dataset.state, 'empty');
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('data view: the fill area runs under the curve and closes on the baseline at the real ends', () => {
  const history = [
    at(1, 1_000, makeFeedforward({ total_power_w: 40, filtered_power_w: 39 })),
    at(2, 21_000, makeFeedforward({ total_power_w: 50, filtered_power_w: 44 })),
    at(3, 41_000, makeFeedforward({ total_power_w: 45, filtered_power_w: 43 })),
  ];
  const trend = feedforwardTrend(history);
  const total = trend.total;
  assert.match(total.path, /^M0\.00 /, 'the line starts at the first real x');
  assert.match(total.path, /L720\.00 /, 'the newest real sample sits on the right edge');
  const firstMove = total.path.match(/^M[\d.]+ [\d.]+/)[0];
  assert.ok(total.area.startsWith(firstMove), 'the area starts on the same first point as the line');
  assert.match(
    total.area,
    / L720\.00 160\.00 L0\.00 160\.00 Z$/,
    'the area drops to the baseline at the last real x and returns along it to the first x',
  );
  assert.equal((total.area.match(/M/g) || []).length, 1, 'one run is one closed area');
  assert.equal((total.area.match(/Z/g) || []).length, 1);
  assert.notEqual(total.area, total.path, 'the fill is not the polygon the polyline happens to enclose');

  const shell = mount(history[2], history);
  try {
    const card = trendCard(panelOf(shell));
    assert.equal(card.querySelector('.trend-area--total').getAttribute('d'), total.area, 'the view paints the area path');
    assert.equal(card.querySelector('.trend-line--total').getAttribute('d'), total.path, 'the line keeps its own path');
  } finally {
    shell.destroy();
  }
});

test('data view: each contiguous run gets its own under-curve fill and none crosses the gap', () => {
  const history = [
    at(1, 0, makeFeedforward({ total_power_w: 10, filtered_power_w: 10 })),
    at(2, 10_000, makeFeedforward({ total_power_w: 12, filtered_power_w: 11 })),
    at(3, 20_000, makeFeedforward({ total_power_w: null, filtered_power_w: null })),
    at(4, 30_000, makeFeedforward({ total_power_w: 20, filtered_power_w: 18 })),
    at(5, 40_000, makeFeedforward({ total_power_w: 22, filtered_power_w: 20 })),
  ];
  const trend = feedforwardTrend(history);
  const area = trend.total.area;
  assert.equal(trend.totalPoints, 4);
  assert.equal((area.match(/M/g) || []).length, 2, 'one area per contiguous run');
  assert.equal((area.match(/Z/g) || []).length, 2, 'each area closes on its own');
  const closures = [...area.matchAll(/L([\d.]+) 160\.00 L([\d.]+) 160\.00 Z/g)].map((match) => [match[1], match[2]]);
  assert.deepEqual(closures, [
    ['180.00', '0.00'],
    ['720.00', '540.00'],
  ]);
  assert.doesNotMatch(area, /360\.00/, 'the gap tick contributes no coordinate, so no fill bridges it');
});

test('data view: the line and fill stop at the last real sample instead of growing a tail', () => {
  const history = [
    at(1, 0, makeFeedforward({ total_power_w: 30, filtered_power_w: 30 })),
    at(2, 10_000, makeFeedforward({ total_power_w: 32, filtered_power_w: 31 })),
    at(3, 20_000, makeFeedforward({ total_power_w: null, filtered_power_w: null })),
    at(4, 30_000, makeFeedforward({ total_power_w: null, filtered_power_w: null })),
    at(5, 40_000, makeFeedforward({ total_power_w: null, filtered_power_w: null })),
  ];
  const trend = feedforwardTrend(history);
  assert.equal(trend.totalPoints, 2, 'no point is fabricated for the null ticks');
  assert.match(trend.total.path, / L180\.00 [\d.]+$/, 'the line ends at the last real x');
  assert.match(trend.total.area, / L180\.00 160\.00 L0\.00 160\.00 Z$/, 'the fill ends there too');
  assert.doesNotMatch(trend.total.path, /360\.00|540\.00|720\.00/);

  const shell = mount(history[4], history);
  try {
    const card = trendCard(panelOf(shell));
    assert.match(card.querySelector('.trend-area--total').getAttribute('d'), /L180\.00 160\.00 L0\.00 160\.00 Z$/);
    assert.equal(card.querySelectorAll('.trend-area--total, .trend-line--total').length, 2);
  } finally {
    shell.destroy();
  }
});

test('data view: a held filtered value is state, not a sample, so its fill stops too', () => {
  const history = [
    at(1, 0, makeFeedforward({ total_power_w: 40, filtered_power_w: 39 })),
    at(2, 10_000, makeFeedforward({ total_power_w: 42, filtered_power_w: 40 })),
    // Source dead from here on: total is null while bypass-feed holds the
    // low-pass at 40.0 W (ruling ⑭). The card labels that 保持; the trend must
    // not turn one sample into three more.
    at(3, 20_000, makeFeedforward({ total_power_w: null, filtered_power_w: 40 })),
    at(4, 30_000, makeFeedforward({ total_power_w: null, filtered_power_w: 40 })),
    at(5, 40_000, makeFeedforward({ total_power_w: null, filtered_power_w: 40 })),
  ];
  const trend = feedforwardTrend(history);
  assert.equal(trend.totalPoints, 2);
  assert.equal(trend.filteredPoints, 2, 'a held value is not a new sample');
  assert.match(trend.filtered.path, / L180\.00 [\d.]+$/, 'the filtered line ends at the last real input');
  assert.match(trend.filtered.area, / L180\.00 160\.00 L0\.00 160\.00 Z$/);
  assert.doesNotMatch(trend.filtered.path, /360\.00|540\.00|720\.00/, 'no flat held tail');

  const held = feedforward(history[4]);
  assert.equal(held.held, true, 'the card still reports the hold as a hold');
  assert.equal(held.rows.find((row) => row.id === 'filtered_power_w').valueText, '40.0');

  // Nothing but holds in the window: no samples means no chart, and the empty
  // text must not claim the filtered slot was null.
  const onlyHeld = feedforwardTrend([
    at(1, 0, makeFeedforward({ total_power_w: null, filtered_power_w: 40 })),
    at(2, 1_000, makeFeedforward({ total_power_w: null, filtered_power_w: 40 })),
  ]);
  assert.equal(onlyHeld.hasPoints, false);
  assert.equal(onlyHeld.emptyKey, 'view.data.trend.empty');
});

test('data view: without a snapshot every card is inert and says so', () => {
  const shell = createShell({
    onOpenDrawer() {},
    onNoticeClose() {},
    onExitService() {},
    commands: null,
  });
  shell.update(buildRunModel(null, { meta: { receivedTicks: 0 } }));
  shell.setActive('data');
  try {
    const panel = panelOf(shell);
    assert.equal(rowsOf(sourceCard(panel)).status.value, '无 source 对象');
    assert.equal(feedCard(panel).querySelector('.tag').textContent, '无 feedforward');
    assert.equal(trendCard(panel).dataset.state, 'empty');
    assert.match(trendCard(panel).querySelector('.trend-empty').textContent, /尚未收到快照/);
    assert.equal(trendCard(panel).querySelector('.trend-line--total').getAttribute('d'), '');
    noRed(panel);
  } finally {
    shell.destroy();
  }
});

test('linked cursor chooses a real neighbour without bridging gaps or extending endpoints', () => {
  const line = { samples: [10, 20, null, 40].map((v, t) => ({ t, v })) };
  assert.deepEqual([-1, 0, 0.6, 1.5, 2, 2.5, 3, 4].map((time) => sampleAt(line, time)),
    [null, 10, 20, null, null, null, 40, null]);
});

test('a legacy chart pause is cleared even when the new session has the same display suffix', () => {
  const view = createDataView();
  const first = modelFor(makeTick({ sessionId: 1758000000000, link: { port: 'COM6' } }));
  const next = modelFor(makeTick({ sessionId: 1758000065536, link: { port: 'COM8' } }));
  assert.equal(first.session.idText, next.session.idText);
  view.update(first);
  const pause = view.el.querySelector('.chart-pause');
  click(pause);
  view.update(first);
  assert.equal(pause.getAttribute('aria-pressed'), 'true');
  view.update(next);
  assert.equal(pause.getAttribute('aria-pressed'), 'false');
});

test('read-only board charts plot all four heat readings without configuring control', () => {
  const view = createDataView({ boardSupport: true });
  const status = makeBoardStatus({ heat_config: null, heat_demand: null });
  status.heat.source_status = 'live';
  status.heat.channels.reverse();
  view.updateBoard(status, true, 1000);
  view.updateBoard(status, true, 1200);
  status.heat.seq++;
  const before = structuredClone(status);
  view.updateBoard(status, true, 1500);
  assert.deepEqual(status, before);
  for (const id of ['cpu-watts', 'gpu-watts', 'cpu-heat', 'gpu-heat']) {
    assert.match(view.el.querySelector('.chart-line--' + id).getAttribute('d'), /^M.*L/, id);
  }
  assert.deepEqual(heatValues(view.boardTrends), [[90, 90], [130, 130], [57, 57], [61, 61]]);
});

function heatValues(trends) {
  return BOARD_SERIES.slice(3, 5).flatMap((series) =>
    trends.chart(series, 30, 5000).series.map((line) => line.samples.map(({ v }) => v)));
}

test('heat charts respect partial bindings and never substitute another GPU for a missing or replaced one', () => {
  const trends = createBoardTrends();
  const status = makeBoardStatus();
  const [, , power, temperature] = status.heat.channels;
  const other = [power, temperature].map((channel) => ({
    ...channel, id: channel.id.replace('gpu-nvidia/0', 'gpu-nvidia/1'), physical_device_id: 'other', value: 99,
  }));
  status.heat.channels.unshift(...other);
  trends.record(status, 1000);
  assert.deepEqual(heatValues(trends), [[90], [], [57], []]);

  status.heat_config = { channels: [[null, null], [power.id, null]], gpu_physical_device_id: power.physical_device_id };
  trends.record(status, 1500);
  assert.deepEqual(heatValues(trends), [[90], [130], [57], [61]]);
  status.heat.channels = other;
  status.heat.seq++;
  trends.record(status, 2000);
  power.physical_device_id = temperature.physical_device_id = 'replacement';
  status.heat.channels.push(power, temperature);
  status.heat.seq++;
  trends.record(status, 2500);
  assert.deepEqual(heatValues(trends), [[90, null], [130, null], [57, null], [61, null]]);
});

test('heat charts start a new curve when a device changes even if the channel and sequence are reused', () => {
  const trends = createBoardTrends();
  const status = makeBoardStatus();
  const [, , power, temperature] = status.heat.channels;
  trends.record(status, 1000);
  status.heat.seq++;
  trends.record(status, 1500);
  power.physical_device_id = 'new';
  power.value = 170;
  temperature.physical_device_id = 'new';
  temperature.value = 69;
  trends.record(status, 2000);
  assert.deepEqual(heatValues(trends), [[90, 90], [170], [57, 57], [69]]);
});

test('heat charts preserve zero and gaps across stale samples, sidecar loss and recovery', () => {
  const trends = createBoardTrends();
  const status = makeBoardStatus();
  const [power, temperature] = status.heat.channels;
  power.value = 0;
  temperature.validity = 'invalid';
  status.heat.age_ms = 2500;
  trends.record(status, 3000);
  assert.deepEqual(heatValues(trends), [[0], [130], [], [61]]);
  status.heat.age_ms++;
  status.heat.seq++;
  trends.record(status, 3500);
  trends.record({ ...status, heat: null }, 4000);
  status.heat.age_ms = 100;
  temperature.validity = 'measured';
  status.heat.seq++;
  trends.record(status, 4500);
  assert.deepEqual(heatValues(trends), [[0, null, 0], [130, null, 130], [57], [61, null, 61]]);
  assert.equal(trends.chart(BOARD_SERIES[3], 30, 5000).hasLine, false);
});

test('two isolated flow readings have statistics without a line across the gap', () => {
  const view = createDataView({ boardSupport: true });
  const status = makeBoardStatus();
  const chart = view.el.querySelectorAll('.card--chart-flow')[1];
  for (const [i, value] of [1300, null, 1700].entries()) {
    Object.assign(status.telemetry.flow, { value: value ?? 1300, seq: 10 + i,
      quality: value === null ? 5 : 1, age_ms: value === null ? 2600 : 20 });
    status.telemetry.uptime_ms += 3000;
    view.updateBoard(status, true, 5000 + i * 3000);
  }
  const stats = chart.querySelector('.chart-stats');
  assert.equal(chart.dataset.state, 'sparse');
  assert.equal(stats.parentNode.hidden, false);
  stats.open = true;
  stats.dispatchEvent({ type: 'toggle' });
  assert.match(stats.textContent, /1\.3 \/ 1\.5 \/ 1\.7/);
  assert.equal(chart.querySelector('.chart-plot').hidden, true);
});

test('pausing board charts keeps collecting, toggles retain gaps and a new session clears the paused image', () => {
  const view = createDataView({ boardSupport: true });
  const status = makeBoardStatus();
  const pause = view.el.querySelector('.chart-pause');
  const chart = view.el.querySelector('.card--chart-heat-flow');
  const path = chart.querySelector('.chart-line--flow-base');
  view.updateBoard(status, true, 1000);
  assert.equal(chart.dataset.state, 'sparse');
  assert.doesNotMatch(chart.textContent, /\{n\}|已校准/);
  click(pause);
  assert.equal(view.el.querySelector('#data-window').disabled, true);
  status.telemetry.uptime_ms += 500;
  view.updateBoard(status, true, 1500);
  assert.equal(chart.dataset.state, 'sparse');
  click(pause);
  view.updateBoard(status, true, 1550);
  assert.equal(chart.dataset.state, 'line');
  assert.match(path.getAttribute('d'), /^M.*L/);
  const toggle = chart.querySelector('.trend-key');
  click(toggle);
  assert.equal(path.hidden, true);
  view.updateBoard(status, true, 1600);
  assert.equal(path.hidden, true);
  click(toggle);
  assert.equal(path.hidden, false);
  click(pause);
  status.protocol_session = 'new';
  view.updateBoard(status, true, 1750);
  assert.equal(pause.getAttribute('aria-pressed'), 'false');
  assert.equal(path.getAttribute('d'), '');
});

test('data view: semantic tables and display-only chart controls', () => {
  const shell = mount(makeTick());
  try {
    const panel = panelOf(shell);
    for (const selector of [
      '.card--data-source',
      '.card--data-feed',
      '.card--chart-temperature',
      '.card--chart-flow',
      '.card--chart-current',
      '.card--data-trend',
    ]) {
      const card = cardOf(panel, selector);
      assert.ok(card, `${selector} is mounted`);
      assert.ok(card.querySelector('h2.card-title'), 'each card has a heading');
    }
    for (const selector of ['.card--data-source', '.card--data-feed']) {
      const table = cardOf(panel, selector).querySelector('table.data-table');
      assert.ok(table, 'the card is a native table');
      assert.equal(table.querySelectorAll('th[scope="row"]').length, 7);
      assert.equal(table.querySelectorAll('th[scope="col"]').length, 2);
      assert.ok(table.querySelector('caption.sr-only'), 'the table has an accessible caption');
    }
    const windowSelect = panel.querySelector('#data-window');
    assert.ok(windowSelect, 'the record window is selectable');
    assert.equal(windowSelect.tagName, 'SELECT');
    assert.deepEqual(
      windowSelect.querySelectorAll('option').map((option) => option.value),
      ['30', '60', '120', '300'],
    );
    const label = panel.querySelector('label[for="data-window"]');
    assert.ok(label, 'the control has a real label');
    assert.match(label.textContent, /记录窗口/);
    const controls = panel.querySelectorAll('button, input, textarea')
      .filter(node => !node.classList.contains('explanation-help'));
    assert.equal(controls.length, 9, 'pause and eight series toggles only');
    assert.equal(panel.querySelectorAll('button.chart-pause').length, 1);
    assert.equal(panel.querySelectorAll('button.trend-key').length, 8);
    for (const control of controls) {
      assert.equal(control.getAttribute('type'), 'button');
      assert.equal(control.getAttribute('aria-pressed'), control.classList.contains('trend-key') ? 'true' : 'false');
    }
    assert.equal(panel.querySelectorAll('select').length, 1);
    for (const selector of ['.card--data-trend', '.card--chart-temperature', '.card--chart-flow', '.card--chart-current']) {
      const svg = cardOf(panel, selector).querySelector('.data-trend');
      assert.equal(svg.getAttribute('aria-hidden'), 'true');
      assert.ok(cardOf(panel, selector).querySelector('.sr-only'), 'the chart has a text summary');
    }
  } finally {
    shell.destroy();
  }
});

test('data view: every projection key resolves in both catalogues and no switch is exposed', () => {
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.ok(zh && en);
  assert.deepEqual(Object.keys(zh), Object.keys(en), 'zh-CN and en-US keep 100% key parity');
  assert.equal(getLocale(), 'zh-CN', 'M3 still boots in zh-CN');
  assert.deepEqual([...LOCALES], ['zh-CN', 'en-US']);

  for (const key of [
    'view.data.subtitle',
    'view.data.source.statusMissing',
    'view.data.source.body.transport',
    'view.data.feedforward.badgeOn',
    'view.data.feedforward.notePartial',
    'view.data.trend.empty',
    'view.data.trend.sparse',
    'view.data.window.label',
    'view.data.window.option',
    'view.data.window.aria',
    'view.data.window.hint',
    'view.data.chart.axis',
    'view.data.chart.count',
    'view.data.chart.points',
    'view.data.chart.none',
    'view.data.chart.empty',
    'view.data.chart.sparse',
    'view.data.chart.foot',
    'view.data.chart.decimated',
  ]) {
    assert.ok(hasKey(key, 'zh-CN'), `zh-CN missing ${key}`);
    assert.ok(hasKey(key, 'en-US'), `en-US missing ${key}`);
  }

  for (const def of CHART_DEFS) {
    for (const key of [def.titleKey, def.subKey, def.ariaKey, def.unitKey]) {
      assert.ok(hasKey(key, 'zh-CN'), `zh-CN missing ${key}`);
      assert.ok(hasKey(key, 'en-US'), `en-US missing ${key}`);
    }
    for (const series of def.series) {
      assert.ok(hasKey(series.labelKey, 'zh-CN'), `zh-CN missing ${series.labelKey}`);
      assert.ok(hasKey(series.labelKey, 'en-US'), `en-US missing ${series.labelKey}`);
    }
  }

  const statuses = [
    'live',
    'transport',
    'hardware_absent',
    'ring0_channel_missing',
    'driver_missing',
    'not_permitted',
    'never_tried',
  ];
  for (const status of statuses) {
    const snapshot = makeTick({ source: makeSource({ status, power_w: status === 'live' ? 42 : null }) });
    const model = buildRunModel(snapshot, { history: [snapshot] });
    assert.ok(hasKey(model.data.source.statusKey, 'en-US'), `missing en-US ${model.data.source.statusKey}`);
    assert.ok(hasKey(model.feedforward.badgeKey, 'en-US'), `missing en-US ${model.feedforward.badgeKey}`);
    assert.ok(hasKey(model.feedforward.noteKey, 'en-US'), `missing en-US ${model.feedforward.noteKey}`);
  }

  const feed = feedforward(makeTick());
  for (const row of feed.rows) {
    assert.ok(hasKey(row.labelKey, 'en-US'), `missing en-US label ${row.labelKey}`);
    if (row.unitKey) assert.ok(hasKey(row.unitKey, 'en-US'), `missing en-US unit ${row.unitKey}`);
  }
  assert.equal(zh['view.data.feedforward.badgeOff'], '未合成');
  assert.equal(en['view.data.feedforward.badgeOff'], 'Not composed');
  assert.notEqual(zh['view.data.trend.empty'], en['view.data.trend.empty']);
  assert.equal(t('sidecar.status.never_tried_connected'), '已连接 · 暂无读数');
});
