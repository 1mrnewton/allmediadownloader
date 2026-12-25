// The tabs' state. Browsers stop a background script that is idle and start
// it again for the next event, so memory is only a copy of `storage.session`,
// which lives as long as the browser and is not written to disk.

import { newTab } from "./tab.js";

const PREFIX = "tab:";

export class Store {
  #api;
  #tabs = new Map();
  ready;

  constructor(api) {
    this.#api = api;
    this.ready = api.storage.session.get(null).then(
      (stored) => {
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

  remove(tabId) {
    this.#tabs.delete(tabId);
    return this.#api.storage.session.remove(PREFIX + tabId).catch(() => {});
  }
}
