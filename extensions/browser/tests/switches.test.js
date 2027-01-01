import { describe, expect, test } from "bun:test";
import { Browser } from "./browser.js";
import { Page, load } from "./dom.js";

const AllMedia = await load();

const file = { type: "media", mime: "video/mp4", size: 9_000_000 };
const HLS = { mime: "application/vnd.apple.mpegurl" };

async function on(url = "https://www.site.test/watch") {
  const browser = new Browser();
  await browser.visit(1, url, "The film");
  return browser;
}

describe("off", () => {
  test("for one site, and only there", async () => {
    const browser = await on();
    await browser.visit(2, "https://other.test/");
    await browser.request(1, "https://cdn.test/a.mp4", file);
    await browser.popup(1, { type: "set", name: "site", on: false });

    expect(await browser.popup(1, { type: "view" })).toEqual({
      site: "site.test",
      loginSite: "site.test",
      siteOn: false,
      catchVideos: true,
      takeOver: false,
      rows: [],
    });
    expect(browser.badges.get(1)).toBe("");
    expect(browser.toldOf("catch")).toEqual([
      [1, { type: "catch", on: false }],
      [2, { type: "catch", on: true }],
    ]);
    await browser.request(1, "https://cdn.test/b.mp4", file);
    await browser.request(2, "https://cdn.test/b.mp4", file);
    expect(await browser.page(1, { type: "hello" })).toEqual({ on: false });
    expect(await browser.page(1, { type: "media", items: [{ stream: true }] })).toEqual({ on: false });
    expect(await browser.page(1, { type: "player", src: "https://cdn.test/a.mp4" })).toEqual({ state: "off" });
    expect(await browser.rows(1)).toEqual([]);
    expect(await browser.rows(2)).toHaveLength(1);
    // A frame of the site belongs to the page it is in.
    expect(await browser.page(2, { type: "hello" }, { frameId: 3, url: "https://site.test/embed" })).toEqual({ on: true });

    browser.start();
    expect(await browser.page(1, { type: "hello" })).toEqual({ on: false });
    await browser.popup(1, { type: "set", name: "site", on: true });
    expect(await browser.page(1, { type: "hello" })).toEqual({ on: true });
  });

  test("everywhere", async () => {
    const browser = await on();
    await browser.request(1, "https://cdn.test/a.mp4", file);
    await browser.popup(1, { type: "set", name: "catchVideos", on: false });
    await browser.visit(2, "https://other.test/");
    await browser.request(2, "https://cdn.test/a.mp4", file);
    expect([await browser.rows(1), await browser.rows(2)]).toEqual([[], []]);
    expect(await browser.page(1, { type: "download", id: 1 })).toEqual({ state: "gone" });
    expect(browser.sent).toEqual([]);
    expect(JSON.parse(browser.local.data.get("settings"))).toEqual({ catchVideos: false, sitesOff: [], takeOver: false });
  });
});

describe("protected", () => {
  test("by the page's use of encrypted media: all streams, but not a plain file", async () => {
    const browser = await on();
    await browser.request(1, "https://cdn.test/v/master.m3u8", HLS);
    await browser.request(1, "https://cdn.test/v2/manifest.mpd", { mime: "application/dash+xml", frameId: 2 });
    await browser.page(1, { type: "protected", stream: true });
    await browser.request(1, "https://cdn.test/v3/master.m3u8", { ...HLS, later: 60_000 });
    await browser.request(1, "https://cdn.test/trailer.mp4", file);

    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([true, true, true, false]);
    expect(await browser.page(1, { type: "player", stream: true })).toEqual({ state: "protected" });
    expect(browser.badges.get(1)).toBe("1");
    browser.start();
    for (const { id } of (await browser.rows(1)).slice(0, 3)) {
      expect(await browser.popup(1, { type: "download", id })).toEqual({ state: "protected" });
      expect(await browser.page(1, { type: "download", id })).toEqual({ state: "protected" });
    }
    await browser.choose(1, { mediaType: "video", srcUrl: "blob:https://site.test/1" });
    expect(browser.told.at(-1)).toEqual([1, { type: "notice", state: "protected" }]);
    expect(browser.sent).toEqual([]);
  });

  test("a single file, but not the others", async () => {
    const browser = await on();
    await browser.request(1, "https://cdn.test/locked.mp4", file);
    await browser.request(1, "https://cdn.test/open.mp4", file);
    await browser.page(1, { type: "protected", src: "https://cdn.test/locked.mp4?x" });
    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([true, false]);
    expect(await browser.popup(1, { type: "download", id: 1 })).toEqual({ state: "protected" });
    await browser.choose(1, { mediaType: "video", srcUrl: "https://cdn.test/locked.mp4" });
    expect(browser.sent).toEqual([]);
    expect(browser.badges.get(1)).toBe("1");
  });

  test("by a link to it, too, and by a download of the browser", async () => {
    const browser = await on();
    await browser.popup(1, { type: "set", name: "takeOver", on: true });
    const urls = ["https://cdn.test/film.mp4", "https://cdn.test/v/master.m3u8", "https://cdn.test/v/720p.m3u8"];
    await browser.request(1, urls[0], file);
    await browser.page(1, { type: "protected", src: urls[0] });
    for (const url of urls.slice(1)) await browser.request(1, url, HLS);
    await browser.page(1, { type: "protected", stream: true });
    await browser.visit(2, "https://other.test/");
    let id = 0;
    for (const url of urls) {
      await browser.choose(1, { linkUrl: url });
      expect(browser.told.at(-1)).toEqual([1, { type: "notice", state: "protected" }]);
      await browser.download({ id: ++id, url, finalUrl: url });
      await browser.download({ id: ++id, url: "https://site.test/get", finalUrl: url });
    }
    expect(browser.sent).toEqual([]);
    expect(browser.cancelled).toEqual([]);
    // Everything else on that page is still taken.
    await browser.choose(1, { linkUrl: "https://cdn.test/notes.pdf" });
    await browser.download({ id: ++id, url: "https://cdn.test/a.zip" });
    expect(browser.messages("add")).toHaveLength(2);
  });

  // The second is the same host, written as a full name.
  test.each(["https://www.netflix.com", "https://www.netflix.com."])("by the host, before any key is asked for: %s", async (host) => {
    const browser = await on(`${host}/watch/1`);
    await browser.request(1, "https://cdn.test/trailer.mp4", file);
    await browser.page(1, { type: "media", items: [{ stream: true, media: "video" }] });
    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([true, true]);
    expect(await browser.page(1, { type: "player", src: "https://cdn.test/trailer.mp4" })).toEqual({ state: "protected" });
    for (const id of [1, 2]) expect(await browser.popup(1, { type: "download", id })).toEqual({ state: "protected" });
    await browser.choose(1, { mediaType: "video", srcUrl: "https://cdn.test/trailer.mp4" });
    await browser.choose(1, { linkUrl: `${host}/watch/2` });
    expect(browser.sent).toEqual([]);
  });

  test("a new page starts afresh", async () => {
    const browser = await on();
    await browser.page(1, { type: "protected", stream: true });
    await browser.visit(1, "https://www.site.test/clear");
    await browser.request(1, "https://cdn.test/v/master.m3u8", HLS);
    expect((await browser.rows(1)).map((row) => row.protected)).toEqual([false]);
  });
});

describe("the menu", () => {
  test("is on links, images, video and audio", async () => {
    expect((await on()).menu).toMatchObject({
      title: "Download with All Media Downloader",
      contexts: ["link", "image", "video", "audio"],
    });
  });

  test("sends links and images without a cookie, and says how it went", async () => {
    const browser = await on();
    await browser.choose(1, { linkUrl: "https://files.test/a.zip", mediaType: "image", srcUrl: "https://files.test/a.png" });
    await browser.choose(1, { mediaType: "image", srcUrl: "https://files.test/a.png" });
    const page = { kind: "chosen", page_url: "https://www.site.test/watch", page_title: "The film", headers: [] };
    expect(browser.messages("add").map((message) => message.links)).toEqual([
      [{ url: "https://files.test/a.zip", ...page }],
      [{ url: "https://files.test/a.png", ...page }],
    ]);
    expect(browser.toldOf("notice")).toEqual(Array(2).fill([1, { type: "notice", state: "sent" }]));
  });

  test("sends a caught video as the button does", async () => {
    const browser = await on();
    const page = new Page();
    await browser.join(AllMedia, 1, page);
    page.player("video", "blob:https://site.test/1");
    await browser.request(1, "https://cdn.test/v/master.m3u8", { ...HLS, send: { Cookie: "a=1" } });
    await browser.choose(1, { mediaType: "video", srcUrl: "blob:https://site.test/1" });
    expect(browser.messages("add")[0].links[0]).toMatchObject({ url: "https://cdn.test/v/master.m3u8", kind: "caught" });
    expect(browser.messages("add")[0].links[0].headers).toContainEqual({ name: "Cookie", value: "a=1" });
  });

  test("sends the page's link for one of several players: nothing says which stream is whose", async () => {
    const browser = await on();
    const page = new Page();
    await browser.join(AllMedia, 1, page);
    for (const name of ["a", "b"]) {
      page.player("video", `blob:https://site.test/${name}`);
      await browser.request(1, `https://cdn.test/${name}/master.m3u8`, HLS);
    }
    await browser.choose(1, { mediaType: "video", srcUrl: "blob:https://site.test/a" });
    expect(browser.messages("add")[0].links[0].url).toBe("https://www.site.test/watch");
  });

  test("works where catching is off: the user has asked", async () => {
    const browser = await on();
    await browser.popup(1, { type: "set", name: "catchVideos", on: false });
    await browser.choose(1, { mediaType: "video", srcUrl: "https://cdn.test/a.mp4" });
    expect(browser.messages("add")[0].links[0]).toMatchObject({ url: "https://cdn.test/a.mp4", kind: "chosen" });
  });

  test("has nothing to do with addresses that are not of the web", async () => {
    const browser = await on();
    for (const linkUrl of ["javascript:alert(1)", "mailto:a@b.test", "file:///etc/passwd"]) await browser.choose(1, { linkUrl });
    expect(browser.sent).toEqual([]);
  });
});

test("the popup's connection and its link to the app", async () => {
  const browser = await on();
  expect(await browser.popup(1, { type: "ping" })).toEqual({ running: true });
  browser.app = (message) => ({ id: message.id, ok: true, running: false, version: "0.1.0" });
  expect(await browser.popup(1, { type: "ping" })).toEqual({ running: false });
  browser.app = () => "Specified native messaging host not found.";
  expect(await browser.popup(1, { type: "ping" })).toEqual({ running: false });
  expect(await browser.popup(1, { type: "show" })).toMatchObject({ state: "not_running" });
  expect(browser.messages("show")).toHaveLength(1);
});
