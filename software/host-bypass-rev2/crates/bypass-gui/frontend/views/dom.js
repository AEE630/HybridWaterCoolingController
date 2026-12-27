/** Tiny DOM helpers — no framework, no virtual DOM, no build step. */
import { iconSvg } from './icons.js';
import { isExplanatoryClass } from './explanations.js';

export function append(parent, children) {
  if (children === null || children === undefined) return parent;
  if (Array.isArray(children)) {
    for (const child of children) append(parent, child);
    return parent;
  }
  if (typeof children === 'string' || typeof children === 'number') {
    parent.appendChild(document.createTextNode(String(children)));
    return parent;
  }
  if (children instanceof Node) parent.appendChild(children);
  return parent;
}

export function h(tag, options = {}, children = []) {
  const element = document.createElement(tag);
  if (options.class) element.className = options.class;
  if (isExplanatoryClass(options.class)) element.dataset.explain = 'true';
  if (options.id) element.id = options.id;
  if (options.text !== undefined && options.text !== null) element.textContent = String(options.text);
  if (options.html !== undefined) element.innerHTML = options.html;
  if (options.attrs) {
    for (const [name, value] of Object.entries(options.attrs)) {
      if (value === null || value === undefined || value === false) continue;
      element.setAttribute(name, value === true ? '' : String(value));
    }
  }
  if (options.data) {
    for (const [name, value] of Object.entries(options.data)) {
      if (value === null || value === undefined) continue;
      element.dataset[name] = String(value);
    }
  }
  if (options.on) {
    for (const [name, handler] of Object.entries(options.on)) {
      element.addEventListener(name, handler);
    }
  }
  append(element, children);
  return element;
}

export function icon(name, className = '') {
  return h('span', { class: `icon-slot${className ? ` ${className}` : ''}`, html: iconSvg(name) });
}

export function setText(element, value) {
  if (!element) return;
  const text = value === null || value === undefined ? '' : String(value);
  if (element.textContent !== text) element.textContent = text;
}

export function setAttr(element, name, value) {
  if (!element) return;
  if (value === null || value === undefined || value === false) element.removeAttribute(name);
  else element.setAttribute(name, value === true ? '' : String(value));
}

export function setTone(element, tone) {
  if (!element) return;
  if (tone) element.dataset.tone = tone;
  else delete element.dataset.tone;
}

export function setHidden(element, hidden) {
  if (!element) return;
  if (hidden) element.setAttribute('hidden', '');
  else element.removeAttribute('hidden');
}

export function setBusy(element, busy) {
  if (!element) return;
  if (busy) element.setAttribute('aria-busy', 'true');
  else element.removeAttribute('aria-busy');
}

export function clear(element) {
  if (element) element.replaceChildren();
}

/** Section navigation must never scroll the fixed desktop shell/body. */
export function scrollInWorkarea(target, stickyHeader) {
  let container = target.parentNode;
  while (container && !container.classList?.contains('workarea')) container = container.parentNode;
  if (!container || typeof target.getBoundingClientRect !== 'function') return;
  const padding = parseFloat(globalThis.getComputedStyle?.(container).scrollPaddingTop) || 0;
  const inset = padding + (stickyHeader?.getBoundingClientRect().height || 0);
  container.scrollTop = (container.scrollTop || 0)
    + target.getBoundingClientRect().top - container.getBoundingClientRect().top - inset;
}

export function svgPath(pathData, attrs = {}) {
  const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  path.setAttribute('d', pathData);
  for (const [name, value] of Object.entries(attrs)) path.setAttribute(name, String(value));
  return path;
}

export function fragment(children) {
  const frag = document.createDocumentFragment();
  append(frag, children);
  return frag;
}
