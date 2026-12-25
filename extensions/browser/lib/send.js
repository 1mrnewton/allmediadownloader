// Handing things over: caught videos, links from the menu, and downloads the
// browser has begun.

import { isProtectedService, web } from "./hosts.js";
import { link } from "./host.js";
import { fileName, keyOf, MAX_URL } from "./media.js";
import { pick } from "./headers.js";
import { isProtected, playerOf } from "./tab.js";

/** A download that began longer ago is one of the browser's list, not a new one. */
const FRESH = 60_000;

export class Sender {
  #api;
  #host;
  #store;
  #settings;
  #book;
  /** Hand-overs under way: a second click waits for the first one's answer. */
  #open = new Map();
  #seen = new Set();

  constructor({ api, host, store, settings, book }) {
    this.#api = api;
    this.#host = host;
    this.#store = store;
    this.#settings = settings;
    this.#book = book;
  }

  /** Hands over a caught video after a click. Resolves with `{ state, message }`. */
  async entry(tabId, entryId) {
    const tab = this.#store.get(tabId);
    const entry = tab?.entries.find((one) => one.id === entryId);
    if (!entry) return { state: "gone" };
    if (!this.#settings.catches(tab.url)) return { state: "off" };
    if (isProtected(tab, entry)) return { state: "protected" };
    // The headers now, the page's title later: they may be gone by then.
    const headers = pick(this.#book.of(tabId, entryId), { clicked: true });
    const { url, kind, frame } = entry;
    return this.#once(tabId, tab, kind === "page" ? url : entry.keys[0], async () => {
      const page = await this.#page(tabId, tab);
      return link({
        url: kind === "page" && frame === 0 ? (page.pageUrl ?? url) : url,
        ...page,
        fileName: kind === "file" ? fileName(url) : null,
        headers,
      });
    });
  }

  /** Hands over what the context menu was opened on. */
  async menu({ linkUrl, srcUrl, mediaType, frameId = 0 }, tabId) {
    const tab = this.#store.open(tabId);
    if (mediaType === "video" || mediaType === "audio") {
      const src = web(srcUrl) ? srcUrl : null;
      const alone = !src && (await this.#api.tabs.sendMessage(tabId, { type: "alone" }, { frameId }).catch(() => false)) === true;
      const player = playerOf(tab, { src, stream: !src, alone }, frameId);
      if (player?.protected) return { state: "protected" };
      if (player && this.#settings.catches(tab.url)) return this.entry(tabId, player.entry.id);
      // Nothing was caught, or catching is off. The user has asked all the same.
      return this.#link(tabId, tab, src ?? tab.url);
    }
    return this.#link(tabId, tab, linkUrl ?? srcUrl);
  }

  async #link(tabId, tab, url) {
    if (!web(url) || url.length > MAX_URL) return { state: "bad_request" };
    if (isProtectedService(url)) return { state: "protected" };
    return this.#once(tabId, tab, keyOf(url), async () => link({ url, ...(await this.#page(tabId, tab)) }));
  }

  /**
   * Sends one link and never the same one twice at a time. If no answer came,
   * the app may have it: then this page can't send it again.
   */
  #once(tabId, tab, key, make) {
    if (tab.unknown.includes(key)) return Promise.resolve({ state: "unknown_outcome" });
    const name = `${tabId} ${key}`;
    if (!this.#open.has(name)) {
      const sending = (async () => {
        const answer = await this.#host.add([await make()]);
        if (answer.error === "unknown_outcome") {
          tab.unknown.push(key);
          if (this.#store.get(tabId) === tab) await this.#store.save(tabId);
        }
        return answer.ok ? { state: "sent" } : { state: answer.error, message: answer.message };
      })().finally(() => this.#open.delete(name));
      this.#open.set(name, sending);
    }
    return this.#open.get(name);
  }

  async #page(tabId, tab) {
    const shown = await this.#api.tabs.get(tabId).catch(() => null);
    const pageUrl = shown?.url ?? tab.url;
    return { pageUrl: web(pageUrl) ? pageUrl : null, pageTitle: shown?.title };
  }

  /**
   * A download of the browser. The app gets the link first, and the browser's
   * own download is stopped only once the app has said yes. In every other
   * case it is not touched.
   */
  async download(item) {
    if (!(await this.#wanted(item))) return false;
    const url = item.finalUrl || item.url;
    const load = this.#book.load(url) ?? this.#book.load(item.url);
    // A form's answer, or a sign-in by header, can't be asked for again by a link.
    if (load && (load.method !== "GET" || load.signedIn)) return false;
    const headers = load ? load.headers : [];
    if (!load && web(item.referrer)) headers.push({ name: "Referer", value: item.referrer });
    const answer = await this.#host.add([
      link({
        url,
        pageUrl: item.referrer,
        // The last part only: the user's folders are nobody's business.
        fileName: item.filename?.split(/[\\/]/).pop(),
        headers,
      }),
    ]);
    if (answer.ok !== true) return false;
    await this.#api.downloads.cancel(item.id).catch(() => {});
    return true;
  }

  async #wanted(item) {
    if (this.#seen.has(item.id)) return false;
    this.#seen.add(item.id);
    if (!this.#settings.takesOver) return false;
    if (item.byExtensionId) return false;
    // Browsers also announce the entries of their list, old and finished ones.
    if (item.state !== "in_progress" || Date.now() - Date.parse(item.startTime) > FRESH) return false;
    if (!web(item.url) || (item.finalUrl && !web(item.finalUrl))) return false;
    if ((item.finalUrl || item.url).length > MAX_URL) return false;
    if (isProtectedService(item.referrer) || isProtectedService(item.url)) return false;
    if (item.incognito && !(await this.#api.extension.isAllowedIncognitoAccess())) return false;
    return true;
  }
}
