// Writes the messages that the tests of the native host and of the app begin
// with, so that these three cannot drift apart: every kind of link, and the
// login of a site, as this extension sends them from a stand-in browser. Run it
// with `bun run messages` after a change to what is sent; a test compares.

import { join } from "node:path";
import { Browser, cookie, NAVIGATORS } from "../tests/browser.js";

const TESTS = join(import.meta.dir, "../../../apps/allmedia-native-host/tests");
/** Links of every kind. */
const LINKS = join(TESTS, "from-extension.json");
/** The login of one site. */
const LOGIN = join(TESTS, "cookies-from-extension.json");
const PAGE = "https://site.test/watch?v=7";
const TITLE = "A talk: part 1/2";
/** The tests look for this word where nothing of a link may be. */
const SECRET = "?sig=s3cr3t";
const send = { Cookie: "session=s3cr3t", Origin: "https://site.test" };

const HLS = { mime: "application/x-mpegurl", send };

export async function make() {
  const chrome = new Browser();
  await chrome.visit(1, PAGE, TITLE);
  await chrome.request(1, `https://cdn.test/v/master.m3u8${SECRET}`, HLS);
  await chrome.request(1, `https://cdn.test/v/The%20clip.mp4${SECRET}`, { type: "media", mime: "video/mp4", send });
  // Two that were caught, with the popup and with the button on the page.
  const [stream, file] = await chrome.rows(1);
  await chrome.popup(1, { type: "download", id: stream.id });
  await chrome.page(1, { type: "download", id: file.id });
  // From the menu: a document, and a video that the page links to.
  await chrome.choose(1, { linkUrl: `https://files.test/Report.pdf${SECRET}` });
  await chrome.choose(1, { linkUrl: `https://files.test/In%20full.mp4${SECRET}` });

  // Downloads of another browser: one with a name, and one without yet.
  const firefox = new Browser({ takeOver: true, navigator: NAVIGATORS.firefox });
  for (const [id, filename] of [[7, "/home/someone/Slides (1).zip"], [8, ""]]) {
    await firefox.download({ id, url: `https://files.test/get/${id}${SECRET}`, referrer: PAGE, filename });
  }
  // One that was caught on a page without a title.
  await firefox.visit(2, PAGE, "");
  await firefox.request(2, `https://cdn.test/w/untitled.m3u8${SECRET}`, HLS);
  await firefox.popup(2, { type: "download", id: (await firefox.rows(2))[0].id });

  const lines = [chrome, firefox].flatMap((browser) => browser.messages("add")).map((message) => JSON.stringify(message));
  return { [LINKS]: `[\n  ${lines.join(",\n  ")}\n]\n`, [LOGIN]: await login() };
}

/** For a page of www.example.com in a browser that has those of others too. */
async function login() {
  const edge = new Browser({ navigator: NAVIGATORS.edge });
  edge.granted.add("cookies");
  edge.cookies = [
    cookie(".example.com", "sid", "s3cr3t-sid", { secure: true, session: false, expirationDate: 4102444800.25 }),
    cookie("www.example.com", "member", "s3cr3t-member"),
    cookie(".example.com", "part", "s3cr3t-part", { secure: true, partitionKey: { topLevelSite: "https://example.com" } }),
    cookie("other.org", "sid", "s3cr3t-other"),
  ];
  await edge.visit(1, "https://www.example.com/account");
  await edge.popup(1, { type: "login", site: "example.com" });
  const [message] = edge.messages("cookies");
  return `${JSON.stringify(message)}\n`;
}

if (import.meta.main) {
  for (const [path, text] of Object.entries(await make())) await Bun.write(path, text);
}
