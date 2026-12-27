import { t } from '../i18n/index.js';

// Only prose belongs here. Live values, refusals, errors and alarm states retain
// their own visibility; hiding prose never mutates their `hidden` attributes.
const COPY_CLASSES = new Set([
  'card-sub', 'card-copy', 'page-subtitle', 'page-eyebrow', 'topbar-sub',
  'notice-body', 'conclusion-sub', 'cell-sub', 'tile-hint', 'tile-source', 'flow-bound-note',
  'source-next', 'source-feedforward', 'operator-guide-body', 'footer-right',
  'rail-evidence-desc', 'control-note--safety', 'control-duty-help',
  'control-confirm-body', 'auto-feed', 'auto-snapshot', 'auto-cal-hint',
  'settings-safety', 'settings-copy', 'pref-desc', 'cal-hint', 'cal-fixed-note',
  'cal-preview-note', 'settings-storage-key', 'data-foot', 'drawer-prose', 'close-guard-body', 'button-note',
]);

export function isExplanatoryClass(className = '') {
  return className.split(/\s+/).some(name => COPY_CLASSES.has(name));
}

const SCOPES = [
  ['.card', '.card-head'], ['.control-confirm', '.control-confirm-title'],
  ['.close-guard-panel', '.close-guard-title'], ['.rail-safety', '.rail-section'],
  ['.page-head', '.page-title'], ['.conclusion', '.conclusion-title-row'],
  ['.source-strip', '.source-eyebrow'], ['.operator-guide', '.operator-guide-copy'],
  ['.notice', '.notice-text'], ['.drawer-section', '.drawer-section-head'],
  ['.service-banner', '.service-banner-tag'],
];

let nextTooltipId = 0;

/** One floating, text-only tooltip shared by the shell and its overlays. */
export function createExplanationHelp({ root, doc = document, win = window }) {
  const tooltip = doc.createElement('div');
  tooltip.id = `explanation-tooltip-${++nextTooltipId}`;
  tooltip.className = 'explanation-tooltip';
  tooltip.setAttribute('role', 'tooltip');
  tooltip.hidden = true;
  doc.body.appendChild(tooltip);
  const registrations = new Map();
  let prefs = { showExplanatoryText: true, showHoverHelp: true };
  let current = null;
  let pinned = false;
  let timer = null;

  function clearTimer() {
    if (timer !== null) win.clearTimeout(timer);
    timer = null;
  }

  function close() {
    clearTimer();
    if (current) {
      current.button.setAttribute('aria-expanded', 'false');
      current.button.removeAttribute('aria-describedby');
    }
    tooltip.hidden = true;
    current = null;
    pinned = false;
  }

  function copyFor(scope) {
    return [...scope.querySelectorAll('[data-explain]')]
      .filter(node => {
        // A closed confirmation may contain prose whose own hidden flag is
        // clear. Do not expose that dormant branch through a parent tooltip.
        for (let ancestor = node; ancestor && ancestor !== scope; ancestor = ancestor.parentNode) {
          if (ancestor.hidden) return false;
        }
        return true;
      })
      .map(node => node.textContent.trim())
      .filter((text, index, all) => text && all.indexOf(text) === index);
  }

  function position() {
    if (!current || typeof current.button.getBoundingClientRect !== 'function') return;
    const anchor = current.button.getBoundingClientRect();
    const bounds = tooltip.getBoundingClientRect();
    const scope = current.scope.getBoundingClientRect();
    const width = win.innerWidth;
    const height = win.innerHeight;
    let left = anchor.right - bounds.width;
    let top;
    // Prefer space outside the source section, particularly for compact
    // confirmation panels whose buttons sit immediately below the heading.
    if (scope.top - bounds.height - 8 >= 12) top = scope.top - bounds.height - 8;
    else if (scope.right + bounds.width + 8 <= width - 12) {
      left = scope.right + 8;
      top = anchor.top;
    } else if (scope.left - bounds.width - 8 >= 12) {
      left = scope.left - bounds.width - 8;
      top = anchor.top;
    } else if (scope.bottom + bounds.height + 8 <= height - 12) top = scope.bottom + 8;
    else top = anchor.bottom + bounds.height + 12 <= height ? anchor.bottom + 8 : anchor.top - bounds.height - 8;
    tooltip.style.left = `${Math.max(12, Math.min(left, width - bounds.width - 12))}px`;
    tooltip.style.top = `${Math.max(12, Math.min(top, height - bounds.height - 12))}px`;
  }

  function show(entry, pin = false) {
    clearTimer();
    if (prefs.showExplanatoryText || !prefs.showHoverHelp) return;
    const copy = copyFor(entry.scope);
    if (!copy.length) return;
    if (current !== entry) close();
    current = entry;
    pinned = pin || pinned;
    tooltip.replaceChildren(...copy.map(text => {
      const paragraph = doc.createElement('p');
      paragraph.textContent = text;
      return paragraph;
    }));
    tooltip.hidden = false;
    entry.button.setAttribute('aria-expanded', 'true');
    entry.button.setAttribute('aria-describedby', tooltip.id);
    position();
  }

  function scheduleClose() {
    clearTimer();
    if (!pinned) timer = win.setTimeout(close, 180);
  }

  function register(target = root) {
    for (const [selector, headingSelector] of SCOPES) {
      for (const scope of target.querySelectorAll(selector)) {
        if (registrations.has(scope) || !scope.querySelector('[data-explain]')) continue;
        const heading = selector === '.page-head' ? scope : scope.querySelector(headingSelector);
        if (!heading) continue;
        const label = scope.querySelector('.card-title') || heading;
        const button = doc.createElement('button');
        button.type = 'button';
        button.className = 'explanation-help';
        button.textContent = '?';
        button.setAttribute('aria-label', t('help.section', { title: label.textContent.trim() }));
        button.setAttribute('aria-expanded', 'false');
        button.setAttribute('aria-controls', tooltip.id);
        const entry = { scope, heading, button };
        const enter = () => {
          clearTimer();
          if (!pinned && !prefs.showExplanatoryText && prefs.showHoverHelp) timer = win.setTimeout(() => show(entry), 300);
        };
        const focus = () => show(entry);
        const click = event => {
          event.preventDefault();
          if (typeof event.stopPropagation === 'function') event.stopPropagation();
          if (current === entry && pinned) close();
          else show(entry, true);
        };
        heading.addEventListener('pointerenter', enter);
        heading.addEventListener('pointerleave', scheduleClose);
        button.addEventListener('focus', focus);
        button.addEventListener('click', click);
        heading.appendChild(button);
        registrations.set(scope, { ...entry, enter, focus, click });
      }
    }
  }

  function update(next) {
    prefs = next;
    for (const target of [root, doc.body]) {
      target.dataset.explanations = next.showExplanatoryText ? 'visible' : 'hidden';
      target.dataset.hoverHelp = next.showHoverHelp ? 'true' : 'false';
    }
    close();
  }

  function onKey(event) {
    if (event.key !== 'Escape' || !current) return;
    event.preventDefault();
    if (typeof event.stopImmediatePropagation === 'function') event.stopImmediatePropagation();
    close();
  }
  function onScroll(event) { if (event.target !== tooltip) close(); }
  function onPointer(event) {
    if (!current) return;
    let node = event.target;
    while (node) {
      if (node === tooltip || node === current.heading) return;
      node = node.parentNode;
    }
    close();
  }
  tooltip.addEventListener('pointerenter', clearTimer);
  tooltip.addEventListener('pointerleave', scheduleClose);
  doc.addEventListener('keydown', onKey);
  doc.addEventListener('pointerdown', onPointer);
  doc.addEventListener('focusin', onPointer);
  doc.addEventListener('scroll', onScroll, true);
  win.addEventListener('resize', close);
  register();
  return {
    register, update, close,
    destroy() {
      close();
      doc.removeEventListener('keydown', onKey);
      doc.removeEventListener('pointerdown', onPointer);
      doc.removeEventListener('focusin', onPointer);
      doc.removeEventListener('scroll', onScroll, true);
      win.removeEventListener('resize', close);
      for (const entry of registrations.values()) {
        entry.heading.removeEventListener('pointerenter', entry.enter);
        entry.heading.removeEventListener('pointerleave', scheduleClose);
        entry.button.removeEventListener('focus', entry.focus);
        entry.button.removeEventListener('click', entry.click);
        entry.button.parentNode.removeChild(entry.button);
      }
      tooltip.parentNode.removeChild(tooltip);
      delete doc.body.dataset.explanations;
      delete doc.body.dataset.hoverHelp;
    },
  };
}
