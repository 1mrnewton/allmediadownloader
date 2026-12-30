// The popup over the stand-in for the browser.

import { Page, load } from "./dom.js";
import { open } from "../popup.js";

await load();
export const html = await Bun.file(new URL("../popup.html", import.meta.url)).text();

/** The popup of a tab, with the real background script behind it. */
export async function popup(browser, tabId = 1) {
  const page = new Page();
  for (const [, id] of html.matchAll(/ id="(\w+)"/g)) {
    const part = page.document.createElement("div");
    part.setAttribute("id", id);
    page.document.documentElement.append(part);
  }
  page.part = (id) => page.document.getElementById(id);
  /** The browser hears of a permission only while it hands out a click. */
  let clicking = false;
  page.click = async (id) => {
    clicking = true;
    page.part(id).fire("click");
    clicking = false;
    await browser.settle();
  };
  const permissions = {
    request(wanted) {
      if (!clicking) throw new Error("This function must be called during a user gesture");
      return browser.api.permissions.request(wanted);
    },
  };
  const api = {
    permissions,
    runtime: { sendMessage: ({ tabId: tab, ...message }) => browser.popup(tab, message) },
    tabs: { query: async () => [{ id: tabId, ...browser.tabs.get(tabId) }] },
    storage: browser.api.storage,
  };
  await open(page.document, api);
  await browser.settle();
  page.switches = () => page.part("switches").querySelectorAll("label").map((line) => [line.textContent, line.querySelector("input").checked]);
  return page;
}
