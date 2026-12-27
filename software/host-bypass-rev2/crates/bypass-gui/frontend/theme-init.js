/* Runs before CSS/first paint, under the production script-src 'self' CSP.
 * Keep the storage key/options in sync with prefs.js (covered by theme tests).
 * No migration/write, IPC or device access belongs in this bootstrap.
 */
(() => {
  let theme = 'studio-light';
  try {
    const value = JSON.parse(localStorage.getItem('bypass.ui.display-prefs.v2'));
    if (value && value.version === 2 && ['studio-light', 'studio-dark', 'dark'].includes(value.theme)) {
      theme = value.theme;
    }
  } catch { /* The default also works when storage is disabled. */ }
  document.documentElement.dataset.theme = theme;
  document.documentElement.dataset.design = theme === 'dark' ? 'classic' : 'studio';
})();
