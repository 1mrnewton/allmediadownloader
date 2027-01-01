// Which browser this is, for the list of browsers in the app's settings.
// Nothing here behaves differently because of it, but that Firefox is not named.

/**
 * By the address of the extension's own files, which no setting changes, as
 * some do with the user agent:
 * https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/runtime/getURL
 */
export const isFirefox = (api) => api.runtime.getURL("").startsWith("moz-extension:");

/**
 * What the browsers call themselves in `navigator.userAgentData.brands`.
 * Microsoft documents "Microsoft Edge", and says to go through the whole list,
 * whose order changes:
 * https://learn.microsoft.com/en-us/microsoft-edge/web-platform/user-agent-guidance
 * "Google Chrome" is from
 * https://developer.mozilla.org/en-US/docs/Web/API/NavigatorUAData/brands
 * Others made from Chromium have a name of their own beside "Chromium", and
 * Chromium itself has none.
 */
const BRANDS = { "Microsoft Edge": "edge", "Google Chrome": "chrome" };

/**
 * One brand is made up, so that no site goes by a list that never changes:
 * "Not_A Brand" with two signs that change as well. The rule is in
 * https://wicg.github.io/ua-client-hints/#create-arbitrary-brand-section
 */
const MADE_UP = /^\s*Not[^a-z]A[^a-z]Brand$/i;

/**
 * "chrome", "edge", "chromium" or "other", for all but Firefox. Without
 * `userAgentData` the user agent has to tell, by the tokens in
 * https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/Browser_detection_using_the_user_agent
 * and, for Edge, on Microsoft's page.
 */
export function browserName({ userAgentData, userAgent = "" }) {
  const brands = userAgentData?.brands?.map(({ brand }) => brand) ?? [];
  if (brands.length) {
    const known = brands.find((brand) => Object.hasOwn(BRANDS, brand));
    if (known) return BRANDS[known];
    const real = brands.filter((brand) => !MADE_UP.test(brand));
    return real.length && real.every((brand) => brand === "Chromium") ? "chromium" : "other";
  }
  if (/\bEdg\//.test(userAgent)) return "edge";
  if (/\b(Edg\w*|OPR)\//.test(userAgent)) return "other";
  if (/\bChromium\//.test(userAgent)) return "chromium";
  return /\bChrome\//.test(userAgent) ? "chrome" : "other";
}
