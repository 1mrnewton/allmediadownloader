import { expect, spyOn, test } from "bun:test";
import { Browser, failing, FAILURES } from "./browser.js";

const SECRETS = { Cookie: "session=secret-1", Authorization: "Bearer secret-2", Origin: "https://site.test" };
const file = { type: "media", mime: "video/mp4", size: 9_000_000, send: SECRETS };

async function caught() {
  const browser = new Browser({ takeOver: true });
  await browser.visit(1, "https://site.test/watch", "The film");
  await browser.request(1, "https://cdn.test/film.mp4", file);
  return browser;
}

const stored = (browser) => JSON.stringify([...browser.session.data, ...browser.local.data]);

test("cookie and authorization go only with a click, and are never stored or logged", async () => {
  const logs = ["log", "info", "warn", "error", "debug"].map((name) => spyOn(console, name));
  const browser = await caught();
  // Everything that happens without a click.
  await browser.page(1, { type: "media", items: [{ src: "https://cdn.test/film.mp4", media: "video" }] });
  await browser.page(1, { type: "player", src: "https://cdn.test/film.mp4" });
  await browser.popup(1, { type: "view" });
  await browser.popup(1, { type: "ping" });
  await browser.request(1, "https://files.test/big.iso", { type: "main_frame", send: { Cookie: "session=secret-3" } });
  await browser.download({});
  expect(browser.messages("add")).toHaveLength(1);
  expect(JSON.stringify(browser.sent)).not.toContain("secret");
  expect(stored(browser)).toContain("film.mp4");

  await browser.page(1, { type: "download", id: 1 });
  expect(browser.messages("add")[1].links).toEqual([
    {
      url: "https://cdn.test/film.mp4",
      kind: "caught",
      page_url: "https://site.test/watch",
      page_title: "The film",
      file_name: "film.mp4",
      headers: [
        { name: "Referer", value: "https://site.test/" },
        { name: "User-Agent", value: "Test/1.0" },
        { name: "Cookie", value: "session=secret-1" },
        { name: "Authorization", value: "Bearer secret-2" },
        { name: "Origin", value: "https://site.test" },
      ],
    },
  ]);
  for (const text of [stored(browser), JSON.stringify(browser.told)]) {
    expect(text).not.toContain("secret");
    expect(text).not.toContain("Test/1.0");
  }
  for (const log of logs) {
    expect(log).not.toHaveBeenCalled();
    log.mockRestore();
  }
});

test("the headers are those of the last request, after redirects", async () => {
  const browser = new Browser();
  await browser.visit(1, "https://site.test/");
  await browser.request(1, "https://cdn.test/film.mp4", { ...file, from: "https://site.test/get" });
  await browser.request(1, "https://cdn.test/film.mp4", { ...file, send: { Cookie: "session=new" } });
  await browser.popup(1, { type: "download", id: 1 });
  expect(browser.messages("add")[0].links[0].headers.filter(({ name }) => name === "Cookie")).toEqual([
    { name: "Cookie", value: "session=new" },
  ]);
});

test("after a restart the headers are gone until the next request", async () => {
  const browser = await caught();
  browser.start();
  await browser.popup(1, { type: "download", id: 1 });
  expect(browser.messages("add")[0].links[0].headers).toEqual([]);
});

test("another page never gets the headers of the one before", async () => {
  const browser = await caught();
  await browser.visit(1, "https://other.test/");
  await browser.page(1, { type: "media", items: [{ src: "https://cdn.test/film.mp4", media: "video" }] });
  await browser.popup(1, { type: "download", id: 2 });
  expect(browser.messages("add")[0].links[0].headers).toEqual([]);
});

test("two clicks at once are one message", async () => {
  const browser = await caught();
  const both = await Promise.all([browser.page(1, { type: "download", id: 1 }), browser.popup(1, { type: "download", id: 1 })]);
  expect(both).toEqual([{ state: "sent" }, { state: "sent" }]);
  expect(browser.messages("add")).toHaveLength(1);
});

test("without an answer the same video is not sent again from its page, not even after a restart", async () => {
  const browser = await caught();
  browser.app = failing(FAILURES.unknown_outcome[0]);
  expect(await browser.page(1, { type: "download", id: 1 })).toMatchObject({ state: "unknown_outcome" });
  browser.start();
  expect(await browser.popup(1, { type: "download", id: 1 })).toEqual({ state: "unknown_outcome" });
  await browser.choose(1, { mediaType: "video", srcUrl: "https://cdn.test/film.mp4" });
  expect(browser.messages("add")).toHaveLength(1);
});

test("without an answer a link is not sent again by any way", async () => {
  const browser = await caught();
  const linkUrl = "https://files.test/big.iso";
  const item = { url: linkUrl };
  browser.app = failing(FAILURES.unknown_outcome[0]);
  await browser.choose(1, { linkUrl });
  await browser.download({ id: 1, ...item });
  await browser.download({ id: 2, ...item });
  await browser.visit(1, "https://site.test/watch");
  await browser.choose(1, { linkUrl });
  browser.start();
  await browser.download({ id: 3, ...item });
  await browser.visit(2, "https://other.test/");
  await browser.choose(2, { linkUrl });
  expect(browser.messages("add")).toHaveLength(1);
  expect(browser.toldOf("notice").at(-1)).toEqual([2, { type: "notice", state: "unknown_outcome" }]);
  expect(browser.cancelled).toEqual([]);
  // Another link of the same server is another matter.
  await browser.download({ id: 4, url: "https://files.test/other.iso" });
  expect(browser.messages("add")).toHaveLength(2);
});

test("a video without an answer is not sent as a download either, nor the other way round", async () => {
  const browser = await caught();
  browser.app = failing(FAILURES["a host that ended"][0]);
  await browser.page(1, { type: "download", id: 1 });
  await browser.download({ id: 1, url: "https://cdn.test/film.mp4" });
  expect(browser.messages("add")).toHaveLength(1);
  await browser.download({ id: 2, url: "https://cdn.test/b.mp4" });
  await browser.request(1, "https://cdn.test/b.mp4", file);
  expect(await browser.popup(1, { type: "download", id: 2 })).toEqual({ state: "unknown_outcome" });
  expect(browser.messages("add")).toHaveLength(2);
});

test("after a clear no the user can try again", async () => {
  const browser = await caught();
  browser.app = failing(FAILURES.not_running[0]);
  expect(await browser.page(1, { type: "download", id: 1 })).toMatchObject({ state: "not_running" });
  browser.app = failing({ ok: true });
  expect(await browser.page(1, { type: "download", id: 1 })).toEqual({ state: "sent" });
});
