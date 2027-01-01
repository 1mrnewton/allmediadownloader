import { expect, test } from "bun:test";
import { Browser, cookie, FAILURES, NAVIGATORS, failing, without } from "./browser.js";
import { browserName } from "../lib/browser.js";
import { became, Host, link } from "../lib/host.js";
import { make } from "../tools/messages.js";

test("the messages of the contract, one of each", async () => {
  const browser = new Browser();
  const host = new Host(browser.api, browser.navigator);
  for (let i = 0; i < 6; i++) await host.ping();
  browser.sent.length = 0;

  const answers = [
    await host.ping(),
    await host.show(),
    await host.add([
      link({
        url: "https://cdn.test/film.mp4",
        kind: "caught",
        pageUrl: "https://site.test/watch",
        pageTitle: "A film",
        fileName: "film.mp4",
        headers: [{ name: "Referer", value: "https://site.test/" }],
      }),
    ]),
  ];

  const from = '"from":{"browser":"chrome","version":"0.1.0"}';
  expect(browser.sent.map(({ host: name }) => name)).toEqual(Array(3).fill("app.allmedia.host"));
  expect(browser.sent.map(({ message }) => JSON.stringify(message))).toEqual([
    `{"v":1,"id":7,"type":"ping",${from}}`,
    `{"v":1,"id":8,"type":"show",${from}}`,
    '{"v":1,"id":9,"type":"add","links":[{"url":"https://cdn.test/film.mp4","kind":"caught",' +
      '"page_url":"https://site.test/watch","page_title":"A film","file_name":"film.mp4",' +
      `"headers":[{"name":"Referer","value":"https://site.test/"}]}],${from}}`,
  ]);
  expect(answers).toEqual([
    { id: 7, ok: true, running: true, version: "0.1.0" },
    { id: 8, ok: true },
    { id: 9, ok: true },
  ]);
});

test("the messages that the tests of the host and of the app begin with are this extension's own", async () => {
  // `bun run messages` writes them again.
  for (const [path, text] of Object.entries(await make())) expect(await Bun.file(path).text()).toBe(text);
});

test("the app hears of the extension when the browser starts, when it is new, and when the popup opens", async () => {
  const browser = new Browser({ navigator: NAVIGATORS.edge });
  const ping = (id) => ({ v: 1, id, type: "ping", from: { browser: "edge", version: "0.1.0" } });
  expect(browser.greeting.map(({ message }) => message)).toEqual([ping(1)]);

  // The browser stops the background script and wakes it up all day long.
  browser.start();
  await browser.visit(1, "https://site.test/");
  expect(browser.sent).toEqual([]);

  browser.api.runtime.onStartup.fire();
  await browser.settle();
  expect(browser.messages("ping")).toEqual([ping(1)]);
  await browser.popup(1, { type: "ping" });
  expect(browser.messages("ping")).toEqual([ping(1), ping(2)]);

  // Switched on again. Older browsers and Firefox don't tell.
  browser.api.runtime.onEnabled.fire();
  await browser.settle();
  expect(browser.messages("ping")).toEqual([ping(1), ping(2), ping(3)]);
  browser.chrome = false;
  browser.start();
  expect(browser.api.runtime.onEnabled).toBeUndefined();
});

test("Firefox sends neither its name nor the version of the add-on, with no message", async () => {
  const browser = new Browser({ takeOver: true, navigator: NAVIGATORS.firefox });
  expect(browser.greeting.map(({ message }) => message)).toEqual([{ v: 1, id: 1, type: "ping" }]);
  browser.granted.add("cookies");
  browser.cookies = [cookie("site.test", "own")];
  await browser.visit(1, "https://site.test/");
  await browser.request(1, "https://cdn.test/a.mp4", { type: "media", mime: "video/mp4" });
  await browser.popup(1, { type: "ping" });
  await browser.popup(1, { type: "show" });
  await browser.popup(1, { type: "download", id: (await browser.rows(1))[0].id });
  await browser.choose(1, { linkUrl: "https://files.test/a.pdf" });
  await browser.download({ id: 7 });
  await browser.popup(1, { type: "login", site: "site.test" });

  const fields = browser.sent.map(({ message }) => Object.keys(message).join(" "));
  const add = "v id type links";
  expect(fields).toEqual(["v id type", "v id type", add, add, add, "v id type site cookies"]);
  // Nor anywhere inside. The links have the headers of the page's own request.
  for (const { message } of browser.sent) expect(JSON.stringify(message)).not.toMatch(/firefox|0\.1\.0/i);
});

test("the browsers are told apart by what they call themselves", () => {
  const mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko)";
  const agent = (rest) => ({ userAgent: `${mac} ${rest}` });
  const brands = (...names) => ({ ...agent("Chrome/120.0.0.0 Safari/537.36"), userAgentData: { brands: names.map((brand) => ({ brand })) } });
  const all = [
    [NAVIGATORS.chrome, "chrome"],
    [NAVIGATORS.edge, "edge"],
    // The order of the brands changes.
    [brands("Microsoft Edge", "Not_A Brand", "Chromium"), "edge"],
    [brands("Chromium", "Brave", "Not_A Brand"), "other"],
    // Chromium itself has no other name, and the made-up one changes.
    [brands("Chromium", "Not_A Brand"), "chromium"],
    [brands("Not)A;Brand", "Chromium"), "chromium"],
    [brands(" Not A;Brand", "Chromium"), "chromium"],
    [brands("Chromium", "Not A Brand of Mine"), "other"],
    [brands("Not_A Brand"), "other"],
    [brands("constructor"), "other"],
    // Without brands the user agent has to do.
    [{ ...agent("Chrome/120.0.0.0 Safari/537.36"), userAgentData: { brands: [] } }, "chrome"],
    [agent("Chrome/120.0.0.0 Safari/537.36"), "chrome"],
    [agent("Chrome/120.0.0.0 Safari/537.36 Edg/120.0.0.0"), "edge"],
    [agent("Chrome/120.0.0.0 Safari/537.36 OPR/106.0.0.0"), "other"],
    [agent("Ubuntu Chromium/120.0.0.0 Chrome/120.0.0.0 Safari/537.36"), "chromium"],
    [agent("Ubuntu Chromium/120.0.0.0 Chrome/120.0.0.0 Safari/537.36 OPR/106.0.0.0"), "other"],
    [agent("Version/17.0 Safari/605.1.15"), "other"],
    // It never gets that far, and is told by something better.
    [NAVIGATORS.firefox, "other"],
    [{}, "other"],
  ];
  for (const [navigator, name] of all) expect([navigator, browserName(navigator)]).toEqual([navigator, name]);
});

test("of three links the answer says which one was left out, and why", async () => {
  const browser = new Browser();
  const host = new Host(browser.api, browser.navigator);
  const links = ["https://a.test/1", "magnet:?xt=urn:btih:a", "https://a.test/3"].map((url) => link({ url, kind: "chosen" }));
  browser.app = without((url) => url.startsWith("magnet:") && "Magnet links can’t be downloaded yet.");
  const answer = await host.add(links);
  expect([1, 2, 3].map((number) => became(answer, number))).toEqual([
    { state: "sent" },
    { state: "not_added", message: "Magnet links can’t be downloaded yet." },
    { state: "sent" },
  ]);
});

test("the answer of an older host is a yes to all, and a list that can't be read is no yes", async () => {
  const browser = new Browser();
  const host = new Host(browser.api, browser.navigator);
  const say = async (left_out) => {
    browser.app = ({ id }) => ({ id, ok: true, left_out });
    return became(await host.add([link({ url: "https://a.test/1", kind: "chosen" })]));
  };
  for (const none of [undefined, null, [], "one", 1]) expect(await say(none)).toEqual({ state: "sent" });
  for (const one of [null, 1, {}, { number: "1" }, { number: 1, message: ["no"] }]) {
    expect(await say([one])).toEqual({ state: "not_added", message: "" });
  }
  expect(await say([{ number: 2, message: "No." }])).toEqual({ state: "sent" });
  expect((await say([{ number: 1, message: "é".repeat(500) }])).message).toHaveLength(200);
});

for (const [name, [answer, error]] of Object.entries(FAILURES)) {
  test(`${name} is "${error}"`, async () => {
    const browser = new Browser();
    browser.app = failing(answer);
    const result = await new Host(browser.api, browser.navigator).show();
    expect(result).toMatchObject({ ok: false, error });
    expect(browser.sent).toHaveLength(1);
  });
}

test("an answer to another message is not taken", async () => {
  const browser = new Browser();
  browser.app = (message) => ({ id: message.id + 1, ok: true });
  const result = new Host(browser.api, browser.navigator).show();
  expect(await Promise.race([result, browser.settle().then(() => "waiting")])).toBe("waiting");
});

test("a host that can't read the message says so without an id", async () => {
  const browser = new Browser();
  browser.app = () => ({ id: null, ok: false, error: "bad_request", message: "" });
  expect(await new Host(browser.api, browser.navigator).show()).toMatchObject({ ok: false, error: "bad_request" });
});

test("fields without a value, and addresses that are not of the web, are left out", () => {
  expect(link({ url: "https://a.test/x", kind: "chosen", pageUrl: "chrome://newtab/", pageTitle: "", fileName: "" })).toEqual({
    url: "https://a.test/x",
    kind: "chosen",
    headers: [],
  });
  const long = link({ url: "https://a.test/x", pageTitle: "😀".repeat(600) });
  expect([...long.page_title]).toHaveLength(500);
  expect(long.page_title.isWellFormed()).toBe(true);
});
