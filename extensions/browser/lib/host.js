// The way to the app: messages to the native host `app.allmedia.host`.

import { MAX_URL } from "./media.js";
import { web } from "./hosts.js";

export const HOST = "app.allmedia.host";
export const VERSION = 1;

const ERRORS = new Set(["not_running", "refused", "bad_request", "version", "unknown_outcome"]);
const MAX_TITLE = 500;
const MAX_FILE_NAME = 255;

/**
 * What a browser says when it did not start the host at all, so that the
 * message has certainly not been passed on. Chrome's sentences, then Firefox's.
 */
const NOT_STARTED = [
  /native messaging host not found/i,
  /failed to start native messaging host/i,
  /access to the specified native messaging host is forbidden/i,
  /no such native application/i,
];

/** One link of an `add` message. Fields without a value are left out. */
export function link({ url, pageUrl, pageTitle, fileName, headers = [] }) {
  const made = { url };
  const page = web(pageUrl);
  if (page && pageUrl.length <= MAX_URL) made.page_url = pageUrl;
  if (pageTitle) made.page_title = cut(pageTitle, MAX_TITLE);
  if (fileName && fileName.length <= MAX_FILE_NAME) made.file_name = fileName;
  made.headers = headers;
  return made;
}

// By whole characters: half of a surrogate pair is not valid in JSON for the host.
const cut = (text, max) => [...text].slice(0, max).join("");

export class Host {
  #api;
  #nextId = 1;

  constructor(api) {
    this.#api = api;
  }

  ping = () => this.#ask({ type: "ping" });
  show = () => this.#ask({ type: "show" });
  add = (links) => this.#ask({ type: "add", links });

  /**
   * Sends one message, once, to a host of its own, and resolves with its
   * answer; it never rejects. An open port, unlike `sendNativeMessage`, is
   * documented to keep the background script alive until the answer is there.
   */
  #ask(body) {
    const id = this.#nextId++;
    return new Promise((resolve) => {
      let port;
      const end = (answer) => {
        resolve(answer);
        port?.disconnect();
        port = null;
      };
      const failed = (reason) => {
        const missing = NOT_STARTED.some((one) => one.test(reason ?? ""));
        end({ id, ok: false, error: missing ? "not_running" : "unknown_outcome", message: "" });
      };
      try {
        port = this.#api.runtime.connectNative(HOST);
      } catch {
        return end({ id, ok: false, error: "not_running", message: "" });
      }
      port.onMessage.addListener((answer) => {
        if (answer?.id === id) end(checked(answer));
        // A host that could not read the message answers without an id.
        else if (answer?.id === null) end(checked({ ...answer, id }));
      });
      port.onDisconnect.addListener((gone) => {
        failed(gone?.error?.message ?? this.#api.runtime.lastError?.message);
      });
      try {
        port.postMessage({ v: VERSION, id, ...body });
      } catch {
        failed(null);
      }
    });
  }
}

/** Only `true` is a yes, and an error that is not in the contract is a riddle. */
function checked(answer) {
  if (answer.ok === true) return answer;
  return {
    id: answer.id,
    ok: false,
    error: ERRORS.has(answer.error) ? answer.error : "unknown_outcome",
    message: typeof answer.message === "string" ? cut(answer.message, 200) : "",
  };
}
