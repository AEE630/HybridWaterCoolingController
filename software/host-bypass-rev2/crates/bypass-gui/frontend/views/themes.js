/** Display-only theme application. It never remounts a view or touches drafts. */
import { DEFAULT_THEME, THEME_OPTIONS } from '../prefs.js';

export function applyTheme(value, doc = document) {
  const theme = THEME_OPTIONS.includes(value) ? value : DEFAULT_THEME;
  const root = doc.documentElement || doc.body;
  root.dataset.theme = theme;
  root.dataset.design = theme === 'dark' ? 'classic' : 'studio';
  return theme;
}
