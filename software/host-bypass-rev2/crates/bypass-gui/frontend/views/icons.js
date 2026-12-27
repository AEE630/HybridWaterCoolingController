/**
 * Static 16 px line icons. All strings are authored here, never interpolated
 * with data, so `innerHTML` is safe and the CSP question stays out of scope.
 */
const ICONS = {
  theme: '<circle cx="8" cy="8" r="5.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M8 2.5v11a5.5 5.5 0 0 0 0-11" fill="currentColor"/>',
  run: '<path d="M1.5 8h3l1.6-3.4 2.2 6.8L10 8h4.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>',
  control:
    '<path d="M2 5h12M2 11h12" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/><circle cx="5.5" cy="5" r="1.7" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="10.5" cy="11" r="1.7" fill="none" stroke="currentColor" stroke-width="1.4"/>',
  data: '<ellipse cx="8" cy="4" rx="5.2" ry="2.1" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M2.8 4v8c0 1.2 2.3 2.1 5.2 2.1s5.2-.9 5.2-2.1V4" fill="none" stroke="currentColor" stroke-width="1.4"/>',
  diagnostics:
    '<path d="M4.5 4.5 2 8l2.5 3.5M11.5 4.5 14 8l-2.5 3.5M9.5 3.5 6.5 12.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>',
  settings:
    '<circle cx="8" cy="8" r="2.1" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M8 1.8v1.5M8 12.7v1.5M14.2 8h-1.5M3.3 8H1.8M12.4 3.6l-1.1 1.1M4.7 11.3l-1.1 1.1M12.4 12.4l-1.1-1.1M4.7 4.7 3.6 3.6" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>',
  evidence:
    '<rect x="2.5" y="2.5" width="11" height="11" rx="2" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M5.5 5.5h5M5.5 8h5M5.5 10.5h3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>',
  stop: '<rect x="2" y="1.5" width="12" height="13" rx="3" fill="none" stroke="currentColor" stroke-width="1.4"/><rect x="6" y="5.5" width="4" height="5" rx="1" fill="currentColor"/>',
  check: '<path d="M3 8.5 6.3 12 13 4.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>',
  alert:
    '<path d="M8 2.2 14.4 13H1.6L8 2.2Z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/><path d="M8 6.2v3.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/><circle cx="8" cy="11.3" r="0.8" fill="currentColor"/>',
  unknown:
    '<circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M6.2 6.1a1.9 1.9 0 1 1 2.4 1.9c-.4.2-.6.5-.6 1v.4" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/><circle cx="8" cy="11.8" r="0.75" fill="currentColor"/>',
  close: '<path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>',
  arrow: '<path d="M6 3.5 10.5 8 6 12.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>',
  arrowUpRight: '<path d="M5 11 11 5M6 5h5v5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>',
  lock: '<rect x="3.5" y="7" width="9" height="6.5" rx="1.6" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M5.5 7V5.3a2.5 2.5 0 0 1 5 0V7" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>',
  wire: '<path d="M2 8h2.2l1.4-3.4L8 11l1.6-4.2L11.2 8H14" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>',
};

export function iconSvg(name, className = '') {
  const body = ICONS[name] || ICONS.unknown;
  return `<svg class="icon${className ? ` ${className}` : ''}" viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" focusable="false">${body}</svg>`;
}

export function iconNames() {
  return Object.keys(ICONS);
}
