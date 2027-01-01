// Handing things over: caught videos, links from the menu, and downloads the
// browser has begun.

import { isProtectedService, web } from "./hosts.js";
import { became, CAUGHT, CHOSEN, DOWNLOAD, link } from "./host.js";
import { fileName, keyOf, MAX_URL } from "./media.js";
import { pick } from "./headers.js";
import { isProtected, isProtectedLink, markProtected, playerOf } from "./tab.js";

/** A download that began longer ago is one of the browser's list, not a new one. */
const FRESH = 60_000;
/** So long the page's scripts have to answer; a page that is stuck does not hold up a click. */
const PATIENCE = 1000;

/** What a link is remembered by. Some sites keep a page's address behind the "#". */
const linkKey = (url) => keyOf(url) + (/^#[!/]/.test(web(url).hash) ? web(url).hash : "");

export class Sender {
  #api;
  #host;
  #store;
  #settings;
  #book;
  #changed;
  /** Hand-overs under way, by link: who wants the same one waits for that answer. */
  #open = new Map();
  #seen = new Set();

  constructor({ api, host, store, settings, book, changed }) {
    this.#api = api;
    this.#host = host;
    this.#store = store;
    this.#settings = settings;
    this.#book = book;
    this.#changed = changed;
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
    await this.#look(tabId, tab);
    if (isProtected(tab, entry)) return { state: "protected" };
    return this.#once([...new Set([linkKey(url), ...(kind === "page" ? [] : entry.keys)])], async () => {
      const page = await this.#page(tabId, tab);
      return link({
        url: kind === "page" && frame === 0 ? (page.pageUrl ?? url) : url,
        kind: CAUGHT,
        ...page,
        fileName: kind === "file" ? fileName(url) : null,
        headers,
      });
    });
  }

  /**
   * Hands over what the context menu was opened on. On a player whose video was
   * caught that is the same as its button.
   */
  async menu({ linkUrl, srcUrl, mediaType, frameId = 0 }, tabId) {
    const tab = this.#store.open(tabId);
    const alone = (await this.#look(tabId, tab)).get(frameId)?.alone === true;
    if (mediaType === "video" || mediaType === "audio") {
      const src = web(srcUrl) ? srcUrl : null;
      const player = playerOf(tab, { src, stream: !src, alone }, frameId);
      if (player?.protected) return { state: "protected" };
      if (player && this.#settings.catches(tab.url)) return this.entry(tabId, player.entry.id);
      // Nothing was caught, or catching is off. The user has asked all the same.
      return this.#link(tabId, tab, src ?? tab.url);
    }
    return this.#link(tabId, tab, linkUrl ?? srcUrl);
  }

  /**
   * Has the page's scripts look at their players right now: one that is
   * protected may have come since they last did. Resolves with the answers, by
   * frame.
   */
  async #look(tabId, tab) {
    const answers = new Map();
    const frames = (await this.#api.webNavigation.getAllFrames({ tabId }).catch(() => null)) ?? [{ frameId: 0 }];
    const asked = frames.map(async ({ frameId }) => {
      const answer = await this.#api.tabs.sendMessage(tabId, { type: "players" }, { frameId }).catch(() => null);
      if (answer) answers.set(frameId, answer);
    });
    let timer;
    await Promise.race([Promise.all(asked), new Promise((late) => (timer = setTimeout(late, PATIENCE)))]);
    clearTimeout(timer);
    let news = false;
    for (const [frameId, { locked }] of answers) {
      for (const one of Array.isArray(locked) ? locked : []) news = markProtected(tab, web(one?.src) ? one.src : null, frameId) || news;
    }
    if (news) await this.#changed(tabId);
    return answers;
  }

  async #link(tabId, tab, url) {
    if (!web(url) || url.length > MAX_URL) return { state: "bad_request" };
    if (isProtectedLink(tab, url)) return { state: "protected" };
    return this.#once([linkKey(url)], async () => link({ url, kind: CHOSEN, ...(await this.#page(tabId, tab)) }));
  }

  /**
   * Sends one link, known by `keys`, and never the same one twice at a time.
   * If no answer came, the app may have it: then it is not sent again, from
   * no page and by no way.
   */
  #once(keys, make) {
    if (this.#store.isUnknown(keys)) return Promise.resolve({ state: "unknown_outcome" });
    const open = keys.find((key) => this.#open.has(key));
    if (open) return this.#open.get(open);
    const sending = (async () => {
      const answer = await this.#host.add([await make()]);
      if (answer.error === "unknown_outcome") await this.#store.addUnknown(keys);
      return became(answer);
    })().finally(() => {
      for (const key of keys) this.#open.delete(key);
    });
    for (const key of keys) this.#open.set(key, sending);
    return sending;
  }

  async #page(tabId, tab) {
    const shown = await this.#api.tabs.get(tabId).catch(() => null);
    const pageUrl = shown?.url ?? tab.url;
    return { pageUrl: web(pageUrl) ? pageUrl : null, pageTitle: shown?.title };
  }

  /**
   * A download of the browser. The app gets the link first, and the browser's
   * own download is stopped only once the app has taken it. In every other
   * case it is not touched.
   */
  async download(item) {
    if (!this.#wanted(item)) return false;
    const url = item.finalUrl || item.url;
    const load = this.#book.load(url) ?? this.#book.load(item.url);
    // A form's answer, or a sign-in by header, can't be asked for again by a link.
    if (load && (load.method !== "GET" || load.signedIn)) return false;
    const headers = load ? load.headers : [];
    if (!load && web(item.referrer)) headers.push({ name: "Referer", value: item.referrer });
    const keys = [...new Set([linkKey(url), linkKey(item.url)])];
    const { state } = await this.#once(keys, async () =>
      link({
        url,
        kind: DOWNLOAD,
        pageUrl: item.referrer,
        // The last part only: the user's folders are nobody's business.
        fileName: item.filename?.split(/[\\/]/).pop(),
        headers,
      }),
    );
    if (state !== "sent") return false;
    await this.#api.downloads.cancel(item.id).catch(() => {});
    return true;
  }

  #wanted(item) {
    if (this.#seen.has(item.id)) return false;
    this.#seen.add(item.id);
    if (!this.#settings.takesOver) return false;
    // Nobody has asked for it, and the app would remember it. What the user may
    // have allowed the extension in private windows changes nothing about that.
    if (item.incognito) return false;
    if (item.byExtensionId) return false;
    // Browsers also announce the entries of their list, old and finished ones.
    if (item.state !== "in_progress" || Date.now() - Date.parse(item.startTime) > FRESH) return false;
    if (!web(item.url) || (item.finalUrl && !web(item.finalUrl))) return false;
    if ((item.finalUrl || item.url).length > MAX_URL) return false;
    if (isProtectedService(item.referrer) || isProtectedService(item.url)) return false;
    // Nothing says which tab a download is of.
    const links = [item.url, item.finalUrl || item.url];
    if (this.#store.entries().some(([, tab]) => links.some((url) => isProtectedLink(tab, url)))) return false;
    return true;
  }
}
