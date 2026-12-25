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

/** How long after a master its player is still fetching the playlists it names. */
const FAMILY_TIME = 10_000;
const MASTER_NAME = /master|manifest/i;
const VARIANT_NAME =
  /(?:^|[-_.])(?:v?\d{3,4}p?\d*|\d+k(?:bps)?|v\d+|audio|video|subs?|subtitles|chunklist|media|low|mid|medium|high|hd|sd)(?:[-_.]|$)/i;

/** The folder of a playlist, its name, and the name of the folder. */
function place({ pathname }) {
  const folder = pathname.slice(0, pathname.lastIndexOf("/") + 1);
  return { folder, name: pathname.slice(folder.length).replace(/\.m3u8$/i, ""), inside: folder.split("/").at(-2) };
}

/** "1080p" and "720p", or "1234" and "1235": names of one kind, none of them the master. */
const peers = (one, other) => one.replace(/\d+/g, "0") === other.replace(/\d+/g, "0");

const soundsLikeVariant = ({ name, inside }) => !MASTER_NAME.test(name) && (VARIANT_NAME.test(name) || VARIANT_NAME.test(inside));

/**
 * Whether the playlist `url`, asked for at `at`, sounds like a quality of the
 * playlist `entry`: called like one, while `entry` is not, and asked for right
 * after it.
 */
export function followsAsVariant(entry, url, at) {
  const [first, other] = [web(entry.url), web(url)];
  if (!first || !other || at < entry.at || at - entry.at > FAMILY_TIME) return false;
  return soundsLikeVariant(place(other)) && !soundsLikeVariant(place(first));
}

/**
 * Whether the playlist `url`, asked for at `at`, belongs to the master
 * `entry`. The playlists are not read. On the master's own server its place
 * and name decide: below the master's folder, or beside it and named like a
 * quality. Any other folder is another video's. From another server it must
 * sound like a variant. Time alone never decides: two players of a page also
 * start at the same moment.
 */
export function belongsTo(entry, url, at) {
  const [first, other] = [web(entry.url), web(url)];
  if (!first || !other) return false;
  if (first.origin !== other.origin) return followsAsVariant(entry, url, at);
  const [master, theirs] = [place(first), place(other)];
  if (theirs.folder === master.folder) {
    if (peers(theirs.name, master.name)) return false;
    return VARIANT_NAME.test(theirs.name) || (!!master.name && theirs.name.startsWith(master.name) && /^[-_.]/.test(theirs.name.slice(master.name.length)));
  }
  // The root is everybody's folder, so being below it says nothing.
  return master.folder !== "/" && theirs.folder.startsWith(master.folder);
}
