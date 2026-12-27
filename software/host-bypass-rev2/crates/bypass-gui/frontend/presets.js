/** Four local host-auto parameter presets. No sensors or lifecycle state. */
import { AUTO_PARAM_DEFS, validateParams } from './calibration.js';

export const PRESET_STORAGE_KEY = 'bypass.ui.auto-presets.v1';
export const PRESET_VERSION = 1;
export const PRESET_COUNT = 4;
export const PRESET_NAME_LIMIT = 24;
const ids = AUTO_PARAM_DEFS.map(def => def.id);
const copy = slot => slot ? { name: slot.name, params: { ...slot.params } } : null;

export function sameAutoParams(a, b) {
  return Boolean(a && b && ids.every(id => a[id] === b[id]));
}

function validSlot(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  if (typeof value.name !== 'string') return null;
  const name = [...value.name.trim()].slice(0, PRESET_NAME_LIMIT).join('');
  const checked = validateParams(value.params);
  if (!name || Object.keys(checked.errors).length) return null;
  return { name, params: checked.values };
}

export function createAutoPresets({ storage = undefined } = {}) {
  let target = storage;
  if (target === undefined) {
    try { target = globalThis.localStorage; } catch { target = null; }
  }
  let slots = Array(PRESET_COUNT).fill(null);
  const listeners = new Set();
  try {
    const value = JSON.parse(target?.getItem(PRESET_STORAGE_KEY) ?? 'null');
    if (value?.version === PRESET_VERSION && Array.isArray(value.slots)) {
      slots = slots.map((_, index) => validSlot(value.slots[index]));
    }
  } catch { /* Corrupt or unavailable storage starts with empty slots. */ }

  function get() { return slots.map(copy); }
  function save(index, name, params) {
    if (!Number.isInteger(index) || index < 0 || index >= PRESET_COUNT) return { ok: false, error: 'slot' };
    const slot = validSlot({ name, params });
    if (!slot) return { ok: false, error: 'invalid' };
    const next = get();
    next[index] = slot;
    try {
      if (!target || typeof target.setItem !== 'function') throw Error('unavailable');
      target.setItem(PRESET_STORAGE_KEY, JSON.stringify({ version: PRESET_VERSION, slots: next }));
    } catch { return { ok: false, error: 'storage' }; }
    slots = next;
    for (const listener of [...listeners]) {
      try { listener(get()); } catch { /* Other views must still receive updates. */ }
    }
    return { ok: true, value: copy(slot) };
  }
  return {
    get, save,
    match: (params, preferred = -1) => slots[preferred] && sameAutoParams(slots[preferred].params, params)
      ? preferred : slots.findIndex(slot => slot && sameAutoParams(slot.params, params)),
    subscribe(listener) { listeners.add(listener); return () => listeners.delete(listener); },
  };
}
