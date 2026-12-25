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
