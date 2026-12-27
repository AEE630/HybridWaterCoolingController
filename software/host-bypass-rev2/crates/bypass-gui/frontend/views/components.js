/** Shared visual primitives. Every state is icon + word + colour, never colour alone. */
import { t } from '../i18n/index.js';
import { h, icon, setAttr, setHidden, setText, setTone } from './dom.js';

// Keep the disclosure open across telemetry refreshes without rebuilding its rows.
export function createDraftComparison() {
  const summary = h('summary');
  const list = h('ul');
  const el = h('details', { class: 'draft-comparison' }, [summary, list]);
  let previous = '';
  function update(changes) {
    const key = JSON.stringify(changes);
    if (key === previous) return;
    previous = key;
    setHidden(el, !changes.length);
    setText(summary, t('settings.draft', { count: changes.length }));
    list.replaceChildren(...changes.map(([name, before, after]) => h('li', {}, [
      h('span', { text: name }), h('span', { text: before + ' → ' + after }),
    ])));
  }
  return { el, update };
}

export function createChip() {
  const dot = h('span', { class: 'chip-dot', attrs: { 'aria-hidden': 'true' } });
  const label = h('span', { class: 'chip-label' });
  const el = h('span', { class: 'chip' }, [dot, label]);
  function update({ text, value, suffix, tone, title, hidden }) {
    if (value === undefined) {
      setText(label, text);
    } else {
      // The tail value gets its own tabular slot (`.chip-value`) so a changing
      // digit count cannot resize the chip. `text` is the fixed prefix and the
      // optional `suffix` stays outside the slot (a lease chip's "/800"), so
      // the slot alone can reserve the digits.
      const children = [document.createTextNode(String(text)), h('span', { class: 'chip-value', text: String(value) })];
      if (suffix !== undefined) children.push(document.createTextNode(String(suffix)));
      label.replaceChildren(...children);
    }
    setTone(el, tone || 'unknown');
    if (title) setAttr(el, 'title', title);
    else el.removeAttribute('title');
    setHidden(el, Boolean(hidden));
  }
  return { el, update };
}

export function createBadge() {
  const dot = h('span', { class: 'badge-dot', attrs: { 'aria-hidden': 'true' } });
  const label = h('span', { class: 'badge-label' });
  const el = h('span', { class: 'badge' }, [dot, label]);
  function update({ text, tone }) {
    setText(label, text);
    setTone(el, tone || 'unknown');
  }
  return { el, update };
}

export function statusGlyph(tone) {
  const name = tone === 'ok' ? 'check' : tone === 'warn' || tone === 'danger' ? 'alert' : 'unknown';
  const el = h('span', { class: 'status-glyph', attrs: { 'aria-hidden': 'true' } }, [icon(name)]);
  setTone(el, tone);
  function update(nextTone) {
    setTone(el, nextTone);
    el.replaceChildren(icon(nextTone === 'ok' ? 'check' : nextTone === 'warn' || nextTone === 'danger' ? 'alert' : 'unknown'));
  }
  return { el, update };
}

export function createCard(title, options = {}) {
  const heading = h('h2', { class: 'card-title', text: title });
  const sub = h('p', { class: 'card-sub', text: options.sub || '' });
  const badgeSlot = h('span', { class: 'card-badge-slot' });
  const actions = h('div', { class: 'card-actions' });
  const head = h('header', { class: 'card-head' }, [
    h('div', { class: 'card-heading' }, [h('div', { class: 'card-title-line' }, [heading, badgeSlot]), sub]),
    actions,
  ]);
  const body = h('div', { class: 'card-body' });
  const el = h('section', { class: `card${options.className ? ` ${options.className}` : ''}` }, [head, body]);
  if (options.id) el.id = options.id;
  if (options.ariaLabel) setAttr(el, 'aria-labelledby', options.ariaLabel);
  function setSub(text) {
    setText(sub, text);
    setHidden(sub, !text);
  }
  function setBadge(node) {
    if (node) badgeSlot.replaceChildren(node);
    else badgeSlot.replaceChildren();
  }
  return { el, body, actions, head, setSub, setBadge };
}

export function createNotice({ title, body, tone = 'unknown', iconName = 'alert' }) {
  const iconEl = h('span', { class: 'notice-icon', attrs: { 'aria-hidden': 'true' } }, [icon(iconName)]);
  const text = h('div', { class: 'notice-text' }, [
    h('p', { class: 'notice-title', text: title }),
    h('p', { class: 'notice-body', text: body }),
  ]);
  const el = h('div', { class: 'notice', attrs: { role: 'note' } }, [iconEl, text]);
  setTone(el, tone);
  function update(next) {
    if (next.title !== undefined) setText(el.querySelector('.notice-title'), next.title);
    if (next.body !== undefined) setText(el.querySelector('.notice-body'), next.body);
    setTone(el, next.tone || tone);
  }
  return { el, update };
}

export function createTag(text, tone = 'unknown') {
  const el = h('span', { class: 'tag', text });
  setTone(el, tone);
  return el;
}

/**
 * The 800 ms hold progress meter, shared by the control-page button and the
 * top-bar stop. The fill is driven by CSS while `.is-holding` is present, so
 * there is no timer to keep in sync with the hold itself.
 */
export function holdMeter() {
  return h('span', { class: 'hold-meter', attrs: { 'aria-hidden': 'true' } }, [
    h('span', { class: 'hold-meter-fill' }),
  ]);
}

export function createTextButton(label, options = {}) {
  const el = h('button', {
    class: `text-button${options.className ? ` ${options.className}` : ''}`,
    attrs: { type: 'button' },
    text: label,
    on: options.onClick ? { click: options.onClick } : undefined,
  });
  if (options.disabled) el.setAttribute('aria-disabled', 'true');
  return el;
}

export function createEmptyState(title, body, meta) {
  const titleEl = h('p', { class: 'empty-title', text: title });
  const bodyEl = h('p', { class: 'empty-body', text: body });
  const metaEl = h('p', { class: 'empty-meta', text: meta || '' });
  setHidden(metaEl, !meta);
  const el = h('div', { class: 'empty-state' }, [
    h('span', { class: 'empty-mark', attrs: { 'aria-hidden': 'true' } }, [icon('unknown')]),
    h('div', {}, [titleEl, bodyEl, metaEl]),
  ]);
  function update(next) {
    if (next.title !== undefined) setText(titleEl, next.title);
    if (next.body !== undefined) setText(bodyEl, next.body);
    if (next.meta !== undefined) {
      setText(metaEl, next.meta || '');
      setHidden(metaEl, !next.meta);
    }
  }
  return { el, update };
}
