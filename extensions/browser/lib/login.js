// The login of one site: the cookies that the browser has for the page of one
// tab. They are read when the user has clicked for it and never else, go to
// the app, and are not kept, shown or written anywhere here.

import { web } from "./hosts.js";

/** As much as the app takes, and all of them or none. */
const MAX_COOKIES = 400;
/** In bytes, the name and the value together. Browsers take no more either. */
const MAX_COOKIE = 4096;
/** In bytes, all of them as text. The whole message may have 1 MiB. */
const MAX_ALL = 900_000;
/** No line breaks nor their like, which could begin a header of their own. A tab is allowed. */
const BROKEN = /[\u0000-\u0008\u000A-\u001F\u007F]/;

const PERMISSION = { permissions: ["cookies"] };
const bytes = (text) => new TextEncoder().encode(text).length;

/**
 * The cookies for the page of a tab: `{ site, cookies }`, or `{ state }` with
 * why there are none to send.
 */
export async function loginOf(api, tab) {
  const site = web(tab?.url)?.hostname;
  if (!site) return { state: "unreadable" };
  if (!(await api.permissions.contains(PERMISSION))) return { state: "not_allowed" };
  let found;
  try {
    found = await read(api.cookies, tab, site);
  } catch {
    // Not even the error is kept: nobody knows what is in it.
    return { state: "unreadable" };
  }
  const cookies = found.map(sendable);
  if (!cookies.length) return { state: "no_login" };
  if (cookies.length > MAX_COOKIES) return { state: "too_many" };
  if (cookies.some((one) => bytes(one.name + one.value) > MAX_COOKIE)) return { state: "too_large" };
  if (bytes(JSON.stringify(cookies)) > MAX_ALL) return { state: "too_large" };
  if (cookies.some((one) => BROKEN.test(one.name + one.value + one.path))) return { state: "broken" };
  return { site, cookies };
}

/**
 * What the page itself is sent, which has the cookies of the domains above it,
 * and what its host and those below it have. The browser knows where a site
 * ends, and never gives a cookie of another one for these questions.
 */
async function read(cookies, tab, site) {
  const storeId = await storeOf(cookies, tab);
  // What a site keeps apart for the pages of its own (`Partitioned`). Only a
  // browser that can say which part it is gives them.
  const part = await cookies.getPartitionKey?.({ tabId: tab.id, frameId: 0 });
  const parts = [{}, ...(part?.partitionKey ? [{ partitionKey: part.partitionKey }] : [])];
  const questions = parts.flatMap((one) => [{ ...one, url: tab.url, storeId }, { ...one, domain: site, storeId }]);
  const all = (await Promise.all(questions.map((question) => cookies.getAll(question)))).flat();
  const key = (one) => JSON.stringify([one.name, one.domain, one.path, one.partitionKey?.topLevelSite ?? null]);
  return [...new Map(all.map((one) => [key(one), one])).values()];
}

/** Where the cookies of this tab are: a private window and a container have their own. */
async function storeOf(cookies, tab) {
  if (tab.cookieStoreId) return tab.cookieStoreId;
  const stores = await cookies.getAllCookieStores();
  const store = stores.find((one) => one.tabIds.includes(tab.id));
  // Without it the browser would give those of another window.
  if (!store) throw new Error("no cookie store has this tab");
  return store.id;
}

/** What the app needs of a cookie, and nothing else that the browser says of it. */
function sendable({ name, value, domain, hostOnly, path, secure, httpOnly, session, expirationDate, partitionKey }) {
  return {
    name,
    value,
    domain,
    hostOnly,
    path,
    secure,
    httpOnly,
    session,
    ...(expirationDate !== undefined && { expirationDate }),
    ...(partitionKey?.topLevelSite && { partitionKey: { topLevelSite: partitionKey.topLevelSite } }),
  };
}
