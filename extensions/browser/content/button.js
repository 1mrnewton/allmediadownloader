// The box in the corner of a player. It knows how it looks and nothing else.

globalThis.AllMedia ??= {};

globalThis.AllMedia.STYLE = `
:host { all: initial; }
.box {
  position: fixed;
  z-index: 2147483647;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  min-height: var(--control-md);
  padding-right: var(--sp-8);
  background: var(--bg-raised);
  border: var(--border) solid var(--border-raised);
  border-radius: var(--r-md);
  box-shadow: 0 4px 12px var(--shadow-menu);
  color: var(--text-primary);
}
.box[hidden] { display: none; }
.box:has(button.main:not(:disabled):hover) { background: var(--bg-raised-hover); }
.box:has(button.main:not(:disabled):active) { background: var(--bg-raised-pressed); }
button {
  all: unset;
  box-sizing: border-box;
  cursor: default;
  border-radius: var(--r-md);
}
button:focus-visible { outline: var(--focus-ring-width) solid var(--focus-ring); outline-offset: var(--focus-gap); }
.main {
  display: flex;
  align-items: center;
  gap: var(--sp-6);
  min-height: calc(var(--control-md) - 2 * var(--border));
  padding-left: calc(var(--sp-8) - var(--border));
  font: var(--text-md-strong);
  font-variant-numeric: tabular-nums;
}
.main svg { flex: none; color: var(--accent-text); }
.main[data-kind="failed"] svg, .main[data-kind="protected"] svg { color: var(--state-warning); }
.main[data-kind="protected"] { color: var(--text-secondary); }
.close {
  flex: none;
  display: grid;
  place-items: center;
  width: var(--control-sm);
  height: var(--control-sm);
  margin-left: var(--sp-4);
  color: var(--text-secondary);
}
.close:hover { background: var(--fill-hover); color: var(--text-primary); }
.close:active { background: var(--fill-pressed); }
`;

/**
 * `onDownload` and `onClose` are called for clicks of the user only, not for
 * those a page makes up.
 */
globalThis.AllMedia.makeButton = (document, { onDownload, onClose }) => {
  const { icon, words, theme, STYLE } = globalThis.AllMedia;
  const host = document.createElement("allmedia-button");
  // Closed: the page can take the element away, but not look into it or press it.
  const root = host.attachShadow({ mode: "closed" });
  addStyle(document, root, theme + STYLE);
  const box = document.createElement("div");
  box.className = "box";
  box.hidden = true;
  box.setAttribute("aria-live", "polite");
  root.append(box);

  const close = document.createElement("button");
  close.className = "close";
  close.type = "button";
  close.title = "Hide on this page";
  close.setAttribute("aria-label", close.title);
  close.append(icon(document, "close"));
  close.addEventListener("click", (event) => {
    if (event.isTrusted) onClose();
  });

  let shown = "";
  return {
    host,
    root,
    /** `kind` is "ready", "sending", "sent", "failed" or "protected". */
    show(kind, text = words.download) {
      if (shown === `${kind} ${text}`) return;
      shown = `${kind} ${text}`;
      const pressable = kind === "ready";
      const main = document.createElement(pressable ? "button" : "div");
      main.className = "main";
      main.dataset.kind = kind;
      const label = document.createElement("span");
      label.textContent = text;
      main.append(icon(document, kind === "failed" || kind === "protected" ? "warning" : "download"), label);
      if (pressable) {
        main.type = "button";
        main.addEventListener("click", (event) => {
          if (event.isTrusted) onDownload();
        });
      }
      box.replaceChildren(main, close);
      box.hidden = false;
    },
    hide() {
      box.hidden = true;
      shown = "";
    },
    get visible() {
      return !box.hidden;
    },
    /**
     * Puts the box's top right corner there, in pixels of the window. A long
     * message wraps before it leaves the window on the left.
     */
    place({ top, right }) {
      box.style.top = `${top}px`;
      box.style.right = `${right}px`;
      box.style.maxWidth = `calc(100vw - ${right}px - var(--sp-8))`;
    },
  };
};

/**
 * A page's rules about inline styles do not apply to a constructed sheet. Not
 * every browser lets a content script use one in a page's document, so a
 * plain style element stands in.
 */
function addStyle(document, root, text) {
  try {
    const sheet = new document.defaultView.CSSStyleSheet();
    sheet.replaceSync(text);
    root.adoptedStyleSheets = [sheet];
  } catch {
    const style = document.createElement("style");
    style.textContent = text;
    root.append(style);
  }
}
