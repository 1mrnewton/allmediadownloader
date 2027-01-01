// The login of one site, from the click to what goes to the app. All cookies
// are made up here.

import { expect, spyOn, test } from "bun:test";
import { Browser, cookie, failing, NAVIGATORS } from "./browser.js";
import { popup } from "./popup.js";
import { PROTECTED_HOSTS } from "../lib/hosts.js";

const SECRET = "s3cr3t";
const APP = "All Media Downloader";

async function site(url = "https://example.com/", options) {
  const browser = new Browser(options);
  browser.cookies = [
    cookie("example.com", "own"),
    cookie("www.example.com", "www"),
    cookie("other.org", "other"),
    cookie(".notexample.com", "alike"),
  ];
  await browser.visit(1, url);
  return browser;
}

const names = (message) => message.cookies.map(({ name }) => name).sort();
const said = (page) => (page.part("message").hidden ? null : page.part("message").textContent);

test("one click hands over the cookies of the page's site and of no other", async () => {
  const browser = await site();
  const page = await popup(browser);
  expect(page.part("send").textContent).toBe("Send this site’s login to the app");
  expect(page.part("about").textContent).toBe(`Hands the cookies of example.com to ${APP} on this computer.`);
  await page.click("send");
  const [message, ...more] = browser.messages("cookies");
  expect(more).toEqual([]);
  expect([message.site, names(message)]).toEqual(["example.com", ["own", "www"]]);
  // Only what the app needs of each.
  expect(Object.keys(message.cookies[0])).toEqual(["name", "value", "domain", "hostOnly", "path", "secure", "httpOnly", "session"]);
  expect(said(page)).toBe(`${APP} asks whether to keep this login. Answer it there.`);
  expect(page.part("message").className).toBe("");

  // Another site has a click of its own, though the browser allows it by now.
  await browser.visit(1, "https://other.org/");
  await popup(browser);
  expect(browser.messages("cookies")).toHaveLength(1);
  await (await popup(browser)).click("send");
  expect(browser.messages("cookies").map(({ site }) => site)).toEqual(["example.com", "other.org"]);
  expect(names(browser.messages("cookies")[1])).toEqual(["other"]);
});

test("a page gets what its parents have for it, and what lies below", async () => {
  const browser = await site("https://www.example.com/account/");
  browser.cookies = [
    cookie(".example.com", "parent"),
    cookie("example.com", "not sent to www"),
    cookie("media.www.example.com", "below"),
    cookie(".www.example.com", "deep", SECRET, { path: "/elsewhere" }),
    cookie("api.example.com", "beside"),
    cookie(".www.example.com", "part", SECRET, { partitionKey: { topLevelSite: "https://example.com" } }),
    cookie(".www.example.com", "part of others", SECRET, { partitionKey: { topLevelSite: "https://other.org" } }),
  ];
  await (await popup(browser)).click("send");
  const [message] = browser.messages("cookies");
  expect(names(message)).toEqual(["below", "deep", "parent", "part"]);
  expect(message.cookies.find(({ name }) => name === "part").partitionKey).toEqual({ topLevelSite: "https://example.com" });
  // The browser was never asked for more either.
  for (const { url, domain, storeId } of browser.asked) {
    expect([url ?? domain, storeId]).toEqual([url ? "https://www.example.com/account/" : "www.example.com", "0"]);
  }
});

test("two sites below one shared suffix: neither gets the cookies of the other", async () => {
  const all = [
    cookie("a.github.io", "a"),
    cookie(".a.github.io", "a and below"),
    cookie("www.a.github.io", "below a"),
    cookie("b.github.io", "b"),
    cookie(".b.github.io", "b and below"),
    cookie("a.b.github.io", "a below b"),
    cookie("ba.github.io", "alike"),
    cookie("github.io", "the suffix itself"),
  ];
  const sent = async (url) => {
    const browser = await site(url);
    browser.cookies = all;
    await (await popup(browser)).click("send");
    return names(browser.messages("cookies")[0]);
  };
  expect(await sent("https://a.github.io/")).toEqual(["a", "a and below", "below a"]);
  expect(await sent("https://b.github.io/")).toEqual(["a below b", "b", "b and below"]);
  // A known limit, in the README: the page of the suffix itself has them all below it.
  expect(await sent("https://github.io/")).toHaveLength(all.length);
});

test("without the permission nothing reaches for a cookie", async () => {
  const browser = await site();
  await browser.request(1, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4" });
  const page = await popup(browser);
  for (const { id } of await browser.rows(1)) await browser.popup(1, { type: "download", id });
  await browser.choose(1, { linkUrl: "https://files.test/a.pdf" });
  await browser.download({ url: "https://files.test/b.zip" });
  // A page can't ask for it, and the popup's word alone is not enough.
  expect(await browser.page(1, { type: "login", site: "example.com" })).toBeUndefined();
  expect(await browser.popup(1, { type: "login", site: "example.com" })).toEqual({ state: "not_allowed" });

  browser.grants = false;
  await page.click("send");
  expect(said(page)).toBe("Not sent. The browser may not hand over cookies without your permission.");
  expect(page.part("message").className).toBe("");
  expect(page.part("send").disabled).toBe(false);
  await page.later(60_000);
  expect([browser.touched, browser.asked, browser.messages("cookies")]).toEqual([0, [], []]);
});

test("allowed once, it still happens at a click only", async () => {
  const browser = await site();
  browser.granted.add("cookies");
  await popup(browser);
  browser.start();
  await browser.visit(1, "https://example.com/next");
  await browser.request(1, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4" });
  await browser.choose(1, { linkUrl: "https://files.test/a.pdf" });
  expect([browser.asked, browser.messages("cookies")]).toEqual([[], []]);
});

test("every way in which it fails says its own sentence", async () => {
  const many = (count, value = "v") => Array.from({ length: count }, (_, i) => cookie("example.com", `c${i}`, value));
  const app = (error, message = "") => failing({ ok: false, error, message });
  const cases = [
    [{ app: app("not_running") }, `${APP} isn’t running. Open it and try again.`],
    [{ app: app("refused", "Finish the import that is open in the app first.") }, "Finish the import that is open in the app first."],
    [{ app: app("version") }, `This extension and ${APP} don’t fit together. Update both.`],
    [{ app: app("unknown_outcome") }, `No answer from ${APP}. It may have this already: look there.`],
    [{ app: app("bad_request") }, "Not sent. A cookie of this site has something in it that no cookie may have."],
    [{ cookies: [] }, "There are no cookies for this site. Sign in on the page first.", true],
    [{ cookies: many(401) }, "Not sent. This site has more than 400 cookies.", true],
    [{ cookies: many(1, "é".repeat(2048)) }, "Not sent. The cookies of this site are too large.", true],
    [{ cookies: many(300, "v".repeat(4000)) }, "Not sent. The cookies of this site are too large.", true],
    [{ cookies: many(1, "a\r\nX: b") }, "Not sent. A cookie of this site has something in it that no cookie may have.", true],
    [{ hidden: true }, "Not sent. The browser didn’t give the cookies of this site.", true],
  ];
  for (const [{ hidden, ...change }, sentence, isUnsent] of cases) {
    const browser = Object.assign(await site(), change);
    const page = await popup(browser);
    browser.granted.add("cookies");
    // A store that the extension may not see, as of a private window.
    if (hidden) browser.api.tabs.get = async (id) => ({ id: id + 1, ...browser.tabs.get(id) });
    await page.click("send");
    expect(said(page)).toBe(sentence);
    expect([...sentence].length).toBeLessThanOrEqual(100);
    expect([sentence, browser.messages("cookies").length]).toEqual([sentence, isUnsent ? 0 : 1]);
    expect(page.part("message").className).toBe("failed");
  }
});

test("as many and as large as the app takes", async () => {
  const browser = await site();
  browser.cookies = Array.from({ length: 400 }, (_, i) => cookie("example.com", `c${String(i).padStart(3, "0")}`, "v".repeat(i ? 1000 : 4092)));
  await (await popup(browser)).click("send");
  expect(browser.messages("cookies")[0].cookies).toHaveLength(400);
});

test("the site is the one that the popup names", async () => {
  const browser = await site();
  const page = await popup(browser);
  // The tab has gone on, and the popup has not heard of it yet.
  browser.tabs.set(1, { url: "https://other.org/", title: "" });
  await page.click("send");
  expect(said(page)).toBe("Not sent. The page has changed since you opened this.");
  expect(browser.asked).toEqual([]);
});

test("no button where there is no site", async () => {
  const browser = await site("chrome://settings/");
  const page = await popup(browser);
  expect(page.part("login").hidden).toBe(true);
  expect(await browser.popup(1, { type: "login", site: null })).toEqual({ state: "moved" });
  await browser.visit(1, "https://example.com/");
  expect((await popup(browser)).part("login").hidden).toBe(false);
});

test("a protected service is not offered the button, and a message for it is refused", async () => {
  const browser = await site();
  browser.granted.add("cookies");
  for (const host of PROTECTED_HOSTS) {
    for (const name of [host, `www.${host}`, `www.${host}.`]) {
      browser.cookies = [cookie(name, "own"), cookie(`.${host}`, "parent")];
      await browser.visit(1, `https://${name}/watch/1`);
      const page = await popup(browser);
      expect([name, page.part("login").hidden, page.part("about").textContent]).toEqual([name, true, ""]);
      // The switch for the site is still there.
      const named = name.replace(/^www\./, "");
      expect(page.switches()[0][0]).toBe(`Catch videos on ${named}`);
      expect([name, await browser.popup(1, { type: "login", site: named })]).toEqual([name, { state: "protected" }]);
    }
  }
  expect([browser.asked, browser.messages("cookies")]).toEqual([[], []]);

  // A name that only looks like one of them is a site like any other.
  await browser.visit(1, "https://notnetflix.com/");
  expect((await popup(browser)).part("login").hidden).toBe(false);
});

test("the button goes when the tab goes on to a protected service", async () => {
  const browser = await site();
  const page = await popup(browser);
  expect(page.part("login").hidden).toBe(false);
  await browser.visit(1, "https://www.netflix.com/");
  await browser.settle();
  expect(page.part("login").hidden).toBe(true);
  await page.click("send");
  expect([browser.asked, browser.messages("cookies")]).toEqual([[], []]);
});

test("a private window is not offered the button, and a message for it is refused", async () => {
  for (const navigator of Object.values(NAVIGATORS)) {
    const browser = await site("https://example.com/", { navigator });
    browser.granted.add("cookies");
    browser.tabs.set(2, { url: "https://example.com/", title: "", incognito: true });
    browser.stores = { 1: [2] };
    browser.cookies.push(cookie("example.com", "private", SECRET, { storeId: "1" }));
    const page = await popup(browser, 2);
    expect([page.part("login").hidden, page.part("about").textContent]).toEqual([true, ""]);
    // The rest of the popup is there.
    expect(page.switches()[0][0]).toBe("Catch videos on example.com");
    await page.click("send");
    expect(await browser.popup(2, { type: "login", site: "example.com" })).toEqual({ state: "private" });
    expect([browser.asked, browser.messages("cookies")]).toEqual([[], []]);

    // The window beside it sends its own, and none of the private one.
    await (await popup(browser, 1)).click("send");
    expect(browser.messages("cookies").map(names)).toEqual([["own", "www"]]);
  }
});

test("Firefox: a container has its own, and nothing is asked that only Chrome knows", async () => {
  const browser = await site("https://example.com/", { navigator: NAVIGATORS.firefox });
  browser.chrome = false;
  browser.start();
  browser.tabs.set(1, { ...browser.tabs.get(1), cookieStoreId: "firefox-container-3" });
  browser.cookies.push(cookie("example.com", "of the container", SECRET, { storeId: "firefox-container-3" }));
  await (await popup(browser)).click("send");
  expect(names(browser.messages("cookies")[0])).toEqual(["of the container"]);
  expect(browser.asked.some((asked) => "partitionKey" in asked)).toBe(false);
});

test("no value and no name of a cookie is logged, kept or shown", async () => {
  const written = [];
  const spies = ["log", "info", "warn", "error", "debug"].map((name) => spyOn(console, name).mockImplementation((...all) => void written.push(all)));
  try {
    const browser = await site();
    browser.cookies = [cookie("example.com", `${SECRET}-name`, `${SECRET}-value`)];
    const answers = [
      browser.app,
      failing({ ok: false, error: "refused", message: "Finish the import that is open in the app first." }),
      failing("Native host has exited."),
    ];
    const shown = [];
    for (const app of answers) {
      browser.app = app;
      const page = await popup(browser);
      await page.click("send");
      shown.push(page.document.documentElement.textContent, said(page));
    }
    // One that the browser fails to give, with a reason that says too much.
    Object.defineProperty(browser.api, "cookies", { value: { getAllCookieStores: async () => { throw new Error(SECRET); } } });
    const page = await popup(browser);
    await page.click("send");
    shown.push(said(page));
    expect(browser.messages("cookies")).toHaveLength(3);
    expect(JSON.stringify(browser.messages("cookies"))).toContain(SECRET);
    const kept = [...browser.local.data, ...browser.session.data, ...browser.badges, browser.told];
    expect(browser.session.data.size).toBeGreaterThan(0);
    expect(JSON.stringify([kept, shown, written])).not.toContain(SECRET);
  } finally {
    for (const spy of spies) spy.mockRestore();
  }
});
