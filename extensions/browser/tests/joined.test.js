// The real script of a page and the real background script, joined by the
// stand-ins: what goes wrong between the two shows only here.

import { describe, expect, test } from "bun:test";
import { Browser } from "./browser.js";
import { Page, load } from "./dom.js";

const AllMedia = await load();
const HLS = { mime: "application/vnd.apple.mpegurl" };
const LABEL = "Download this video";

/** A tab with the page's script running in it. */
async function open(url = "https://site.test/watch") {
  const browser = new Browser();
  await browser.visit(1, url);
  const page = new Page();
  page.location.href = url;
  await browser.join(AllMedia, 1, page);
  const both = {
    browser,
    page,
    async later(time) {
      await page.later(time);
      await browser.settle();
    },
    /** Moves the pointer and returns what the button says. */
    async point(x, y) {
      await page.point(x, y);
      await browser.settle();
      const box = page.document.querySelector("allmedia-button")?.shadow.querySelector(".box");
      return box && !box.hidden ? box.querySelector("span").textContent : null;
    },
    async press() {
      page.document.querySelector("allmedia-button").shadow.querySelector(".main").fire("click");
      await browser.settle();
    },
    links: () => browser.messages("add").map((message) => message.links[0].url),
  };
  return both;
}

const DRM = "DRM-protected, can’t be downloaded";

/** Asks for every row of the popup and for the button's video; nothing may be sent. */
async function nothingGoes({ browser, point }) {
  const rows = await browser.rows(1);
  expect(rows.length).toBeGreaterThan(0);
  for (const { id, protected: locked } of rows) {
    expect(locked).toBe(true);
    expect(await browser.popup(1, { type: "download", id })).toEqual({ state: "protected" });
  }
  expect(await point(100, 100)).toBe(DRM);
  await browser.choose(1, { mediaType: "video", srcUrl: "blob:https://site.test/1" });
  expect(browser.sent).toEqual([]);
}

/** So long the box shows what became of the menu. */
const NOTICE = 4000;

describe("a protected video stays protected", () => {
  /** A page whose player has asked for a key; with or without keys of its own by now. */
  async function locked({ keys = true } = {}) {
    const tab = await open("https://site.test/watch?v=1");
    const player = tab.page.player("video", "blob:https://site.test/1");
    await tab.browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    if (keys) player.mediaKeys = {};
    tab.page.document.fire("encrypted", { target: player });
    await tab.later(600);
    await nothingGoes(tab);
    return { ...tab, player };
  }

  for (const keys of [true, false]) {
    test(`when the page comes back out of the browser's cache, keys ${keys}`, async () => {
      const tab = await locked({ keys });
      const { browser, page, later } = tab;
      const [script] = browser.scripts.splice(0);
      await browser.visit(1, "https://other.test/");
      browser.scripts.push(script);
      await browser.visit(1, "https://site.test/watch?v=1");
      await browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
      await nothingGoes(tab);
      page.show({ persisted: true });
      await later(600);
      await nothingGoes(tab);
    });
  }

  test("when the page speaks before the browser says that it is back", async () => {
    const tab = await locked();
    tab.page.show({ persisted: true });
    await tab.browser.visit(1, "https://site.test/watch?v=1");
    await tab.later(600);
    await nothingGoes(tab);
  });

  test("where catching was off when the page came back", async () => {
    const tab = await locked();
    await tab.browser.popup(1, { type: "set", name: "catchVideos", on: false });
    await tab.browser.visit(1, "https://site.test/watch?v=1");
    await tab.later(600);
    await tab.browser.popup(1, { type: "set", name: "catchVideos", on: true });
    await tab.later(600);
    await nothingGoes(tab);
  });

  test("when its key was reported before the new address was", async () => {
    const { browser, page, later, point } = await open("https://site.test/watch?v=1");
    const player = page.player("video", "blob:https://site.test/1");
    await later(600);
    page.location.href = "https://site.test/watch?v=2";
    player.currentSrc = "blob:https://site.test/2";
    player.mediaKeys = {};
    page.document.fire("encrypted", { target: player });
    await later(600);
    await browser.move(1, "https://site.test/watch?v=2");
    // Before the page has looked again, too.
    await browser.request(1, "https://cdn.test/2/master.m3u8", HLS);
    await nothingGoes({ browser, point });
    await later(600);
    await nothingGoes({ browser, point });
    await browser.request(1, "https://cdn.test/3/master.m3u8", HLS);
    await nothingGoes({ browser, point });
  });

  test("after a restart of the background script in between", async () => {
    const tab = await locked();
    await tab.browser.move(1, "https://site.test/watch?v=2");
    tab.browser.start();
    await tab.browser.request(1, "https://cdn.test/2/master.m3u8", HLS);
    await nothingGoes(tab);
    await tab.later(600);
    await nothingGoes(tab);
  });

  test("but the next page of the same site can be free", async () => {
    const { browser, page, player, later, point, press, links } = await locked();
    page.location.href = "https://site.test/watch?v=2";
    await browser.move(1, "https://site.test/watch?v=2");
    player.remove();
    page.player("video", "blob:https://site.test/2");
    await later(NOTICE);
    await browser.request(1, "https://cdn.test/2/master.m3u8", HLS);
    expect(await point(110, 100)).toBe(LABEL);
    await press();
    expect(links()).toEqual(["https://cdn.test/2/master.m3u8"]);
  });

  test("and what was caught of the protected one just before is still not offered there", async () => {
    const { browser, page, player, later } = await locked();
    player.remove();
    browser.api.webNavigation.onHistoryStateUpdated.fire({ tabId: 1, frameId: 0, url: "https://site.test/2", timeStamp: browser.now() });
    await browser.settle();
    page.location.href = "https://site.test/2";
    await later(600);
    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([true]);
  });

  test("a frame that is gone is not waited for", async () => {
    const { browser, page, later } = await open("https://site.test/watch?v=1");
    const frame = new Page();
    await browser.join(AllMedia, 1, frame, 7);
    frame.document.fire("encrypted", { target: frame.player("video", "blob:https://embed.test/1") });
    await browser.settle();
    await browser.move(1, "https://site.test/watch?v=2");
    await browser.request(1, "https://cdn.test/2/master.m3u8", HLS);
    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([true]);
    browser.scripts = browser.scripts.filter((script) => script.frameId !== 7);
    page.location.href = "https://site.test/watch?v=2";
    await later(600);
    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([false]);
  });

  test("an answer to an earlier question does not count", async () => {
    const { browser } = await locked();
    await browser.move(1, "https://site.test/watch?v=2");
    await browser.move(1, "https://site.test/watch?v=3");
    await browser.request(1, "https://cdn.test/3/master.m3u8", HLS);
    await browser.page(1, { type: "looked", round: 1 });
    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([true]);
  });
});

describe("a player inside a shadow root", () => {
  /** An element of the page with a player in its shadow root. */
  function hidden(page, { name = "my-player", mode = "closed", parent, src = "blob:https://site.test/1" } = {}) {
    const host = page.document.createElement(name);
    (parent ?? page.document.documentElement).append(host);
    const root = host.attachShadow({ mode });
    return { host, root, player: page.player("video", src, { parent: root }) };
  }

  for (const [name, options] of Object.entries({
    "a closed one": {},
    "an open one": { mode: "open" },
    "an open one of an ordinary element": { name: "div", mode: "open" },
  })) {
    test(`is known as protected by its event, in ${name}`, async () => {
      const tab = await open();
      const { root, player } = hidden(tab.page, options);
      tab.page.changed();
      await tab.later(600);
      await tab.browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
      root.fire("encrypted", { target: player });
      await tab.browser.settle();
      await nothingGoes(tab);
    });
  }

  test("is found in a root within a root, and by its keys alone", async () => {
    const tab = await open();
    const { root } = hidden(tab.page);
    root.replaceChildren();
    hidden(tab.page, { parent: root }).player.mediaKeys = {};
    tab.page.changed();
    await tab.later(600);
    await tab.browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    await nothingGoes(tab);
  });

  test("is found in Firefox, which has the root on the element", async () => {
    const browser = new Browser();
    await browser.visit(1, "https://site.test/watch");
    const page = new Page();
    await browser.join(AllMedia, 1, page, 0, undefined);
    const { host, root, player } = hidden(page, { name: "div" });
    host.openOrClosedShadowRoot = root;
    player.mediaKeys = {};
    page.changed();
    await page.later(600);
    await browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    expect(await browser.rows(1)).toMatchObject([{ protected: true }]);
  });

  test("that came without a change of the document is seen before anything is sent", async () => {
    const tab = await open();
    await tab.later(600);
    await tab.browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    hidden(tab.page).player.mediaKeys = {};
    const [{ id }] = await tab.browser.rows(1);
    expect(await tab.browser.popup(1, { type: "download", id })).toEqual({ state: "protected" });
    await nothingGoes(tab);
    expect(tab.browser.badges.get(1)).toBe("");
  });

  for (const name of ["div", "section", "span", "main"]) {
    test(`that is a closed one of a <${name}> is seen before anything is sent, by the popup and by the menu`, async () => {
      for (const way of ["popup", "menu"]) {
        const tab = await open();
        // One closed root in another, both of ordinary elements.
        const { root } = hidden(tab.page, { name });
        root.replaceChildren();
        hidden(tab.page, { name, parent: root }).player.mediaKeys = {};
        tab.page.changed();
        await tab.later(600);
        await tab.browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
        const [{ id }] = await tab.browser.rows(1);
        if (way === "popup") expect(await tab.browser.popup(1, { type: "download", id })).toEqual({ state: "protected" });
        else await tab.browser.choose(1, { mediaType: "video", srcUrl: "blob:https://site.test/1" });
        expect(tab.browser.sent).toEqual([]);
        // From now on it is known like any other.
        await tab.later(NOTICE);
        await nothingGoes(tab);
      }
    });
  }

  test("that a click has found is listened to from then on", async () => {
    const tab = await open();
    const { root, player } = hidden(tab.page, { name: "div" });
    await tab.browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    const [{ id }] = await tab.browser.rows(1);
    expect(await tab.browser.popup(1, { type: "download", id })).toEqual({ state: "sent" });
    tab.browser.sent.length = 0;
    root.fire("encrypted", { target: player });
    await tab.browser.settle();
    await tab.later(600);
    await nothingGoes(tab);
  });

  test("costs Chrome no question for an ordinary element until there is a click, and none for others", async () => {
    const { browser, page, later } = await open();
    const asked = [];
    const { openOrClosedShadowRoot } = page.dom;
    page.dom.openOrClosedShadowRoot = (element) => (asked.push(element.localName), openOrClosedShadowRoot(element));
    for (const name of ["div", "a", "table", "my-player"]) page.document.documentElement.append(page.document.createElement(name));
    page.changed();
    await later(600);
    expect(asked).toEqual(["my-player"]);
    await browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    asked.length = 0;
    await browser.popup(1, { type: "download", id: (await browser.rows(1))[0].id });
    expect(asked).toEqual(["div", "my-player"]);
  });

  test("is seen by the menu where catching is off", async () => {
    const { browser, page } = await open();
    await browser.popup(1, { type: "set", name: "catchVideos", on: false });
    hidden(page).player.mediaKeys = {};
    await browser.choose(1, { mediaType: "video", srcUrl: "blob:https://site.test/1" });
    expect(browser.told.at(-1)).toEqual([1, { type: "notice", state: "protected" }]);
    expect(browser.sent).toEqual([]);
  });

  test("has the button like any other, and one observer is enough", async () => {
    const { browser, page, later, point, press, links } = await open();
    const { host, root } = hidden(page, { src: "" });
    page.changed();
    await later(600);
    // The page puts the player in only now; just the root changes.
    root.replaceChildren();
    page.player("video", "blob:https://site.test/2", { parent: root });
    page.changed(root);
    await later(600);
    await browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    expect(await point(100, 100)).toBe(LABEL);
    await press();
    expect(links()).toEqual(["https://cdn.test/1/master.m3u8"]);
    expect(page.observers).toHaveLength(1);
    host.remove();
    await later(3000);
    expect(await point(120, 100)).toBeNull();
  });

  test("that is set up late is found when the pointer comes to it", async () => {
    const { browser, page, later } = await open();
    await later(600);
    await browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    const { host } = hidden(page);
    const label = async (x) => {
      await page.point(x, 100, host);
      await browser.settle();
      return page.document.querySelector("allmedia-button")?.shadow.querySelector("span").textContent ?? null;
    };
    expect(await label(100)).toBeNull();
    await later(600);
    expect(await label(110)).toBe(LABEL);
  });

  test("a page that is stuck does not hold up a click", async () => {
    const { browser } = await open();
    await browser.request(1, "https://cdn.test/1/master.m3u8", HLS);
    const { sendMessage } = browser.api.tabs;
    browser.api.tabs.sendMessage = (id, message, to) => (message.type === "players" ? new Promise(() => {}) : sendMessage(id, message, to));
    const [{ id }] = await browser.rows(1);
    expect(await browser.popup(1, { type: "download", id })).toEqual({ state: "sent" });
  });
});

describe("a page that the browser loads ahead of the click", () => {
  const VIDEO = "https://video.test/watch";
  const AHEAD = { documentId: "ahead", documentLifecycle: "prerender" };

  /** A search page with the video's page loaded behind it. */
  async function ahead(browser = new Browser()) {
    await browser.visit(1, "https://search.test/", "Search");
    browser.api.webNavigation.onCommitted.fire({ tabId: 1, frameId: 5, url: VIDEO, timeStamp: browser.now(), ...AHEAD });
    const page = new Page();
    page.location.href = VIDEO;
    page.document.prerendering = true;
    await browser.join(AllMedia, 1, page, 5);
    page.player("video", "blob:https://video.test/1");
    await page.later(600);
    return { browser, page };
  }

  const start = (page) => {
    page.document.prerendering = false;
    page.document.fire("prerenderingchange");
  };
  const show = async (browser) => {
    browser.scripts[0].frameId = 0;
    await browser.visit(1, VIDEO, "The film", { documentId: "ahead", documentLifecycle: "active" });
  };

  test("adds nothing to the page in front of it", async () => {
    const { browser, page } = await ahead();
    await browser.request(1, "https://cdn.test/v/master.m3u8", { ...HLS, frameId: 5, document: AHEAD });
    browser.api.webNavigation.onHistoryStateUpdated.fire({ tabId: 1, frameId: 0, url: `${VIDEO}?1`, timeStamp: browser.now(), ...AHEAD });
    await page.later(600);
    expect(await browser.rows(1)).toEqual([]);
    expect((await browser.popup(1, { type: "view" })).site).toBe("search.test");
    expect(browser.badges.get(1)).toBe("");
  });

  for (const first of ["the script", "the browser"]) {
    test(`has its video once it is shown, if ${first} speaks first`, async () => {
      const { browser, page } = await ahead();
      if (first === "the script") {
        start(page);
        await page.later(600);
        await show(browser);
      } else {
        page.document.prerendering = false;
        await show(browser);
        start(page);
      }
      await page.later(600);
      await browser.settle();
      expect(await browser.rows(1)).toMatchObject([{ title: "The film", facts: { stream: true } }]);
      expect(browser.badges.get(1)).toBe("1");
      await page.point(100, 100);
      await browser.settle();
      page.document.querySelector("allmedia-button").shadow.querySelector(".main").fire("click");
      await browser.settle();
      expect(browser.messages("add")[0].links[0].url).toBe(VIDEO);
    });
  }

  test("tells of a key that was asked for ahead, if the browser speaks first", async () => {
    const { browser, page } = await ahead();
    page.document.fire("encrypted", { target: page.document.querySelector("video") });
    await page.later(10);
    await show(browser);
    start(page);
    await page.later(600);
    await browser.request(1, "https://cdn.test/v/master.m3u8", HLS);
    expect(await browser.rows(1)).toMatchObject([{ protected: true }]);
  });

  test("keeps the manifest it fetched before, with its headers", async () => {
    const { browser, page } = await ahead();
    await browser.request(1, "https://cdn.test/v/master.m3u8", { ...HLS, frameId: 5, document: AHEAD });
    await browser.request(1, "https://cdn.test/x/master.m3u8", { ...HLS, frameId: 6, document: { ...AHEAD, documentId: "another" } });
    start(page);
    await show(browser);
    await page.later(600);
    await browser.settle();
    const rows = await browser.rows(1);
    expect(rows).toHaveLength(1);
    await browser.popup(1, { type: "download", id: rows[0].id });
    const [link] = browser.messages("add")[0].links;
    expect(link.url).toBe("https://cdn.test/v/master.m3u8");
    expect(link.headers).not.toEqual([]);
  });

  test("has the manifest that was answered only once it was shown", async () => {
    const { browser, page } = await ahead();
    const request = { requestId: "slow", tabId: 1, type: "xmlhttprequest", method: "GET", url: "https://cdn.test/v/master.m3u8" };
    browser.api.webRequest.onSendHeaders.fire({ ...request, frameId: 5, timeStamp: browser.now(), requestHeaders: [], ...AHEAD });
    start(page);
    await show(browser);
    browser.api.webRequest.onResponseStarted.fire({
      ...request,
      frameId: 0,
      timeStamp: browser.now(),
      statusCode: 200,
      responseHeaders: [{ name: "Content-Type", value: HLS.mime }],
      ...AHEAD,
      documentLifecycle: "active",
    });
    await page.later(600);
    await browser.settle();
    await browser.popup(1, { type: "download", id: (await browser.rows(1))[0].id });
    expect(browser.messages("add")[0].links[0].url).toBe("https://cdn.test/v/master.m3u8");
  });

  test("goes by the switch of its own site, not of the page before", async () => {
    for (const [off, rows] of [["https://search.test/", 1], [VIDEO, 0]]) {
      const browser = new Browser();
      await browser.visit(1, off);
      await browser.popup(1, { type: "set", name: "site", on: false });
      const { page } = await ahead(browser);
      await browser.request(1, "https://cdn.test/v/master.m3u8", { ...HLS, frameId: 5, document: AHEAD });
      // It asks while the tab still counts as the search page.
      start(page);
      await page.later(10);
      await show(browser);
      await page.later(600);
      await browser.settle();
      expect(await browser.rows(1)).toHaveLength(rows);
      expect(page.observers[0].on).toBe(rows === 1);
    }
  });
});

describe("streams and players", () => {
  test("with two players and two streams there is no button, and the popup has both", async () => {
    const { browser, page, later, point, links } = await open();
    page.player("video", "blob:https://site.test/1");
    page.player("video", "blob:https://site.test/2", { top: 400 });
    await browser.request(1, "https://cdn.test/a/master.m3u8", HLS);
    await browser.request(1, "https://cdn.test/b/master.m3u8", HLS);
    await later(600);
    expect(await point(100, 100)).toBeNull();
    expect(await point(100, 500)).toBeNull();
    for (const { id } of await browser.rows(1)) await browser.popup(1, { type: "download", id });
    expect(links()).toEqual(["https://cdn.test/a/master.m3u8", "https://cdn.test/b/master.m3u8"]);
  });

  test("with two players and one stream there is none either: it may be the other's", async () => {
    const { browser, page, point } = await open();
    page.player("video", "blob:https://site.test/1");
    page.player("video", "blob:https://site.test/2", { top: 400 });
    await browser.request(1, "https://cdn.test/a/master.m3u8", HLS);
    expect(await point(100, 100)).toBeNull();
    expect(await point(100, 500)).toBeNull();
  });

  test("two players without a manifest stand for their page", async () => {
    const { page, later, point, press, links } = await open();
    page.player("video", "blob:https://site.test/1");
    page.player("video", "blob:https://site.test/2", { top: 400 });
    await later(600);
    expect(await point(100, 100)).toBe(LABEL);
    await press();
    expect(links()).toEqual(["https://site.test/watch"]);
  });

  test("the only player has the stream asked for last", async () => {
    const { browser, page, point, press, links } = await open();
    page.player("video", "blob:https://site.test/1");
    // A tag with an address of its own takes nothing from it.
    page.player("video", "https://cdn.test/clip.mp4", { top: 400 });
    await browser.request(1, "https://cdn.test/a/master.m3u8", HLS);
    await browser.request(1, "https://cdn.test/b/master.m3u8", HLS);
    expect(await point(100, 100)).toBe(LABEL);
    await press();
    expect(links()).toEqual(["https://cdn.test/b/master.m3u8"]);
  });

  test("and its master, where the qualities lie in another folder", async () => {
    const { browser, page, point, press, links } = await open();
    page.player("video", "blob:https://site.test/1");
    for (const path of ["lists/42.m3u8", "hls/42/720p.m3u8", "hls/42/audio.m3u8"]) await browser.request(1, `https://cdn.test/${path}`, HLS);
    expect(await point(100, 100)).toBe(LABEL);
    await press();
    expect(links()).toEqual(["https://cdn.test/lists/42.m3u8"]);
  });
});

describe("one player, and what it asks for", () => {
  /** Requests `urls`, each `gap` ms after the one before; returns the number of entries and the button's link. */
  async function play(urls, gap = 300) {
    const { browser, page, point, press, links } = await open();
    page.player("video", "blob:https://site.test/1");
    for (const url of urls) await browser.request(1, new URL(url, "https://cdn.test").href, { ...HLS, later: gap });
    const badge = browser.badges.get(1);
    expect(await point(100, 100)).toBe(LABEL);
    await press();
    return [badge, new URL(links()[0]).pathname];
  }
  const LATER = 10 * 60_000;

  test.each([
    ["/live/master.m3u8", "/live/out_0.m3u8", "/live/out_1.m3u8"],
    ["/live/master.m3u8", "/live/stream_0.m3u8", "/live/stream_1.m3u8"],
    ["/live/master.m3u8", "/live/0.m3u8", "/live/1.m3u8"],
    ["/live/master.m3u8", "/live/playlist.m3u8"],
    ["/live/master.m3u8", "/live/9f8e7d6c5b4a39281706f5e4d3c2b1a0.m3u8"],
    ["/live/manifest.m3u8", "/live/en.m3u8", "/live/1234.m3u8"],
    ["/live/cats-master.m3u8", "/live/cats-1080p.m3u8", "/live/cats-audio.m3u8"],
    ["/v/film.m3u8", "/v/film_1200.m3u8", "/v/film_2500.m3u8"],
    ["/v/film.m3u8", "/v/film/720p/index.m3u8", "/v/film/1080p/index.m3u8"],
    ["/v/playlist.m3u8", "/v/chunklist_w1234567_b1628000.m3u8", "/v/chunklist_w1234567_b2628000.m3u8"],
    ["/v/index.m3u8", "/v/index-f1-v1-a1.m3u8", "/v/index-f2-v1-a1.m3u8"],
    ["/v/index.m3u8", "/v/a81f/index.m3u8", "/v/b72e/index.m3u8"],
    ["/v/master.m3u8", "/v/1080p/manifest.m3u8", "/v/720p/manifest.m3u8"],
    ["/x.ism/manifest(format=m3u8-aapl)", "/x.ism/QualityLevels(1128472)/Manifest(video,format=m3u8-aapl)"],
  ])("%s is one video with all its qualities, now and later", async (...urls) => {
    expect(await play(urls)).toEqual(["1", urls[0]]);
    expect(await play(urls, LATER)).toEqual(["1", urls[0]]);
  });

  test("a master on one host with its qualities on another, for as long as the stream lasts", async () => {
    const token = (letter) => `https://edge.test/v1/playlist/${letter.repeat(60)}.m3u8`;
    const urls = ["/channel/foo.m3u8", token("a")];
    expect(await play(urls)).toEqual(["1", urls[0]]);
    // The playlist is renewed every few seconds, and at some time the quality changes.
    expect(await play([...urls, ...Array(10).fill(token("a")), token("b"), token("b")], 4000)).toEqual(["1", urls[0]]);
  });

  test.each([
    ["/hls/cats-1080p.m3u8", "/hls/dogs-1080p.m3u8"],
    ["/hls/cats-1042.m3u8", "/hls/dogs-2087.m3u8"],
    ["/hls/trailer.m3u8", "/hls/movie-2024.m3u8"],
    ["/hls/trailer.m3u8", "/hls/trailer-2024.m3u8"],
    ["/hls/trailer.m3u8", "/hls/movie-1080p.m3u8"],
    ["/hls/intro.m3u8", "/hls/48213.m3u8"],
    ["/videos/intro.m3u8", "/videos/film/master.m3u8"],
    ["/videos/intro.m3u8", "/videos/film/index.m3u8"],
    ["/hls/cats-master.m3u8", "/hls/dogs-1080p.m3u8"],
    ["/hls/cats.m3u8", "https://other.test/hls/dogs.m3u8"],
    ["/hls/720p.m3u8", "/hls/1080p.m3u8"],
  ])("%s and, minutes later, %s are two videos", async (one, other) => {
    expect(await play([one, other], LATER)).toEqual(["2", new URL(other, "https://cdn.test").pathname]);
  });

  test("where neither place nor name tells, the first of two at once goes before", async () => {
    expect(await play(["/lists/42.m3u8", "/streams/x9.m3u8"])).toEqual(["2", "/lists/42.m3u8"]);
    expect(await play(["/v/1/index.m3u8", "/v/2/index.m3u8"])).toEqual(["2", "/v/2/index.m3u8"]);
    // Three videos, each a while after the one before.
    expect(await play(["/a.m3u8", "/b.m3u8", "/c.m3u8"], 11_000)).toEqual(["3", "/c.m3u8"]);
  });
});
