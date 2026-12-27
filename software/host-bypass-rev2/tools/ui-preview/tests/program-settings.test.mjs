import assert from 'node:assert/strict';
import { test } from 'node:test';

import { createDisplayPrefs, PREFS_STORAGE_KEY, PREFS_VERSION } from '../../../crates/bypass-gui/frontend/prefs.js';
import { PRESET_STORAGE_KEY } from '../../../crates/bypass-gui/frontend/presets.js';
import { loadProgramSettings } from '../../../crates/bypass-gui/frontend/program-settings.js';

test('program settings take precedence and migrate only missing UI sections', async (ctx) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  const cached = new Map([
    [PREFS_STORAGE_KEY, JSON.stringify({ version: PREFS_VERSION, theme: 'dark' })],
    [PRESET_STORAGE_KEY, JSON.stringify({ version: 1, slots: [null, null, null, null] })],
  ]);
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
    getItem: (key) => cached.get(key),
    setItem: (key, value) => cached.set(key, value),
  } });
  ctx.after(() => {
    if (descriptor) Object.defineProperty(globalThis, 'localStorage', descriptor);
    else delete globalThis.localStorage;
  });
  const writes = [];
  const commands = {
    async invoke(name, { change } = {}) {
      assert.equal(name, 'ui_settings');
      if (change) {
        writes.push(change);
        return { ok: true, value: null };
      }
      return { ok: true, value: { display: { version: PREFS_VERSION, theme: 'studio-light' }, presets: null } };
    },
  };
  const storage = await loadProgramSettings(commands, assert.fail);
  const prefs = createDisplayPrefs({ storage });
  assert.equal(prefs.get().theme, 'studio-light');
  prefs.update({ showFreshnessNumber: false });
  await storage.flush();
  assert.deepEqual(writes.map(({ key }) => key), ['presets', 'display']);
  assert.equal(writes[1].value.showFreshnessNumber, false);
});
