import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createRpmDisplay } from '../../../crates/bypass-gui/frontend/rpm-display.js';

test('RPM display smooths three channels by the sample clock and ignores duplicate frames', () => {
  const filter = createRpmDisplay();
  const observe = (sample, sampledAtMs, readings, seconds) =>
    filter.update({ sessionId: 'first', sample, sampledAtMs, readings }, seconds);
  assert.deepEqual(observe(1, 0, [900, 1050, 2100]), [900, 1050, 2100]);
  assert.deepEqual(observe(2, 1000, [1050, 900, 2000]), [995, 955, 2037]);
  assert.deepEqual(observe(2, 1300, [1050, 900, 2000]), [995, 955, 2037]);
  assert.deepEqual(observe(3, 1500, [1050, 900, 2000]), [1017, 933, 2022]);
  assert.deepEqual(observe(3, 1500, [1050, 900, 2000], 0), [1050, 900, 2000]);
});

test('zero and unavailable RPM bypass smoothing, and new connections start from their own reading', () => {
  const filter = createRpmDisplay();
  const observe = (sessionId, sample, sampledAtMs, readings) =>
    filter.update({ sessionId, sample, sampledAtMs, readings });
  assert.deepEqual(observe('first', 1, 1000, [900, 1050, 2100]), [900, 1050, 2100]);
  assert.deepEqual(observe('first', 2, 1200, [0, null, 2300]), [0, null, 2136]);
  assert.deepEqual(observe('first', 3, 1400, [0, 1350, 2300]), [0, 1350, 2166]);
  assert.deepEqual(observe(null, null, null, []), [null, null, null]);
  assert.deepEqual(observe('second', 1, 50, [1050, 1500, 2000]), [1050, 1500, 2000]);
  assert.deepEqual(observe('third', 1, 150, [900, 600, 1500]), [900, 600, 1500]);
});
