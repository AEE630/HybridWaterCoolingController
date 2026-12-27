/**
 * L3 evidence drawer: raw keys, raw frames, counters, the rules the shell
 * actually applied, and the list of producers that do not exist yet. It is the
 * only surface allowed to show machine words (67 §2.5.1 CR10).
 */
import { t } from '../i18n/index.js';
import { createTag } from './components.js';
import { h, icon, setHidden, setText } from './dom.js';

export const DRAWER_RENDER_MS = 250;

function rawTable(rows, emptyText) {
  if (!rows || rows.length === 0) {
    return h('p', { class: 'drawer-empty', text: emptyText });
  }
  const body = h('tbody');
  for (const row of rows) {
    body.appendChild(
      h('tr', {}, [
        h('th', { scope: 'row', class: 'raw-key', text: row.key }),
        h('td', { class: 'raw-value', text: row.value }),
      ]),
    );
  }
  return h('table', { class: 'raw-table' }, [
    h('thead', {}, [
      h('tr', {}, [
        h('th', { attrs: { scope: 'col' }, text: t('drawer.table.key') }),
        h('th', { attrs: { scope: 'col' }, text: t('drawer.table.value') }),
      ]),
    ]),
    body,
  ]);
}

function wireTable(wire) {
  if (!wire.rows || wire.rows.length === 0) {
    return h('p', { class: 'drawer-empty', text: t('drawer.wire.empty') });
  }
  const body = h('tbody');
  for (const entry of wire.rows) {
    body.appendChild(
      h('tr', {}, [
        h('td', { class: 'raw-num', text: String(entry.n) }),
        h('td', { class: 'raw-num', text: String(entry.t) }),
        h('td', { class: 'raw-dir', text: entry.dir }),
        h('td', { class: 'raw-dir', text: entry.tag }),
        h('td', { class: 'raw-num', text: String(entry.len) }),
        h('td', { class: 'raw-hex', text: entry.hex || '' }),
      ]),
    );
  }
  return h('table', { class: 'raw-table wire-table' }, [
    h('thead', {}, [
      h('tr', {}, [
        h('th', { attrs: { scope: 'col' }, text: 'n' }),
        h('th', { attrs: { scope: 'col' }, text: 't' }),
        h('th', { attrs: { scope: 'col' }, text: 'dir' }),
        h('th', { attrs: { scope: 'col' }, text: 'tag' }),
        h('th', { attrs: { scope: 'col' }, text: 'len' }),
        h('th', { attrs: { scope: 'col' }, text: 'hex' }),
      ]),
    ]),
    body,
  ]);
}

/**
 * One collapsible evidence section. Every section starts closed: opening the
 * drawer shows the titles only, and the operator expands what they need. The
 * shell is built once and only its body is re-rendered, so toggling survives
 * the 250 ms refresh.
 */
function section(title) {
  const header = h('summary', { class: 'drawer-section-head' }, [h('h3', { text: title })]);
  const content = h('div', { class: 'drawer-section-body' });
  return {
    el: h('details', { class: 'drawer-section' }, [header, content]),
    header,
    content,
  };
}

function setSectionMeta(section, meta) {
  const existing = section.header.querySelector('.drawer-section-meta');
  if (!meta) {
    if (existing && existing.parentNode) existing.parentNode.removeChild(existing);
    return;
  }
  if (existing) {
    setText(existing, meta);
    return;
  }
  section.header.appendChild(h('span', { class: 'drawer-section-meta', text: meta }));
}

function setSectionContent(section, content) {
  section.content.replaceChildren(content);
}

export function createDrawer({ onClose }) {
  const eyebrow = h('p', { class: 'drawer-eyebrow', text: t('drawer.eyebrow') });
  const title = h('h2', { class: 'drawer-title', text: t('drawer.title') });
  const close = h('button', {
    class: 'drawer-close',
    attrs: { type: 'button', 'aria-label': t('drawer.close') },
    on: { click: () => onClose() },
  }, [icon('close')]);
  const head = h('header', { class: 'drawer-head' }, [h('div', {}, [eyebrow, title]), close]);
  const body = h('div', { class: 'drawer-body' });
  const sections = {
    basis: section(t('drawer.basis.title')),
    state: section(t('drawer.state.title')),
    telemetry: section(t('drawer.telemetry.title')),
    link: section(t('drawer.link.title')),
    counters: section(t('drawer.counters.title')),
    snapshot: section(t('drawer.snapshot.title')),
    meta: section(t('drawer.meta.title')),
    wire: section(t('drawer.wire.title')),
    pending: section(t('drawer.pending.title')),
    note: section(t('drawer.note.title')),
  };
  body.append(...Object.values(sections).map((entry) => entry.el));
  const el = h(
    'aside',
    { class: 'drawer', attrs: { id: 'evidence-drawer', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'drawer-title' } },
    [head, body],
  );
  title.id = 'drawer-title';
  const scrim = h('div', { class: 'drawer-scrim', attrs: { 'aria-hidden': 'true' }, on: { click: () => onClose() } });
  setHidden(el, true);
  setHidden(scrim, true);

  let open = false;
  let lastModel = null;
  let lastRender = 0;
  let hasRendered = false;
  let restoreFocus = null;

  // `summary` is natively focusable, so the trap must see the disclosure
  // headers as well as the close button.
  const focusables = () =>
    [...el.querySelectorAll('summary, button:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])')].filter(
      (node) => node.offsetParent !== null,
    );

  function render(model) {
    setSectionContent(
      sections.basis,
      h('div', { class: 'drawer-prose' }, [
        h('p', { text: t('drawer.basis.body') }),
        h('p', { text: t('drawer.basis.verdict') }),
        h('p', { text: t('drawer.basis.wire') }),
      ]),
    );
    setSectionContent(sections.state, rawTable(model.stateRows, t('drawer.state.empty')));
    setSectionMeta(
      sections.state,
      model.stateMeta ? t(model.stateMeta.key, model.stateMeta.params) : '',
    );
    setSectionContent(
      sections.telemetry,
      rawTable(model.telemetryRows, t('drawer.telemetry.empty')),
    );
    setSectionContent(sections.link, rawTable(model.linkRows, t('drawer.link.empty')));
    setSectionContent(sections.counters, rawTable(model.counterRows, t('drawer.telemetry.empty')));
    setSectionContent(
      sections.snapshot,
      h('div', {}, [
        rawTable(model.snapshotRows, t('drawer.snapshot.empty')),
        h('p', { class: 'drawer-note' }, [
          t('drawer.session.started', { time: model.startedText }),
          h('span', { class: 'drawer-dot', text: '·' }),
          t('drawer.schema', { version: model.schemaText }),
        ]),
      ]),
    );
    setSectionContent(sections.meta, rawTable(model.metaRows, ''));
    setSectionContent(
      sections.wire,
      h('div', {}, [
        wireTable(model.wire),
        h(
          'p',
          { class: 'drawer-note' },
          t('drawer.wire.meta', { n: model.wire.rows.length, capacity: model.wire.capacity }),
        ),
      ]),
    );
    setSectionContent(
      sections.pending,
      h(
        'ul',
        { class: 'pending-list pending-list--plain' },
        model.pending.map((item) =>
          h('li', { class: 'pending-item' }, [createTag(item.tag, 'unknown'), h('span', { text: t(item.key) })]),
        ),
      ),
    );
    setSectionContent(sections.note, rawTable(model.noteRows, ''));
    hasRendered = true;
  }

  function update(model) {
    lastModel = model;
    if (!open) return;
    const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
    // The skeletons are mounted up front, so "has children" is not proof of a
    // render; only throttle after the first real paint.
    if (hasRendered && now - lastRender < DRAWER_RENDER_MS) return;
    lastRender = now;
    render(model);
  }

  function openDrawer(trigger) {
    if (open) return;
    open = true;
    restoreFocus = trigger || (typeof document !== 'undefined' ? document.activeElement : null);
    setHidden(el, false);
    setHidden(scrim, false);
    el.classList.add('is-open');
    if (lastModel) render(lastModel);
    lastRender = typeof performance !== 'undefined' ? performance.now() : Date.now();
    close.focus({ preventScroll: true });
  }

  function closeDrawer() {
    if (!open) return;
    open = false;
    el.classList.remove('is-open');
    setHidden(el, true);
    setHidden(scrim, true);
    if (restoreFocus && typeof restoreFocus.focus === 'function') restoreFocus.focus({ preventScroll: true });
    restoreFocus = null;
  }

  el.addEventListener('keydown', (event) => {
    if (event.key !== 'Tab') return;
    const nodes = focusables();
    if (nodes.length === 0) return;
    const first = nodes[0];
    const last = nodes[nodes.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  });

  return {
    el,
    scrim,
    open: openDrawer,
    close: closeDrawer,
    isOpen: () => open,
    update,
    setTitle(text) {
      setText(title, text);
    },
  };
}
