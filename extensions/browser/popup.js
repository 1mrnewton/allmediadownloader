import { facts } from "./lib/facts.js";

/** Fills the popup for the tab in front. Everything from a page is set as text. */
export async function open(document, api) {
  const { aboutLogin, icon, outcome, words } = globalThis.AllMedia;
  const window = document.defaultView;
  const part = (id) => document.getElementById(id);
  const ask = (message) => api.runtime.sendMessage({ ...message, tabId });

  const [tab] = await api.tabs.query({ active: true, currentWindow: true });
  const tabId = tab?.id ?? -1;

  function make(tag, className, text) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    if (text !== undefined) element.textContent = text;
    return element;
  }

  let clearing = null;
  function say({ text, kind, time }) {
    part("message").textContent = text;
    part("message").className = kind === "sent" ? "" : "failed";
    part("message").hidden = false;
    window.clearTimeout(clearing);
    clearing = window.setTimeout(() => {
      part("message").hidden = true;
    }, time);
  }

  /** Rows whose video is being handed over. */
  const busy = new Set();
  /** Why the app did not take the video of a row, for as long as that is shown. */
  const notes = new Map();

  function note(id, { text, time }) {
    const said = { text };
    notes.set(id, said);
    window.setTimeout(() => {
      // The next click may have brought another one.
      if (notes.get(id) !== said) return;
      notes.delete(id);
      fill();
    }, time);
  }

  function row({ id, title, facts: known, protected: locked }) {
    const item = make("li");
    const text = make("div", "text");
    const name = make("div", "title", title);
    name.title = title;
    const why = notes.get(id);
    const line = make("div", why ? "why" : "facts", why ? why.text : facts(known));
    if (why) line.setAttribute("role", "alert");
    text.append(name, line);
    if (locked) {
      item.append(text, make("span", "tag", "DRM-protected"));
      return item;
    }
    const button = make("button", "small", "Download");
    button.type = "button";
    button.setAttribute("aria-label", `Download ${title}`);
    button.disabled = busy.has(id);
    button.addEventListener("click", async () => {
      busy.add(id);
      button.disabled = true;
      // The last answer goes at once: the app may take its time for this one.
      if (notes.delete(id)) fill();
      const result = await ask({ type: "download", id });
      busy.delete(id);
      button.disabled = false;
      // With several rows only the row itself says which one it is about.
      const inRow = result?.state === "not_added";
      if (inRow) note(id, outcome(result));
      else say(outcome(result));
      await fill();
      // The page may have gone on meanwhile, and the row with it.
      if (inRow && !listed.has(id)) {
        notes.delete(id);
        say(outcome(result));
      }
    });
    item.append(text, button);
    return item;
  }

  function check(label, name, checked, enabled = true) {
    const line = make("label", "check");
    const box = make("span", "box");
    const input = make("input");
    input.type = "checkbox";
    input.checked = checked;
    input.disabled = !enabled;
    input.addEventListener("change", async () => {
      await ask({ type: "set", name, on: input.checked });
      await fill();
    });
    box.append(input, icon(document, "mark-done"));
    const text = make("span", "label", label);
    text.title = label;
    line.append(box, text);
    return line;
  }

  /** The site whose login the button sends: the one that is named beside it. */
  let loginSite = null;
  part("send").textContent = words.sendLogin;
  part("send").addEventListener("click", async () => {
    const site = loginSite;
    // At once: a browser hears this only from the click itself. It is kept, so
    // from the second time on nobody is asked.
    const asked = (async () => api.permissions.request({ permissions: ["cookies"] }))();
    part("send").disabled = true;
    const allowed = await asked.catch(() => false);
    const result = allowed ? await ask({ type: "login", site }) : { state: "not_allowed" };
    part("send").disabled = false;
    say(outcome(result ?? { state: "unreadable" }));
  });

  function login(site) {
    loginSite = site;
    part("login").hidden = !site;
    if (site) part("about").textContent = aboutLogin(site, tab.incognito === true);
  }

  /** The videos that have a row. */
  let listed = new Set();
  let shown = "";
  async function fill() {
    const view = await ask({ type: "view" });
    if (!view) return;
    listed = new Set(view.rows.map(({ id }) => id));
    const now = JSON.stringify([view, [...busy], [...notes]]);
    // Only what is new is drawn, so that the focus stays where it is.
    if (now === shown) return;
    shown = now;
    const focused = document.activeElement?.closest?.("li, label");
    const place = focused && [...focused.parentElement.children].indexOf(focused);
    const list = focused?.parentElement?.id;

    part("videos").replaceChildren(...view.rows.map(row));
    part("empty").hidden = view.rows.length > 0;
    login(view.loginSite);
    part("switches").replaceChildren(
      ...(view.site ? [check(`Catch videos on ${view.site}`, "site", view.siteOn && view.catchVideos, view.catchVideos)] : []),
      check("Catch videos on all sites", "catchVideos", view.catchVideos),
      check("Take over downloads from the browser", "takeOver", view.takeOver),
    );
    if (list) part(list)?.children[place]?.querySelector("button, input")?.focus();
  }

  async function connect() {
    const running = (await ask({ type: "ping" }))?.running === true;
    const connection = part("connection");
    connection.className = running ? "" : "off";
    connection.replaceChildren(...(running ? [] : [icon(document, "mark-warning")]), running ? "Connected" : "Not running");
  }

  part("open").addEventListener("click", async () => {
    const result = await ask({ type: "show" });
    if (result?.state === "sent") window.close();
    else say(outcome(result ?? { state: "not_running" }));
  });
  // A video caught while the popup is open.
  api.storage.session.onChanged.addListener((changes) => {
    if (`tab:${tabId}` in changes) fill();
  });

  await Promise.all([fill(), connect()]);
}

{
  const api = globalThis.browser ?? globalThis.chrome;
  if (api?.runtime?.id) open(document, api);
}
