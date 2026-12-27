/**
 * The only bridge to Tauri. One telemetry event (`bypass://tick`), the UI-only
 * tray Exit request, and the frozen command
 * names. Every invoke settles as `{ ok: true, value }` or `{ ok: false, error }`
 * so the views can show the backend's refusal verbatim without a second error
 * vocabulary. A plain browser has no `window.__TAURI__`, so `available` is false
 * and the shell renders 「未连接」 without drawing any synthetic data.
 */
export const TICK_EVENT = 'bypass://tick';
export const EXIT_REQUESTED_EVENT = 'bypass://exit-requested';

export function createTauriBridge(win = window) {
  const tauri = win && win.__TAURI__ ? win.__TAURI__ : null;
  const core = tauri && tauri.core ? tauri.core : null;
  const events = tauri && tauri.event ? tauri.event : null;
  const available = Boolean(core && typeof core.invoke === 'function' && events && typeof events.listen === 'function');
  const windowApi = Boolean(
    tauri && tauri.window && typeof tauri.window.getCurrentWindow === 'function',
  );
  let lastError = null;

  return {
    available,
    windowApi,
    get lastError() {
      return lastError;
    },
    async engineMode() {
      if (!available) return null;
      try {
        return await core.invoke('engine_mode', {});
      } catch (error) {
        lastError = String(error);
        return { error: lastError };
      }
    },
    /**
     * One command. The name and argument keys are the registered ones
     * (Tauri camelCases command parameters, so `max_power_w` is `maxPowerW`).
     */
    async invoke(name, args = {}) {
      if (!available) return { ok: false, error: 'no command channel' };
      try {
        return { ok: true, value: await core.invoke(name, args) };
      } catch (error) {
        lastError = String(error);
        return { ok: false, error: lastError };
      }
    },
    async subscribeTicks(handler) {
      if (!available) {
        lastError = 'no event channel';
        return null;
      }
      try {
        const unlisten = await events.listen(TICK_EVENT, (event) => {
          if (event && event.payload) handler(event.payload);
        });
        return typeof unlisten === 'function' ? unlisten : () => {};
      } catch (error) {
        lastError = String(error);
        return null;
      }
    },
    /** Native tray exit request; separate from telemetry and window X/hide. */
    async onExitRequested(handler) {
      if (!available) return null;
      try {
        const unlisten = await events.listen(EXIT_REQUESTED_EVENT, handler);
        return typeof unlisten === 'function' ? unlisten : () => {};
      } catch (error) {
        lastError = String(error);
        return null;
      }
    },
    /**
     * Intercept the native close request (D4). Registering a JS listener makes
     * Tauri prevent the default close, so the handler MUST either close the
     * window itself or return with the window open. Returns the unlisten
     * function, or null when the window API is unavailable.
     */
    async onCloseRequested(handler) {
      const tauriWindow = tauri && tauri.window;
      if (!tauriWindow || typeof tauriWindow.getCurrentWindow !== 'function') return null;
      try {
        const current = tauriWindow.getCurrentWindow();
        if (!current || typeof current.onCloseRequested !== 'function') return null;
        const unlisten = await current.onCloseRequested(handler);
        return typeof unlisten === 'function' ? unlisten : () => {};
      } catch (error) {
        lastError = String(error);
        return null;
      }
    },
    /**
     * Exit after explicit tray Exit confirmation. `window.close()` is a no-op
     * in WebView2 for a window the host created, so this must be the Tauri
     * handle's `destroy()` — the one call that force-closes without emitting
     * another close request (which the guard would intercept again). Needs
     * `core:window:allow-destroy` in `capabilities/default.json`.
     */
    async closeWindow() {
      const tauriWindow = tauri && tauri.window;
      if (!tauriWindow || typeof tauriWindow.getCurrentWindow !== 'function') {
        return { ok: false, error: 'no window channel' };
      }
      try {
        const current = tauriWindow.getCurrentWindow();
        if (!current || typeof current.destroy !== 'function') {
          return { ok: false, error: 'no window handle' };
        }
        await current.destroy();
        return { ok: true };
      } catch (error) {
        lastError = String(error);
        return { ok: false, error: lastError };
      }
    },
  };
}
