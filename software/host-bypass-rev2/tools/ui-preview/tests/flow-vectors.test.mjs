// 05 §3.3.2 / §6.1 V18 host vectors for flow. These fill only the gaps 03 §4.2
// names: the 0.00…20.00 L/min boundaries, the post-pulse upper-bound tail, and
// the static disclosure that the frame has no flow quality bit. The existing
// calibration tests already pin 1.42 / 1.39 / 0.71 and tile==chart.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { makeTick } from '../fixture.js';
import {
  DEFAULT_SENSORS,
  calibrateFlow,
  flowDisplayLpm,
} from '../../../crates/bypass-gui/frontend/calibration.js';
import { catalogueFor, hasKey } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createApp } from '../../../crates/bypass-gui/frontend/main.js';
import { telemetryTrend } from '../../../crates/bypass-gui/frontend/selectors/metrics.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createStore } from '../../../crates/bypass-gui/frontend/store.js';
import { flush, installDom } from './dom-stub.mjs';

// [raw L/min, expected text at K=450, expected text at K=900]. 0.05 and 0.25
// are also the half-way rounding boundaries of `raw × 450 / 900`.
const BOUNDARIES = [
  [0, '0.00', '0.00'],
  [0.05, '0.05', '0.03'],
  [0.1, '0.10', '0.05'],
  [0.2, '0.20', '0.10'],
  [0.25, '0.25', '0.13'],
  [0.5, '0.50', '0.25'],
  [1, '1.00', '0.50'],
  [2, '2.00', '1.00'],
  [5, '5.00', '2.50'],
  [10, '10.00', '5.00'],
  [20, '20.00', '10.00'],
];

function tickWithFlow(raw, seq = 1, producedAt = seq * 1_000) {
  return makeTick({
    seq,
    producedAt,
    telemetry: { flow_lpm: raw, adc_ok: true, aht_ok: true, ina_ok: true },
  });
}

function flowReadout(tick, history, sensors = null) {
  const calibration = sensors ? { sensors } : null;
  return buildRunModel(tick, { history, calibration })
    .readouts.find((readout) => readout.id === 'flow');
}

test('flow boundaries 0.00…20.00 stay raw and display as raw × 450 / K', () => {
  const half = { ...DEFAULT_SENSORS, flow_k_ppl: 900 };
  for (const [raw, at450, at900] of BOUNDARIES) {
    const tick = tickWithFlow(raw);
    const factory = flowReadout(tick, [tick]);
    assert.equal(factory.raw, raw, `K=450 keeps raw ${raw}`);
    assert.equal(factory.valueText, at450, `K=450 displays ${raw}`);
    assert.equal(factory.calibration, null, `K=450 has no calibrated badge data`);

    const calibrated = flowReadout(tick, [tick], half);
    assert.equal(calibrated.raw, raw, `K=900 keeps raw ${raw}`);
    assert.equal(calibrated.valueText, at900, `K=900 displays ${raw}`);
    assert.equal(flowDisplayLpm(raw, 900), Number(at900));
  }
  // The scale itself is exact before the 0.01 rounding step.
  assert.ok(Math.abs(calibrateFlow(0.05, 900) - 0.025) < 1e-12);
});

test('a stop-flow upper-bound tail is shown exactly as received, never smoothed', () => {
  // 05 §3.3.2: 5.00 L/min, 400 ms hold, min(prev, floor(6e9/(450·D))) at
  // 400.2 ms / 1 s / 2 s / 3.999 s, then 0 at 4 s. The helper is the spec
  // fixture, not production code: the host only prints the word it receives.
  const upperBoundX100 = (dUs, prevX100) => {
    if (dUs <= 400_000) return prevX100;
    if (dUs >= 4_000_000) return 0;
    return Math.min(prevX100, Math.floor(6e9 / (450 * dUs)));
  };
  const tail = [0, 400_000, 400_200, 1_000_000, 2_000_000, 3_999_000, 4_000_000].map(
    (dUs) => upperBoundX100(dUs, 500) / 100,
  );
  assert.deepEqual(tail, [5.0, 5.0, 0.33, 0.13, 0.06, 0.03, 0.0]);
  const history = tail.map((raw, index) => tickWithFlow(raw, index + 1));
  let previous = Infinity;
  for (const tick of history) {
    const readout = flowReadout(tick, history);
    assert.equal(
      readout.valueText,
      tick.telemetry.flow_lpm.toFixed(2),
      'the host prints the wire value and invents no hold/smoothing',
    );
    assert.ok(readout.display <= previous, 'an upper bound may only fall');
    previous = readout.display;
  }
  const trend = telemetryTrend(history, 'flow', { windowMs: 60_000 });
  assert.equal(trend.calibrated, false);
  assert.equal(trend.series[0].latest, 0);
  assert.equal(trend.series[0].points, tail.length, 'no point is merged or invented');
});

test('the upper-bound disclosure exists in both catalogues and names raw evidence', () => {
  const keys = ['readout.flow.boundNote', 'view.data.chart.flowBoundTitle'];
  for (const key of keys) {
    assert.ok(hasKey(key, 'zh-CN'), `zh-CN missing ${key}`);
    assert.ok(hasKey(key, 'en-US'), `en-US missing ${key}`);
  }
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.match(zh['readout.flow.boundNote'], /上界/);
  assert.match(zh['readout.flow.boundNote'], /4 s/);
  assert.match(zh['readout.flow.boundNote'], /延长/);
  assert.match(zh['readout.flow.boundNote'], /10 s/);
  assert.match(zh['readout.flow.boundNote'], /1 s 平均/);
  assert.match(zh['readout.flow.boundNote'], /0\.19/);
  assert.doesNotMatch(zh['readout.flow.boundNote'], /0\.15/);
  assert.match(zh['readout.flow.boundNote'], /原始/);
  assert.match(en['readout.flow.boundNote'], /upper bound/i);
  assert.match(en['readout.flow.boundNote'], /4 s/);
  assert.match(en['readout.flow.boundNote'], /extended/i);
  assert.match(en['readout.flow.boundNote'], /at most 10 s/i);
  assert.match(en['readout.flow.boundNote'], /~1 s average/i);
  assert.match(en['readout.flow.boundNote'], /0\.19/);
  assert.doesNotMatch(en['readout.flow.boundNote'], /0\.15/);
  assert.match(en['readout.flow.boundNote'], /raw/i);
  assert.match(zh['view.data.chart.flowBoundTitle'], /10 s/);
  assert.match(zh['view.data.chart.flowBoundTitle'], /0\.19/);
  assert.match(en['view.data.chart.flowBoundTitle'], /at most 10 s/i);
  assert.match(en['view.data.chart.flowBoundTitle'], /0\.19/);
});

test('the run card footnote and the data flow chart tooltip carry the wording', async () => {
  const env = installDom();
  try {
    const root = env.doc.createElement('div');
    root.id = 'app';
    env.doc.register(root);
    const store = createStore({ capacity: 64 });
    const app = createApp({
      store,
      environment: { tauri: true, preview: false },
      commands: null,
      doc: env.doc,
      win: env.win,
    });
    app.start();
    store.ingest(tickWithFlow(0.05));
    env.clock.advance(20);
    app.navigate('run');
    env.clock.advance(20);
    await flush();

    const note = app.shell.el.querySelector('.view--run .flow-bound-note');
    assert.ok(note, 'the run readouts card has the flow footnote');
    assert.match(note.textContent, /上界/);
    assert.match(note.textContent, /4 s/);

    app.navigate('data');
    env.clock.advance(20);
    await flush();
    const chart = app.shell.el.querySelector('.card--chart-flow');
    assert.ok(chart, 'the data page mounts the flow chart');
    assert.match(chart.getAttribute('title'), /上界/, 'the flow chart tooltip states the bound');
    app.destroy();
  } finally {
    env.restore();
  }
});
