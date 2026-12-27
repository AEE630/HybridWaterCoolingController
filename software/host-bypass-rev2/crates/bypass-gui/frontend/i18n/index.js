/**
 * i18n code layer (D9). M3 ships a zh-CN catalogue plus an en-US catalogue with
 * key parity; no language switch is exposed in M3, so the app boots in zh-CN.
 * Missing keys fall back to the key itself so a typo is visible without throwing.
 */
import enUS from './en-US.js';
import zhCN from './zh-CN.js';

const CATALOGUES = Object.freeze({
  'zh-CN': zhCN,
  'en-US': enUS,
});

let active = 'zh-CN';

export const DEFAULT_LOCALE = 'zh-CN';
export const LOCALES = Object.freeze(Object.keys(CATALOGUES));

export function setLocale(tag) {
  if (Object.prototype.hasOwnProperty.call(CATALOGUES, tag)) {
    active = tag;
  }
  return active;
}

export function getLocale() {
  return active;
}

export function hasKey(key, tag = active) {
  const catalogue = CATALOGUES[tag];
  return Boolean(catalogue && Object.prototype.hasOwnProperty.call(catalogue, key));
}

export function t(key, params = undefined) {
  const catalogue = CATALOGUES[active];
  let text = Object.prototype.hasOwnProperty.call(catalogue, key) ? catalogue[key] : key;
  if (params && typeof text === 'string') {
    text = text.replace(/\{(\w+)\}/g, (match, name) =>
      Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
    );
  }
  return text;
}

export function catalogueFor(tag) {
  return CATALOGUES[tag] || null;
}
