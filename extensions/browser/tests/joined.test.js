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
