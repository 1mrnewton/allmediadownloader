// Runs in every page: tells the background script what the page's players
// have, and shows the button. It must cost little, so all looking is done at
// most twice a second and nothing is done while the page is still.

globalThis.AllMedia ??= {};

globalThis.AllMedia.watch = (window, runtime) => {
  const { document } = window;
  const { makeButton, outcome, words } = globalThis.AllMedia;

  const LOOK_EVERY = 500; // between two looks at the page's players
  const MOVE_EVERY = 100; // between two looks at the pointer
  const ASK_AGAIN = 1000; // while nothing was caught for a player
  const HIDE_AFTER = 2000;
  const MIN_WIDTH = 200;
  const MIN_HEIGHT = 120;
  const INSET = 8;

  let on = false;
  let stopped = false;
  let address = window.location.href;

  /** Sends a message; `null` when there is nobody any more to answer it. */
  async function ask(message) {
    if (stopped || document.prerendering) return null;
    try {
      return await runtime.sendMessage(message);
    } catch {
      // The extension was updated or taken out. This script is a left-over.
      if (!runtime.id) stop();
      return null;
    }
  }

  // What the page plays

  /** The last report about each player, so that nothing is said twice. */
  let told = new WeakMap();
  let looking = null;
  /** The background script's question that the next look answers. */
  let round = null;

  function sourceOf(player) {
    const src = player.currentSrc || player.src || player.querySelector("source")?.src || "";
    if (/^https?:/i.test(src)) return { src };
    // A script feeds the player. A camera or a call has no address at all.
    return /^blob:/i.test(src) ? { stream: true } : null;
  }

  /** Whether only one of the page's players is fed by a script. */
  const alone = () => [...document.querySelectorAll("video, audio")].filter((player) => sourceOf(player)?.stream).length === 1;

  function bigEnough({ width, height }) {
    return width >= MIN_WIDTH && height >= MIN_HEIGHT;
  }

  function look() {
    looking = null;
    if (address !== window.location.href) {
      address = window.location.href;
      told = new WeakMap();
      closed = false;
    }
    const items = [];
    for (const player of document.querySelectorAll("video, audio")) {
      if (isLocked(player)) tellProtected(player);
      const source = on && sourceOf(player);
      if (!source) continue;
      const media = player.localName === "audio" ? "audio" : "video";
      if (source.stream && (media === "audio" || !bigEnough(player.getBoundingClientRect()))) continue;
      const item = { ...source, media };
      if (source.src && player.videoHeight) item.height = Math.min(player.videoWidth, player.videoHeight);
      const report = JSON.stringify(item);
      if (told.get(player) === report) continue;
      told.set(player, report);
      items.push(item);
    }
    if (items.length) ask({ type: "media", items });
    if (round !== null) ask({ type: "looked", round });
    round = null;
  }

  /**
   * The background script's list was cleared, so everything is news again,
   * also where catching is off. With `asked` the page has only changed its
   * address: then its players get their time to change too, and the background
   * script waits for the answer to this question.
   */
  function lookAgain(asked = null) {
    told = new WeakMap();
    toldLocked = new WeakMap();
    round = asked;
    if (round === null) {
      for (const player of document.querySelectorAll("video, audio")) if (isLocked(player)) tellProtected(player);
    }
    // What the button offered belonged to the old list.
    lastAsked = 0;
    window.clearTimeout(looking);
    looking = window.setTimeout(look, LOOK_EVERY);
  }

  function lookSoon() {
    looking ??= window.setTimeout(look, LOOK_EVERY);
  }

  /** Players the page has asked a key for, with what they played then. */
  const locked = new WeakMap();
  /** The last report about each of them. */
  let toldLocked = new WeakMap();

  const playing = (player) => player.currentSrc || player.src || player.srcObject || "";

  /** A player stays locked for as long as it plays the same, or has keys. */
  const isLocked = (player) =>
    (player.mediaKeys && playing(player) !== "") || (locked.has(player) && locked.get(player) === playing(player));

  function tellProtected(player) {
    const source = sourceOf(player) ?? { stream: true };
    const report = source.src ?? "stream";
    if (toldLocked.get(player) === report) return;
    toldLocked.set(player, report);
    ask({ type: "protected", ...source });
    if (current === player && button.visible && !busy) show("protected", words.protected);
  }

  // The button

  let current = null;
  let closed = false;
  /** While a hand-over runs or a message is read, the box stays. */
  let busy = false;
  let id = null;
  let lastAsked = 0;
  let moved = 0;
  let hiding = null;

  const button = makeButton(document, {
    onClose() {
      closed = true;
      hide();
    },
    async onDownload() {
      if (busy || id === null) return;
      const player = current;
      busy = true;
      window.clearTimeout(hiding);
      show("sending", words.sending);
      const said = outcome(await ask({ type: "download", id }));
      say(said, () => {
        if (current === player) forget();
      });
    },
  });

  function show(kind, text) {
    if (!button.host.isConnected) document.documentElement.append(button.host);
    button.show(kind, text);
    place();
  }

  /** Shows a message for its time, then hides the box. */
  function say({ kind, text, time }, then) {
    busy = true;
    show(kind, text);
    window.clearTimeout(hiding);
    hiding = window.setTimeout(() => {
      busy = false;
      hide();
      then?.();
    }, time);
  }

  function hide() {
    window.clearTimeout(hiding);
    button.hide();
  }

  function forget() {
    current = null;
    id = null;
    lastAsked = 0;
  }

  function place() {
    const corner = { top: INSET, right: INSET };
    if (current) {
      const { top, right } = current.getBoundingClientRect();
      corner.top = Math.max(top, 0) + INSET;
      corner.right = Math.max(document.documentElement.clientWidth - right, 0) + INSET;
    }
    button.place(corner);
  }

  function playerAt(x, y) {
    for (const player of document.getElementsByTagName("video")) {
      const box = player.getBoundingClientRect();
      if (bigEnough(box) && x >= box.left && x < box.right && y >= box.top && y < box.bottom) return player;
    }
    return null;
  }

  async function pointerMoved(event) {
    if (!on || closed || busy || event.timeStamp - moved < MOVE_EVERY) return;
    moved = event.timeStamp;
    const player = playerAt(event.clientX, event.clientY);
    if (player !== current) {
      hide();
      forget();
      current = player;
    }
    if (!player) return;
    if (isLocked(player)) return appear("protected", words.protected);
    const source = sourceOf(player);
    if (!source) return;
    // Asked again now and then: the video can change under the same player.
    if (!lastAsked || event.timeStamp - lastAsked >= ASK_AGAIN) {
      lastAsked = event.timeStamp;
      const found = await ask({ type: "player", ...source, ...(source.stream && { alone: alone() }) });
      if (current !== player || busy || closed || !on) return;
      id = found?.state === "ready" ? found.id : null;
      if (found?.state === "protected") return appear("protected", words.protected);
      if (id === null) return hide();
    }
    if (id !== null) appear("ready", words.download);
  }

  function appear(kind, text) {
    show(kind, text);
    window.clearTimeout(hiding);
    hiding = window.setTimeout(hide, HIDE_AFTER);
  }

  // Events

  const passive = { capture: true, passive: true };
  const changes = new window.MutationObserver(lookSoon);
  const onLocked = (event) => {
    const player = event.target;
    if (player?.localName !== "video" && player?.localName !== "audio") return;
    locked.set(player, playing(player));
    tellProtected(player);
  };
  const onScroll = () => {
    if (button.visible) place();
  };

  // A page's encrypted media is watched for even where catching is off, so
  // that the answer is right when it is switched on again.
  document.addEventListener("encrypted", onLocked, passive);
  document.addEventListener("waitingforkey", onLocked, passive);
  // Going back can bring a page out of the browser's cache with this script in it.
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) lookAgain();
  });
  runtime.onMessage.addListener(onMessage);

  function onMessage(message, from, reply) {
    if (from.id !== runtime.id || document.prerendering) return;
    if (message.type === "alone") reply(alone());
    if (message.type === "catch") setOn(message.on);
    if (message.type === "again") {
      setOn(message.on);
      lookAgain(message.round);
    }
    if (message.type === "notice") {
      forget();
      say(outcome(message));
    }
  }

  function setOn(now) {
    if (stopped || on === !!now) return;
    on = !!now;
    if (on) {
      told = new WeakMap();
      changes.observe(document, { childList: true, subtree: true, attributes: true, attributeFilter: ["src"] });
      for (const name of ["loadedmetadata", "playing"]) document.addEventListener(name, lookSoon, passive);
      document.addEventListener("pointermove", pointerMoved, passive);
      document.addEventListener("scroll", onScroll, passive);
      lookSoon();
    } else {
      changes.disconnect();
      for (const name of ["loadedmetadata", "playing"]) document.removeEventListener(name, lookSoon, passive);
      document.removeEventListener("pointermove", pointerMoved, passive);
      document.removeEventListener("scroll", onScroll, passive);
      if (!busy) hide();
      forget();
    }
  }

  function stop() {
    setOn(false);
    stopped = true;
    window.clearTimeout(looking);
    document.removeEventListener("encrypted", onLocked, passive);
    document.removeEventListener("waitingforkey", onLocked, passive);
    button.host.remove();
  }

  async function begin() {
    const answer = await ask({ type: "hello" });
    if (answer) setOn(answer.on);
  }

  // Chrome can load a page before the user goes there. Until then the tab
  // belongs to the page that is shown, and this one has nothing to say.
  if (document.prerendering) document.addEventListener("prerenderingchange", begin, { once: true });
  else begin();
};

{
  const runtime = (globalThis.browser ?? globalThis.chrome)?.runtime;
  if (runtime?.id && !globalThis.AllMedia.watching) {
    globalThis.AllMedia.watching = true;
    globalThis.AllMedia.watch(window, runtime);
  }
}
