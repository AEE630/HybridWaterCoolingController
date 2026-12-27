/**
 * Minimal DOM/timer stub for node regression tests (TEST-ONLY).
 *
 * The frontend has no build step and no third-party DOM library, so the tests
 * mount the real views against this stub instead of adding a dependency. It
 * implements only what `crates/bypass-gui/frontend/views/*` touches: element
 * creation, attributes, classList, dataset, text nodes, child management, a
 * tiny class/attribute querySelector, and a deterministic timer clock.
 *
 * It is not a browser and proves nothing about layout. It exists so the
 * top-bar stop wiring and the control-view timer can be exercised end-to-end.
 */

class StubNode {}

class StubText extends StubNode {
  constructor(text) {
    super();
    this.nodeType = 3;
    this.parentNode = null;
    this._text = String(text);
  }

  get textContent() {
    return this._text;
  }

  set textContent(value) {
    this._text = String(value);
  }
}

class StubClassList {
  constructor(element) {
    this.element = element;
  }

  names() {
    return String(this.element.className || '')
      .split(/\s+/)
      .filter(Boolean);
  }

  write(names) {
    this.element.className = names.join(' ');
  }

  add(...names) {
    const list = this.names();
    for (const name of names) if (name && !list.includes(name)) list.push(name);
    this.write(list);
  }

  remove(...names) {
    this.write(this.names().filter((name) => !names.includes(name)));
  }

  contains(name) {
    return this.names().includes(name);
  }

  toggle(name, force) {
    const has = this.contains(name);
    const want = force === undefined ? !has : Boolean(force);
    if (want) this.add(name);
    else this.remove(name);
    return want;
  }
}

function parseToken(token) {
  const attrs = [];
  let rest = String(token).replace(/\[([^\]]+)\]/g, (match, expr) => {
    const parsed = expr.match(/^([^=]+)(?:=(?:"([^"]*)"|'([^']*)'|([^\]]*)))?$/);
    if (parsed) attrs.push({ name: parsed[1].trim(), value: parsed[2] ?? parsed[3] ?? parsed[4] ?? null });
    return '';
  });
  let id = null;
  const idMatch = rest.match(/#([A-Za-z0-9_-]+)/);
  if (idMatch) {
    id = idMatch[1];
    rest = rest.replace(idMatch[0], '');
  }
  const classes = [];
  rest = rest.replace(/\.([A-Za-z0-9_-]+)/g, (match, name) => {
    classes.push(name);
    return '';
  });
  rest = rest.replace(/:{1,2}[a-z-]+(\([^)]*\))?/gi, '');
  return { tag: rest.trim() || null, id, classes, attrs };
}

function matchesToken(element, token) {
  if (token.tag && element.tagName !== token.tag.toUpperCase()) return false;
  if (token.id && element.id !== token.id) return false;
  for (const name of token.classes) if (!element.classList.contains(name)) return false;
  for (const attr of token.attrs) {
    const value = element.getAttribute(attr.name);
    if (value === null) return false;
    if (attr.value !== null && attr.value !== '' && value !== attr.value) return false;
  }
  return true;
}

function walkElements(node, visit) {
  for (const child of node.childNodes || []) {
    if (child instanceof StubElement) {
      visit(child);
      walkElements(child, visit);
    }
  }
}

class StubElement extends StubNode {
  constructor(tagName, namespaceURI = null) {
    super();
    this.nodeType = 1;
    this.tagName = String(tagName).toUpperCase();
    this.nodeName = this.tagName;
    this.namespaceURI = namespaceURI;
    this.parentNode = null;
    this.childNodes = [];
    this.ownerDocument = null;
    this.attributes = Object.create(null);
    this.dataset = new Proxy(Object.create(null), {
      set: (target, key, value) => {
        target[key] = String(value);
        this.attributes[`data-${key}`] = String(value);
        return true;
      },
      deleteProperty: (target, key) => {
        delete target[key];
        delete this.attributes[`data-${key}`];
        return true;
      },
    });
    this.listeners = new Map();
    this.className = '';
    this.id = '';
    this.classList = new StubClassList(this);
    this._value = undefined;
    this.checked = false;
    this.disabled = false;
    this._title = '';
    this.innerHTML = '';
    this.offsetParent = {};
    this.style = {};
    this.hidden = false;
  }

  get children() {
    return this.childNodes.filter((node) => node instanceof StubElement);
  }

  get childElementCount() {
    return this.children.length;
  }

  get textContent() {
    return this.childNodes.map((node) => node.textContent).join('');
  }

  set textContent(value) {
    this.childNodes = [];
    if (value !== null && value !== undefined && String(value) !== '') {
      this.appendChild(new StubText(value));
    }
  }

  get title() {
    return this._title;
  }

  set title(value) {
    this._title = value === null || value === undefined ? '' : String(value);
    if (this._title) this.attributes.title = this._title;
    else delete this.attributes.title;
  }

  get value() {
    if (this._value !== undefined) return this._value;
    const attr = this.attributes.value;
    return attr === undefined ? '' : attr;
  }

  set value(next) {
    this._value = next === null || next === undefined ? '' : String(next);
  }

  get hidden() {
    return Object.prototype.hasOwnProperty.call(this.attributes, 'hidden');
  }

  set hidden(next) {
    if (next) this.attributes.hidden = '';
    else delete this.attributes.hidden;
  }

  setAttribute(name, value) {
    const text = value === null || value === undefined ? '' : String(value);
    this.attributes[name] = text;
    if (name === 'value') this._value = text;
    if (name === 'id') this.id = text;
    if (name === 'class') this.className = text;
    if (name === 'title') this._title = text;
  }

  getAttribute(name) {
    return Object.prototype.hasOwnProperty.call(this.attributes, name) ? this.attributes[name] : null;
  }

  hasAttribute(name) {
    return Object.prototype.hasOwnProperty.call(this.attributes, name);
  }

  removeAttribute(name) {
    delete this.attributes[name];
    if (name === 'value') this._value = undefined;
    if (name === 'title') this._title = '';
  }

  appendChild(node) {
    if (!(node instanceof StubNode)) return node;
    node.parentNode = this;
    this.childNodes.push(node);
    return node;
  }

  removeChild(node) {
    const index = this.childNodes.indexOf(node);
    if (index === -1) return node;
    this.childNodes.splice(index, 1);
    node.parentNode = null;
    return node;
  }

  append(...nodes) {
    for (const node of nodes) {
      if (node instanceof StubNode) this.appendChild(node);
      else this.appendChild(new StubText(node));
    }
  }

  replaceChildren(...nodes) {
    this.childNodes = [];
    this.append(...nodes);
  }

  addEventListener(type, handler) {
    if (typeof handler !== 'function') return;
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(handler);
  }

  removeEventListener(type, handler) {
    const list = this.listeners.get(type);
    if (!list) return;
    this.listeners.set(type, list.filter((item) => item !== handler));
  }

  dispatchEvent(event) {
    const ev = event && typeof event === 'object' ? event : { type: String(event) };
    if (typeof ev.preventDefault !== 'function') {
      ev.defaultPrevented = false;
      ev.preventDefault = () => {
        ev.defaultPrevented = true;
      };
    }
    ev.target = ev.target || this;
    ev.currentTarget = this;
    for (const handler of [...(this.listeners.get(ev.type) || [])]) handler.call(this, ev);
    return !ev.defaultPrevented;
  }

  matches(selector) {
    return matchesToken(this, parseToken(selector));
  }

  querySelectorAll(selector) {
    const groups = String(selector)
      .split(',')
      .map((part) => part.trim())
      .filter(Boolean);
    const found = [];
    for (const group of groups) {
      const tokens = group.split(/\s+/).filter(Boolean);
      if (tokens.length === 0) continue;
      const last = parseToken(tokens[tokens.length - 1]);
      const ancestors = tokens.slice(0, -1).map(parseToken);
      walkElements(this, (element) => {
        if (!matchesToken(element, last)) return;
        let index = ancestors.length - 1;
        let parent = element.parentNode;
        while (index >= 0 && parent instanceof StubElement) {
          if (matchesToken(parent, ancestors[index])) index -= 1;
          parent = parent.parentNode;
        }
        if (index < 0) found.push(element);
      });
    }
    return found;
  }

  querySelector(selector) {
    return this.querySelectorAll(selector)[0] || null;
  }

  focus() {
    if (this.ownerDocument) this.ownerDocument.activeElement = this;
  }

  scrollIntoView() {}
}

class StubDocumentFragment extends StubElement {
  constructor() {
    super('#document-fragment');
  }
}

export function createClock() {
  let now = 0;
  let nextId = 1;
  const timers = new Map();
  return {
    now: () => now,
    setTimeout(handler, delay = 0) {
      const id = nextId;
      nextId += 1;
      timers.set(id, { at: now + Math.max(0, Number(delay) || 0), handler });
      return id;
    },
    clearTimeout(id) {
      timers.delete(id);
    },
    requestAnimationFrame(handler) {
      return this.setTimeout(handler, 16);
    },
    cancelAnimationFrame(id) {
      timers.delete(id);
    },
    advance(ms) {
      const target = now + Math.max(0, Number(ms) || 0);
      for (;;) {
        let due = null;
        for (const [id, timer] of timers) {
          if (timer.at > target) continue;
          if (due === null || timer.at < due.timer.at) due = { id, timer };
        }
        if (due === null) break;
        timers.delete(due.id);
        now = due.timer.at;
        due.timer.handler();
      }
      now = target;
    },
    pending: () => timers.size,
  };
}

function createDocument() {
  const doc = {
    hidden: false,
    activeElement: null,
    _byId: new Map(),
    _listeners: new Map(),
    createElement(tag) {
      const element = new StubElement(tag);
      element.ownerDocument = doc;
      return element;
    },
    createElementNS(namespaceURI, tag) {
      const element = new StubElement(tag, namespaceURI);
      element.ownerDocument = doc;
      return element;
    },
    createTextNode(text) {
      return new StubText(text);
    },
    createDocumentFragment() {
      return new StubDocumentFragment();
    },
    getElementById(id) {
      return doc._byId.get(id) || null;
    },
    register(element) {
      if (element && element.id) doc._byId.set(element.id, element);
      return element;
    },
    addEventListener(type, handler) {
      if (typeof handler !== 'function') return;
      if (!doc._listeners.has(type)) doc._listeners.set(type, []);
      doc._listeners.get(type).push(handler);
    },
    removeEventListener(type, handler) {
      const list = doc._listeners.get(type);
      if (!list) return;
      doc._listeners.set(type, list.filter((item) => item !== handler));
    },
    dispatchEvent(event) {
      const ev = event && typeof event === 'object' ? event : { type: String(event) };
      if (typeof ev.preventDefault !== 'function') {
        ev.defaultPrevented = false;
        ev.preventDefault = () => {
          ev.defaultPrevented = true;
        };
      }
      ev.target = ev.target || doc;
      ev.currentTarget = doc;
      for (const handler of [...(doc._listeners.get(ev.type) || [])]) handler.call(doc, ev);
      return !ev.defaultPrevented;
    },
  };
  doc.body = doc.createElement('body');
  return doc;
}

export function installDom() {
  const doc = createDocument();
  const clock = createClock();
  const win = {
    setTimeout: (handler, delay) => clock.setTimeout(handler, delay),
    clearTimeout: (id) => clock.clearTimeout(id),
    requestAnimationFrame: (handler) => clock.requestAnimationFrame(handler),
    cancelAnimationFrame: (id) => clock.cancelAnimationFrame(id),
    _listeners: new Map(),
    addEventListener(type, handler) {
      if (typeof handler !== 'function') return;
      if (!this._listeners.has(type)) this._listeners.set(type, []);
      this._listeners.get(type).push(handler);
    },
    removeEventListener(type, handler) {
      const list = this._listeners.get(type);
      if (!list) return;
      this._listeners.set(type, list.filter((item) => item !== handler));
    },
    dispatchEvent(event) {
      const ev = event && typeof event === 'object' ? event : { type: String(event) };
      if (typeof ev.preventDefault !== 'function') {
        ev.defaultPrevented = false;
        ev.preventDefault = () => {
          ev.defaultPrevented = true;
        };
      }
      ev.target = ev.target || win;
      ev.currentTarget = win;
      for (const handler of [...(this._listeners.get(ev.type) || [])]) handler.call(win, ev);
      return !ev.defaultPrevented;
    },
  };
  const previous = {
    document: globalThis.document,
    window: globalThis.window,
    Node: globalThis.Node,
  };
  globalThis.document = doc;
  globalThis.window = win;
  globalThis.Node = StubNode;
  return {
    doc,
    clock,
    win,
    restore() {
      if (previous.document === undefined) delete globalThis.document;
      else globalThis.document = previous.document;
      if (previous.window === undefined) delete globalThis.window;
      else globalThis.window = previous.window;
      if (previous.Node === undefined) delete globalThis.Node;
      else globalThis.Node = previous.Node;
    },
  };
}

// Test helpers -------------------------------------------------------------

export function walk(node, visit) {
  visit(node);
  for (const child of node.childNodes || []) walk(child, visit);
}

export function findAll(root, predicate) {
  const found = [];
  walk(root, (node) => {
    if (node !== root && predicate(node)) found.push(node);
  });
  return found;
}

export function findButton(root, text) {
  return (
    findAll(root, (node) => node.tagName === 'BUTTON' && node.textContent.trim() === text)[0] || null
  );
}

export function click(node) {
  return node.dispatchEvent({ type: 'click' });
}

export function pointerDown(node, button = 0) {
  return node.dispatchEvent({ type: 'pointerdown', button });
}

export function pointerUpOnDocument(doc) {
  return doc.dispatchEvent({ type: 'pointerup' });
}

export function keydown(doc, key, repeat = false) {
  return doc.dispatchEvent({ type: 'keydown', key, repeat });
}

export function keyup(doc, key) {
  return doc.dispatchEvent({ type: 'keyup', key });
}

export async function flush() {
  for (let index = 0; index < 20; index += 1) await Promise.resolve();
  await new Promise((resolve) => setImmediate(resolve));
}
