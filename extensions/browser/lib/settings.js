// The switches of the popup, kept in `storage.local`.

import { siteOf } from "./hosts.js";

const KEY = "settings";
const DEFAULTS = { catchVideos: true, sitesOff: [], takeOver: false };

export class Settings {
  #api;
  #now = { ...DEFAULTS };
  ready;

  constructor(api) {
    this.#api = api;
    this.ready = api.storage.local.get(KEY).then(
      (stored) => this.#read(stored[KEY]),
      () => {},
    );
  }

  #read(stored) {
    this.#now = {
      catchVideos: stored?.catchVideos !== false,
      sitesOff: Array.isArray(stored?.sitesOff) ? stored.sitesOff : [],
      takeOver: stored?.takeOver === true,
    };
  }

  get all() {
    return { catchVideos: this.#now.catchVideos, takeOver: this.#now.takeOver };
  }

  siteOn(url) {
    return !this.#now.sitesOff.includes(siteOf(url));
  }

  /** Whether videos are caught on the page `url`. */
  catches(url) {
    return this.#now.catchVideos && siteOf(url) !== null && this.siteOn(url);
  }

  get takesOver() {
    return this.#now.takeOver;
  }

  async set(name, on, url) {
    const next = { ...this.#now };
    if (name === "catchVideos" || name === "takeOver") next[name] = on === true;
    else if (name === "site" && siteOf(url)) {
      const others = next.sitesOff.filter((site) => site !== siteOf(url));
      next.sitesOff = on === true ? others : [...others, siteOf(url)];
    } else return;
    this.#now = next;
    await this.#api.storage.local.set({ [KEY]: next });
  }
}
