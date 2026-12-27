import { t } from '../i18n/index.js';
import { h, setAttr, setHidden } from './dom.js';

// Give the selected section prominence with the existing button and surface
// tokens. Keep edits in mounted panels so navigation preserves each draft.
export function createSectionTabs(page, sections, onSelect = () => {}) {
  const nav = h('div', { class: 'section-tabs', attrs: {
    role: 'tablist', 'aria-label': t(`nav.${page}`),
  } });
  const tabs = new Map();
  let selected;

  function select(id, focus = false) {
    const target = tabs.get(id);
    if (!target || target.button.hidden) return false;
    if (selected !== id) {
      selected = id;
      for (const [key, { button, panel }] of tabs) {
        setAttr(button, 'aria-selected', key === id ? 'true' : 'false');
        setAttr(button, 'tabindex', key === id ? 0 : -1);
        setHidden(panel, key !== id);
      }
      let workarea = nav.parentNode;
      while (workarea && !workarea.classList?.contains('workarea')) workarea = workarea.parentNode;
      if (workarea) workarea.scrollTop = 0;
      onSelect(id);
    }
    if (focus) target.button.focus({ preventScroll: true });
    return true;
  }

  for (const [id, panel] of Object.entries(sections)) {
    panel.id = `${page}-panel-${id}`;
    const button = h('button', {
      id: `${page}-tab-${id}`, class: 'button',
      attrs: { type: 'button', role: 'tab', 'aria-controls': panel.id },
      text: t(`subnav.${page}.${id}`),
      on: { click: () => select(id), keydown: (event) => {
        const ids = [...tabs.keys()].filter((key) => !tabs.get(key).button.hidden);
        const index = ids.indexOf(id);
        let next;
        switch (event.key) {
          case 'ArrowLeft': next = ids[(index + ids.length - 1) % ids.length]; break;
          case 'ArrowRight': next = ids[(index + 1) % ids.length]; break;
          case 'Home': next = ids[0]; break;
          case 'End': next = ids.at(-1); break;
          default: return;
        }
        event.preventDefault();
        select(next, true);
      } },
    });
    setAttr(panel, 'role', 'tabpanel');
    setAttr(panel, 'aria-labelledby', button.id);
    setAttr(panel, 'tabindex', 0);
    tabs.set(id, { button, panel });
    nav.appendChild(button);
  }
  select(tabs.keys().next().value);

  function setAvailable(ids) {
    const focused = document.activeElement;
    const previous = tabs.get(selected);
    for (const [id, { button }] of tabs) setHidden(button, !ids.includes(id));
    if (!ids.includes(selected)) {
      select(ids[0], previous.button === focused || previous.panel.contains?.(focused));
    }
  }

  return { nav, select, setAvailable };
}
