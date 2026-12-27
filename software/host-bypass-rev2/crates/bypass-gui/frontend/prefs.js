/**
 * Display-only preferences (P1-A, extended by P1-B).
 *
 * These are UI affordances, not lifecycle state: `armed`, `released` and
 * `feedforward.active` are never written here (D5). The display toggles
 * and the data page's record-window length live in the WebView's own
 * localStorage under one versioned key instead of a new Rust config file.
 *
 * Schema v2 adds `recordWindowSeconds` (30/60/120/300). A v1 value is migrated
 * on read: the three booleans are carried over, the window takes its default of
 * 60 s, and the result is written back under the v2 key. A corrupt or
 * future-version v2 value falls back to defaults and never resurrects v1.
 * `showHoverHelp` is an optional v2 boolean added for the compact prose view;
 * existing v1/v2 payloads without it receive the default `true`.
 * `theme` is an additive v2 enum; older payloads adopt studio-light. Theme
 * selection never persists connection, authority or automatic-mode state.
 *
 * Storage is best-effort: a missing, disabled, quota-full or corrupt store
 * always degrades to DEFAULT_DISPLAY_PREFS and never throws into the UI.
 */

import { DEFAULT_RPM_SMOOTHING_SECONDS } from './rpm-display.js';

export const PREFS_STORAGE_KEY = 'bypass.ui.display-prefs.v2';
export const LEGACY_PREFS_STORAGE_KEY = 'bypass.ui.display-prefs.v1';
export const PREFS_VERSION = 2;
export const LEGACY_PREFS_VERSION = 1;

/** Record windows offered by the data page, in seconds. */
export const RECORD_WINDOW_OPTIONS = Object.freeze([30, 60, 120, 300]);
export const DEFAULT_RECORD_WINDOW_SECONDS = 60;
export const THEME_OPTIONS = Object.freeze(['studio-light', 'studio-dark', 'dark']);
export const DEFAULT_THEME = 'studio-light';

export const DEFAULT_DISPLAY_PREFS = Object.freeze({
  // Display only. `dark` retains the classic console; studio variants share
  // a new layout. Missing/unknown values adopt the new light theme.
  theme: DEFAULT_THEME,
  // Top-bar and Run view freshness details: ages, frame and sequence numbers
  // can be hidden while the status and readings stay visible.
  showFreshnessNumber: true,
  // Top-bar lease chip: keep "续租正常" / "续租未启动" but drop age/expected.
  showLeaseNumber: true,
  // All explanatory prose, including safety notes and confirmation bodies.
  // Actual confirmations, errors and live status retain their own state.
  showExplanatoryText: true,
  // Additive v2 preference; existing persisted values default to hover help on.
  showHoverHelp: true,
  // Data page record window applied to every chart on that page.
  recordWindowSeconds: DEFAULT_RECORD_WINDOW_SECONDS,
  rpmSmoothingSeconds: DEFAULT_RPM_SMOOTHING_SECONDS,
  // Manual board target edits can be merged and sent after a short idle pause.
  immediateApply: false,
});

const PREF_KEYS = Object.freeze(Object.keys(DEFAULT_DISPLAY_PREFS));

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isStorage(value) {
  return (
    value !== null &&
    typeof value === 'object' &&
    typeof value.getItem === 'function' &&
    typeof value.setItem === 'function'
  );
}

function resolveStorage(storage) {
  if (storage !== undefined) return isStorage(storage) ? storage : null;
  try {
    const candidate = globalThis.localStorage;
    return isStorage(candidate) ? candidate : null;
  } catch {
    // Access itself can throw when storage is blocked by policy.
    return null;
  }
}

function defaults() {
  return { ...DEFAULT_DISPLAY_PREFS };
}

/**
 * Coerce an object to the known keys. Anything else (wrong type, extra key,
 * older/unknown version when `requireVersion` is set) is ignored so one bad
 * field cannot poison the others; the record window must be one of the
 * offered options and otherwise takes the 60 s default.
 */
export function sanitizeDisplayPrefs(value, { requireVersion = false, version = PREFS_VERSION } = {}) {
  if (!isPlainObject(value)) return defaults();
  if (requireVersion && value.version !== version) return defaults();
  const next = defaults();
  for (const key of PREF_KEYS) {
    if (key === 'theme') {
      if (THEME_OPTIONS.includes(value[key])) next[key] = value[key];
    } else if (key === 'recordWindowSeconds') {
      if (RECORD_WINDOW_OPTIONS.includes(value[key])) next[key] = value[key];
    } else if (key === 'rpmSmoothingSeconds') {
      if (Number.isFinite(value[key]) && value[key] >= 0) {
        next[key] = value[key];
      }
    } else if (typeof value[key] === 'boolean') {
      next[key] = value[key];
    }
  }
  return next;
}

function readRaw(target, key) {
  let raw;
  try {
    raw = target.getItem(key);
  } catch {
    return { present: false, invalid: false, value: null };
  }
  if (typeof raw !== 'string' || raw.trim() === '') return { present: false, invalid: false, value: null };
  try {
    return { present: true, invalid: false, value: JSON.parse(raw) };
  } catch {
    return { present: true, invalid: true, value: null };
  }
}

export function readDisplayPrefs(storage) {
  const target = resolveStorage(storage);
  if (!target || !isStorage(target)) return defaults();

  const current = readRaw(target, PREFS_STORAGE_KEY);
  if (current.present) {
    // A corrupt or future-version v2 value is not guessed, and it must not
    // resurrect stale v1 values either: the operator sees the defaults.
    if (current.invalid) return defaults();
    return sanitizeDisplayPrefs(current.value, { requireVersion: true });
  }

  // v2 is absent: migrate a well-formed v1 value. The three booleans survive;
  // the new window key did not exist in v1 and takes its default.
  const legacy = readRaw(target, LEGACY_PREFS_STORAGE_KEY);
  if (legacy.present && !legacy.invalid) {
    const migrated = sanitizeDisplayPrefs(legacy.value, {
      requireVersion: true,
      version: LEGACY_PREFS_VERSION,
    });
    // v1 had no theme field; ignore an unrelated extra key there. This also
    // keeps the pre-CSS bootstrap and the migration's initial theme aligned.
    migrated.theme = DEFAULT_THEME;
    writeDisplayPrefs(target, migrated);
    return migrated;
  }
  return defaults();
}

export function writeDisplayPrefs(storage, prefs) {
  const target = resolveStorage(storage);
  if (!target || !isStorage(target)) return false;
  const payload = { version: PREFS_VERSION, ...sanitizeDisplayPrefs(prefs) };
  try {
    target.setItem(PREFS_STORAGE_KEY, JSON.stringify(payload));
    return true;
  } catch {
    return false;
  }
}

/**
 * Small observable store used by the shell. `update` merges a patch, persists
 * the sanitized result and notifies subscribers only when a value changed.
 */
export function createDisplayPrefs(options = {}) {
  const storage = resolveStorage(options.storage);
  let current = readDisplayPrefs(storage);
  const listeners = new Set();

  function get() {
    return { ...current };
  }

  function same(a, b) {
    return PREF_KEYS.every((key) => a[key] === b[key]);
  }

  function notify() {
    for (const listener of [...listeners]) {
      try {
        listener(get());
      } catch {
        // A broken settings row must not stop the others from updating.
      }
    }
  }

  function update(patch) {
    if (!isPlainObject(patch)) return get();
    const next = sanitizeDisplayPrefs({ ...current, ...patch });
    if (same(current, next)) return get();
    current = next;
    writeDisplayPrefs(storage, current);
    notify();
    return get();
  }

  function reset() {
    const next = defaults();
    if (same(current, next)) return get();
    current = next;
    writeDisplayPrefs(storage, current);
    notify();
    return get();
  }

  function subscribe(listener) {
    if (typeof listener !== 'function') return () => {};
    listeners.add(listener);
    return () => listeners.delete(listener);
  }

  return {
    get,
    update,
    reset,
    subscribe,
    isDefault: () => same(current, DEFAULT_DISPLAY_PREFS),
  };
}
