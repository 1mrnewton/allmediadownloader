// A stand-in for a page: the little of the DOM that the button and the popup
// use. Time stands still until `later` is called.

class Node {
  children = [];
  attributes = {};
  dataset = {};
  style = {};
  hidden = false;
  className = "";
  #listeners = [];
  #text = "";

  constructor(document, name) {
    this.document = document;
    this.localName = name;
  }
  get id() {
    return this.attributes.id;
  }
  get textContent() {
    return this.#text + this.children.map((child) => child.textContent).join("");
  }
  set textContent(text) {
    this.children = [];
    this.#text = String(text);
  }
  append(...nodes) {
    for (const node of nodes) {
      const child = typeof node === "string" ? Object.assign(new Node(this.document, "#text"), { textContent: node }) : node;
      child.remove();
      child.parentElement = this;
      this.children.push(child);
    }
  }
  replaceChildren(...nodes) {
    for (const child of this.children) child.parentElement = null;
    this.textContent = "";
    this.append(...nodes);
  }
  remove() {
    if (this.parentElement) this.parentElement.children = this.parentElement.children.filter((child) => child !== this);
    this.parentElement = null;
  }
  get isConnected() {
    return this === this.document.documentElement || !!(this.parentElement ?? this.host)?.isConnected;
  }
  setAttribute(name, value) {
    this.attributes[name] = String(value);
  }
  /** A tree of its own: no selector looks into it, and no event of a player gets out. */
  attachShadow({ mode }) {
    this.shadowMode = mode;
    this.shadow = new Node(this.document, "#shadow");
    this.shadow.host = this;
    return this.shadow;
  }
  get shadowRoot() {
    return this.shadowMode === "open" ? this.shadow : null;
  }
  /** All elements below, in order, that fit "*", "name", ".class" or a list of them. */
  querySelectorAll(selectors) {
    const wanted = selectors.split(",").map((one) => one.trim());
    const fits = (node) =>
      wanted.some((one) => one === "*" ? node.localName[0] !== "#" : (one[0] === "." ? node.className.split(" ").includes(one.slice(1)) : node.localName === one));
    return this.children.flatMap((child) => [...(fits(child) ? [child] : []), ...child.querySelectorAll(selectors)]);
  }
  querySelector(selectors) {
    return this.querySelectorAll(selectors)[0] ?? null;
  }
  getElementsByTagName(name) {
    return this.querySelectorAll(name);
  }
  closest() {
    return null;
  }
  addEventListener(name, listener) {
    this.#listeners.push([name, listener]);
  }
  removeEventListener(name, listener) {
    this.#listeners = this.#listeners.filter(([one, other]) => one !== name || other !== listener);
  }
  fire(name, event = {}) {
    for (const [one, listener] of this.#listeners) if (one === name) listener({ target: this, isTrusted: true, ...event });
  }
  heard = (name) => this.#listeners.filter(([one]) => one === name).length;
}

export class Page {
  now = 1000;
  #timers = new Map();
  #next = 1;
  location = { href: "https://site.test/watch" };
  closed = false;
  observers = [];

  constructor() {
    const page = this;
    const document = (this.document = new Node(null, "#document"));
    document.document = document;
    document.documentElement = new Node(document, "html");
    document.append(document.documentElement);
    Object.assign(document.documentElement, { clientWidth: 1000 });
    document.createElement = (name) => new Node(document, name);
    document.createElementNS = (_, name) => new Node(document, name);
    document.getElementById = (id) => document.querySelectorAll("*").concat(all(document)).find((node) => node.id === id) ?? null;
    document.defaultView = this;
    this.MutationObserver = class {
      constructor(changed) {
        this.changed = changed;
        this.on = false;
        this.roots = [];
        page.observers.push(this);
      }
      observe(root) {
        this.on = true;
        this.roots.push(root);
      }
      disconnect() {
        this.on = false;
        this.roots = [];
      }
    };
  }

  setTimeout = (work, time) => {
    this.#timers.set(this.#next, { work, at: this.now + time });
    return this.#next++;
  };
  clearTimeout = (id) => void this.#timers.delete(id);
  #shows = [];
  addEventListener = (name, listener) => void this.#shows.push([name, listener]);
  show = (event) => this.#shows.forEach(([, listener]) => listener(event));
  close = () => {
    this.closed = true;
  };

  async later(time) {
    const end = this.now + time;
    for (;;) {
      await settle();
      const [id, timer] = [...this.#timers].filter(([, { at }]) => at <= end).sort(([, a], [, b]) => a.at - b.at)[0] ?? [];
      if (!timer) break;
      this.#timers.delete(id);
      this.now = Math.max(this.now, timer.at);
      timer.work();
    }
    this.now = end;
    await settle();
  }

  /** Chrome's interface for shadow roots. */
  dom = { openOrClosedShadowRoot: (element) => element.shadow ?? null };

  player(name, src, { left = 0, top = 0, width = 640, height = 360, parent = this.document.documentElement } = {}) {
    const player = this.document.createElement(name);
    Object.assign(player, {
      currentSrc: src,
      src: "",
      mediaKeys: null,
      getBoundingClientRect: () => ({ left, top, width, height, right: left + width, bottom: top + height }),
    });
    parent.append(player);
    return player;
  }

  /** Something changed in the document, or in the shadow root `root`. */
  changed(root = this.document) {
    for (const observer of this.observers) if (observer.roots.includes(root)) observer.changed();
  }

  async point(clientX, clientY, target = this.document) {
    this.now += 200;
    this.document.fire("pointermove", { clientX, clientY, timeStamp: this.now, target });
    await settle();
  }
}

const all = (node) => node.children.flatMap((child) => [child, ...all(child)]);

export async function settle() {
  for (let i = 0; i < 20; i++) await null;
}

/** Loads the scripts that share one global object, as a page or the popup does. */
export async function load() {
  await import("../content/words.js");
  await import("../content/icons.js");
  await import("../content/theme.js");
  await import("../content/button.js");
  await import("../content.js");
  return globalThis.AllMedia;
}
