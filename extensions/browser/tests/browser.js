// A stand-in for the browser: the part of its interface that the extension
// uses, with the browser's own rules where they matter: storage holds copies
// of plain data, a background script that is stopped loses its memory and its
// ports, and a native host answers over a port.

import { start } from "../lib/extension.js";

const ID = "abcdefghijklmnopabcdefghijklmnop";

const brands = (...names) => ({ userAgentData: { brands: names.map((brand) => ({ brand, version: "120" })) } });

/** What browsers say about themselves. Of Firefox only the user agent does. */
export const NAVIGATORS = {
  chrome: brands("Not_A Brand", "Chromium", "Google Chrome"),
  edge: brands("Not_A Brand", "Chromium", "Microsoft Edge"),
  firefox: { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:140.0) Gecko/20100101 Firefox/140.0" },
};

/** What a browser calls a site, for the hosts of these tests. */
const siteOf = (url) => `${new URL(url).protocol}//${new URL(url).hostname.split(".").slice(-2).join(".")}`;

/** A cookie as browsers give it. With a dot in front the domain is no host only. */
export const cookie = (domain, name, value = "s3cr3t", more = {}) => ({
  name,
  value,
  domain,
  hostOnly: !domain.startsWith("."),
  path: "/",
  secure: false,
  httpOnly: true,
  session: true,
  sameSite: "lax",
  storeId: "0",
  ...more,
});

class Signal {
  listeners = [];
  addListener(listener) {
    this.listeners.push(listener);
  }
  fire(...values) {
    return this.listeners.map((listener) => listener(...values));
  }
}

function area(changes) {
  const data = new Map();
  return {
    data,
    onChanged: changes,
    async get(key) {
      const all = key === null ? [...data] : [...data].filter(([name]) => name === key);
      return Object.fromEntries(all.map(([name, text]) => [name, JSON.parse(text)]));
    },
    async set(values) {
      for (const [name, value] of Object.entries(values)) data.set(name, JSON.stringify(value));
      changes.fire(Object.fromEntries(Object.keys(values).map((name) => [name, {}])));
    },
    async remove(name) {
      data.delete(name);
    },
  };
}

export class Browser {
  local = area(new Signal());
  session = area(new Signal());
  tabs = new Map();
  /** All that was sent to the native host. */
  sent = [];
  cancelled = [];
  badges = new Map();
  menu = null;
  /** What was sent to the pages' scripts. */
  told = [];
  /** The scripts that run in pages: `{ tabId, frameId, hear }`. */
  scripts = [];
  /** Made up by the tests, as the browser gives them. */
  cookies = [];
  /** The tabs of each cookie store but the first, which has all others. */
  stores = {};
  /** What the user says when a permission is asked for, and what was granted. */
  grants = true;
  granted = new Set();
  /** How often something reached for the cookies without the permission. */
  touched = 0;
  /** Whether the browser is one that knows "extraHeaders". */
  chrome = true;
  navigator = NAVIGATORS.chrome;
  /** The address of the extension's own files. In Firefox it has a number made for this browser alone. */
  get own() {
    return this.navigator === NAVIGATORS.firefox ? "moz-extension://2c127fa4-62c7-7e4f-90e5-472b45eecfdc/" : `chrome-extension://${ID}/`;
  }
  #requests = 0;
  #clock = Date.now();

  /** The app: gets a message, returns the answer, or a string: how the host ended. */
  app = (message) => ({ id: message.id, ok: true, ...(message.type === "ping" ? { running: true, version: "0.1.0" } : {}) });

  constructor({ takeOver, navigator } = {}) {
    if (takeOver) this.local.data.set("settings", JSON.stringify({ takeOver: true }));
    if (navigator) this.navigator = navigator;
    this.start();
    this.api.runtime.onInstalled.fire({ reason: "install" });
    /** What was sent because it is new here. Kept apart: tests look at what follows. */
    this.greeting = this.sent.splice(0);
  }

  /** Starts the background script; everything it had in memory is gone. */
  start() {
    this.api = this.#makeApi();
    start(this.api, this.navigator);
  }

  #makeApi() {
    const browser = this;
    const signals = (...names) => Object.fromEntries(names.map((name) => [name, new Signal()]));
    return {
      runtime: {
        id: ID,
        ...signals("onMessage", "onInstalled", "onStartup", ...(this.chrome ? ["onEnabled"] : [])),
        getManifest: () => ({ manifest_version: 3, version: "0.1.0" }),
        getURL: (path) => browser.own + path,
        lastError: undefined,
        connectNative(name) {
          return browser.#connect(this, name);
        },
      },
      storage: { local: this.local, session: this.session },
      tabs: {
        ...signals("onRemoved"),
        get: async (id) => {
          if (!browser.tabs.has(id)) throw new Error("No tab with id");
          return { id, ...browser.tabs.get(id) };
        },
        query: async () => [...browser.tabs].map(([id, tab]) => ({ id, ...tab })),
        sendMessage: async (id, message, { frameId } = {}) => {
          browser.told.push([id, message]);
          let answer;
          for (const script of browser.scripts) {
            if (script.tabId !== id || (frameId !== undefined && script.frameId !== frameId)) continue;
            script.hear(message, { id: ID }, (reply) => (answer ??= reply));
          }
          return answer;
        },
      },
      webRequest: {
        ...signals("onErrorOccurred"),
        onSendHeaders: Object.assign(new Signal(), {
          addListener(listener, filter, extra) {
            if (!browser.chrome && extra.includes("extraHeaders")) throw new Error("Error processing extraInfoSpec");
            this.listeners.push(listener);
            browser.extra = extra;
          },
        }),
        onResponseStarted: new Signal(),
        ...(this.chrome ? { OnSendHeadersOptions: { REQUEST_HEADERS: "requestHeaders", EXTRA_HEADERS: "extraHeaders" } } : {}),
      },
      webNavigation: {
        ...signals("onCommitted", "onHistoryStateUpdated"),
        getAllFrames: async ({ tabId }) => [
          { frameId: 0 },
          ...browser.scripts.filter((script) => script.tabId === tabId && script.frameId).map(({ frameId }) => ({ frameId })),
        ],
      },
      downloads: { ...signals("onCreated"), cancel: async (id) => void browser.cancelled.push(id) },
      contextMenus: {
        ...signals("onClicked"),
        removeAll: async () => {},
        create: (menu) => {
          browser.menu = menu;
        },
      },
      action: {
        setBadgeText: async ({ tabId, text }) => void browser.badges.set(tabId, text),
        setBadgeBackgroundColor: ({ color }) => {
          browser.badgeColour = color;
        },
        setBadgeTextColor: () => {},
      },
      permissions: {
        request: async ({ permissions }) => {
          if (browser.grants) for (const one of permissions) browser.granted.add(one);
          return browser.grants;
        },
        contains: async ({ permissions }) => permissions.every((one) => browser.granted.has(one)),
      },
      get cookies() {
        if (browser.granted.has("cookies")) return browser.#cookies();
        browser.touched++;
        return new Proxy({}, { get: () => { throw new Error("no permission for cookies"); } });
      },
    };
  }

  /** The cookies as Chrome gives them, with its own rules for what is asked. */
  #cookies() {
    const below = (host, domain) => host === domain || host.endsWith(`.${domain}`);
    const matches = (one, { url, domain, storeId = "0", partitionKey, ...unknown }) => {
      if (Object.keys(unknown).length) throw new Error(`Unexpected property: ${Object.keys(unknown)}`);
      const own = one.domain.replace(/^\./, "");
      if (one.storeId !== storeId) return false;
      // Without a key only those that are in no part.
      if (one.partitionKey && one.partitionKey.topLevelSite !== partitionKey?.topLevelSite) return false;
      if (domain !== undefined && !below(own, domain)) return false;
      if (url === undefined) return true;
      const to = new URL(url);
      const isSent = one.hostOnly ? to.hostname === own : below(to.hostname, own);
      return isSent && to.pathname.startsWith(one.path) && (!one.secure || to.protocol === "https:");
    };
    const storeOf = (tab) => Object.keys(this.stores).find((id) => this.stores[id].includes(tab)) ?? "0";
    return {
      getAll: async (asked) => {
        this.asked.push(asked);
        return this.cookies.filter((one) => matches(one, asked)).map((one) => ({ ...one }));
      },
      getAllCookieStores: async () =>
        ["0", ...Object.keys(this.stores)].map((id) => ({ id, tabIds: [...this.tabs.keys()].filter((tab) => storeOf(tab) === id) })),
      ...(this.chrome && {
        getPartitionKey: async ({ tabId }) => ({ partitionKey: { topLevelSite: siteOf(this.tabs.get(tabId).url), hasCrossSiteAncestor: false } }),
      }),
    };
  }
  /** What was asked of the cookies. */
  asked = [];

  #connect(runtime, name) {
    const port = { onMessage: new Signal(), onDisconnect: new Signal(), open: true };
    const gone = (message) => {
      if (!port.open) return;
      port.open = false;
      runtime.lastError = { message };
      port.onDisconnect.fire(port);
      runtime.lastError = undefined;
    };
    port.disconnect = () => {
      port.open = false;
    };
    port.postMessage = async (message) => {
      this.sent.push(JSON.parse(JSON.stringify({ host: name, message })));
      const answer = await this.app(message);
      if (typeof answer === "string") gone(answer);
      else if (port.open) port.onMessage.fire(answer);
    };
    return port;
  }

  /** Lets the real script run in a stand-in page, as the one of a tab's frame. */
  async join(AllMedia, tabId, page, frameId = 0, dom = page.dom) {
    // The browser gives a page loaded ahead another frame's number once it is shown.
    const script = { tabId, frameId };
    const runtime = {
      id: ID,
      onMessage: { addListener: (hear) => this.scripts.push(Object.assign(script, { hear })) },
      sendMessage: (message) => this.page(tabId, message, { frameId: script.frameId, url: page.location.href }),
    };
    AllMedia.watch(page, runtime, dom);
    await this.settle();
  }

  /** What was sent to the pages' scripts, of one type. */
  toldOf = (type) => this.told.filter(([, message]) => message.type === type);

  /** The messages of one type. */
  messages(type) {
    return this.sent.map(({ message }) => message).filter((message) => message.type === type);
  }

  /** Lets everything that is under way come to an end. */
  async settle() {
    for (let i = 0; i < 5; i++) await new Promise((done) => setTimeout(done, 0));
  }

  now(later = 0) {
    this.#clock += later || 1;
    return this.#clock;
  }

  async visit(tabId, url, title = "A page", { later = 0, ...document } = {}) {
    this.tabs.set(tabId, { url, title });
    this.api.webNavigation.onCommitted.fire({ tabId, frameId: 0, url, timeStamp: this.now(later), ...document });
    await this.settle();
  }

  async move(tabId, url, title = "A page") {
    this.tabs.set(tabId, { url, title });
    this.api.webNavigation.onHistoryStateUpdated.fire({ tabId, frameId: 0, url, timeStamp: this.now(5000) });
    await this.settle();
  }

  /** One request of a page and its answer. */
  async request(tabId, url, options = {}) {
    const { document = {} } = options;
    const { type = "xmlhttprequest", mime = "", size, status = 200, send = {}, answer = {}, frameId = 0, method = "GET", from, later } = options;
    const requestId = String(++this.#requests);
    const common = { requestId, tabId, frameId, type, method, ...document };
    const list = (headers) => Object.entries(headers).map(([name, value]) => ({ name, value }));
    const requestHeaders = list({ Referer: "https://site.test/", "User-Agent": "Test/1.0", Accept: "*/*", ...send });
    if (from) this.api.webRequest.onSendHeaders.fire({ ...common, url: from, timeStamp: this.now(later), requestHeaders });
    this.api.webRequest.onSendHeaders.fire({ ...common, url, timeStamp: this.now(later), requestHeaders });
    this.api.webRequest.onResponseStarted.fire({
      ...common,
      url,
      statusCode: status,
      timeStamp: this.now(),
      responseHeaders: list({ "Content-Type": mime, ...(size === undefined ? {} : { "Content-Length": String(size) }), ...answer }),
    });
    await this.settle();
  }

  async download(item) {
    const whole = {
      id: 1,
      url: "https://files.test/big.iso",
      finalUrl: item.url ?? "https://files.test/big.iso",
      referrer: "https://files.test/list",
      filename: "",
      state: "in_progress",
      incognito: false,
      startTime: new Date().toISOString(),
      ...item,
    };
    this.api.downloads.onCreated.fire(whole);
    await this.settle();
  }

  #message(message, from) {
    return new Promise((resolve) => {
      const heard = this.api.runtime.onMessage.fire(message, { id: ID, ...from }, resolve);
      if (!heard.includes(true)) resolve(undefined);
    });
  }

  /** A message of the script in a page. */
  page(tabId, message, { frameId = 0, url = this.tabs.get(tabId).url } = {}) {
    return this.#message(message, { url, frameId, tab: { id: tabId, ...this.tabs.get(tabId) } });
  }

  popup(tabId, message) {
    return this.#message({ ...message, tabId }, { url: `${this.own}popup.html` });
  }

  rows = async (tabId) => (await this.popup(tabId, { type: "view" })).rows;

  async choose(tabId, info) {
    this.api.contextMenus.onClicked.fire({ menuItemId: this.menu.id, ...info }, { id: tabId });
    await this.settle();
  }
}

/** An app that takes all links but those that `refuses` has a reason against. */
export const without =
  (refuses) =>
  ({ id, type, links }) => {
    if (type !== "add") return { id, ok: true, running: true };
    const left_out = links.flatMap(({ url }, index) => (refuses(url) ? [{ number: index + 1, message: refuses(url) }] : []));
    return { id, ok: true, ...(left_out.length && { left_out }) };
  };

/** The ways in which a hand-over fails, by the error of the contract. */
export const FAILURES = {
  "a missing host": ["Specified native messaging host not found.", "not_running"],
  "a missing host in Firefox": ["No such native application app.allmedia.host", "not_running"],
  "a host that ended": ["Native host has exited.", "unknown_outcome"],
  refused: [{ ok: false, error: "refused", message: "The disk is full." }, "refused"],
  not_running: [{ ok: false, error: "not_running", message: "" }, "not_running"],
  bad_request: [{ ok: false, error: "bad_request", message: "" }, "bad_request"],
  version: [{ ok: false, error: "version", message: "" }, "version"],
  unknown_outcome: [{ ok: false, error: "unknown_outcome", message: "" }, "unknown_outcome"],
  "an error nobody knows": [{ ok: false, error: "tired" }, "unknown_outcome"],
  "a yes that is none": [{ ok: "true" }, "unknown_outcome"],
};

export const failing = (answer) => (message) => (typeof answer === "string" ? answer : { id: message.id, ...answer });
