// Every sentence that the button and the popup share, as the design system
// has them.

globalThis.AllMedia ??= {};

globalThis.AllMedia.words = {
  download: "Download this video",
  sending: "Sending to All Media Downloader…",
  sent: "Sent to All Media Downloader",
  protected: "DRM-protected, can’t be downloaded",
  notRunning: "All Media Downloader isn’t running. Open it and try again.",
  noAnswer: "No answer from All Media Downloader. It may have this already: look there.",
  version: "This extension and All Media Downloader don’t fit together. Update both.",
  refused: "All Media Downloader didn’t take this.",
  notAdded: "Not added: ",
  gone: "This video is no longer on the page.",
  sendLogin: "Send this site’s login to the app",
  loginAsked: "All Media Downloader asks whether to keep this login. Answer it there.",
  loginNotAllowed: "Not sent. The browser may not hand over cookies without your permission.",
  loginMoved: "Not sent. The page has changed since you opened this.",
  noLogin: "There are no cookies for this site. Sign in on the page first.",
  loginTooMany: "Not sent. This site has more than 400 cookies.",
  loginTooLarge: "Not sent. The cookies of this site are too large.",
  loginBroken: "Not sent. A cookie of this site has something in it that no cookie may have.",
  loginUnreadable: "Not sent. The browser didn’t give the cookies of this site.",
};

/** What goes where with the login, before anybody clicks. */
globalThis.AllMedia.aboutLogin = (site, isPrivate) =>
  `Hands the cookies of ${site} to All Media Downloader on this computer.` +
  (isPrivate ? " If you keep them, they stay after this private window is closed." : "");

/** How long a message stays, in milliseconds. */
globalThis.AllMedia.times = { sent: 2000, failed: 4000 };

/** What to say about the outcome of a hand-over. */
globalThis.AllMedia.outcome = (result) => {
  const { words, times } = globalThis.AllMedia;
  /** At most 100 characters, by whole words. */
  const short = (text) => {
    const start = [...text].slice(0, 100).join("");
    return start === text ? text : `${start.replace(/\s+\S*$/, "")}…`;
  };
  const failed = (text) => ({ text, kind: "failed", time: times.failed });
  switch (result?.state) {
    case "sent":
      return { text: words.sent, kind: "sent", time: times.sent };
    case "protected":
      return { text: words.protected, kind: "protected", time: times.failed };
    case "not_running":
      return failed(words.notRunning);
    case "unknown_outcome":
      return failed(words.noAnswer);
    case "version":
      return failed(words.version);
    case "gone":
    case "off":
      return failed(words.gone);
    case "asked":
      return { text: words.loginAsked, kind: "sent", time: times.failed };
    case "not_allowed":
      // The user has just said so.
      return { text: words.loginNotAllowed, kind: "sent", time: times.failed };
    case "moved":
      return failed(words.loginMoved);
    case "no_login":
      return failed(words.noLogin);
    case "too_many":
      return failed(words.loginTooMany);
    case "too_large":
      return failed(words.loginTooLarge);
    case "broken":
      return failed(words.loginBroken);
    case "unreadable":
      return failed(words.loginUnreadable);
    case "not_added":
      return failed(result.message ? words.notAdded + short(result.message) : words.refused);
    case "refused":
      // The app's own reason says more than any sentence here.
      return failed(result.message || words.refused);
    default:
      return failed(words.refused);
  }
};
