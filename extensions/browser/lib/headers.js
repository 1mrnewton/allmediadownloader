// The headers of requests, in memory only. They are never stored and never
// logged; when the browser stops the background script they are gone, and the
// next request of a player brings new ones.

/** Sent along with every link. */
const PLAIN = ["referer", "origin", "user-agent"];
/** Sent only for a video the user has clicked to download. */
const SECRET = ["cookie", "authorization"];

const MAX_OPEN = 500;
const MAX_LOADS = 50;
/** The app takes no longer value. */
const MAX_VALUE = 32 * 1024;

export function pick(headers = [], { clicked }) {
  const wanted = clicked ? [...PLAIN, ...SECRET] : PLAIN;
  return headers
    .filter(({ name, value }) => wanted.includes(name.toLowerCase()) && value && value.length <= MAX_VALUE)
    .map(({ name, value }) => ({ name, value }));
}

export class HeaderBook {
  /** Requests without an answer yet, by their id. */
  #open = new Map();
  /** Headers of caught media, by "tab:entry". */
  #kept = new Map();
  /** What is needed of a page load that may become a download, by address. */
  #loads = new Map();

  sent({ requestId, url, method, type, timeStamp, requestHeaders, documentLifecycle }) {
    const before = this.#open.get(requestId);
    // Redirects keep the id: the first address stays, the headers are the last ones.
    this.#open.set(requestId, {
      first: before?.first ?? url,
      at: before?.at ?? timeStamp,
      /** Whether the page was still being loaded ahead of the click. */
      ahead: before?.ahead ?? documentLifecycle === "prerender",
      headers: pick(requestHeaders, { clicked: true }),
    });
    trim(this.#open, MAX_OPEN);
    if (type === "main_frame" || type === "sub_frame" || type === "other") {
      this.#loads.delete(url);
      this.#loads.set(url, {
        method,
        headers: pick(requestHeaders, { clicked: false }),
        signedIn: !!requestHeaders?.some(({ name }) => name.toLowerCase() === "authorization"),
      });
      trim(this.#loads, MAX_LOADS);
    }
  }

  /** Takes a request out: it was answered, or it failed. */
  take(requestId) {
    const request = this.#open.get(requestId);
    this.#open.delete(requestId);
    return request;
  }

  keep(tabId, entryId, headers) {
    this.#kept.set(`${tabId}:${entryId}`, headers);
  }

  of(tabId, entryId) {
    return this.#kept.get(`${tabId}:${entryId}`) ?? [];
  }

  /** Forgets what belongs to entries that are gone. */
  forget(tabId, stay = []) {
    const names = new Set(stay.map((id) => `${tabId}:${id}`));
    for (const name of this.#kept.keys()) {
      if (name.startsWith(`${tabId}:`) && !names.has(name)) this.#kept.delete(name);
    }
  }

  load(url) {
    return this.#loads.get(url);
  }
}

function trim(map, max) {
  if (map.size > max) map.delete(map.keys().next().value);
}
