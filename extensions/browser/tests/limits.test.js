// What the README says the extension gets wrong, held to that. A change that
// makes one of these right is welcome: then the README has one point less.

import { describe, expect, test } from "bun:test";
import { Browser } from "./browser.js";
import { Page, load } from "./dom.js";

const AllMedia = await load();
const HLS = { mime: "application/vnd.apple.mpegurl" };
const LABEL = "Download this video";
const README = await Bun.file(new URL("../README.md", import.meta.url)).text();

const SOON = 4000;
const LATE = 45_000;

async function open() {
  const browser = new Browser();
  await browser.visit(1, "https://site.test/watch");
  const page = new Page();
  await browser.join(AllMedia, 1, page);
  return { browser, page };
}

/** Presses the button of the player at the top and returns the link that went to the app. */
async function press({ browser, page }) {
  await page.point(100, 100);
  await browser.settle();
  const box = page.document.querySelector("allmedia-button").shadow.querySelector(".box");
  expect([box.hidden, box.querySelector("span").textContent]).toEqual([false, LABEL]);
  box.querySelector(".main").fire("click");
  await browser.settle();
  return browser.messages("add").at(-1).links[0].url;
}

/**
 * By the number of the point: the playlists in the order they are asked for,
 * "late" before those that come late; how many entries there are, and which
 * playlist the button sends.
 */
const LAYOUTS = [
  [1, "/v/film late /v/a/index", 2, "/v/a/index"],
  [1, "/v/film late /v/film_1", 2, "/v/film_1"],
  [1, "/v/film-1 late /v/film-1_0", 2, "/v/film-1_0"],
  [1, "/v/film-1 late /v/1/film-1", 2, "/v/1/film-1"],
  [1, "/v/film-1 late /v/hls/film-1/2500/index", 2, "/v/hls/film-1/2500/index"],
  [1, "/v/7 late /v/2500/7", 2, "/v/2500/7"],
  [1, "/v/film late //edge/x/film_720p", 2, "//edge/x/film_720p"],
  [1, "/v/video-1 /v/cats /v/hls/video-1_2500 /v/hls/video-1_5000 late /v/hls/cats_2500 /v/hls/cats_5000", 4, "/v/hls/cats_5000"],
  [2, "/lists/42 /hls/42/720p /hls/42/1080p", 3, "/lists/42"],
  [2, "/lists/42 /hls/42/720p late /hls/42/1080p", 3, "/lists/42"],
  [2, "/lists/42 /hls/42/1 late /hls/42/2", 3, "/hls/42/2"],
  [3, "/film /2500/film /5000/film", 3, "/5000/film"],
  [3, "/film /hls/film/1 late /hls/film/2", 3, "/hls/film/2"],
  [3, "/film /hls/film/1 /hls/film/2", 2, "/film"],
  [4, "/v/film //edge/2500/film", 2, "//edge/2500/film"],
  [4, "/v/index //edge/0/index", 2, "//edge/0/index"],
  [5, "/v/film /v/0", 2, "/v/film"],
  [5, "/v/film /v/0 /v/1", 2, "/v/film"],
  [5, "/v/film /v/0 late /v/1", 3, "/v/1"],
  [6, "/v/film /v/720p/index late /v/trailer/index", 2, "/v/trailer/index"],
  [6, "/v/film /v/720p late /v/en", 2, "/v/en"],
  [7, "/v/film /v/english /v/720p/index", 2, "/v/english"],
  [8, "/v/master /v/2500/master /v/5000/master", 3, "/v/5000/master"],
  [9, "/v/video-1 /v/720p", 2, "/v/720p"],
  [9, "/v/video-1 //edge/720p/index", 2, "//edge/720p/index"],
  [9, "/v/video-1 /v/english/video-1", 2, "/v/english/video-1"],
  [9, "/v/audio-1 //edge/audio-1/720p", 2, "//edge/audio-1/720p"],
  [9, "/v/video1 /v/hls/video1 late /v/hls/video2", 2, "/v/hls/video2"],
  [9, "/v/track-1 /v/720p/index /v/track-2/index", 2, "/v/track-1"],
  [9, "/v/track-1 /v/1/track-1 /v/1/track-2", 2, "/v/1/track-2"],
  [9, "/v/track-1 /v/track-1/track-1 /v/track-2/track-2", 2, "/v/track-2/track-2"],
  [9, "/v/track-1 //edge/x/track-1/index late //edge/x/track-2/index", 2, "//edge/x/track-2/index"],
  [9, "/v/track-1-master /v/1/track-1 /v/1/track-2", 2, "/v/track-1-master"],
  [9, "/v/video1 /v/1/video1 /v/1/video2", 2, "/v/1/video2"],
  [9, "/v/video2 /v/1/video1 /v/1/audio1", 2, "/v/1/video1"],
  [9, "/v/track-1 /v/streams/track-1", 2, "/v/streams/track-1"],
  [9, "/v/track-1 /v/streams/track-1/720p", 2, "/v/track-1"],
  [9, "/v/track-1 /v/streams/track-1/10", 2, "/v/track-1"],
  [9, "/v/track-1 /v/streams/track-1/audio", 2, "/v/track-1"],
  [9, "/v/track-1 /v/streams/lo/track-1 /v/streams/hi/track-1", 3, "/v/streams/hi/track-1"],
  [10, "/hls/1234 /hls/10", 2, "/hls/10"],
  [10, "/v/film /v/film_2500 late /v/film_2", 2, "/v/film_2"],
  [11, "/hls/720p /hls/1080p", 2, "/hls/1080p"],
  [12, "/v/master late /v/film", 1, "/v/master"],
  [12, "/v/stream /v/film", 1, "/v/stream"],
  [13, "/v/cats //edge/x/dogs", 1, "/v/cats"],
  [14, "/v/film /v/720p/index late /v/1080p/index", 1, "/v/film"],
  [14, "/v/film /v/trailer/index", 1, "/v/film"],
  [14, "/v/film-1 /v/cats/film-1", 1, "/v/film-1"],
  [14, "/v/track-1 /v/hls/track-1 /v/hls/track-2", 1, "/v/track-1"],
  [15, "/v/film /v/film-2", 1, "/v/film"],
  [15, "/v/lesson-1 /v/lesson-1-extra", 1, "/v/lesson-1"],
  [15, "/v/film /v/film_1 late /v/film-2", 1, "/v/film"],
  [15, "/v/film late /v/film-2_720p", 1, "/v/film"],
  [16, "/hls/99 /hls/98", 1, "/hls/99"],
  [17, "/v/film late /v/en/film", 1, "/v/film"],
  [17, "/v/film late /v/cats_720p/film", 1, "/v/film"],
  [18, "/v/cats /v/dogs", 2, "/v/cats"],
  [18, "/v/track-1 /v/cats /v/track-1/cats", 2, "/v/track-1"],
];

describe("layouts that are not told apart", () => {
  const section = README.split("## Layouts that are not told apart")[1].split("\n## ")[0];
  const points = [...section.matchAll(/^(\d+)\. ([\s\S]*?)(?=^\d+\. |^\S|(?![\s\S]))/gm)].map(([, number, text]) => [Number(number), text]);

  test("the README's list is the one that is tested", () => {
    expect(points.map(([number]) => number)).toEqual([...new Set(LAYOUTS.map(([number]) => number))]);
    for (const [number, urls] of LAYOUTS) {
      const [, text] = points.find(([one]) => one === number);
      for (const url of urls.split(" ")) if (url !== "late") expect([number, url, text.includes(`\`${url}\``)]).toEqual([number, url, true]);
    }
  });

  test.each(LAYOUTS)("%d: %s", async (_, urls, count, sent) => {
    const full = (path) => new URL(`${path}.m3u8`.replace("//edge/", "https://edge.test/"), "https://cdn.test").href;
    const both = await open();
    both.page.player("video", "blob:https://site.test/1");
    let later = 0;
    for (const url of urls.split(" ")) {
      if (url === "late") {
        later = LATE;
        continue;
      }
      await both.browser.request(1, full(url), { ...HLS, later });
      later = SOON;
    }
    expect([Number(both.browser.badges.get(1)), await press(both)]).toEqual([count, full(sent)]);
  });
});

describe("other limits that no other test shows", () => {
  test("the button is never put into the element that fills the screen", async () => {
    const both = await open();
    both.page.document.fullscreenElement = both.page.document.createElement("div");
    both.page.document.documentElement.append(both.page.document.fullscreenElement);
    both.page.player("video", "blob:https://site.test/1", { parent: both.page.document.fullscreenElement });
    await both.browser.request(1, "https://cdn.test/v/film.m3u8", HLS);
    await press(both);
    expect(both.page.document.querySelector("allmedia-button").parentElement).toBe(both.page.document.documentElement);
  });

  test("a player that was never put into the document is not known as protected", async () => {
    const { browser, page } = await open();
    const player = page.player("video", "blob:https://site.test/1");
    player.remove();
    player.mediaKeys = {};
    await browser.request(1, "https://cdn.test/v/film.m3u8", HLS);
    await page.later(1000);
    await browser.settle();
    const rows = await browser.rows(1);
    expect(rows.map((row) => row.protected)).toEqual([false]);
    await browser.popup(1, { type: "download", id: rows[0].id });
    expect(browser.messages("add")[0].links[0].url).toBe("https://cdn.test/v/film.m3u8");
  });

  test("a stream that plays on under a new address, with no playlist asked for again, stands for its page", async () => {
    const { browser, page } = await open();
    page.player("video", "blob:https://site.test/1");
    await browser.request(1, "https://cdn.test/v/film.m3u8", HLS);
    await page.later(60_000);
    page.location.href = "https://site.test/watch?chat";
    await browser.move(1, page.location.href);
    await page.later(1000);
    await browser.settle();
    expect(await press({ browser, page })).toBe("https://site.test/watch?chat");
  });
});
