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
};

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
    case "not_added":
      return failed(result.message ? words.notAdded + short(result.message) : words.refused);
    case "refused":
      // The app's own reason says more than any sentence here.
      return failed(result.message || words.refused);
    default:
      return failed(words.refused);
  }
};
