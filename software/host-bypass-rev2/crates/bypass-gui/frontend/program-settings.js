import { LEGACY_PREFS_STORAGE_KEY, PREFS_STORAGE_KEY } from './prefs.js';
import { PRESET_STORAGE_KEY } from './presets.js';

const sections = new Map([[PREFS_STORAGE_KEY, 'display'], [PRESET_STORAGE_KEY, 'presets']]);

/** Storage facade for the existing preference and preset stores. The local copy also seeds the theme before CSS loads. */
export async function loadProgramSettings(commands, onError) {
  const stored = new Map();
  let local;
  try { local = globalThis.localStorage; } catch { /* WebView storage may be blocked. */ }
  const response = await commands.invoke('ui_settings', {});
  if (!response.ok) onError(response.error);
  let writes = Promise.resolve();

  function localValue(key) {
    try { return local?.getItem(key) ?? null; } catch { return null; }
  }

  function cache(key, text) {
    stored.set(key, text);
    try { local?.setItem(key, text); } catch { /* Program settings are authoritative. */ }
  }

  function setItem(key, text) {
    const section = sections.get(key);
    if (!section || stored.get(key) === text) return;
    const value = JSON.parse(text);
    cache(key, text);
    writes = writes.then(async () => {
      const saved = await commands.invoke('ui_settings', { change: { key: section, value } });
      if (!saved.ok) onError(saved.error);
    }).catch(error => onError(String(error)));
  }

  for (const [key, section] of sections) {
    const saved = response.ok ? response.value?.[section] : null;
    if (saved) {
      cache(key, JSON.stringify(saved));
    } else if (response.ok) {
      const previous = localValue(key);
      try {
        const value = previous && JSON.parse(previous);
        if (value && typeof value === 'object' && !Array.isArray(value)) setItem(key, previous);
      } catch { /* An invalid WebView value is handled by its store. */ }
    }
  }

  return {
    getItem: (key) => stored.get(key) ?? (key === LEGACY_PREFS_STORAGE_KEY || sections.has(key) ? localValue(key) : null),
    setItem,
    flush: () => writes,
  };
}
