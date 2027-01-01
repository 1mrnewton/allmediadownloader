// Two short, fixed lists of hosts. A name covers its subdomains.

/** Servers that deliver advertising. What they send is never listed. */
export const AD_HOSTS = [
  "2mdn.net",
  "adform.net",
  "adnxs.com",
  "adsafeprotected.com",
  "amazon-adsystem.com",
  "doubleclick.net",
  "googleadservices.com",
  "googlesyndication.com",
  "imasdk.googleapis.com",
  "innovid.com",
  "moatads.com",
  "pubmatic.com",
  "rubiconproject.com",
  "serving-sys.com",
  "springserve.com",
  "teads.tv",
];

/**
 * Services that protect everything they play. Their pages count as protected
 * before the first video asks for a key, so that nothing is offered there.
 */
export const PROTECTED_HOSTS = [
  "crunchyroll.com",
  "dazn.com",
  "discoveryplus.com",
  "disneyplus.com",
  "hbomax.com",
  "hulu.com",
  "max.com",
  "netflix.com",
  "nowtv.com",
  "open.spotify.com",
  "paramountplus.com",
  "peacocktv.com",
  "primevideo.com",
  "showmax.com",
  "tv.apple.com",
];

/** The parsed address, if it is one of the web. */
export function web(url) {
  try {
    const parsed = new URL(url);
    return parsed.protocol === "https:" || parsed.protocol === "http:" ? parsed : null;
  } catch {
    return null;
  }
}

function listed(url, hosts) {
  // A full name may end in a dot, and is the same host.
  const name = web(url)?.hostname.replace(/\.$/, "");
  return !!name && hosts.some((host) => name === host || name.endsWith(`.${host}`));
}

export const isAd = (url) => listed(url, AD_HOSTS);
export const isProtectedService = (url) => listed(url, PROTECTED_HOSTS);

/** What the popup calls a site and the settings remember: the host, without "www.". */
export function siteOf(url) {
  return web(url)?.hostname.replace(/^www\./, "") ?? null;
}
