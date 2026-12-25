import { describe, expect, test } from "bun:test";
import { Browser } from "./browser.js";
import { belongsTo, classify, extension, keyOf } from "../lib/media.js";
import { MAX_ENTRIES } from "../lib/tab.js";

const HLS = "application/vnd.apple.mpegurl";
const MB = 1024 * 1024;

async function on(url = "https://site.test/watch", title = "A page") {
  const browser = new Browser();
  await browser.visit(1, url, title);
  return browser;
}

const facts = async (browser, tab = 1) => (await browser.rows(tab)).map((row) => row.facts);
const STREAM = { stream: true };

test("an MP4 asked for in ranges is one entry", async () => {
  const browser = await on();
  for (let i = 0; i < 20; i++) {
    await browser.request(1, "https://cdn.test/film.mp4?token=" + i, {
      type: "media",
      mime: "video/mp4",
      status: 206,
      size: 1000,
      answer: { "Content-Range": `bytes ${i * 1000}-${i * 1000 + 999}/${142 * MB}` },
    });
  }
  expect(await facts(browser)).toEqual([{ height: null, format: "MP4", size: 142 * MB }]);
  expect(browser.badges.get(1)).toBe("1");
  expect(browser.badgeColour).toBe("#0B7285");
  await browser.popup(1, { type: "download", id: 1 });
  expect(browser.messages("add")[0].links[0].url).toEndWith("token=19");
});

test("a master with variants and a hundred segments is one entry", async () => {
  const browser = await on();
  await browser.request(1, "https://cdn.test/v/42/master.m3u8", { mime: HLS });
  for (const name of ["1080p/index.m3u8", "720p/index.m3u8", "audio/en.m3u8"]) {
    await browser.request(1, `https://cdn.test/v/42/${name}`, { mime: HLS });
  }
  for (let i = 0; i < 100; i++) {
    await browser.request(1, `https://cdn.test/v/42/1080p/${i}.ts`, { mime: "video/mp2t", size: MB });
  }
  // Much later the player changes the quality.
  await browser.request(1, "https://cdn.test/v/42/480p/index.m3u8", { mime: HLS, later: 60_000 });
  expect(await facts(browser)).toEqual([STREAM]);
  await browser.popup(1, { type: "download", id: 1 });
  expect(browser.messages("add")[0].links[0].url).toBe("https://cdn.test/v/42/master.m3u8");
});

test("a DASH manifest is one entry, whatever its pieces are called", async () => {
  const browser = await on();
  for (let i = 0; i < 3; i++) {
    await browser.request(1, "https://cdn.test/v/manifest.mpd", { mime: "application/dash+xml", later: 5000 });
  }
  for (let i = 0; i < 50; i++) {
    await browser.request(1, `https://cdn.test/v/video-${i}.m4s`, { mime: "video/iso.segment", size: MB });
    await browser.request(1, `https://other.test/${i}-of-many.mp4`, { mime: "video/mp4", size: MB });
  }
  expect(await facts(browser)).toEqual([STREAM]);
});

test("ads and tiny files are none, even if the page has them in a tag", async () => {
  const browser = await on();
  const ad = "https://redirector.doubleclick.net/spot.mp4";
  const tiny = "https://cdn.test/hover.mp4";
  // The tag may be seen before the answer is.
  await browser.page(1, { type: "media", items: [{ src: tiny, media: "video" }] });
  await browser.request(1, ad, { type: "media", mime: "video/mp4", size: 30 * MB });
  await browser.request(1, "https://r1.cdn.test/x.mp4", { type: "media", mime: "video/mp4", size: 30 * MB, from: ad });
  await browser.request(1, "https://ads.adnxs.com/vast.m3u8", { mime: HLS });
  await browser.request(1, tiny, { type: "media", mime: "video/mp4", size: 199_000 });
  await browser.page(1, { type: "media", items: [{ src: tiny, media: "video" }, { src: ad, media: "video" }] });
  expect(await facts(browser)).toEqual([]);
  expect(browser.badges.get(1)).toBe("");
});

test("a new page clears the tab, and late answers of the old one stay out", async () => {
  const browser = await on();
  await browser.request(1, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4" });
  await browser.visit(2, "https://site.test/other");
  await browser.request(2, "https://cdn.test/b.mp4", { type: "media", mime: "video/mp4" });

  const request = { requestId: "late", tabId: 1, frameId: 0, type: "media", method: "GET", url: "https://cdn.test/late.mp4" };
  browser.api.webRequest.onSendHeaders.fire({ ...request, timeStamp: browser.now(), requestHeaders: [] });
  await browser.visit(1, "https://site.test/next");
  browser.api.webRequest.onResponseStarted.fire({
    ...request,
    timeStamp: browser.now(),
    statusCode: 200,
    responseHeaders: [{ name: "content-type", value: "video/mp4" }],
  });
  await browser.settle();

  expect(await facts(browser, 1)).toEqual([]);
  expect(browser.badges.get(1)).toBe("");
  expect(await facts(browser, 2)).toHaveLength(1);
});

test("a page that changes its address by script keeps only what it has just fetched", async () => {
  const browser = await on("https://site.test/watch?v=1");
  await browser.request(1, "https://cdn.test/1/master.m3u8", { mime: HLS });
  await browser.move(1, "https://site.test/watch?v=1#chapter-2");
  expect(await facts(browser)).toEqual([STREAM]);
  await browser.request(1, "https://cdn.test/2/master.m3u8", { mime: HLS, later: 20_000 });
  browser.api.webNavigation.onHistoryStateUpdated.fire({
    tabId: 1,
    frameId: 0,
    url: "https://site.test/watch?v=2",
    timeStamp: browser.now(500),
  });
  await browser.settle();
  expect((await browser.rows(1)).map((row) => row.id)).toEqual([2]);
  // The page may have reported its players before the event came.
  expect(browser.told).toEqual(Array(2).fill([1, { type: "again", on: true }]));
});

test("a new document in a frame clears what that frame had", async () => {
  const browser = await on();
  await browser.request(1, "https://cdn.test/1/master.m3u8", { mime: HLS });
  await browser.request(1, "https://embed.test/2/master.m3u8", { mime: HLS, frameId: 7 });
  expect(await facts(browser)).toHaveLength(2);
  browser.api.webNavigation.onCommitted.fire({ tabId: 1, frameId: 7, url: "https://embed.test/b", timeStamp: browser.now() });
  await browser.settle();
  expect((await browser.rows(1)).map((row) => row.id)).toEqual([1]);
});

test("the list outlives the background script, and closing the tab removes it", async () => {
  const browser = await on();
  await browser.request(1, "https://cdn.test/v/42/master.m3u8", { mime: HLS });
  browser.start();
  await browser.request(1, "https://cdn.test/v/42/720p/index.m3u8", { mime: HLS });
  await browser.request(1, "https://cdn.test/song.mp3", { type: "media", mime: "audio/mpeg", size: 5 * MB });
  expect(await facts(browser)).toEqual([STREAM, { height: null, format: "MP3", size: 5 * MB }]);
  browser.start();
  expect(await facts(browser)).toHaveLength(2);
  await browser.popup(1, { type: "download", id: 1 });
  expect(browser.messages("add")[0].links[0].url).toBe("https://cdn.test/v/42/master.m3u8");
  browser.api.tabs.onRemoved.fire(1);
  await browser.settle();
  expect([...browser.session.data.keys()]).toEqual([]);
});

test("a request that wakes the background script is not lost", async () => {
  const browser = await on();
  browser.start();
  // At once, before the storage has answered.
  const request = browser.request(1, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4" });
  await request;
  expect(await facts(browser)).toHaveLength(1);
});

test("at most fifty entries; the oldest leaves", async () => {
  const browser = await on();
  for (let i = 1; i <= MAX_ENTRIES + 5; i++) {
    await browser.request(1, `https://cdn.test/clip${i}.webm`, { type: "media", mime: "video/webm" });
  }
  const rows = await browser.rows(1);
  expect(rows).toHaveLength(50);
  expect(rows[0].title).toBe("clip6.webm");
  expect(browser.badges.get(1)).toBe("50");
});

test("a tag with a direct address is an entry, and its request the same one", async () => {
  const browser = await on("https://site.test/", "The film");
  const src = "https://site.test/get?id=7";
  await browser.page(1, { type: "media", items: [{ src, media: "video", height: 1080 }] });
  await browser.request(1, "https://cdn.test/signed/7", { type: "media", mime: "video/mp4", size: 142 * MB, from: src });
  expect(await browser.rows(1)).toEqual([
    { id: 1, title: "The film", facts: { height: 1080, format: "MP4", size: 142 * MB }, protected: false },
  ]);
  expect(await browser.page(1, { type: "player", src })).toEqual({ state: "ready", id: 1 });
});

test("two files under one path are two entries, and each player has its own", async () => {
  const browser = await on();
  const [one, two] = [1, 2].map((id) => `https://cdn.test/get.mp4?id=${id}`);
  await browser.request(1, one, { type: "media", mime: "video/mp4", size: 90 * MB });
  await browser.request(1, two, { type: "media", mime: "video/mp4", size: 80 * MB });
  expect((await facts(browser)).map(({ size }) => size)).toEqual([90 * MB, 80 * MB]);
  for (const src of [one, two]) {
    const { id } = await browser.page(1, { type: "player", src });
    await browser.page(1, { type: "download", id });
  }
  expect(browser.messages("add").map((message) => message.links[0].url)).toEqual([one, two]);
});

test("a hash can be the name of the file", async () => {
  const browser = await on();
  for (const [name, size] of [["hash=aa", 9 * MB], ["hash=bb", 8 * MB], ["md5=cc", 7 * MB]]) {
    await browser.request(1, `https://cdn.test/get.mp4?${name}`, { type: "media", mime: "video/mp4", size });
  }
  // One that signs the link is seen by the size.
  await browser.request(1, "https://cdn.test/get.mp4?md5=dd&expires=1", { type: "media", mime: "video/mp4", size: 7 * MB });
  expect((await facts(browser)).map(({ size }) => size)).toEqual([9 * MB, 8 * MB, 7 * MB]);
});

test("a signature that nobody knows is seen by the size of the file", async () => {
  const browser = await on();
  for (let i = 0; i < 30; i++) {
    const range = { "Content-Range": `bytes ${i}-9/${9 * MB}` };
    await browser.request(1, `https://cdn.test/film.mp4?zz=${i}`, { type: "media", mime: "video/mp4", status: 206, answer: range });
  }
  expect(await facts(browser)).toEqual([{ height: null, format: "MP4", size: 9 * MB }]);
});

test("a file whose name counts parts goes with its size and its headers", async () => {
  const browser = await on();
  const src = "https://cdn.test/course-part-2.mp4";
  await browser.request(1, src, { type: "media", mime: "video/mp4", size: 900 * MB, send: { Cookie: "a=1" } });
  await browser.page(1, { type: "media", items: [{ src, media: "video" }] });
  expect(await facts(browser)).toEqual([{ height: null, format: "MP4", size: 900 * MB }]);
  await browser.page(1, { type: "download", id: 1 });
  expect(browser.messages("add")[0].links[0].headers.map(({ name }) => name)).toEqual(["Referer", "User-Agent", "Cookie"]);
  // The rule for tiny files holds for it as well.
  await browser.request(1, "https://cdn.test/part1.mp4", { type: "media", mime: "video/mp4", size: 1000 });
  expect(await facts(browser)).toHaveLength(1);
});

test("a tag's file in the folder of a manifest is a video of its own", async () => {
  const browser = await on();
  await browser.request(1, "https://cdn.test/videos/a.m3u8", { mime: HLS });
  await browser.request(1, "https://cdn.test/videos/trailer.mp4", { type: "media", mime: "video/mp4", size: 9 * MB });
  expect(await facts(browser)).toEqual([STREAM, { height: null, format: "MP4", size: 9 * MB }]);
  await browser.popup(1, { type: "download", id: 2 });
  expect(browser.messages("add")[0].links[0].headers).not.toEqual([]);
});

test("a manifest that a tag plays has its segments fetched by the tag", async () => {
  const browser = await on();
  await browser.request(1, "https://cdn.test/v/film.m3u8", { type: "media", mime: HLS });
  await browser.request(1, "https://cdn.test/v/init.mp4", { type: "media", mime: "video/mp4", size: MB });
  for (let i = 0; i < 5; i++) await browser.request(1, `https://cdn.test/v/seg-${i}.mp4`, { type: "media", mime: "video/mp4", size: MB });
  expect(await facts(browser)).toEqual([STREAM]);
});

describe("a manifest that a tag plays, with files that are called like any other", () => {
  const media = { type: "media", mime: "video/mp4", size: MB };
  const played = async () => {
    const browser = await on();
    await browser.request(1, "https://cdn.test/v/master.m3u8", { type: "media", mime: HLS });
    await browser.request(1, "https://cdn.test/v/720p/index.m3u8", { type: "media", mime: HLS });
    return browser;
  };

  test("is one entry", async () => {
    const browser = await played();
    for (let i = 0; i < 100; i++) await browser.request(1, `https://cdn.test/v/720p/fileSequence${i}.mp4`, media);
    for (let i = 0; i < 5; i++) {
      const range = { "Content-Range": `bytes ${i}-9/${90 * MB}` };
      await browser.request(1, "https://cdn.test/v/main.mp4", { ...media, status: 206, answer: range });
    }
    expect(await facts(browser)).toEqual([STREAM]);
    expect(browser.badges.get(1)).toBe("1");
  });

  test("and the file of another player beside it is a second one, with size and headers", async () => {
    const browser = await played();
    const src = "https://cdn.test/v/trailer.mp4";
    await browser.request(1, src, { ...media, send: { Cookie: "a=1" } });
    await browser.request(1, "https://cdn.test/other/film.mp4", media);
    expect(browser.badges.get(1)).toBe("2");
    await browser.page(1, { type: "media", items: [{ src, media: "video" }] });
    expect(browser.badges.get(1)).toBe("3");
    const { id } = await browser.page(1, { type: "player", src });
    expect((await browser.rows(1)).find((row) => row.id === id).facts).toEqual({ height: null, format: "MP4", size: MB });
    await browser.page(1, { type: "download", id });
    expect(browser.messages("add")[0].links[0].headers).toContainEqual({ name: "Cookie", value: "a=1" });
  });
});

describe("a manifest that a tag plays, with its files in another place", () => {
  const media = { type: "media", mime: "video/mp4", size: MB };
  const played = async () => {
    const browser = await on();
    await browser.request(1, "https://cdn.test/pl/master.m3u8", { type: "media", mime: HLS });
    return browser;
  };

  for (const folder of ["https://cdn.test/media", "https://edge.test/x/y"]) {
    test(`is one entry, with them in ${folder}`, async () => {
      const browser = await played();
      for (let i = 0; i < 30; i++) await browser.request(1, `${folder}/fileSequence${i}.mp4`, media);
      // The user goes back to an earlier place.
      for (const i of [0, 28, 29]) await browser.request(1, `${folder}/fileSequence${i}.mp4`, media);
      expect(await facts(browser)).toEqual([STREAM]);
      expect(browser.badges.get(1)).toBe("1");
      await browser.popup(1, { type: "download", id: 1 });
      expect(browser.messages("add")[0].links[0].url).toBe("https://cdn.test/pl/master.m3u8");
    });
  }

  test("and the files of other players stay, whether they or their requests are told first", async () => {
    const browser = await played();
    const [one, two, three] = ["a", "b", "c"].map((name) => `https://cdn.test/media/${name}.mp4`);
    const tell = (src) => browser.page(1, { type: "media", items: [{ src, media: "video" }] });
    await tell(one);
    await browser.request(1, one, media);
    await browser.request(1, two, { ...media, send: { Cookie: "a=1" } });
    await tell(two);
    for (let i = 0; i < 30; i++) await browser.request(1, `https://cdn.test/media/fileSequence${i}.mp4`, media);
    await browser.request(1, three, media);
    expect((await browser.rows(1)).map(({ title }) => title)).toEqual(["A page", "a.mp4", "b.mp4"]);
    // A player that names one of the files brings it back, with its headers.
    await tell(three);
    expect(browser.badges.get(1)).toBe("4");
    const { id } = await browser.page(1, { type: "player", src: two });
    await browser.page(1, { type: "download", id });
    expect(browser.messages("add")[0].links[0].headers).toContainEqual({ name: "Cookie", value: "a=1" });
  });

  test("but two files are two files, and so are many without such a manifest, or before it", async () => {
    const browser = await played();
    for (const name of ["a", "b"]) await browser.request(1, `https://cdn.test/media/${name}.mp4`, media);
    expect(await facts(browser)).toHaveLength(3);

    const before = await on();
    for (const name of ["a", "b", "c", "d"]) await before.request(1, `https://cdn.test/media/${name}.mp4`, media);
    await before.request(1, "https://cdn.test/pl/master.m3u8", { type: "media", mime: HLS });
    await before.request(1, "https://cdn.test/media/e.mp4", media);
    expect(await facts(before)).toHaveLength(6);
  });
});

describe("a page that changes its address while the video plays on", () => {
  const src = "https://cdn.test/film.mp4";
  const report = { type: "media", items: [{ src, media: "video" }] };

  test("keeps the file with its size and headers, once the player says so again", async () => {
    const browser = await on("https://site.test/watch?v=1");
    await browser.request(1, src, { type: "media", mime: "video/mp4", size: 9 * MB, send: { Cookie: "a=1" } });
    for (const time of [10, 20]) await browser.move(1, `https://site.test/watch?v=1&t=${time}`);
    expect(await facts(browser)).toEqual([]);
    await browser.page(1, report);
    expect(await browser.rows(1)).toMatchObject([{ id: 1, facts: { size: 9 * MB } }]);
    await browser.page(1, { type: "download", id: 1 });
    expect(browser.messages("add")[0].links[0].headers).toContainEqual({ name: "Cookie", value: "a=1" });
    // A page that is loaded anew has nothing of it.
    await browser.visit(1, "https://site.test/watch?v=1");
    await browser.page(1, report);
    expect(await browser.rows(1)).toMatchObject([{ facts: { size: null } }]);
  });

  test("keeps a master whose qualities are still asked for", async () => {
    const browser = await on("https://site.test/live");
    await browser.request(1, "https://cdn.test/v/master.m3u8", { mime: HLS });
    await browser.request(1, "https://cdn.test/v/out_0.m3u8", { mime: HLS });
    await browser.move(1, "https://site.test/live?chat");
    expect(await facts(browser)).toEqual([]);
    await browser.request(1, "https://cdn.test/v/out_0.m3u8", { mime: HLS });
    expect(await facts(browser)).toEqual([STREAM]);
    await browser.popup(1, { type: "download", id: 1 });
    expect(browser.messages("add")[0].links[0].url).toBe("https://cdn.test/v/master.m3u8");
  });
});

describe("a player fed by a script", () => {
  const stream = { type: "media", items: [{ stream: true, media: "video" }] };

  test("stands for its page while nothing else was seen", async () => {
    const browser = await on("https://site.test/watch?v=1", "The film");
    await browser.page(1, stream);
    expect(await facts(browser)).toEqual([STREAM]);
    expect(await browser.page(1, { type: "player", stream: true })).toEqual({ state: "ready", id: 1 });
    await browser.page(1, { type: "download", id: 1 });
    expect(browser.messages("add")[0].links[0]).toMatchObject({
      url: "https://site.test/watch?v=1",
      page_url: "https://site.test/watch?v=1",
      page_title: "The film",
    });
  });

  test("stands for the frame it is in", async () => {
    const browser = await on("https://blog.test/post");
    await browser.page(1, stream, { frameId: 4, url: "https://player.test/embed/9" });
    await browser.popup(1, { type: "download", id: 1 });
    expect(browser.messages("add")[0].links[0]).toMatchObject({
      url: "https://player.test/embed/9",
      page_url: "https://blog.test/post",
    });
  });

  test("gives way to its manifest", async () => {
    const browser = await on();
    await browser.page(1, stream);
    await browser.request(1, "https://cdn.test/v/master.m3u8", { mime: HLS });
    const rows = await browser.rows(1);
    expect(rows.map((row) => row.id)).toEqual([2]);
    expect(await browser.page(1, { type: "player", stream: true, alone: true })).toEqual({ state: "ready", id: 2 });
  });

  test("gives way to the one file it reads in ranges", async () => {
    const browser = await on();
    await browser.page(1, stream);
    for (let i = 0; i < 5; i++) {
      await browser.request(1, "https://cdn.test/film.mp4", { mime: "video/mp4", status: 206, answer: { "Content-Range": `bytes ${i}-9/${9 * MB}` } });
    }
    expect(await facts(browser)).toEqual([{ height: null, format: "MP4", size: 9 * MB }]);
  });

  test("whose many files are pieces stands for its page again", async () => {
    const browser = await on();
    await browser.page(1, stream);
    for (let i = 0; i < 10; i++) {
      await browser.request(1, `https://cdn.test/${i}a7f.mp4`, { mime: "video/mp4", size: MB });
    }
    expect(await facts(browser)).toEqual([STREAM]);
  });
});

test("what a page's script sends is taken apart, not trusted", async () => {
  const browser = await on();
  const items = [null, 5, { src: 7 }, { src: "javascript:alert(1)" }, { src: "file:///etc/passwd" }, { src: "https://a.test/" + "x".repeat(20_000) }];
  await browser.page(1, { type: "media", items });
  await browser.page(1, { type: "media", items: "all" });
  expect(await facts(browser)).toEqual([]);
  // A page's script may not use what belongs to the popup, or another tab.
  expect(await browser.page(1, { type: "set", name: "takeOver", on: true, tabId: 1 })).toBeUndefined();
  await browser.visit(2, "https://site.test/2");
  await browser.request(2, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4" });
  expect(await browser.page(1, { type: "download", id: 1, tabId: 2 })).toEqual({ state: "gone" });
  expect(browser.sent).toEqual([]);
});

test("Firefox is not asked for what it does not know", async () => {
  expect((await on()).extra).toEqual(["requestHeaders", "extraHeaders"]);
  const firefox = new Browser();
  firefox.chrome = false;
  firefox.start();
  expect(firefox.extra).toEqual(["requestHeaders"]);
});

describe("what a request is", () => {
  const of = (url, mime, more = {}) =>
    classify({ url, status: 200, headers: [{ name: "Content-Type", value: mime }], ...more })?.kind ?? null;

  test.each([
    ["https://a.test/x.m3u8", "text/plain", "hls"],
    ["https://a.test/live", "audio/mpegurl; charset=utf-8", "hls"],
    ["https://a.test/x.mpd", "text/xml", "dash"],
    ["https://a.test/x.mp4", "application/octet-stream", "file"],
    ["https://a.test/x.mkv", "", "file"],
    ["https://a.test/x", "video/webm", "file"],
    ["https://a.test/segments-explained.mp4", "video/mp4", "file"],
    ["https://a.test/x.mp4", "text/html", null],
    ["https://a.test/x.m3u8", "text/html", null],
    ["https://a.test/course-part-2.mp4", "video/mp4", "file"],
    ["https://a.test/Movie_Part1.mp4", "video/mp4", "file"],
    ["https://a.test/part1.mp4", "video/mp4", "file"],
    ["https://a.test/x.ts", "text/plain", null],
    ["https://a.test/x.js", "text/javascript", null],
  ])("%s as %s", (url, mime, kind) => expect(of(url, mime)).toBe(kind));

  test.each(["seg-12.mp4", "init.mp4", "chunk_3-0.webm", "v?range=0-999"])("%s is a piece only for a script", (name) => {
    expect(of(`https://a.test/${name}`, "video/mp4", { script: true })).toBeNull();
    expect(of(`https://a.test/${name}`, "video/mp4")).toBe("file");
  });

  test.each(["course-part-2.mp4", "Movie_Part1.mp4", "part1.mp4"])("%s is a file for a script too", (name) => {
    expect(of(`https://a.test/${name}`, "video/mp4", { script: true })).toBe("file");
  });

  test("an error or another method is nothing", () => {
    expect(of("https://a.test/x.mp4", "video/mp4", { status: 404 })).toBeNull();
    expect(of("https://a.test/x.mp4", "video/mp4", { method: "POST" })).toBeNull();
  });

  test("keys and names", () => {
    expect(keyOf("https://a.test/x.mp4?sig=1#t")).toBe("https://a.test/x.mp4");
    expect(keyOf("https://a.test/x.mp4?id=1&X-Amz-Signature=2&hdnts=3&e=1790000000&t=1790000000")).toBe("https://a.test/x.mp4?id=1");
    expect(keyOf("https://a.test/x.mp4?e=12&t=3")).toBe("https://a.test/x.mp4?e=12&t=3");
    expect(keyOf("https://a.test/live.m3u8?_HLS_msn=5")).toBe("https://a.test/live.m3u8");
    expect(keyOf("https://a.test/get?id=1&range=0-5")).toBe("https://a.test/get?id=1");
    // Without a file's name the token may be all that tells two files apart.
    expect(keyOf("https://a.test/get?token=1")).not.toBe(keyOf("https://a.test/get?token=2"));
    expect(keyOf("blob:https://a.test/1")).toBeNull();
    expect(extension("https://a.test/%E0%A4%A.mp4")).toBe("mp4");
  });
});

test.each([
  ["/v/1/index.m3u8", "/v/2/index.m3u8"],
  ["/aaaa/playlist.m3u8", "/bbbb/playlist.m3u8"],
  ["/AAA.m3u8", "/BBB.m3u8"],
  ["/hls/1234.m3u8", "/hls/1235.m3u8"],
])("%s and %s are two videos, though asked for at once", async (one, other) => {
  const browser = await on();
  for (const path of [one, other]) await browser.request(1, `https://cdn.test${path}`, { mime: HLS });
  expect(browser.badges.get(1)).toBe("2");
  await browser.popup(1, { type: "download", id: 2 });
  expect(browser.messages("add")[0].links[0].url).toBe(`https://cdn.test${other}`);
});

describe("which playlist belongs to a master", () => {
  const entry = { url: "https://a.test/v/film.m3u8", at: 0, variants: [] };
  const LATER = 60_000;
  test.each([
    ["https://a.test/v/hd/index.m3u8", LATER, true],
    ["https://a.test/v/film_720.m3u8", LATER, true],
    ["https://a.test/v/1080p.m3u8", LATER, true],
    ["https://a.test/v/other.m3u8", LATER, false],
    ["https://a.test/w/720p.m3u8", 500, false],
    ["https://a.test/w/film.m3u8", 500, false],
    ["https://b.test/x/y.m3u8", 500, true],
    ["https://b.test/x/y.m3u8", LATER, false],
    ["https://b.test/x/film.m3u8", 500, false],
    ["https://b.test/x/720p.m3u8", 500, true],
    ["https://b.test/720p/y.m3u8", 500, true],
    ["https://b.test/x/720p.m3u8", LATER, false],
    ["https://b.test/x/master.m3u8", 500, false],
  ])("%s after %d ms", (url, at, expected) => expect(belongsTo(entry, url, at)).toBe(expected));
});
