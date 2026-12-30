// Which browser this is, for the list of browsers in the app's settings.
// Nothing here behaves differently because of it.

/**
 * What the browsers call themselves in `navigator.userAgentData.brands`.
 * Microsoft documents "Microsoft Edge", and says to go through the whole list,
 * whose order changes:
 * https://learn.microsoft.com/en-us/microsoft-edge/web-platform/user-agent-guidance
 * "Google Chrome" is from
 * https://developer.mozilla.org/en-US/docs/Web/API/NavigatorUAData/brands
 * Others made from Chromium have a name of their own beside "Chromium".
 */
const BRANDS = { "Microsoft Edge": "edge", "Google Chrome": "chrome" };

/**
 * "chrome", "edge", "firefox" or "other". Firefox has no `userAgentData`, so
 * there the user agent has to tell, by the tokens in
 * https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/Browser_detection_using_the_user_agent
 * and, for Edge, on Microsoft's page.
 */
export function browserName({ userAgentData, userAgent = "" }) {
  const brands = userAgentData?.brands?.map(({ brand }) => brand) ?? [];
  if (brands.length) return BRANDS[brands.find((brand) => Object.hasOwn(BRANDS, brand))] ?? "other";
  if (/\bFirefox\//.test(userAgent) && !/\bSeamonkey\//i.test(userAgent)) return "firefox";
  if (/\bEdg\//.test(userAgent)) return "edge";
  if (/\bChrome\//.test(userAgent) && !/\b(Chromium|Edg\w*|OPR)\//.test(userAgent)) return "chrome";
  return "other";
}
