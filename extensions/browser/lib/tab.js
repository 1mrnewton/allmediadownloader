// What was caught on one tab: plain data, so that it can be kept in
// `storage.session`, and the functions that change it. Headers are never part
// of it. Every function that changes something returns whether it did.

import { isAd, isProtectedService, web } from "./hosts.js";
import { MAX_URL, belongsTo, classify, describe, fileName, goesBefore, isLike, keyOf, namedAsPiece, placeKey } from "./media.js";

export const MAX_ENTRIES = 50;
/** So many different files fetched by the script of one player are pieces. */
const PIECES = 3;
/** So many addresses are remembered for one entry. */
const MAX_KEYS = 20;
/** And so many playlists that belong to one master. */
const MAX_VARIANTS = 40;
/** A page that changes its address by script may fetch the video first. */
const HEAD_START = 3000;

const STREAM_KINDS = new Set(["hls", "dash", "page"]);

export function newTab(url = null, since = 0) {
  return {
    url,
    /** Requests that began before this belong to an earlier page. */
    since,
    nextId: 1,
    entries: [],
    /** Keys of files that must stay out: tiny ones and ads. */
    skipped: [],
    /** Frames with a player that is fed by a script, and the address of each. */
    players: {},
    /** Frames whose script fetches a file in pieces. */
    pieces: [],
    /** Frames that play protected streams. One is enough for the whole tab. */
    protectedBy: [],
    /** Of these, the ones that have not said yet whether they still do. */
    unsure: [],
    /** Counts the questions, so that a late answer to an earlier one is known. */
    round: 0,
    /** Keys of single files that turned out to be protected. */
    protectedKeys: [],
  };
}

/** A new document in the tab. */
export function navigated(tab, url, at) {
  Object.assign(tab, newTab(url, at), { nextId: tab.nextId });
}

/**
 * The same document under another address, as sites of one page do it. The
 * players may be the old ones, and the new video may have asked for its key
 * already. So what was protected stays so until its frame was heard again.
 */
export function moved(tab, url, at) {
  if (strip(tab.url) === strip(url)) return false;
  const since = at - HEAD_START;
  const locked = isLocked(tab);
  const entries = tab.entries
    .filter((entry) => entry.kind !== "page" && entry.at >= since)
    // Nobody can say any more which of the two videos these belong to.
    .map((entry) => ({ ...entry, locked: entry.locked || locked }));
  const { nextId, protectedKeys, round } = tab;
  const unsure = [...new Set([...tab.protectedBy, ...tab.unsure])];
  Object.assign(tab, newTab(url, since), { nextId, protectedKeys, entries, unsure, round: round + 1 });
  return true;
}

/**
 * A frame has looked at its players, as it was asked to in `round`, and has
 * named the protected ones before. `there` are the frames the tab has now.
 */
export function looked(tab, frame, round, there) {
  if (round !== tab.round || !tab.unsure.length) return false;
  tab.unsure = tab.unsure.filter((one) => one !== frame && (!there || there.includes(one)));
  return true;
}

const isLocked = (tab) => tab.protectedBy.length > 0 || tab.unsure.length > 0;

/** A new document in one of the tab's frames. */
export function frameNavigated(tab, frame, at) {
  const before = tab.entries.length + tab.unsure.length;
  tab.unsure = tab.unsure.filter((one) => one !== frame);
  tab.entries = tab.entries.filter((entry) => entry.frame !== frame || entry.at >= at);
  delete tab.players[frame];
  tab.pieces = tab.pieces.filter((one) => one !== frame);
  return tab.entries.length + tab.unsure.length !== before;
}

/** Whether an answered request can matter at all, before the tab is asked for. */
export const worthALook = (request) => classify(request) !== null;

/**
 * A request was answered. `request` has `url`, `first` (the address before
 * redirects), `method`, `status`, `headers` of the answer, `script` (fetched
 * by a script and not by a tag), `frame` and `at`, the time it began.
 * Returns the id of the entry it belongs to, or `null`.
 */
export function answered(tab, request) {
  if (request.at < tab.since) return null;
  const found = classify(request);
  const key = keyOf(request.url);
  const first = keyOf(request.first ?? request.url);
  if (!found || !key) return null;

  if (found.kind === "tiny" || found.kind === "ad" || isAd(request.first)) {
    for (const one of new Set([key, first])) skip(tab, one);
    return null;
  }
  if (found.kind === "file" && request.script && isPieceOfStream(tab, request.frame)) return null;

  const known =
    tab.entries.find((entry) => entry.keys.includes(key) || entry.keys.includes(first)) ?? sameSize(tab, request, found);
  if (known) {
    // The newest link is the one whose signature lasts longest.
    known.url = request.url;
    known.size = found.size ?? known.size;
    known.format = found.format ?? known.format;
    for (const one of [key, first]) if (!known.keys.includes(one) && known.keys.length < MAX_KEYS) known.keys.push(one);
    return known.id;
  }
  if (found.kind === "hls" && joinsFamily(tab, request, key)) return null;
  if (found.kind === "file" && !request.script && namedAsPiece(request.url) && tagPlaysManifest(tab, request.frame)) return null;

  const entry = add(tab, {
    ...found,
    url: request.url,
    keys: [...new Set([key, first])],
    frame: request.frame,
    at: request.at,
    script: !!request.script,
  });
  settle(tab, request.frame);
  return tab.entries.includes(entry) ? entry.id : null;
}

/**
 * What a frame's tags play. An item has `src` (an address), or `stream: true`
 * for a player fed by a script, and `media`, "video" or "audio".
 */
export function reported(tab, items, { frame, url, at }) {
  let changed = false;
  for (const item of items) {
    if (item.stream) {
      if (frame in tab.players) continue;
      tab.players[frame] = (frame === 0 && tab.url) || url;
      settle(tab, frame);
      changed = true;
      continue;
    }
    const key = keyOf(item.src);
    if (!key || item.src.length > MAX_URL || isAd(item.src) || tab.skipped.includes(key)) continue;
    const known = tab.entries.find((entry) => entry.keys.includes(key));
    if (known) {
      if (item.height && known.height !== item.height) {
        known.height = item.height;
        changed = true;
      }
      continue;
    }
    const found = describe(item.src, item.media);
    add(tab, { ...found, url: item.src, keys: [key], frame, at, height: item.height ?? null });
    changed = true;
  }
  return changed;
}

/** The page asked for a key: for a script's player in `frame`, or for the file `src`. */
export function markProtected(tab, src, frame) {
  // Without the query: rather one file too many than a protected one offered.
  const key = src && placeKey(src);
  if (key) {
    if (tab.protectedKeys.includes(key)) return false;
    tab.protectedKeys.push(key);
    return true;
  }
  if (tab.protectedBy.includes(frame)) return false;
  tab.protectedBy.push(frame);
  return true;
}

export function isProtected(tab, entry) {
  if (isProtectedService(tab.url) || isProtectedService(entry.url)) return true;
  if ((entry.locked || isLocked(tab)) && STREAM_KINDS.has(entry.kind)) return true;
  return entry.keys.some((key) => tab.protectedKeys.includes(placeKey(key)));
}

/**
 * What the player with this `src`, or with a script behind it, stands for:
 * `{ protected: true }`, `{ entry }` or `null`. Nothing tells which script's
 * player a request was made for, so a caught stream is given only to a player
 * that is `alone`, the only one of its kind in the frame. The others are left
 * to the popup, where the user can choose.
 */
export function playerOf(tab, { src, stream, alone }, frame) {
  if (isProtectedService(tab.url) || (stream && isLocked(tab))) return { protected: true };
  const key = src && keyOf(src);
  if (key && tab.protectedKeys.includes(placeKey(src))) return { protected: true };
  const mine = tab.entries.filter((entry) => entry.frame === frame);
  const entry = stream
    ? ((alone && (newestManifest(mine) ?? mine.findLast((one) => one.kind === "file" && one.script))) ||
      mine.findLast((one) => one.kind === "page"))
    : tab.entries.find((one) => key && one.keys.includes(key));
  if (!entry) return null;
  return isProtected(tab, entry) ? { protected: true } : { entry };
}

/** The number on the toolbar icon: what can be downloaded. */
export const countOf = (tab) => tab.entries.filter((entry) => !isProtected(tab, entry)).length;

/** The rows of the popup. */
export function rowsOf(tab, pageTitle) {
  const files = tab.entries.filter((entry) => entry.kind === "file").length;
  return tab.entries.map((entry) => ({
    id: entry.id,
    title: (entry.kind === "file" && files > 1 && fileName(entry.url)) || pageTitle || fileName(entry.url) || web(entry.url)?.hostname,
    facts: STREAM_KINDS.has(entry.kind)
      ? { stream: true }
      : { height: entry.height ?? null, format: entry.format, size: entry.size },
    protected: isProtected(tab, entry),
  }));
}

function add(tab, entry) {
  const whole = { id: tab.nextId++, format: null, size: null, height: null, script: false, variants: [], ...entry };
  tab.entries.push(whole);
  if (tab.entries.length > MAX_ENTRIES) tab.entries.shift();
  return whole;
}

function skip(tab, key) {
  if (!tab.skipped.includes(key)) tab.skipped.push(key);
  if (tab.skipped.length > MAX_ENTRIES) tab.skipped.shift();
  tab.entries = tab.entries.filter((entry) => !entry.keys.includes(key));
}

/** The entry of the same place with the same whole size: its query was a signature after all. */
function sameSize(tab, request, { kind, size }) {
  if (kind !== "file" || size === null) return undefined;
  const place = placeKey(request.url);
  return tab.entries.find((entry) => entry.kind === "file" && entry.size === size && placeKey(entry.url) === place);
}

const manifestsOf = (tab, frame) =>
  tab.entries.filter((entry) => entry.frame === frame && (entry.kind === "hls" || entry.kind === "dash"));

/** The manifest asked for last, but not one that came as part of an earlier one. */
function newestManifest(entries) {
  const heads = [];
  for (const one of entries) {
    if (one.kind !== "hls" && one.kind !== "dash") continue;
    if (one.kind === "hls" && heads.some((before) => before.kind === "hls" && goesBefore(before, one))) continue;
    heads.push(one);
  }
  return heads.at(-1);
}

const isPieceOfStream = (tab, frame) => tab.pieces.includes(frame) || manifestsOf(tab, frame).length > 0;

/**
 * Whether a playlist belongs to a master of the same frame. It is remembered
 * there: a live stream asks for it again and again, long after its master.
 */
function joinsFamily(tab, { url, frame, at }, key) {
  const masters = manifestsOf(tab, frame).filter((entry) => entry.kind === "hls");
  const master =
    masters.find((entry) => entry.variants.includes(key)) ??
    masters.findLast((entry) => belongsTo(entry, url, at) || entry.variants.some((one) => isLike(one, url)));
  if (!master) return false;
  if (!master.variants.includes(key)) master.variants = [...master.variants, key].slice(-MAX_VARIANTS);
  return true;
}

/** Some browsers play a manifest in a tag. Its segments are then the tag's own requests. */
const tagPlaysManifest = (tab, frame) => manifestsOf(tab, frame).some((entry) => !entry.script);

/**
 * Decides, for a frame with a script's player, whether its own page has to
 * stand in for the video: only while no manifest and no single file was seen.
 */
function settle(tab, frame) {
  if (!(frame in tab.players)) return;
  const scripted = tab.entries.filter((entry) => entry.frame === frame && entry.kind === "file" && entry.script);
  if (scripted.length >= PIECES && !tab.pieces.includes(frame)) tab.pieces.push(frame);
  const manifest = manifestsOf(tab, frame).length > 0;
  if (manifest || tab.pieces.includes(frame)) {
    tab.entries = tab.entries.filter((entry) => !scripted.includes(entry));
  }
  const page = tab.entries.find((entry) => entry.kind === "page" && entry.frame === frame);
  const wanted = !manifest && (tab.pieces.includes(frame) || !scripted.length);
  if (page && !wanted) tab.entries = tab.entries.filter((entry) => entry !== page);
  if (!page && wanted) {
    const url = web(tab.players[frame])?.href;
    if (url) add(tab, { kind: "page", media: "video", url, keys: [`page ${frame}`], frame, at: tab.since });
  }
}

function strip(url) {
  return url?.split("#")[0] ?? null;
}
