// Joins the browser's events to the modules beside this one. Everything the
// browser can wake the background script for is registered here at once,
// before anything is waited for; otherwise the event would be lost.

import { isProtectedService, siteOf, web } from "./hosts.js";
import { HeaderBook } from "./headers.js";
import { Host } from "./host.js";
import { loginOf } from "./login.js";
import { Sender } from "./send.js";
import { Settings } from "./settings.js";
import { Store } from "./store.js";
import * as tabs from "./tab.js";

const MENU = "download";
const BADGE = "#0B7285"; // the light theme's accent, tested against theme.css
const WEB = { urls: ["http://*/*", "https://*/*"] };
const REQUESTS = { ...WEB, types: ["media", "xmlhttprequest", "object", "main_frame", "sub_frame", "other"] };
/** So many pages loaded ahead are remembered; most are never gone to. */
const MAX_EARLY = 10;
const CAUGHT_TYPES = new Set(["media", "xmlhttprequest", "object"]);

export function start(api, navigator) {
  const book = new HeaderBook();
  const host = new Host(api, navigator);
  const settings = new Settings(api);
  const store = new Store(api);
  const sender = new Sender({ api, host, store, settings, book, changed });

  // Events change the tabs one after the other, in the order they came in.
  let last = Promise.all([settings.ready, store.ready]);
  const inOrder = (work) => {
    const done = last.then(work);
    last = done.catch(() => {});
    return done;
  };

  async function changed(tabId) {
    const tab = store.get(tabId);
    if (!tab) return;
    book.forget(tabId, [...tab.entries, ...tab.aside].map((entry) => entry.id));
    const count = tabs.countOf(tab);
    await Promise.all([
      store.save(tabId),
      api.action.setBadgeText({ tabId, text: count ? String(count) : "" }).catch(() => {}),
    ]);
  }

  /** The state of a tab whose page may be watched, or `null`. */
  async function watched(tabId) {
    const tab = await opened(tabId);
    return tab && settings.catches(tab.url) ? tab : null;
  }

  async function opened(tabId) {
    if (!(tabId >= 0)) return null;
    const tab = store.get(tabId);
    if (tab?.url) return tab;
    // The page was there before the extension was.
    const shown = await api.tabs.get(tabId).catch(() => null);
    if (!shown) return null;
    const made = store.open(tabId, shown.url);
    made.url = shown.url ?? null;
    return made;
  }

  /**
   * The tab has a new list. Its scripts may have spoken before that: when the
   * page's address was changed by script, or when the page was loaded already,
   * in the browser's cache or ahead of the click. So they are told whether they
   * have anything to do here, and asked to report everything again.
   */
  async function begun(tabId) {
    await changed(tabId);
    const { url, round, unsure } = store.get(tabId);
    const message = { type: "again", on: settings.catches(url), ...(unsure.length && { round }) };
    api.tabs.sendMessage(tabId, message).catch(() => {});
  }

  function take(tabId, tab, caught, request) {
    const id = tabs.answered(tab, caught);
    if (id !== null && request) book.keep(tabId, id, request.headers);
  }

  // Requests

  const early = new Early();

  const { OnSendHeadersOptions } = api.webRequest;
  api.webRequest.onSendHeaders.addListener(
    (details) => {
      if (details.tabId >= 0) book.sent(details);
    },
    REQUESTS,
    // Chrome shows Referer, Origin and Cookie only with this. Firefox always
    // shows them, does not know the option, and refuses what it does not know.
    ["requestHeaders", ...(OnSendHeadersOptions?.EXTRA_HEADERS ? [OnSendHeadersOptions.EXTRA_HEADERS] : [])],
  );

  api.webRequest.onResponseStarted.addListener(
    (details) => {
      const request = book.take(details.requestId);
      if (!CAUGHT_TYPES.has(details.type)) return;
      // Nearly all requests end here, without a look at the tab.
      const caught = {
        url: details.url,
        first: request?.first,
        method: details.method,
        status: details.statusCode,
        headers: details.responseHeaders,
        script: details.type === "xmlhttprequest",
        frame: details.frameId,
        // Begun before the tab belonged to this very page, it is not an earlier one's.
        at: request && !request.ahead ? request.at : details.timeStamp,
      };
      if (!tabs.worthALook(caught)) return;
      if (details.documentLifecycle === "prerender") return early.add(details.documentId, { caught, request });
      inOrder(async () => {
        const tab = await watched(details.tabId);
        if (!tab) return;
        take(details.tabId, tab, caught, request);
        await changed(details.tabId);
      });
    },
    REQUESTS,
    ["responseHeaders"],
  );

  api.webRequest.onErrorOccurred.addListener((details) => void book.take(details.requestId), REQUESTS);

  // Pages

  // A page loaded ahead of the click is committed twice: then, and when the
  // user goes there. Only then does the tab belong to it.
  api.webNavigation.onCommitted.addListener(({ tabId, frameId, url, timeStamp, documentId, documentLifecycle }) => {
    if (documentLifecycle === "prerender") return;
    inOrder(async () => {
      if (frameId === 0) {
        const tab = store.open(tabId);
        tabs.navigated(tab, url, timeStamp);
        const waiting = early.take(documentId);
        if (settings.catches(url)) {
          for (const { caught, request } of waiting) take(tabId, tab, { ...caught, frame: 0, at: timeStamp }, request);
        }
        await begun(tabId);
      } else if (store.get(tabId) && tabs.frameNavigated(store.get(tabId), frameId, timeStamp)) {
        await changed(tabId);
      }
    });
  });

  api.webNavigation.onHistoryStateUpdated.addListener(({ tabId, frameId, url, timeStamp, documentLifecycle }) => {
    if (frameId !== 0 || documentLifecycle === "prerender") return;
    inOrder(async () => {
      if (tabs.moved(store.open(tabId), url, timeStamp)) await begun(tabId);
    });
  });

  api.tabs.onRemoved.addListener((tabId) => {
    inOrder(async () => {
      book.forget(tabId);
      await store.remove(tabId);
    });
  });

  // Downloads

  api.downloads.onCreated.addListener((item) => {
    // Not in line with the tabs: the app may take its time to start.
    Promise.all([settings.ready, store.ready]).then(() => sender.download(item));
  });

  // Whenever the browser starts, and when the extension is new in it or was
  // switched on again, the app hears that it is there. The popup does the same.
  // A ping starts no app.
  const greet = () => void host.ping();
  api.runtime.onStartup.addListener(greet);
  api.runtime.onInstalled.addListener(greet);
  // Since Chrome 155. Firefox does not have it.
  api.runtime.onEnabled?.addListener(greet);

  // The menu

  api.runtime.onInstalled.addListener(async () => {
    await api.contextMenus.removeAll();
    api.contextMenus.create({
      id: MENU,
      title: "Download with All Media Downloader",
      contexts: ["link", "image", "video", "audio"],
      documentUrlPatterns: WEB.urls,
    });
  });

  api.contextMenus.onClicked.addListener(async (info, shown) => {
    if (info.menuItemId !== MENU || !(shown?.id >= 0)) return;
    await inOrder(() => opened(shown.id));
    const result = await sender.menu(info, shown.id);
    api.tabs.sendMessage(shown.id, { type: "notice", ...result }, { frameId: 0 }).catch(() => {});
  });

  api.action.setBadgeBackgroundColor({ color: BADGE });
  api.action.setBadgeTextColor?.({ color: "#FFFFFF" });

  // Messages of the pages' scripts and of the popup

  api.runtime.onMessage.addListener((message, from, reply) => {
    if (from.id !== api.runtime.id) return false;
    // Only the extension's own pages have its address; a page's script never does.
    const own = from.url?.startsWith(api.runtime.getURL(""));
    const answers = own ? popup : from.tab ? page : {};
    if (!Object.hasOwn(answers, message?.type)) return false;
    answers[message.type](message, from).then(reply, () => reply(null));
    return true;
  });

  const page = {
    async hello(_, { tab }) {
      return { on: !!(await inOrder(() => watched(tab.id))) };
    },
    async media({ items }, { tab, frameId, url }) {
      return inOrder(async () => {
        const state = await watched(tab.id);
        if (!state) return { on: false };
        if (tabs.reported(state, readItems(items), { frame: frameId, url, at: Date.now() })) await changed(tab.id);
        return { on: true };
      });
    },
    // Remembered even where catching is off: it can be switched on again.
    async protected({ src }, { tab, frameId }) {
      return inOrder(async () => {
        const state = await opened(tab.id);
        if (state && tabs.markProtected(state, web(src) ? src : null, frameId)) await changed(tab.id);
        return {};
      });
    },
    async looked({ round }, { tab, frameId }) {
      return inOrder(async () => {
        const state = await opened(tab.id);
        // A frame that was taken out of the page will never answer.
        const frames = await api.webNavigation.getAllFrames({ tabId: tab.id }).catch(() => null);
        if (state && tabs.looked(state, frameId, round, frames?.map((frame) => frame.frameId))) await changed(tab.id);
        return {};
      });
    },
    async player({ src, stream, alone }, { tab, frameId }) {
      return inOrder(async () => {
        const state = await watched(tab.id);
        if (!state) return { state: "off" };
        const player = { src: web(src) ? src : null, stream: stream === true, alone: alone === true };
        const found = tabs.playerOf(state, player, frameId);
        if (!found) return { state: "none" };
        return found.protected ? { state: "protected" } : { state: "ready", id: found.entry.id };
      });
    },
    async download({ id }, { tab }) {
      await last;
      return sender.entry(tab.id, id);
    },
  };

  const popup = {
    async view({ tabId }) {
      const tab = await inOrder(() => opened(tabId));
      const shown = await api.tabs.get(tabId).catch(() => null);
      const on = settings.catches(tab?.url);
      return {
        site: siteOf(tab?.url),
        siteOn: settings.siteOn(tab?.url),
        // Nothing can be downloaded from such a service, so a login would help
        // nobody. And the app would keep one of a private window.
        loginSite: !shown || shown.incognito || isProtectedService(tab?.url) ? null : siteOf(tab?.url),
        ...settings.all,
        rows: on ? tabs.rowsOf(tab, shown?.title) : [],
      };
    },
    async ping() {
      const answer = await host.ping();
      return { running: answer.ok && answer.running === true };
    },
    async show() {
      const answer = await host.show();
      return answer.ok ? { state: "sent" } : { state: answer.error, message: answer.message };
    },
    async download({ tabId, id }) {
      await last;
      return sender.entry(tabId, id);
    },
    /** `site` is what the popup names. The tab may have gone on since. */
    async login({ tabId, site }) {
      const tab = await api.tabs.get(tabId).catch(() => null);
      if (!site || siteOf(tab?.url) !== site) return { state: "moved" };
      // The popup has no button in these two. This is for a message that comes anyway.
      if (tab.incognito) return { state: "private" };
      if (isProtectedService(tab.url)) return { state: "protected" };
      const login = await loginOf(api, tab);
      if (login.state) return login;
      const answer = await host.login(login);
      if (answer.ok) return { state: "asked" };
      return { state: answer.error === "bad_request" ? "broken" : answer.error, message: answer.message };
    },
    async set({ name, on, tabId }) {
      await inOrder(async () => {
        await settings.set(name, on, (await opened(tabId))?.url);
        for (const [id, tab] of store.entries()) {
          if (settings.catches(tab.url) || !(tab.entries.length + tab.aside.length)) continue;
          Object.assign(tab, { entries: [], aside: [], players: {}, pieces: [] });
          await changed(id);
        }
      });
      if (name !== "takeOver") await tell();
      return {};
    },
  };

  /** Tells the scripts in all pages whether they have anything to do. */
  async function tell() {
    for (const { id, url } of await api.tabs.query({})) {
      api.tabs.sendMessage(id, { type: "catch", on: settings.catches(url) }).catch(() => {});
    }
  }
}

/**
 * What pages fetched that the browser loads ahead of the click, by document.
 * In memory only, like the headers that come with it.
 */
class Early {
  #documents = new Map();

  add(documentId, one) {
    if (!documentId) return;
    const all = this.#documents.get(documentId) ?? [];
    this.#documents.set(documentId, all);
    if (all.length < tabs.MAX_ENTRIES) all.push(one);
    if (this.#documents.size > MAX_EARLY) this.#documents.delete(this.#documents.keys().next().value);
  }

  take(documentId) {
    const all = this.#documents.get(documentId) ?? [];
    this.#documents.delete(documentId);
    return all;
  }
}

/** What a page's script says is taken apart and never trusted. */
function readItems(items) {
  if (!Array.isArray(items)) return [];
  return items.slice(0, tabs.MAX_ENTRIES).flatMap((item) => {
    const media = item?.media === "audio" ? "audio" : "video";
    if (item?.stream === true) return [{ stream: true, media }];
    if (!web(item?.src)) return [];
    const height = Number.isInteger(item.height) && item.height > 0 && item.height < 20_000 ? item.height : null;
    return [{ src: item.src, media, height }];
  });
}
