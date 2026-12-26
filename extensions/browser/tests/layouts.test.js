// Where servers put the playlists of one video, and that they count as one
// video whenever the player asks for them. The layouts are examples made up
// for these tests; nothing here is fetched from anywhere.

import { describe, expect, test } from "bun:test";
import { Browser } from "./browser.js";
import { Page, load } from "./dom.js";

const AllMedia = await load();
const HLS = { mime: "application/vnd.apple.mpegurl" };
const LABEL = "Download this video";
const HOME = "https://cdn.test";
const EDGE = "https://edge.test";

const SOON = 300;
const GAPS = [SOON, 45_000, 10 * 60_000];

/**
 * The time limit, in milliseconds, of the tests that play many layouts. Every
 * step of a page waits for timers, and a busy machine is late with each. One
 * test should need a second at most: this only ends one that hangs.
 */
const HANGS = 60_000;

const token = (seed) => seed.repeat(15);

/** What servers call three videos, where all playlists of both lie in one folder. */
const IDS = {
  film: ["film1", "film2", "film3"],
  number: ["1001", "2002", "3003"],
  "short id": ["a81f22c", "b72e11d", "c63d00e"],
  "random name": ["aB3x9Kd2", "cD4y8Le3", "eF5z7Mf4"],
  "word and short number": ["film-1", "film-2", "film-3"],
  "word and number": ["video-1001", "video-2002", "video-3003"],
  uuid: ["0b9a1c5e-7d3f-4a2b-8c6d-1e2f3a4b5c6d", "f1e2d3c4-b5a6-4978-8695-a4b3c2d1e0f9", "3c4d5e6f-1a2b-4c3d-9e8f-7a6b5c4d3e2f"],
  "long id": [token("9f8e"), token("7d6c"), token("5b4a")],
};
/** With a size behind the name in each of the usual ways. */
const SIZES = [["_720p", "_1080p"], ["_720", "_1080"], ["-720p", "-1080p"]];
const FLAT = Object.fromEntries(
  Object.entries(IDS).flatMap(([name, ids]) =>
    SIZES.map((sizes) => [`${name} and ${sizes[0]} in one folder`, (n) => ["", ...sizes].map((size) => `/v/${ids[n - 1]}${size}.m3u8`)]),
  ),
);

/**
 * Each makes the video number `n` (1 to 3): its master, then two qualities.
 * A video of the first list is known by names and places at any time.
 */
const NAMED = {
  ...FLAT,
  "out_0": (n) => [`/${n}/live/master.m3u8`, `/${n}/live/out_0.m3u8`, `/${n}/live/out_1.m3u8`],
  "stream_0": (n) => [`/${n}/live/master.m3u8`, `/${n}/live/stream_0.m3u8`, `/${n}/live/stream_1.m3u8`],
  "bare counts": (n) => [`/${n}/live/master.m3u8`, `/${n}/live/0.m3u8`, `/${n}/live/1.m3u8`],
  "tokens beside a master": (n) => [`/${n}/live/master.m3u8`, `/${n}/live/${token("9f8e")}.m3u8`, `/${n}/live/${token("7d6c")}.m3u8`],
  "a language and a number": (n) => [`/${n}/live/manifest.m3u8`, `/${n}/live/en.m3u8`, `/${n}/live/1234.m3u8`],
  "the video's name in all": (n) => [`/live/cats${n}-master.m3u8`, `/live/cats${n}-1080p.m3u8`, `/live/cats${n}-audio.m3u8`],
  "bitrates behind the name": (n) => [`/v/film${n}.m3u8`, `/v/film${n}_1200.m3u8`, `/v/film${n}_2500.m3u8`],
  "a size behind a master": (n) => [`/v/7${n}/master.m3u8`, `/v/7${n}/master_720p.m3u8`, `/v/7${n}/master_1080p.m3u8`],
  "a folder of the video's name": (n) => [`/v/film${n}.m3u8`, `/v/film${n}/720p/index.m3u8`, `/v/film${n}/1080p/index.m3u8`],
  "chunklists": (n) => [`/${n}/v/playlist.m3u8`, `/${n}/v/chunklist_w1234567_b1628000.m3u8`, `/${n}/v/chunklist_w1234567_b2628000.m3u8`],
  "index-f1": (n) => [`/${n}/v/index.m3u8`, `/${n}/v/index-f1-v1-a1.m3u8`, `/${n}/v/index-f2-v1-a1.m3u8`],
  "index in short ids": (n) => [`/${n}/v/index.m3u8`, `/${n}/v/a81f/index.m3u8`, `/${n}/v/b72e/index.m3u8`],
  "all called master or manifest": (n) => [`/${n}/v/master.m3u8`, `/${n}/v/1080p/manifest.m3u8`, `/${n}/v/720p/manifest.m3u8`],
  "the video's name in folders of bitrates": (n) => [`/v/film-${n}.m3u8`, `/v/2500/film-${n}.m3u8`, `/v/5000/film-${n}.m3u8`],
  "the video's name in lo and hi": (n) => [`/v/film-${n}.m3u8`, `/v/lo/film-${n}.m3u8`, `/v/hi/film-${n}.m3u8`],
  "the video's name in a language and a size": (n) => [`/v/film-${n}.m3u8`, `/v/en/film-${n}.m3u8`, `/v/720p/film-${n}.m3u8`],
  "video-1 in folders of bitrates": (n) => [`/v/video-${n}.m3u8`, `/v/2500/video-${n}.m3u8`, `/v/5000/video-${n}.m3u8`],
  "folders of sizes below video-1": (n) => [`/v/7${n}/video-1.m3u8`, `/v/7${n}/720p/index.m3u8`, `/v/7${n}/1080p/index.m3u8`],
  "numbered pictures below video1": (n) => [`/v/7${n}/video1.m3u8`, `/v/7${n}/video_1/index.m3u8`, `/v/7${n}/video_2/index.m3u8`],
  "a picture and a sound below video1": (n) => [`/v/7${n}/video1.m3u8`, `/v/7${n}/video_1/index.m3u8`, `/v/7${n}/audio_1/index.m3u8`],
  "pictures from 0 below Video1": (n) => [`/v/7${n}/Video1.m3u8`, `/v/7${n}/video_0/index.m3u8`, `/v/7${n}/video_1/index.m3u8`],
  "video1 with sizes in a folder video-1": (n) => [`/v/7${n}/video1.m3u8`, `/v/7${n}/video-1/720p/index.m3u8`, `/v/7${n}/video-1/1080p/index.m3u8`],
  "renditions below a numbered name": (n) => [`/v/7${n}/film-1.m3u8`, `/v/7${n}/rendition_0/index.m3u8`, `/v/7${n}/rendition_1/index.m3u8`],
  "bitrates in brackets": (n) => [
    `/x${n}.ism/manifest(format=m3u8-aapl)`,
    `/x${n}.ism/QualityLevels(1128472)/Manifest(video,format=m3u8-aapl)`,
    `/x${n}.ism/QualityLevels(2128472)/Manifest(video,format=m3u8-aapl)`,
  ],
};

/** Here the first quality is known only because it follows its master at once. */
const TIMED = {
  "one letter for a folder": (n) => [`/v${n}/main.m3u8`, `/v${n}/a/prog_index.m3u8`, `/v${n}/b/prog_index.m3u8`],
  "random names in folders of sizes": (n) => [
    `/ext/1${n}/pu/pl/kQzXbWnYpLmRtVsA.m3u8`,
    `/ext/1${n}/pu/pl/avc1/480x270/Zr8TqLw2NcVb5YxD.m3u8`,
    `/ext/1${n}/pu/pl/avc1/1280x720/mHjGfDsAqWeRtYuI.m3u8`,
  ],
  "lo and hi": (n) => [`/v/7${n}/film.m3u8`, `/v/7${n}/lo/a1.m3u8`, `/v/7${n}/hi/b2.m3u8`],
  "tracks below a numbered name": (n) => [`/v/7${n}/film-1.m3u8`, `/v/7${n}/track-1/index.m3u8`, `/v/7${n}/track-2/index.m3u8`],
  "bitrates below a track in a folder": (n) => [`/v/7${n}/track-1.m3u8`, `/v/7${n}/streams/track-1/128/index.m3u8`, `/v/7${n}/streams/track-1/256/index.m3u8`],
  "bitrates behind a track in a folder": (n) => [`/v/7${n}/track-1.m3u8`, `/v/7${n}/streams/track-1_128.m3u8`, `/v/7${n}/streams/track-1_256.m3u8`],
  "a master called quality-1 and renditions": (n) => [`/v/7${n}/quality-1.m3u8`, `/v/7${n}/renditions/720p/quality-1.m3u8`, `/v/7${n}/renditions/1080p/quality-1.m3u8`],
  "renditions beside a numbered master": (n) => [`/v/7${n}/film-1-master.m3u8`, `/v/7${n}/rendition_0.m3u8`, `/v/7${n}/rendition_1.m3u8`],
  "counted folders": (n) => [`/v/7${n}/film.m3u8`, `/v/7${n}/1/list.m3u8`, `/v/7${n}/2/list.m3u8`],
  "numbers beside a playlist": (n) => [`/v/7${n}/playlist.m3u8`, `/v/7${n}/1234.m3u8`, `/v/7${n}/5678.m3u8`],
  "numbers beside an index": (n) => [`/v/7${n}/index.m3u8`, `/v/7${n}/1234.m3u8`, `/v/7${n}/5678.m3u8`],
  "a master in the root": (n) => [`https://v${n}.test/master.m3u8`, `https://v${n}.test/stream_0/playlist.m3u8`, `https://v${n}.test/stream_1/playlist.m3u8`],
  "a folder put in between": (n) => [`/uu${n}/10s/film.m3u8`, `/uu${n}/8f14e45f/10s/rendition.m3u8`, `/uu${n}/c9f0f895/10s/rendition.m3u8`],
  "a token for a name on another host": (n) => [`/channel/foo${n}.m3u8`, `${EDGE}/v1/playlist/${token(`a${n}`)}.m3u8`, `${EDGE}/v1/playlist/${token(`b${n}`)}.m3u8`],
  "a token for a folder on another host": (n) => [`/8412${n}.m3u8`, `${EDGE}/${token(`a${n}`)}/rendition.m3u8`, `${EDGE}/${token(`b${n}`)}/rendition.m3u8`],
  "a word beside a size": (n) => [`/${n}7/film.m3u8`, `/${n}7/720p/index.m3u8`, `/${n}7/source/index.m3u8`],
  "a size beside a word": (n) => [`/${n}7/film.m3u8`, `/${n}7/original/index.m3u8`, `/${n}7/720p/index.m3u8`],
  "a word behind the name": (n) => [`/v/film${n}.m3u8`, `/v/film${n}_720p.m3u8`, `/v/film${n}_source.m3u8`],
  "a word for a name": (n) => [`/v/7${n}/film.m3u8`, `/v/7${n}/720p.m3u8`, `/v/7${n}/auto.m3u8`],
  "v5 and a1": (n) => [`/7${n}/main.m3u8`, `/7${n}/v5/prog_index.m3u8`, `/7${n}/a1/prog_index.m3u8`],
  "a word beside a size on another host": (n) => [`/vod/12${n}.m3u8`, `${EDGE}/${n}7/720p60/index.m3u8`, `${EDGE}/${n}7/source/index.m3u8`],
  "a master in a folder of a word": (n) => [`/x/12${n}/master.m3u8`, `${EDGE}/x/12${n}/720p/master.m3u8`, `${EDGE}/x/12${n}/source/master.m3u8`],
  "a token and a size for folders on another host": (n) => [`/m/8412${n}.m3u8`, `${EDGE}/${token(`a${n}`)}/720p/index.m3u8`, `${EDGE}/${token(`b${n}`)}/1080p/index.m3u8`],
  "numbered hosts": (n) => [`/m/8412${n}.m3u8`, `https://edge1.test/${n}/720p.m3u8`, `https://edge2.test/${n}/1080p.m3u8`],
  "chunked beside a size on another host": (n) => [`/vod/20${n}.m3u8`, `${EDGE}/ab_${n}/chunked/index-dvr.m3u8`, `${EDGE}/ab_${n}/720p60/index-dvr.m3u8`],
  "a word nobody knows beside a size on another host": (n) => [`/vod/20${n}.m3u8`, `${EDGE}/ab_${n}/finest/index-dvr.m3u8`, `${EDGE}/ab_${n}/720p60/index-dvr.m3u8`],
  "only the sound on another host": (n) => [`/vod/20${n}.m3u8`, `${EDGE}/ab_${n}/720p60/index-dvr.m3u8`, `${EDGE}/ab_${n}/audio_only/index-dvr.m3u8`],
  "a master of a size on another host": (n) => [`/x/12${n}/master.m3u8`, `${EDGE}/x/12${n}/master_720.m3u8`, `${EDGE}/x/12${n}/master_1080.m3u8`],
  "a master in a folder of a size on another host": (n) => [`/x/12${n}/master.m3u8`, `${EDGE}/x/12${n}/720p/master.m3u8`, `${EDGE}/x/12${n}/1080p/master.m3u8`],
};

const whole = (urls) => urls.map((url) => new URL(url, HOME).href);

const TABLE = [
  ...Object.entries(NAMED).flatMap(([name, make]) => GAPS.flatMap((first) => GAPS.map((second) => [name, first, second, make]))),
  ...Object.entries(TIMED).flatMap(([name, make]) => GAPS.map((second) => [name, SOON, second, make])),
];

async function open(browser, frameId = 0) {
  const page = new Page();
  await browser.join(AllMedia, 1, page, frameId);
  return {
    page,
    /** Points at the player there, presses its button, and returns the link that went to the app. */
    async press(top = 0) {
      await page.point(100, top + 100);
      await browser.settle();
      const box = page.document.querySelector("allmedia-button").shadow.querySelector(".box");
      expect([box.hidden, box.querySelector("span").textContent]).toEqual([false, LABEL]);
      const before = browser.messages("add").length;
      box.querySelector(".main").fire("click");
      await browser.settle();
      await page.later(3000);
      expect(browser.messages("add")).toHaveLength(before + 1);
      return browser.messages("add").at(-1).links[0].url;
    },
  };
}

/** The links of all entries, as the popup sends them. */
async function listed(browser) {
  const before = browser.messages("add").length;
  for (const { id } of await browser.rows(1)) await browser.popup(1, { type: "download", id });
  return browser.messages("add").slice(before).map(({ links }) => links[0].url).sort();
}

async function tab() {
  const browser = new Browser();
  await browser.visit(1, "https://site.test/watch");
  return browser;
}

describe("one video", () => {
  test.concurrent.each(TABLE)("%s, the first quality after %d ms and the second after %d", async (_, first, second, make) => {
    const browser = await tab();
    const { page, press } = await open(browser);
    page.player("video", "blob:https://site.test/1");
    const [master, one, other] = whole(make(1));
    await browser.request(1, master, HLS);
    await browser.request(1, one, { ...HLS, later: first });
    await browser.request(1, other, { ...HLS, later: second });
    // Back to the first one, as adaptive players do.
    await browser.request(1, one, { ...HLS, later: second });
    expect(browser.badges.get(1)).toBe("1");
    expect(await press()).toBe(master);
  });
});

describe("two videos on one page", () => {
  test.concurrent.each(TABLE)("%s, played by two scripts in one frame, after %d ms and %d", async (_, first, second, make) => {
    const browser = await tab();
    const { page } = await open(browser);
    for (const top of [0, 400]) page.player("video", `blob:https://site.test/${top}`, { top });
    const videos = [whole(make(1)), whole(make(2))];
    for (const [step, later] of [0, first, second].entries()) {
      await browser.request(1, videos[0][step], { ...HLS, later });
      await browser.request(1, videos[1][step], HLS);
    }
    expect(browser.badges.get(1)).toBe("2");
    expect(await listed(browser)).toEqual(videos.map(([master]) => master).sort());
  });

  test.concurrent.each(TABLE)("%s, played by two tags, after %d ms and %d", async (_, first, second, make) => {
    const browser = await tab();
    const { page, press } = await open(browser);
    const videos = [whole(make(1)), whole(make(2))];
    videos.forEach(([master], i) => page.player("video", master, { top: i * 400 }));
    for (const [master, one] of videos) {
      await browser.request(1, master, { ...HLS, type: "media" });
      await browser.request(1, one, { ...HLS, type: "media", later: first });
    }
    for (const [, , other] of videos) await browser.request(1, other, { ...HLS, type: "media", later: second });
    expect(browser.badges.get(1)).toBe("2");
    expect([await press(0), await press(400)]).toEqual(videos.map(([master]) => master));
  });

  test.concurrent.each(TABLE)("%s, played by scripts in two frames, after %d ms and %d", async (_, first, second, make) => {
    const browser = await tab();
    const videos = [whole(make(1)), whole(make(2))];
    const frames = [await open(browser, 4), await open(browser, 7)];
    for (const { page } of frames) page.player("video", "blob:https://site.test/1");
    // Both at the same time.
    for (const [step, later] of [0, first, second].entries()) {
      await browser.request(1, videos[0][step], { ...HLS, frameId: 4, later });
      await browser.request(1, videos[1][step], { ...HLS, frameId: 7 });
    }
    expect(browser.badges.get(1)).toBe("2");
    expect([await frames[0].press(), await frames[1].press()]).toEqual(videos.map(([master]) => master));
  });

  test.concurrent.each(TABLE)("%s, one after the other in one player, after %d ms and %d", async (_, first, second, make) => {
    const browser = await tab();
    const { page, press } = await open(browser);
    page.player("video", "blob:https://site.test/1");
    const videos = [whole(make(1)), whole(make(2))];
    for (const [master, one, other] of videos) {
      await browser.request(1, master, { ...HLS, later: 60_000 });
      await browser.request(1, one, { ...HLS, later: first });
      await browser.request(1, other, { ...HLS, later: second });
    }
    expect(browser.badges.get(1)).toBe("2");
    // The player has the one that came last.
    expect(await press()).toBe(videos[1][0]);
    expect(await listed(browser)).toEqual(videos.map(([master]) => master).sort());
  });
});

test("two players in one frame, with a word for a quality behind the names", async () => {
  const browser = await tab();
  const { page } = await open(browser);
  for (const top of [0, 400]) page.player("video", `blob:https://site.test/${top}`, { top });
  for (const [tail, later] of [["", 0], ["_720p", SOON], ["_source", 45_000]]) {
    for (const name of ["film-1", "film-2"]) await browser.request(1, `${HOME}/v/${name}${tail}.m3u8`, { ...HLS, later: name === "film-1" ? later : 10 });
  }
  expect(await listed(browser)).toEqual(whole(["/v/film-1.m3u8", "/v/film-2.m3u8"]));
});

/** From the start of one video to the start of the next. */
const NEXT = [4000, 10 * 60_000];
const THREE = [...Object.entries(NAMED), ...Object.entries(TIMED)].flatMap(([name, make]) =>
  NEXT.flatMap((second) => NEXT.map((third) => [name, second, third, make])),
);

describe("three videos, one after the other in one player", () => {
  test.concurrent.each(THREE)("%s, the second after %d ms and the third after %d", async (_, second, third, make) => {
    const browser = await tab();
    const { page, press } = await open(browser);
    page.player("video", "blob:https://site.test/1");
    const videos = [1, 2, 3].map((n) => whole(make(n)));
    for (const [i, [master, one, other]] of videos.entries()) {
      await browser.request(1, master, { ...HLS, later: [0, second - 2 * SOON, third - 2 * SOON][i] });
      await browser.request(1, one, { ...HLS, later: SOON });
      await browser.request(1, other, { ...HLS, later: SOON });
      expect(browser.badges.get(1)).toBe(String(i + 1));
      expect(await press()).toBe(master);
    }
    expect(await listed(browser)).toEqual(videos.map(([master]) => master).sort());
  });

  test.concurrent.each([
    ["1001", "2002", "3003", "4004"],
    ["aB3x9Kd2", "cD4y8Le3", "eF5z7Mf4", "gH6w6Ng5"],
    ["a81f22c", "b72e11d", "c63d00e", "d54c99f"],
  ])("a feed without a master, of which the first two came quickly: %s, %s, %s, %s", async (...ids) => {
    for (const folder of ["/hls", "/hd", "/video", "/v2"]) {
      const urls = ids.map((id) => `${folder}/${id}.m3u8`);
      for (const count of [3, 4]) expect(await play(urls.slice(0, count), 4000, 60_000, 60_000)).toEqual([count, whole(urls)[count - 1]]);
    }
  }, HANGS);
});

describe("a feed whose numbers get shorter goes on to the next video", () => {
  const feeds = [["105", "99"], ["1234", "99"], ["1001", "998"], ["101", "100", "99"]].flatMap((ids) =>
    [SOON, 4000, ...GAPS.slice(1)].map((gap) => [ids, gap]),
  );
  test.concurrent.each(feeds)("%j, each after %d ms", async (ids, gap) => {
    const bare = ids.map((id) => `/hls/${id}.m3u8`);
    expect(await play(bare, ...ids.map(() => gap))).toEqual([ids.length, HOME + bare.at(-1)]);
    // The same with masters, each with a quality in a folder elsewhere or below.
    for (const folder of ["/hls/", "/m/"]) {
      const urls = ids.flatMap((id) => [`/m/${id}.m3u8`, `${folder}${id}/720p.m3u8`]);
      const gaps = ids.flatMap(() => [SOON, gap]);
      expect((await play(urls, ...gaps))[1]).toBe(HOME + urls.at(-2));
    }
  }, HANGS);
});

test("a single digit beside a longer number is a quality of it", async () => {
  for (const counts of [["0", "1", "2"], ["3", "1"], ["01", "02"], ["f1", "f2", "a1"]]) {
    const urls = ["1234", ...counts].map((name) => `/hls/${name}.m3u8`);
    expect((await play(urls, SOON, SOON, SOON))[1]).toBe(HOME + urls[0]);
  }
});

test("a master on another host is a second video, also below a version's folder", async () => {
  for (const second of [`${EDGE}/v/8/master.m3u8`, `${EDGE}/api/v2/master.m3u8`]) {
    for (const gap of GAPS) expect(await play(["/v/7/master.m3u8", second], gap)).toEqual([2, second]);
  }
});

/** The entries, and the link of the button of the page's only player, after `urls` were asked for with these gaps between them. */
async function play(urls, ...gaps) {
  const browser = await tab();
  const { page, press } = await open(browser);
  page.player("video", "blob:https://site.test/1");
  for (const [i, url] of whole(urls).entries()) await browser.request(1, url, { ...HLS, later: i ? gaps[i - 1] : 0 });
  return [Number(browser.badges.get(1)), await press()];
}

describe("a second video beside a master with a known quality is one of its own", () => {
  test.each([
    ["a folder of another name", "/videos/intro.m3u8", "/videos/intro/720p.m3u8", "/videos/film/index.m3u8"],
    ["the next number, without a size", "/v/film1.m3u8", "/v/film1_720p.m3u8", "/v/film2.m3u8"],
    ["the next number, with a size", "/v/film1.m3u8", "/v/film1_720p.m3u8", "/v/film2_720p.m3u8"],
    ["the next number, beside a master", "/v/film1-master.m3u8", "/v/film1-720p.m3u8", "/v/film2.m3u8"],
    ["the next number, with the qualities below", "/v/film1.m3u8", "/v/720p/film1.m3u8", "/v/film2.m3u8"],
    ["the next number, in folders of sizes", "/v/film1.m3u8", "/v/720p/film1.m3u8", "/v/720p/film2.m3u8"],
    ["the next number on the other host", "/m/film1.m3u8", `${EDGE}/v/film1/720p.m3u8`, `${EDGE}/v/film2/720p.m3u8`],
    ["a name without the known one's size", "/m/7.m3u8", `${EDGE}/v/film1_720p.m3u8`, `${EDGE}/v/film2.m3u8`],
    ["the next short number, with a size", "/v/film-1.m3u8", "/v/film-1_720p.m3u8", "/v/film-2_720p.m3u8"],
    ["the next short number, in folders of bitrates", "/v/film-1.m3u8", "/v/2500/film-1.m3u8", "/v/5000/film-2.m3u8"],
    ["the next short number, in a folder of its own", "/v/film-1.m3u8", "/v/film-1/720p.m3u8", "/v/film-2/720p.m3u8"],
    ["the next untitled one, in folders of sizes", "/v/video-1.m3u8", "/v/720p/video-1.m3u8", "/v/720p/video-2.m3u8"],
    ["the same name and a number with a size", "/v/film.m3u8", "/v/film_720p.m3u8", "/v/film-2_720p.m3u8"],
    ["another name", "/videos/intro.m3u8", "/videos/intro_720p.m3u8", "/videos/film_720p.m3u8"],
    ["another number", "/videos/film.m3u8", "/videos/film_720.m3u8", "/videos/film-2.m3u8"],
    ["another number, beside a bare bitrate", "/v/film.m3u8", "/v/film_2500.m3u8", "/v/film-2.m3u8"],
    ["another number and a bare bitrate", "/v/film.m3u8", "/v/film_2500.m3u8", "/v/film-2_2500.m3u8"],
    ["a name where the known one has a size", "/v/film.m3u8", "/v/720p/index.m3u8", "/v/trailer/index.m3u8"],
    ["a name where the known one has a word", "/v/film.m3u8", "/v/source/index.m3u8", "/v/trailer/index.m3u8"],
    ["a1 where the known one has a size", "/v/film.m3u8", "/v/720p/index.m3u8", "/v/a1/index.m3u8"],
    ["a name where the known one has a number", "/v/film.m3u8", "/v/1/list.m3u8", "/v/trailer/list.m3u8"],
    ["a name beside numbers", "/v/playlist.m3u8", "/v/1234.m3u8", "/v/trailer.m3u8"],
    ["a master below the first", "/v/film.m3u8", "/v/1/list.m3u8", "/v/2/master.m3u8"],
    ["a master in the known one's place", "/v/film.m3u8", `${EDGE}/v/7/index.m3u8`, `${EDGE}/v/8/master.m3u8`],
    ["the same place in another folder", "/v/77/index.m3u8", "/v/77/720p/index.m3u8", "/v/78/720p/index.m3u8"],
    ["another folder on the other host", "/m/1.m3u8", `${EDGE}/cats/720p.m3u8`, `${EDGE}/dogs/720p.m3u8`],
    ["two other numbers on the other host", "/m/1.m3u8", `${EDGE}/7/1/x.m3u8`, `${EDGE}/8/2/x.m3u8`],
    ["another host", "/m/1.m3u8", `${EDGE}/7/720p.m3u8`, "https://far.test/7/1080p.m3u8"],
    ["a name in the root", "/master.m3u8", "/stream_0/playlist.m3u8", "/film/playlist.m3u8"],
  ])("%s", async (_, master, known, second) => {
    for (const gap of GAPS.slice(1)) expect(await play([master, known, second], SOON, gap)).toEqual([2, whole([second])[0]]);
  });
});

test("a small bitrate beside bigger ones is a sound track, in whichever order they come", async () => {
  for (const tails of [["2500", "64", "5000"], ["64", "2500", "96"], ["2500", "5000", "96"]]) {
    const urls = ["film", ...tails.map((tail) => `film_${tail}`)].map((name) => `/v/${name}.m3u8`);
    for (const gap of [SOON, 4000]) expect(await play(urls, gap, gap, gap)).toEqual([1, HOME + urls[0]]);
  }
});

test("after a film with bare bitrates comes the next, with bitrates of its own", async () => {
  const urls = ["film", "film_2500", "film_5000", "film-2", "film-2_2500"].map((name) => `/v/${name}.m3u8`);
  for (const next of [4000, 10 * 60_000]) expect(await play(urls, SOON, 45_000, next, SOON)).toEqual([2, `${HOME}/v/film-2.m3u8`]);
});

describe("a master whose name ends in a number", () => {
  test.each([
    [["/v/film-1.m3u8", "/v/2500/film-1.m3u8", "/v/5000/film-1.m3u8"]],
    [["/v/lesson-3.m3u8", "/v/lo/lesson-3.m3u8", "/v/hi/lesson-3.m3u8"]],
    [["/v/77/film-1.m3u8", "/v/77/rendition_0/index.m3u8", "/v/77/rendition_1/index.m3u8"]],
    [["/v/big-buck-bunny-2.m3u8", "/v/hls/2500/big-buck-bunny-2.m3u8", "/v/hls/5000/big-buck-bunny-2.m3u8"]],
  ])("%j are one video", async (urls) => {
    for (const first of GAPS) for (const second of GAPS) expect(await play(urls, first, second)).toEqual([1, HOME + urls[0]]);
  });

  test.each([
    [["/v/track-1.m3u8", "/v/hls/track-1.m3u8", "/v/hls/track-2.m3u8"]],
    [["/v/track-1.m3u8", "/v/audio/track-1/index.m3u8", "/v/audio/track-2/index.m3u8"]],
    [["/v/quality-1.m3u8", "/v/hls/quality-1.m3u8", "/v/hls/quality-2.m3u8"]],
    [["/v/quality-1.m3u8", "/v/quality_1/index.m3u8", "/v/quality_2/index.m3u8"]],
    [["/v/rendition-1.m3u8", "/v/rendition_1/rendition-1_1.m3u8", "/v/rendition_2/rendition-1_2.m3u8"]],
  ])("that may as well count its tracks: %j", async (urls) => {
    for (const second of GAPS) expect(await play(urls, SOON, second)).toEqual([1, HOME + urls[0]]);
  });

  const COUNTED = ["streams", "renditions", "encoded", "cmaf"].flatMap((word) =>
    ["track-1", "quality-1", "rendition-1", "profile-2", "film-1"].flatMap((name) => [SOON, 45_000].map((second) => [name, word, second])),
  );
  test.concurrent.each(COUNTED)("that may as well count its tracks: %s, with qualities in a folder called %s, the second after %d ms", async (name, word, second) => {
    for (const make of [(q) => `${name}/${q}/index`, (q) => `${name}/${q}`, (q) => `${name}_${q}`, (q) => `${name}/${name}_${q}`, (q) => `${q}/${name}_${q}`]) {
      for (const qualities of [["128", "256"], ["lo", "hi"]]) {
        const urls = [`/album/${name}.m3u8`, ...qualities.map((quality) => `/album/${word}/${make(quality)}.m3u8`)];
        expect([urls, ...(await play(urls, SOON, second))]).toEqual([urls, 1, HOME + urls[0]]);
      }
    }
    const urls = [`/album/${name}.m3u8`, ...["720p", "1080p"].map((size) => `/album/${word}/${size}/${name}.m3u8`)];
    expect([urls, ...(await play(urls, SOON, second))]).toEqual([urls, 1, HOME + urls[0]]);
  }, HANGS);

  test("that may as well count its tracks: video1, where all come soon", async () => {
    for (const make of [(n) => `/v/hls/video${n}.m3u8`, (n) => `/v/video${n}/index.m3u8`]) {
      expect(await play(["/v/video1.m3u8", make(1), make(2)], SOON, SOON)).toEqual([1, `${HOME}/v/video1.m3u8`]);
    }
  });

  test("and a word for a master has a picture and a sound", async () => {
    for (const name of ["video-1-master", "video-1-manifest"]) {
      for (const [master, folder] of [["/v/", `${EDGE}/x/`], ["/", "/"]]) {
        const urls = [`${master}${name}.m3u8`, `${folder}video-1/index.m3u8`, `${folder}audio-1/index.m3u8`];
        for (const second of GAPS) expect([urls, ...(await play(urls, SOON, second))]).toEqual([urls, 1, HOME + urls[0]]);
      }
    }
  }, HANGS);

  test("called like a quality is still sent, whatever lies beside it", async () => {
    const urls = ["/v/quality-1.m3u8", "/v/iframe.m3u8", "/v/1280x720.m3u8"];
    expect((await play(urls, 4000, SOON))[1]).toBe(HOME + urls[0]);
  });

  test("is no home for a playlist of another numbered video", async () => {
    for (const other of ["/v/trailer-2_720p.m3u8", "/v/trailer-2/720p.m3u8", "/v/720p/trailer-2.m3u8", "/v/720p/film-2.m3u8", "/v/2500/film-2.m3u8"]) {
      const browser = await tab();
      for (const url of ["/v/film-1.m3u8", other]) await browser.request(1, HOME + url, { ...HLS, later: SOON });
      expect(await listed(browser)).toEqual([other, "/v/film-1.m3u8"].map((url) => HOME + url).sort());
    }
  });
});

describe("the next video of a series gets its own qualities, also where they come late", () => {
  test.concurrent.each([["film-1", "film-2"], ["video-1", "video-2"], ["part-10", "part-9"]])("%s and %s", async (one, two) => {
    for (const make of [(n, q) => `/v/hls/${q}/${n}.m3u8`, (n, q) => `/v/${q}/${n}.m3u8`, (n, q) => `/v/${n}/${q}.m3u8`]) {
      const urls = [`/v/${one}.m3u8`, make(one, "2500"), make(one, "auto"), `/v/${two}.m3u8`, make(two, "auto")];
      for (const late of [SOON, 45_000]) expect(await play(urls, SOON, 45_000, 60_000, late)).toEqual([2, `${HOME}/v/${two}.m3u8`]);
    }
  }, HANGS);

  test("and where the qualities are entries of their own, the button keeps to the next master", async () => {
    const urls = ["/v/film-1.m3u8", "/hls/film-1/720p.m3u8", "/hls/film-1/en.m3u8", "/v/film-2.m3u8", "/hls/film-2/1080p.m3u8"];
    expect((await play(urls, SOON, SOON, 60_000, 45_000))[1]).toBe(`${HOME}/v/film-2.m3u8`);
  });
});

test("a video without a master is none of video-1 or track-1 because of a word nobody knows", async () => {
  for (const urls of [
    ["/v/video-1.m3u8", "/v/video-1/a.m3u8", "/v/cats/a.m3u8"],
    ["/v/video-1.m3u8", "/v/video-1/2500.m3u8", "/v/trailer-2/2500.m3u8"],
    ["/v/video-1.m3u8", "/v/lo/video-1.m3u8", "/v/lo/trailer-2.m3u8"],
    ["/v/track-1.m3u8", "/v/track-1/track-1.m3u8", "/v/cats/track-1.m3u8"],
  ]) {
    expect([urls, ...(await play(urls, SOON, 4000))]).toEqual([urls, 2, HOME + urls[2]]);
  }
});

describe("two masters of a series, both loaded before any quality", () => {
  test.concurrent.each([["film-1", "film-2"], ["quality-1", "quality-2"], ["film-1-master", "film-2-master"]])("%s and %s", async (one, two) => {
    for (const word of ["source", "chunked"]) {
      for (const folder of ["", "/v"]) {
        const urls = [one, two].map((name) => `${folder}/${name}.m3u8`);
        for (const name of [one, two]) for (const quality of [word, "720p"]) urls.push(`${folder}/hls/${name}/${quality}.m3u8`);
        expect([urls, (await play(urls, SOON, SOON, SOON, SOON, SOON))[1]]).toEqual([urls, HOME + urls[1]]);
      }
    }
  }, HANGS);
});

describe("the button keeps to the master where its qualities are entries of their own", () => {
  test.each(["/lists/42", "/video/42", "/media/42", "/v2/42", "/api/v1/master", "/video/master"])("%s", async (name) => {
    const urls = [`${name}.m3u8`, "/hls/42/720p.m3u8", "/hls/42/1080p.m3u8", "/hls/42/480p.m3u8"];
    for (const gap of GAPS) expect((await play(urls, SOON, gap, gap))[1]).toBe(HOME + urls[0]);
    // But the next video is the next video.
    const next = name.endsWith("master") ? "/lists/43.m3u8" : name.replace("42", "43.m3u8");
    expect((await play([...urls, next], SOON, 45_000, 45_000, 45_000))[1]).toBe(HOME + next);
  });
});

/** Playlists of one video that name no size, in the order a player asks for them. */
const PARTS = [
  ["0", "1", "2"],
  ["720p", "en", "1080p"],
  ["720p", "english", "1080p"],
  ["720p", "cc", "1080p"],
  ["en", "720p", "1080p"],
  ["en", "fr", "720p"],
  ["source", "720p", "1080p"],
  ["720p", "iframe", "1080p"],
  ["720p", "720p_iframes", "1080p"],
  ["chunked", "720p", "en"],
  ["v5", "s1", "v3"],
  ["stream_0", "stream_1", "audio_0"],
];
const MASTERS = ["film", "film-1", "1234", "aB3x9Kd2", "master", "index", "playlist"];
const PLACES = {
  "in one folder": ["/v/77/", "/v/77/"],
  "in the root": ["/", "/"],
  "in another folder": ["/play/42/", "/hls/42/"],
};

describe("the button sends the master, whatever sound tracks and subtitles come between the qualities", () => {
  const all = Object.entries(PLACES).flatMap(([where, [above, below]]) => MASTERS.map((master) => [master, where, above, below]));
  test.concurrent.each(all)("%s %s", async (master, _, above, below) => {
    for (const parts of PARTS) {
      const urls = [`${above}${master}.m3u8`, ...parts.map((part) => `${below}${part}.m3u8`)];
      expect([parts, (await play(urls, SOON, SOON, SOON))[1]]).toEqual([parts, HOME + urls[0]]);
    }
  }, HANGS);

  test.concurrent.each(GAPS)("a size after %d ms", async (gap) => {
    for (const parts of [["720p", "en", "1080p"], ["720p", "english", "1080p"], ["source", "720p", "1080p"], ["720p", "iframe", "1080p"]]) {
      for (const master of ["film", "1234", "master"]) {
        const urls = [master, ...parts].map((name) => `/v/77/${name}.m3u8`);
        expect((await play(urls, SOON, SOON, gap))[1]).toBe(HOME + urls[0]);
      }
    }
  }, HANGS);

  test("also where the qualities have folders and the sound track has none", async () => {
    for (const part of ["en", "0", "source", "stream_1"]) {
      const urls = ["/v/77/film.m3u8", "/v/77/720p/index.m3u8", `/v/77/${part}.m3u8`, "/v/77/1080p/index.m3u8"];
      for (const gap of GAPS) expect((await play(urls, SOON, SOON, gap))[1]).toBe(HOME + urls[0]);
    }
  }, HANGS);
});

describe("the next video, which comes within ten seconds", () => {
  test.each([
    ["is the first one's name and a number", "/v/film.m3u8", "/v/film_720p.m3u8", "/v/film-2.m3u8", "/v/film-2_720p.m3u8"],
    ["has a short name, as a language has", "/v/bbc.m3u8", "/v/bbc_720p.m3u8", "/v/cnn.m3u8", "/v/cnn_720p.m3u8"],
    ["has a short name, with folders", "/v/bbc.m3u8", "/v/bbc/720p.m3u8", "/v/cnn.m3u8", "/v/cnn/720p.m3u8"],
    ["has another name", "/v/cats.m3u8", "/v/cats_720p.m3u8", "/v/dogs.m3u8", "/v/dogs_720p.m3u8"],
    ["has its qualities on another host", "/v/cats.m3u8", `${EDGE}/x/720p.m3u8`, "/v/dogs.m3u8", `${EDGE}/y/720p.m3u8`],
  ])("%s", async (_, ...urls) => {
    expect(await play(urls, SOON, 4000, SOON)).toEqual([2, whole(urls)[2]]);
  });
});

describe("a page that never loads a master offers what it did", () => {
  // How many entries, and which of them the button sends: asked for at once, and minutes apart.
  test.each([
    [["/hls/720p.m3u8", "/hls/1080p.m3u8"], 2, [1, 1]],
    [["/hls/cats-720p.m3u8", "/hls/cats-1080p.m3u8"], 2, [1, 1]],
    [["/v/720p/index.m3u8", "/v/1080p/index.m3u8"], 2, [0, 1]],
    [["/v/720p/index.m3u8", "/v/1080p/index.m3u8", "/v/480p/index.m3u8"], 3, [0, 2]],
    [["/v/1/index.m3u8", "/v/2/index.m3u8"], 2, [1, 1]],
    [["/v/chunklist_b1628000.m3u8", "/v/chunklist_b2628000.m3u8"], 2, [1, 1]],
    [["/v/720p.m3u8", `${EDGE}/v/1080p.m3u8`], 2, [1, 1]],
    [["/v/720p.m3u8"], 1, [0, 0]],
    [["/v/5000.m3u8", "/v/64.m3u8"], 2, [0, 1]],
  ])("%j", async (urls, count, [soon, late]) => {
    for (const gap of GAPS) expect(await play(urls, gap, gap)).toEqual([count, whole(urls)[gap === SOON ? soon : late]]);
  });

  test("also where the first two came at once and the third much later", async () => {
    const urls = ["/v/720p/index.m3u8", "/v/1080p/index.m3u8", "/v/480p/index.m3u8"];
    expect(await play(urls, SOON, 45_000)).toEqual([3, whole(urls)[2]]);
  });
});
