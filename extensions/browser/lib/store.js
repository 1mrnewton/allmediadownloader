// The tabs' state. Browsers stop a background script that is idle and start
// it again for the next event, so memory is only a copy of `storage.session`,
// which lives as long as the browser and is not written to disk.

import { newTab } from "./tab.js";

const PREFIX = "tab:";
const UNKNOWN = "unknown";
/** So many links are remembered whose hand-over ended without an answer. */
const MAX_UNKNOWN = 200;

export class Store {
  #api;
  #tabs = new Map();
  #unknown = [];
  ready;

  constructor(api) {
    this.#api = api;
    this.ready = api.storage.session.get(null).then(
      (stored) => {
        this.#unknown.push(...(stored[UNKNOWN] ?? []));
        for (const [key, tab] of Object.entries(stored)) {
          if (key.startsWith(PREFIX)) this.#tabs.set(Number(key.slice(PREFIX.length)), tab);
        }
      },
      () => {},
    );
  }

  get(tabId) {
    return this.#tabs.get(tabId);
  }

  /** The tab's state, new if there is none. */
  open(tabId, url) {
    if (!this.#tabs.has(tabId)) this.#tabs.set(tabId, newTab(url));
    return this.#tabs.get(tabId);
  }

  entries() {
    return [...this.#tabs.entries()];
  }

  /** Writes the tab. If storage is full the copy in memory still serves. */
  save(tabId) {
    return this.#api.storage.session.set({ [PREFIX + tabId]: this.#tabs.get(tabId) }).catch(() => {});
  }

  /** Whether one of these links was sent and no answer came: the app may have it. */
  isUnknown(keys) {
    return keys.some((key) => this.#unknown.includes(key));
  }

  /** Remembers such a link, for all tabs and until the browser is closed. */
  addUnknown(keys) {
    this.#unknown = [...this.#unknown, ...keys].slice(-MAX_UNKNOWN);
    return this.#api.storage.session.set({ [UNKNOWN]: this.#unknown }).catch(() => {});
  }

  remove(tabId) {
    this.#tabs.delete(tabId);
    return this.#api.storage.session.remove(PREFIX + tabId).catch(() => {});
  }
}
