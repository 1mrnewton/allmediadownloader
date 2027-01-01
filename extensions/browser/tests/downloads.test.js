import { describe, expect, test } from "bun:test";
import { Browser, FAILURES, failing, without } from "./browser.js";

const taking = () => new Browser({ takeOver: true });

test("the browser's download is cancelled only after the app said yes", async () => {
  const browser = taking();
  let answer;
  browser.app = (message) => new Promise((resolve) => (answer = () => resolve({ id: message.id, ok: true })));
  await browser.download({ id: 5, url: "https://files.test/big.iso", filename: "/Users/someone/Downloads/big.iso" });

  expect(browser.messages("add")).toHaveLength(1);
  expect(browser.cancelled).toEqual([]);
  answer();
  await browser.settle();
  expect(browser.cancelled).toEqual([5]);
  expect(browser.messages("add")[0].links).toEqual([
    {
      url: "https://files.test/big.iso",
      kind: "download",
      page_url: "https://files.test/list",
      file_name: "big.iso",
      headers: [{ name: "Referer", value: "https://files.test/list" }],
    },
  ]);
});

for (const [name, [answer]] of Object.entries(FAILURES)) {
  test(`after ${name} it goes on in the browser and nothing is sent twice`, async () => {
    const browser = taking();
    browser.app = failing(answer);
    await browser.download({ id: 5 });
    // The browser may announce the same download again.
    await browser.download({ id: 5 });
    expect(browser.messages("add")).toHaveLength(1);
    expect(browser.cancelled).toEqual([]);
  });
}

test("one that the app leaves out goes on in the browser, and the next one is taken", async () => {
  const browser = taking();
  browser.app = without((url) => url.endsWith(".iso") && "The app couldn’t add this link.");
  await browser.download({ id: 5 });
  expect(browser.messages("add")).toHaveLength(1);
  expect(browser.cancelled).toEqual([]);
  await browser.download({ id: 6, url: "https://files.test/a.zip" });
  expect(browser.cancelled).toEqual([6]);
});

test("a second download of the link waits for the first one's answer", async () => {
  const browser = taking();
  let answer;
  browser.app = (message) => new Promise((resolve) => (answer = () => resolve({ id: message.id, ok: false, error: "unknown_outcome" })));
  await browser.download({ id: 5 });
  await browser.download({ id: 6 });
  answer();
  await browser.settle();
  await browser.download({ id: 7 });
  expect(browser.messages("add")).toHaveLength(1);
  expect(browser.cancelled).toEqual([]);
});

describe("left to the browser", () => {
  const left = {
    "a blob": { url: "blob:https://site.test/1", finalUrl: "blob:https://site.test/1" },
    "a data address": { url: "data:text/plain,x", finalUrl: "data:text/plain,x" },
    "a file that ends as a blob": { finalUrl: "blob:https://site.test/1" },
    "another protocol": { url: "ftp://files.test/a", finalUrl: "ftp://files.test/a" },
    "a private window": { incognito: true },
    "a download of this extension": { byExtensionId: "abcdefghijklmnopabcdefghijklmnop" },
    "a download of another extension": { byExtensionId: "other" },
    "a finished one from the list": { state: "complete" },
    "an old one from the list": { startTime: "2026-01-01T00:00:00Z" },
    "a protected service": { referrer: "https://www.netflix.com/watch/1" },
    "a protected service with the dot of a full name": { referrer: "https://www.netflix.com./watch/1" },
    "a file of one": { url: "https://www.netflix.com./x", finalUrl: "https://www.netflix.com./x" },
  };
  for (const [name, item] of Object.entries(left)) {
    test(name, async () => {
      const browser = taking();
      await browser.download(item);
      expect(browser.sent).toEqual([]);
      expect(browser.cancelled).toEqual([]);
    });
  }

  test("everything, until the user switches it on, and after switching it off", async () => {
    const browser = new Browser();
    await browser.visit(1, "https://site.test/");
    await browser.download({ id: 1 });
    expect(browser.sent).toEqual([]);
    await browser.popup(1, { type: "set", name: "takeOver", on: true });
    await browser.download({ id: 2 });
    expect(browser.cancelled).toEqual([2]);
    await browser.popup(1, { type: "set", name: "takeOver", on: false });
    await browser.download({ id: 3 });
    expect(browser.cancelled).toEqual([2]);
  });

  test("the answer to a form, and a sign-in by header", async () => {
    const browser = taking();
    await browser.request(1, "https://files.test/form", { type: "main_frame", method: "POST" });
    await browser.download({ id: 1, url: "https://files.test/form" });
    await browser.request(1, "https://files.test/basic", { type: "main_frame", send: { Authorization: "Basic x" } });
    await browser.download({ id: 2, url: "https://files.test/basic" });
    expect(browser.sent).toEqual([]);
  });
});

test("in a private window only a click sends something: on a video in the popup or on the page, or in the menu", async () => {
  const browser = taking();
  await browser.visit(1, "https://site.test/watch");
  browser.tabs.get(1).incognito = true;
  await browser.request(1, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4" });
  await browser.request(1, "https://cdn.test/b.mp4", { type: "media", mime: "video/mp4" });
  await browser.download({ id: 8, incognito: true, referrer: "https://site.test/watch" });
  expect([browser.sent, browser.cancelled]).toEqual([[], []]);

  const [first, second] = await browser.rows(1);
  expect(await browser.popup(1, { type: "download", id: first.id })).toEqual({ state: "sent" });
  expect(await browser.page(1, { type: "download", id: second.id })).toEqual({ state: "sent" });
  await browser.choose(1, { linkUrl: "https://files.test/a.pdf" });
  expect(browser.messages("add").map(({ links: [{ url, kind }] }) => [url, kind])).toEqual([
    ["https://cdn.test/a.mp4", "caught"],
    ["https://cdn.test/b.mp4", "caught"],
    ["https://files.test/a.pdf", "chosen"],
  ]);
  // A window that is not private beside it is as ever.
  await browser.download({ id: 9 });
  expect(browser.cancelled).toEqual([9]);
});

test("a taken-over download has the page's plain headers and no cookie: nobody clicked for the app", async () => {
  const browser = taking();
  await browser.request(1, "https://files.test/big.iso", { type: "main_frame", send: { Cookie: "session=1" } });
  await browser.download({});
  expect(browser.messages("add")[0].links[0].headers).toEqual([
    { name: "Referer", value: "https://site.test/" },
    { name: "User-Agent", value: "Test/1.0" },
  ]);
});
