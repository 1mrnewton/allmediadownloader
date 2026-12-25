// What a request is, judged by its address, its type and its answer alone.
// Nothing here reads a body.

import { isAd, web } from "./hosts.js";

/** Files below this are previews, blips and trackers. */
export const TINY = 200 * 1024;

/** The longest address the app takes. */
export const MAX_URL = 16 * 1024;

const FORMATS = {
  mp4: ["MP4", "video"],
  m4v: ["MP4", "video"],
  webm: ["WebM", "video"],
  mkv: ["MKV", "video"],
  mov: ["MOV", "video"],
  avi: ["AVI", "video"],
  flv: ["FLV", "video"],
  ogv: ["OGG", "video"],
  mp3: ["MP3", "audio"],
  m4a: ["M4A", "audio"],
  aac: ["AAC", "audio"],
  ogg: ["OGG", "audio"],
  oga: ["OGG", "audio"],
  opus: ["Opus", "audio"],
  flac: ["FLAC", "audio"],
  wav: ["WAV", "audio"],
};

const BY_MIME = {
  "video/mp4": "mp4",
  "video/x-m4v": "mp4",
  "video/webm": "webm",
  "video/x-matroska": "mkv",
  "video/quicktime": "mov",
  "video/x-msvideo": "avi",
  "video/x-flv": "flv",
  "video/ogg": "ogv",
  "audio/mpeg": "mp3",
  "audio/mp3": "mp3",
  "audio/mp4": "m4a",
  "audio/x-m4a": "m4a",
  "audio/aac": "aac",
  "audio/ogg": "ogg",
  "audio/webm": "webm",
  "audio/flac": "flac",
  "audio/x-flac": "flac",
  "audio/wav": "wav",
  "audio/x-wav": "wav",
};

const HLS = new Set([
  "application/vnd.apple.mpegurl",
  "application/x-mpegurl",
  "application/mpegurl",
  "audio/mpegurl",
  "audio/x-mpegurl",
]);

/** Types that say nothing, so that the extension in the address decides. */
const VAGUE = new Set(["", "application/octet-stream", "binary/octet-stream", "text/plain"]);

const PIECE_EXTENSIONS = new Set(["ts", "m4s", "m4f", "cmfv", "cmfa", "cmft", "m2ts"]);
const PIECE_TYPES = new Set(["video/mp2t", "video/iso.segment", "audio/iso.segment"]);
/** "seg-12.mp4", "init.mp4", "chunk_3-0.webm", but not "segments-explained.mp4". */
const PIECE_NAME = /^(?:init|(?:.*[-_.])?(?:seg|segment|frag|fragment|chunk)[-_.]?\d+.*)$/i;

/** Query parameters by which players ask for a part of one file. */
const PART_PARAMETERS = ["range", "bytestart", "byteend", "byterange"];

export function fileName(url) {
  const last = web(url)?.pathname.split("/").pop() ?? "";
  try {
    return decodeURIComponent(last);
  } catch {
    return last;
  }
}

export function extension(url) {
  return /\.([a-z0-9]{1,5})$/i.exec(fileName(url))?.[1].toLowerCase() ?? "";
}

/** Query parameters by which servers sign a link, or let it run out. */
const SIGNATURE =
  /^(?:x-(?:amz|goog|oss|cos)-.+|(?:aws|google|oss)accesskeyid|key-pair-id|policy|(?:.*[-_])?(?:token|sign|sig|signature)|auth|auth_key|hdnts|hdntl|hdnea|hash|hmac|md5|expires?|expiry|exp|nonce|(?:ws|tx)(?:secret|time)|valid(?:from|to)|timestamp|ex|is|hm)$/i;
/** These are signatures only with a time in them: "e" may also be an episode. */
const CLOCK = /^(?:e|t|ts|_)$/i;

const isMedia = (named) => named in FORMATS || named === "m3u8" || named === "mpd";

/** The address without its query, where the path names a media file. */
export function placeKey(url) {
  const parsed = web(url);
  return parsed && isMedia(extension(url)) ? parsed.origin + parsed.pathname : keyOf(url);
}

/**
 * One key for all requests of one file. A server that signs its links gives
 * the same file a new query every time, so where the path names a media file
 * its signature does not count. A player that waits for news asks for its
 * playlist with an ever new query, so there no query counts at all.
 */
export function keyOf(url) {
  const parsed = web(url);
  if (!parsed) return null;
  const named = extension(url);
  const bare = parsed.origin + parsed.pathname;
  if (named === "m3u8" || named === "mpd") return bare;
  const counts = ([name, value]) =>
    !PART_PARAMETERS.includes(name) &&
    !(named in FORMATS && (SIGNATURE.test(name) || (CLOCK.test(name) && /^\d{10,}$/.test(value))));
  const query = new URLSearchParams([...parsed.searchParams].filter(counts)).toString();
  return query ? `${bare}?${query}` : bare;
}

/** The value of a header, whatever the case of its name. */
export function header(headers, name) {
  return headers?.find((one) => one.name.toLowerCase() === name)?.value ?? "";
}

/** The size of the whole file, if the answer tells. */
export function sizeOf(status, headers) {
  const total = /\/(\d+)\s*$/.exec(header(headers, "content-range"))?.[1];
  if (total) return Number(total);
  const length = header(headers, "content-length");
  return status !== 206 && /^\d+$/.test(length) ? Number(length) : null;
}

/**
 * `{ kind, format, media, size }` for something to list, where kind is "file",
 * "hls" or "dash"; `{ kind: "tiny" | "ad" }` for what must stay out even if
 * the page also has it in a tag; `null` for everything else. `script` says that
 * a script asked, and not a tag: only a script fetches a video in files that
 * are pieces of it, so only there a name like "chunk-3.mp4" means one.
 */
export function classify({ url, method = "GET", status, headers, script = false }) {
  const parsed = web(url);
  if (!parsed || url.length > MAX_URL) return null;
  if (!((status >= 200 && status < 300 && status !== 204) || status === 304)) return null;

  const mime = header(headers, "content-type").split(";")[0].trim().toLowerCase();
  const named = extension(url);
  const vague = VAGUE.has(mime);

  if (HLS.has(mime) || (vague && named === "m3u8")) {
    return isAd(url) ? { kind: "ad" } : { kind: "hls" };
  }
  if (mime === "application/dash+xml" || (named === "mpd" && (vague || /[/+]xml$/.test(mime)))) {
    return isAd(url) ? { kind: "ad" } : { kind: "dash" };
  }

  const type = vague ? (FORMATS[named] && named) : BY_MIME[mime];
  const media = mime.startsWith("audio/") ? "audio" : mime.startsWith("video/") ? "video" : FORMATS[type]?.[1];
  if (!media) return null;
  if (isAd(url)) return { kind: "ad" };
  if (method !== "GET" || PIECE_TYPES.has(mime) || PIECE_EXTENSIONS.has(named)) return null;
  if (script && namedAsPiece(url)) return null;

  const size = sizeOf(status, headers);
  if (size !== null && size < TINY) return { kind: "tiny" };
  return { kind: "file", media, format: FORMATS[type ?? named]?.[0] ?? null, size };
}

/** Whether an address reads like that of a segment, or of a part of a file. */
export function namedAsPiece(url) {
  const parsed = web(url);
  const name = parsed.pathname.split("/").pop().replace(/\.[a-z0-9]+$/i, "");
  return PIECE_NAME.test(name) || PART_PARAMETERS.some((one) => parsed.searchParams.has(one));
}

/** What a tag's own address says about its file, before any answer is seen. */
export function describe(url, media) {
  const named = extension(url);
  if (named === "m3u8") return { kind: "hls" };
  if (named === "mpd") return { kind: "dash" };
  return { kind: "file", media, format: FORMATS[named]?.[0] ?? null, size: null };
}

// Which playlist belongs to which master. The playlists are not read, so only
// their place, their names and the time tell. A name is taken apart into its
// words: "film_1080p-audio" is "film", "1080p" and "audio".

/** How long after a master its player is still fetching the playlists it names. */
const FAMILY_TIME = 10_000;
const MASTER = /^(?:playlist)?(?:master|manifest|multivariant)(?:playlist)?\d*$/;
/** Heights, sizes, bitrates and words for them. Any other number may be an id or a year. */
const QUALITY =
  /^(?:\d{3,4}p\d{0,3}|144|180|216|234|240|270|288|360|396|404|406|432|450|468|480|486|504|540|544|576|608|648|720|864|900|960|1080|1152|1440|2160|4320|\d{3,4}x\d{3,4}|\d+k(?:b|bps)?|[1-9]\d{2,4}000|[bw]\d{4,}|v\d{1,2}|[fu]?hd|sd|[hl]q|low|mid|medium|high|qualitylevels)$/;
const TRACK = /^(?:audio|video|subs?|subtitles|captions|chunklist|media)$/;
/** Words that name no video. */
const PLAIN = /^(?:index|playlist|main|stream|video|variant|level|out|output|live|hls|prog)$/;
const COUNT = /^[af]?\d{1,2}$/;
/** A name of this length is a token: a new one for every playlist. */
const TOKEN = 24;

const wordsOf = (text) => text.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);
const saysQuality = (text) => wordsOf(text).some((word) => QUALITY.test(word));
const saysVariant = (text) => wordsOf(text).some((word) => QUALITY.test(word) || TRACK.test(word));
/** What is left of a name without the words for a master, a quality or nothing: the video's own part. */
const ownPart = (text) =>
  wordsOf(text).filter((word) => ![MASTER, QUALITY, TRACK, PLAIN, COUNT].some((one) => one.test(word))).join(" ");

/** A playlist's server, its folder, its name, and the name of the folder. */
function place(url) {
  const parsed = web(url);
  if (!parsed) return null;
  let path = parsed.pathname;
  try {
    path = decodeURIComponent(path);
  } catch {
    // Taken as it is.
  }
  const folder = path.slice(0, path.lastIndexOf("/") + 1);
  const name = path.slice(folder.length).replace(/\.m3u8$/i, "");
  return { origin: parsed.origin, folder, name, inside: folder.split("/").at(-2) };
}

/** Called "master" or "manifest", or named by nothing but its folder. */
const isMaster = ({ name }) => !name || wordsOf(name).some((word) => MASTER.test(word));
/** Called like a quality itself, so nobody's master. */
const isVariant = (one) => !isMaster(one) && !PLAIN.test(one.name.toLowerCase()) && saysVariant(one.name);

const soonAfter = (entry, at) => at >= entry.at && at - entry.at <= FAMILY_TIME;

/**
 * Whether the playlist `url`, asked for at `at`, belongs to the master
 * `entry`. On the master's own server its place and name decide, and where
 * these say too little the time has to fit as well. On another server the
 * time has to fit in any case.
 */
export function belongsTo(entry, url, at) {
  const [first, other] = [place(entry.url), place(url)];
  if (!first || !other) return false;
  const soon = soonAfter(entry, at);
  if (first.origin !== other.origin) {
    if (!soon || isMaster(other) || isVariant(first) || saysQuality(first.inside ?? "")) return false;
    return other.name !== first.name || saysVariant(other.inside ?? "");
  }
  if (!other.folder.startsWith(first.folder)) return false;

  const below = other.folder.slice(first.folder.length);
  // One server has all of a video's playlists called "manifest", in folders named by the bitrate.
  if (isMaster(other)) return !!below && isMaster(first) && saysQuality(below);
  const rest = below + other.name;
  // "film.m3u8" with "film_720.m3u8" or "film/0/index.m3u8". But "film-2" may be the next film.
  if (first.name && rest.startsWith(first.name) && /^[^\p{L}\p{N}]/u.test(rest.slice(first.name.length))) {
    const tail = rest.slice(first.name.length);
    return soon || tail[0] === "/" || saysVariant(tail) || wordsOf(tail).some((word) => /^\d{3,}$/.test(word) && !/^(?:19|20)\d\d$/.test(word));
  }
  if (isVariant(first)) return false;
  // The root is everybody's folder, so being below it says nothing.
  const root = !!below && first.folder === "/";
  if (isMaster(first) && !ownPart(first.name) && !root) return true;
  // Such a name says nothing about the video, so its folder has to: it is the video's own.
  if (/^(?:index|playlist)$/i.test(first.name) && !!below && !root) return true;
  const [mine, theirs] = [ownPart(first.name), ownPart(rest)];
  if (saysVariant(rest) && (!theirs || theirs === mine)) return !root || soon;
  if (!soon || root) return false;
  return !!below || saysVariant(rest) || isMaster(first) || !mine;
}

/**
 * Whether the playlist `url` is one more of the kind of `variant`, a playlist
 * known to be a master's: the same but for its quality, its number or its token.
 */
export function isLike(variant, url) {
  const [one, other] = [place(variant), place(url)];
  if (!one || !other || one.origin !== other.origin || isMaster(other)) return false;
  const without = (text) => wordsOf(text).filter((word) => !QUALITY.test(word) && !TRACK.test(word)).join(" ");
  const folder = ({ folder }) => folder.split("/").map(without).join("/");
  const name = ({ name }) => (name.length >= TOKEN ? "*" : without(name).split(" ").filter((word) => !COUNT.test(word)).join(" "));
  return folder(one) === folder(other) && name(one) === name(other);
}

/**
 * Whether the only player of a page rather plays the playlist `entry` than
 * `later`, asked for after it. Two that are named alike are two videos; else
 * the one that came right after another is taken for one of its qualities.
 */
export function goesBefore(entry, later) {
  if (belongsTo(entry, later.url, later.at)) return true;
  const [first, other] = [place(entry.url), place(later.url)];
  if (!soonAfter(entry, later.at) || isVariant(first) || isMaster(other)) return false;
  const alike = (text) => text.replace(/\d+/g, "0");
  return saysVariant(other.name) || saysVariant(other.inside ?? "") || alike(first.name) !== alike(other.name);
}

/** Whether a file lies in the folder of the manifest `manifest`, or below it. */
export function liesBy(manifest, url) {
  const [one, other] = [place(manifest), place(url)];
  return !!one && !!other && one.origin === other.origin && other.folder.startsWith(one.folder);
}
