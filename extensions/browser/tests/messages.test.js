import { expect, test } from "bun:test";
import { Browser, FAILURES, failing } from "./browser.js";
import { Host, link } from "../lib/host.js";

test("the messages of the contract, one of each", async () => {
  const browser = new Browser();
  const host = new Host(browser.api);
  for (let i = 0; i < 6; i++) await host.ping();
  browser.sent.length = 0;

  const answers = [
    await host.ping(),
    await host.show(),
    await host.add([
      link({
        url: "https://cdn.test/film.mp4",
        pageUrl: "https://site.test/watch",
        pageTitle: "A film",
        fileName: "film.mp4",
        headers: [{ name: "Referer", value: "https://site.test/" }],
      }),
    ]),
  ];

  expect(browser.sent.map(({ host: name }) => name)).toEqual(Array(3).fill("app.allmedia.host"));
  expect(browser.sent.map(({ message }) => JSON.stringify(message))).toEqual([
    '{"v":1,"id":7,"type":"ping"}',
    '{"v":1,"id":8,"type":"show"}',
    '{"v":1,"id":9,"type":"add","links":[{"url":"https://cdn.test/film.mp4","page_url":"https://site.test/watch",' +
      '"page_title":"A film","file_name":"film.mp4","headers":[{"name":"Referer","value":"https://site.test/"}]}]}',
  ]);
  expect(answers).toEqual([
    { id: 7, ok: true, running: true, version: "0.1.0" },
    { id: 8, ok: true },
    { id: 9, ok: true },
  ]);
});

for (const [name, [answer, error]] of Object.entries(FAILURES)) {
  test(`${name} is "${error}"`, async () => {
    const browser = new Browser();
    browser.app = failing(answer);
    const result = await new Host(browser.api).show();
    expect(result).toMatchObject({ ok: false, error });
    expect(browser.sent).toHaveLength(1);
  });
}

test("an answer to another message is not taken", async () => {
  const browser = new Browser();
  browser.app = (message) => ({ id: message.id + 1, ok: true });
  const result = new Host(browser.api).show();
  expect(await Promise.race([result, browser.settle().then(() => "waiting")])).toBe("waiting");
});

test("a host that can't read the message says so without an id", async () => {
  const browser = new Browser();
  browser.app = () => ({ id: null, ok: false, error: "bad_request", message: "" });
  expect(await new Host(browser.api).show()).toMatchObject({ ok: false, error: "bad_request" });
});

test("fields without a value, and addresses that are not of the web, are left out", () => {
  expect(link({ url: "https://a.test/x", pageUrl: "chrome://newtab/", pageTitle: "", fileName: "" })).toEqual({
    url: "https://a.test/x",
    headers: [],
  });
  const long = link({ url: "https://a.test/x", pageTitle: "😀".repeat(600) });
  expect([...long.page_title]).toHaveLength(500);
  expect(long.page_title.isWellFormed()).toBe(true);
});
