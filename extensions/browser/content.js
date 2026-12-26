// Runs in every page: tells the background script what the page's players
// have, and shows the button. It must cost little, so all looking is done at
// most twice a second and nothing is done while the page is still.

globalThis.AllMedia ??= {};

/** `dom` is Chrome's interface that opens shadow roots; Firefox has it on the elements. */
globalThis.AllMedia.watch = (window, runtime, dom) => {
  const { document } = window;
  const { makeButton, outcome, words } = globalThis.AllMedia;

  const LOOK_EVERY = 500; // between two looks at the page's players
  const MOVE_EVERY = 100; // between two looks at the pointer
  const ASK_AGAIN = 1000; // while nothing was caught for a player
  const TELL_AGAIN = 5000; // after a report that did not arrive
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

  /** The players inside of shadow roots, as of the last look. */
  let inside = [];
  /** Shadow roots with listeners, and those whose changes are watched. */
  const listened = new WeakSet();
  let observed = new WeakSet();

  /** Closed roots that Chrome has opened for us, by their element. A root stays for as long as the element does. */
  const opened = new WeakMap();
  /** Besides the elements that a page makes up, these can have a shadow root. */
  const HOSTS = new Set(
    ["article", "aside", "blockquote", "body", "div", "footer", "h1", "h2", "h3", "h4", "h5", "h6"].concat(
      ["header", "main", "nav", "p", "section", "span"],
    ),
  );

  /** The shadow root of an element, a closed one too where the browser lets us. */
  function rootOf(element, thorough) {
    if (element === button.host) return null;
    // Firefox has it on the element.
    if (element.openOrClosedShadowRoot !== undefined) return element.openOrClosedShadowRoot;
    const root = element.shadowRoot ?? opened.get(element);
    if (root || !dom) return root ?? null;
    // Asking Chrome costs more, so while the page runs only for elements that it has made up.
    if (!element.localName.includes("-") && !(thorough && HOSTS.has(element.localName))) return null;
    try {
      const closed = dom.openOrClosedShadowRoot(element);
      if (closed) opened.set(element, closed);
      return closed;
    } catch {
      // Not an element of HTML.
      return null;
    }
  }

  /**
   * All players of the page. Out of a shadow root comes no change and none of
   * the players' events, so each root that is found is watched like the
   * document. A `thorough` search asks every element that can have a root; it
   * is made once for a click, before anything is sent, and what it finds is
   * known from then on.
   */
  function findPlayers({ thorough = false } = {}) {
    const found = [];
    inside = [];
    const search = (root) => {
      for (const element of root.querySelectorAll("*")) {
        if (element.localName === "video" || element.localName === "audio") {
          found.push(element);
          if (root !== document) inside.push(element);
        }
        const shadow = rootOf(element, thorough);
        if (!shadow) continue;
        if (!listened.has(shadow)) {
          listened.add(shadow);
          for (const name of LOCKED) shadow.addEventListener(name, onLocked, passive);
          for (const name of STARTED) shadow.addEventListener(name, onStarted, passive);
        }
        if (on && !observed.has(shadow)) {
          observed.add(shadow);
          changes.observe(shadow, CHANGES);
        }
        search(shadow);
      }
    };
    search(document);
    return found;
  }

  /** Whether only one of the page's players is fed by a script. */
  const alone = (players) => players.filter((player) => sourceOf(player)?.stream).length === 1;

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
    const reports = [];
    for (const player of findPlayers()) {
      if (isLocked(player)) reports.push(tellProtected(player));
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
    if (round !== null) answer(round, reports);
    round = null;
  }

  /** Answers the background script's question, but only once it knows all that is protected. */
  async function answer(asked, reports) {
    if ((await Promise.all(reports)).includes(false)) round ??= asked;
    else ask({ type: "looked", round: asked });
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
      for (const player of findPlayers()) if (isLocked(player)) tellProtected(player);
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

  /** Resolves with whether the background script knows. */
  function tellProtected(player) {
    const source = sourceOf(player) ?? { stream: true };
    const report = source.src ?? "stream";
    if (current === player && button.visible && !busy) show("protected", words.protected);
    const known = toldLocked;
    const before = known.get(player);
    if (before?.report === report) return before.heard;
    const heard = ask({ type: "protected", ...source }).then((answer) => {
      if (answer) return true;
      // It did not arrive, so it was not said.
      if (known.get(player)?.heard === heard) known.delete(player);
      if (!stopped && !document.prerendering) retry ??= window.setTimeout(tellAgain, TELL_AGAIN);
      return false;
    });
    known.set(player, { report, heard });
    return heard;
  }

  let retry = null;
  function tellAgain() {
    retry = null;
    lookSoon();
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
    for (const player of [...document.getElementsByTagName("video"), ...inside]) {
      if (player.localName !== "video" || !player.isConnected) continue;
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
    // An element of the page's own can get its player long after it was put there.
    if (!player && event.target?.localName?.includes("-")) lookSoon();
    if (!player) return;
    if (isLocked(player)) return appear("protected", words.protected);
    const source = sourceOf(player);
    if (!source) return;
    // Asked again now and then: the video can change under the same player.
    if (!lastAsked || event.timeStamp - lastAsked >= ASK_AGAIN) {
      lastAsked = event.timeStamp;
      const found = await ask({ type: "player", ...source, ...(source.stream && { alone: alone(findPlayers()) }) });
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
  const LOCKED = ["encrypted", "waitingforkey"];
  const STARTED = ["loadedmetadata", "playing"];
  const CHANGES = { childList: true, subtree: true, attributes: true, attributeFilter: ["src"] };
  const changes = new window.MutationObserver(lookSoon);
  const onLocked = (event) => {
    const player = event.target;
    if (player?.localName !== "video" && player?.localName !== "audio") return;
    locked.set(player, playing(player));
    tellProtected(player);
  };
  const onStarted = () => {
    if (on) lookSoon();
  };
  const onScroll = () => {
    if (button.visible) place();
  };

  // A page's encrypted media is watched for even where catching is off, so
  // that the answer is right when it is switched on again.
  for (const name of LOCKED) document.addEventListener(name, onLocked, passive);
  // Going back can bring a page out of the browser's cache with this script in it.
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) lookAgain();
  });
  runtime.onMessage.addListener(onMessage);

  function onMessage(message, from, reply) {
    if (from.id !== runtime.id || document.prerendering) return;
    if (message.type === "players") {
      const players = findPlayers({ thorough: true });
      const locked = players.filter(isLocked).map((player) => sourceOf(player) ?? { stream: true });
      reply({ alone: alone(players), locked });
    }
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
      observed = new WeakSet();
      changes.observe(document, CHANGES);
      for (const name of STARTED) document.addEventListener(name, onStarted, passive);
      document.addEventListener("pointermove", pointerMoved, passive);
      document.addEventListener("scroll", onScroll, passive);
      lookSoon();
    } else {
      changes.disconnect();
      for (const name of STARTED) document.removeEventListener(name, onStarted, passive);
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
    window.clearTimeout(retry);
    for (const name of LOCKED) document.removeEventListener(name, onLocked, passive);
    button.host.remove();
  }

  async function begin() {
    const answer = await ask({ type: "hello" });
    if (answer) setOn(answer.on);
  }

  // Chrome can load a page before the user goes there. Until then the tab
  // belongs to the page that is shown, and this one has nothing to say.
  if (document.prerendering) {
    document.addEventListener(
      "prerenderingchange",
      () => {
        begin();
        // What was said before was not heard.
        lookAgain();
      },
      { once: true },
    );
  } else {
    begin();
  }
};

{
  // An element of the page with the id "browser" answers to that name, too.
  const { runtime, dom } = [globalThis.browser, globalThis.chrome].find((api) => api?.runtime?.id) ?? {};
  if (runtime?.id && !globalThis.AllMedia.watching) {
    globalThis.AllMedia.watching = true;
    globalThis.AllMedia.watch(window, runtime, dom);
  }
}
