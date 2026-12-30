import { expect, test } from "bun:test";
import { Browser, failing, without } from "./browser.js";
import { Page, load, settle } from "./dom.js";
import { open } from "../popup.js";
import { size } from "../lib/facts.js";

await load();
const html = await Bun.file(new URL("../popup.html", import.meta.url)).text();

/** The popup of a tab, with the real background script behind it. */
async function popup(browser, tabId = 1) {
  const page = new Page();
  for (const [, id] of html.matchAll(/ id="(\w+)"/g)) {
    const part = page.document.createElement("div");
    part.setAttribute("id", id);
    page.document.documentElement.append(part);
  }
  page.part = (id) => page.document.getElementById(id);
  const api = {
    runtime: { sendMessage: ({ tabId: tab, ...message }) => browser.popup(tab, message) },
    tabs: { query: async () => [{ id: tabId }] },
    storage: browser.api.storage,
  };
  await open(page.document, api);
  await browser.settle();
  page.switches = () => page.part("switches").querySelectorAll("label").map((line) => [line.textContent, line.querySelector("input").checked]);
  return page;
}

async function caught() {
  const browser = new Browser();
  await browser.visit(1, "https://www.example.com/", "<img src=x onerror=alert(1)>");
  await browser.request(1, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4", size: 142 * 1024 * 1024 });
  await browser.request(1, "https://cdn.test/v/master.m3u8", { mime: "application/x-mpegurl" });
  return browser;
}

test("the videos of the tab, with a page's title as text", async () => {
  const page = await popup(await caught());
  const rows = page.part("videos").children;
  expect(rows.map((row) => row.querySelector(".title").textContent)).toEqual(Array(2).fill("<img src=x onerror=alert(1)>"));
  expect(rows.map((row) => row.querySelector(".facts").textContent)).toEqual(["MP4 · 142 MB", "Stream"]);
  expect(page.part("videos").querySelectorAll("img")).toEqual([]);
  expect(page.part("empty").hidden).toBe(true);
  expect(page.part("connection").textContent).toBe("Connected");
  expect(page.switches()).toEqual([
    ["Catch videos on example.com", true],
    ["Catch videos on all sites", true],
    ["Take over downloads from the browser", false],
  ]);
});

test("a video caught while it is open appears", async () => {
  const browser = await caught();
  const page = await popup(browser);
  await browser.request(1, "https://cdn.test/b.webm", { type: "media", mime: "video/webm" });
  expect(page.part("videos").children).toHaveLength(3);
});

test("a download and its outcome", async () => {
  const browser = await caught();
  const page = await popup(browser);
  const button = page.part("videos").querySelectorAll("button")[0];
  button.fire("click");
  expect(button.disabled).toBe(true);
  await browser.settle();
  expect(browser.messages("add")).toHaveLength(1);
  expect(page.part("message").textContent).toBe("Sent to All Media Downloader");
  expect(button.disabled).toBe(false);
  await page.later(2000);
  expect(page.part("message").hidden).toBe(true);

  browser.app = failing({ ok: false, error: "not_running", message: "" });
  button.fire("click");
  await browser.settle();
  expect(page.part("message").textContent).toBe("All Media Downloader isn’t running. Open it and try again.");
  expect(page.part("message").className).toBe("failed");
});

test("three at once, of which the app leaves one out: its row says why, and the others are sent", async () => {
  const browser = await caught();
  await browser.request(1, "https://cdn.test/b.webm", { type: "media", mime: "video/webm" });
  browser.app = without((url) => url.endsWith("master.m3u8") && "The app couldn’t add this link.");
  const page = await popup(browser);
  const lines = () => page.part("videos").children.map((row) => row.querySelector(".text").children[1].textContent);
  const facts = lines();
  for (const button of page.part("videos").querySelectorAll("button")) button.fire("click");
  await browser.settle();
  expect(browser.messages("add")).toHaveLength(3);
  const [first, , third] = facts;
  expect(facts[1]).toBe("Stream");
  expect(lines()).toEqual([first, "Not added: The app couldn’t add this link.", third]);
  expect(page.part("videos").querySelectorAll(".why").map((why) => why.attributes.role)).toEqual(["alert"]);
  expect(page.part("message").textContent).toBe("Sent to All Media Downloader");
  await page.later(4000);
  await browser.settle();
  expect(lines()).toEqual(facts);
});

test("a video that the app refuses says so in its row, until the next click", async () => {
  const browser = await caught();
  browser.app = failing({ ok: false, error: "refused", message: "The disk is full." });
  const page = await popup(browser);
  const click = async () => {
    page.part("videos").querySelectorAll("button")[1].fire("click");
    await browser.settle();
  };
  const why = () => page.part("videos").querySelectorAll(".why").map((one) => one.textContent);
  await click();
  expect(why()).toEqual(["Not added: The disk is full."]);
  expect(page.part("message").textContent).toBe("");
  // A second reason has its own four seconds.
  await page.later(3000);
  browser.app = failing({ ok: false, error: "refused", message: "The disk is still full." });
  await click();
  await page.later(3000);
  await browser.settle();
  expect(why()).toEqual(["Not added: The disk is still full."]);
  browser.app = without(() => null);
  await click();
  expect(why()).toEqual([]);
});

/** An app that answers when the test lets it. */
function slow(browser) {
  let give;
  browser.app = ({ id }) => new Promise((answer) => (give = (what) => answer({ id, ...what })));
  return async (what) => {
    give(what);
    await browser.settle();
  };
}

const FULL = { ok: false, error: "refused", message: "The disk is full." };

test("the next click takes the last reason away before the app has answered", async () => {
  const browser = await caught();
  browser.app = failing(FULL);
  const page = await popup(browser);
  const rows = () => page.part("videos").children;
  rows()[1].querySelector("button").fire("click");
  await browser.settle();
  expect(rows()[1].querySelector(".why").textContent).toBe("Not added: The disk is full.");

  const answer = slow(browser);
  rows()[1].querySelector("button").fire("click");
  await browser.settle();
  expect(rows()[1].querySelector(".why")).toBeNull();
  expect(rows()[1].querySelector(".facts").textContent).toBe("Stream");
  expect(rows().map((row) => row.querySelector("button").disabled)).toEqual([false, true]);
  await answer({ ok: true });
  expect(rows().map((row) => row.querySelector("button").disabled)).toEqual([false, false]);
});

test("a refusal whose row is gone is said in the message line", async () => {
  const browser = await caught();
  const page = await popup(browser);
  const answer = slow(browser);
  page.part("videos").querySelectorAll("button")[1].fire("click");
  await browser.settle();
  await browser.visit(1, "https://www.example.com/next");
  expect(page.part("videos").children).toHaveLength(0);
  await answer(FULL);
  expect(page.part("message").textContent).toBe("Not added: The disk is full.");
  expect([page.part("message").hidden, page.part("message").className]).toEqual([false, "failed"]);
  // The same video again is a new one, and nothing is said of it.
  await browser.request(1, "https://cdn.test/v/master.m3u8", { mime: "application/x-mpegurl" });
  expect(page.part("videos").querySelectorAll(".why")).toEqual([]);
});

test("a protected video has a tag in place of the button", async () => {
  const browser = await caught();
  await browser.page(1, { type: "protected", stream: true });
  const row = (await popup(browser)).part("videos").children[1];
  expect(row.querySelector(".tag").textContent).toBe("DRM-protected");
  expect(row.querySelector("button")).toBeNull();
});

test("nothing caught, and no app", async () => {
  const browser = new Browser();
  browser.app = () => "Specified native messaging host not found.";
  await browser.visit(1, "chrome://newtab/");
  const page = await popup(browser);
  expect(page.part("empty").hidden).toBe(false);
  expect(html).toContain("No video found on this page.");
  expect(page.part("connection").textContent).toBe("Not running");
  // This is no site, so there is nothing to switch off for it.
  expect(page.switches().map(([label]) => label)).toEqual(["Catch videos on all sites", "Take over downloads from the browser"]);
});

test("the switches", async () => {
  const browser = await caught();
  const page = await popup(browser);
  const flip = async (index, on) => {
    const input = page.part("switches").querySelectorAll("input")[index];
    input.checked = on;
    input.fire("change");
    await browser.settle();
  };
  await flip(0, false);
  expect(page.part("videos").children).toHaveLength(0);
  expect(page.switches()[0]).toEqual(["Catch videos on example.com", false]);
  await flip(1, false);
  expect(page.part("switches").querySelectorAll("input")[0].disabled).toBe(true);
  await flip(2, true);
  expect(JSON.parse(browser.local.data.get("settings"))).toEqual({ catchVideos: false, sitesOff: ["example.com"], takeOver: true });
});

test("the link opens the app and closes the popup", async () => {
  const browser = await caught();
  const page = await popup(browser);
  page.part("open").fire("click");
  await browser.settle();
  expect(browser.messages("show")).toHaveLength(1);
  expect(page.closed).toBe(true);
});

test("sizes as the app writes them", () => {
  const all = [512, 1536, 24_956_108, 700 * 1024 ** 2, 1.42 * 1024 ** 3, 1024 ** 2 - 1];
  expect(all.map((bytes) => size(Math.round(bytes)))).toEqual(["512 B", "1.50 KB", "23.8 MB", "700 MB", "1.42 GB", "1.00 MB"]);
});
