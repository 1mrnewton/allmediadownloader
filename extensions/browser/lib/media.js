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
  /^(?:x-(?:amz|goog|oss|cos)-.+|(?:aws|google|oss)accesskeyid|key-pair-id|policy|(?:.*[-_])?(?:token|sign|sig|signature)|auth|auth_key|hdnts|hdntl|hdnea|hmac|expires?|expiry|exp|nonce|(?:ws|tx)(?:secret|time)|valid(?:from|to)|timestamp|ex|is|hm)$/i;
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
/**
 * More words for a quality. Each may as well be the name of a master or of a
 * video, so they count only beside a playlist that is known to be a quality.
 */
const LEVEL = /^(?:source|src|orig|original|auto|ultra|max|min|best|worst|highest|lowest|higher|lower|full|fullhd|normal|standard|default|small|large|tiny|mobile|chunked|iframes?|hdr\d*|sdr)$/;
const TRACK = /^(?:audio|video|subs?|subtitles|captions|chunklist|media)$/;
/** Words that name no video. */
const PLAIN = /^(?:index|playlist|main|stream|video|variant|level|out|output|live|hls|prog)$/;
/** Words that servers put before the number of a quality. A song may be called "track-1" as well. */
const COUNTED = /^(?:rendition|profile|quality|bitrate|layer|gear)$/;
const COUNT = /^[af]?\d{1,2}$/;
/** Such a count can only be that of the qualities, and not the number of a video. */
const INDEX = /^(?:0?\d|[af]\d{1,2})$/;
/** Words that only count or number something: "1", "b2", "a", "5678". */
const NUMBER = /^(?:[a-z]?\d+|[a-z])$/;
/** Such as "a81f": a short id. */
const HEX = /^(?=.*\d)[0-9a-f]{4,}$/;
/** What a video is called that nobody gave a name. A track may be called so as well, but then with a 0, too. */
const UNTITLED = /^(video[-_.]?)(0*[1-9]\d*)(?![\p{L}\p{N}])/iu;
/** The one name of a numbered folder that no video has. */
const RENDITION = /^rendition[-_.]?\d{1,2}$/i;
const LANGUAGE = /^[a-z]{2,3}(?:-[a-z]{2,4})?$/i;
/** Three digits or more that are no year. Behind the name of a video, or around it, they are a bitrate. */
const BITRATE = /^(?!(?:19|20)\d\d$)\d{3,}$/;
/** The usual bitrates of a sound track. Beside bitrates of a video, "film_64" is no 64th film. */
const SOUND_RATE = /^(?:24|32|40|48|56|64|80|96)$/;

/** Whether the number behind a word counts qualities or tracks, though it may as well count videos. */
const isCountWord = (word) => word === "track" || COUNTED.test(word);
const wordsOf = (text) => text.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);
const saysQuality = (text) => wordsOf(text).some((word) => QUALITY.test(word));
const saysVariant = (text) => wordsOf(text).some((word) => QUALITY.test(word) || TRACK.test(word));
/** The same without "v2", which is as often the version of a server's interface. */
const saysSize = (text) => wordsOf(text).some((word) => QUALITY.test(word) && !/^v\d/.test(word));
/** Whether a word says it beside the known quality `known`: there "a1" is a sound track if that one is "v5". */
const isLevel = (word, known) =>
  [QUALITY, TRACK, LEVEL].some((one) => one.test(word)) || (/^a\d{1,2}$/.test(word) && wordsOf(known).some((one) => /^v\d{1,2}$/.test(one)));
/** Whether a folder that holds nothing but playlists of a video's own name may be called so for a quality: "2500", "lo", "en". */
const isCalledQuality = (folder) => saysVariant(folder) || LANGUAGE.test(folder) || BITRATE.test(folder) || RENDITION.test(folder);
const saysLevel = (text, known) => wordsOf(text).some((word) => isLevel(word, known));
/** What is left of a name without the words for a master, a quality or nothing: the video's own part. */
const ownPart = (text) =>
  wordsOf(text).filter((word) => ![MASTER, QUALITY, TRACK, PLAIN, COUNT].some((one) => one.test(word))).join(" ");

/** The own part and the short number behind it, which counts the videos: "film" and 1 of "film-1_720p"; `null` if there is none. */
function serialOf(text) {
  const series = ownPart(text);
  const said = ` ${wordsOf(text).join(" ")} `;
  const number = series && said.split(` ${series} `)[1]?.split(" ")[0];
  return number && /^\d{1,2}$/.test(number) ? { series, number: Number(number) } : null;
}

/** The same for a name like "video-1". The sign counts: "video_1" beside "video1" is a track of it, and not of its series. */
function untitledOf(text) {
  const [, series, number] = UNTITLED.exec(text) ?? [];
  return number ? { series: series.toLowerCase(), number: Number(number) } : null;
}

/** Whether a playlist is called "video-1" and nothing more. */
const isUntitled = ({ name }) => UNTITLED.exec(name)?.[0] === name;

/**
 * Whether a path leads to another video of the series that a master's name
 * counts, as "720p/film-2" does beside "film-1". Each folder and the name are
 * read on their own: taken together, "2500/film-1" would be the first video of
 * a series "2500 film". And other words before a number count something else,
 * as in "profile_0/index".
 */
function isSibling(master, path) {
  const read = isUntitled(master) ? untitledOf : serialOf;
  const here = read(master.name);
  const parts = path.split("/");
  const numbers = parts.map(read).filter((one) => one && one.series === here?.series).map(({ number }) => number);
  // Beside "video-1" any other number makes another video, also "video-2/video-1".
  if (isVariant(master)) return numbers.some((number) => number !== here.number);
  return numbers.length > 0 && !numbers.includes(here.number) && !parts.some((part) => startsWithName(master, part));
}

/** Whether a master is called as its own tracks or qualities may be: "video1", "track-1", "quality-1". */
const isCalledLikeParts = (master) => !isVariant(master) && (isUntitled(master) || isCountWord(serialOf(master.name)?.series));

/** Whether a path says nothing but a word that counts and its number: "audio/track-2" and "track-2/index", but not "0/track-2". */
function isBareCount(path) {
  const parts = path.split("/").filter((part) => ![PLAIN, TRACK].some((one) => one.test(part.toLowerCase())));
  const isBare = (part) => UNTITLED.exec(part)?.[0] === part || (wordsOf(part).length === 2 && isCountWord(serialOf(part)?.series));
  return parts.length === 1 && isBare(parts[0]);
}

/**
 * Whether a path names a numbered video, whatever its words, and not only a
 * numbered quality: the number is in the playlist's own name, as in
 * "0/trailer-2", or a quality is named with it or below it, as in
 * "trailer-2/0". With "stage-2/index" neither is so.
 */
function isNumbered(path) {
  const parts = path.split("/");
  const isTitle = (part) => serialOf(part) && !isCountWord(ownPart(part));
  const at = parts.findIndex(isTitle);
  return at >= 0 && (at === parts.length - 1 || parts.slice(at).some((part) => saysVariant(part) || COUNT.test(part)));
}

/** Whether a path has a word that is neither in the master's name nor one for a quality, short or a number, as "cats/0" has. */
const namesAnother = (master, path) =>
  path.split("/").some((part) => {
    if (isToken(part) || part === master.name || startsWithName(master, part)) return false;
    const isKnown = (word) => [LEVEL, NUMBER, HEX, LANGUAGE, BITRATE, /^video\d+$/].some((one) => one.test(word)) || isCountWord(word.replace(/\d+$/, ""));
    return !wordsOf(ownPart(part)).every(isKnown);
  });

/** How often small letters turn into big ones, letters into digits, or digits into letters. */
const turnsOf = (text) => text.match(/[a-z](?=[A-Z\d])|[A-Z](?=\d)|\d(?=[A-Za-z])/g)?.length ?? 0;

/** Whether a name was made by a machine and is new for every playlist, as "aB3x9Kd2" is, and not "the-film-of-the-year". */
function isToken(text) {
  if (/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(text)) return true;
  const turns = turnsOf(text);
  if (/^[a-z\d]+$/i.test(text)) return text.length >= 24 || turns >= 3;
  return text.length >= 24 && turns >= 4;
}

/**
 * A part of a path without its quality, and with "#" for each number or token:
 * what all qualities of a video share. `known` is that part in a known one.
 */
function pattern(part, known) {
  if (isToken(part)) return "#";
  const words = wordsOf(part).filter((word) => !isLevel(word, known));
  const numbered = (word) => NUMBER.test(word) || HEX.test(word) || turnsOf(word) > 1;
  return words.map((word) => (numbered(word) ? "#" : word.replace(/\d+/g, "#"))).join(" ");
}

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
/** Called so by servers that name the master after nothing. */
const isPlaylist = ({ name }) => /^(?:index|playlist)$/i.test(name);
/** A master of one quality only, by its name or its folder: "master_720" or "720p/master". */
const isPartial = (one) => isMaster(one) && (saysSize(one.name) || saysSize(one.inside ?? ""));
/** Called like a quality itself, so nobody's master. */
const isVariant = (one) => !isMaster(one) && !PLAIN.test(one.name.toLowerCase()) && saysVariant(one.name);

/** Whether a playlist has a size or a bitrate in its name or its folder. */
export function namesQuality(url) {
  const one = place(url);
  return !!one && (saysSize(one.name) || saysSize(one.inside ?? ""));
}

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
    if (!soon || isVariant(first) || saysQuality(first.inside ?? "")) return false;
    // A master for each quality, and one above them.
    if (isMaster(other)) return isPartial(other) && !isPartial(first);
    return other.name !== first.name || saysVariant(other.inside ?? "");
  }
  if (!other.folder.startsWith(first.folder)) {
    return soon && !isMaster(other) && !isVariant(first) && other.name !== first.name && insertedAt(first, other) > 0;
  }

  const below = other.folder.slice(first.folder.length);
  // "master.m3u8" with "master_720p.m3u8" or "master_0.m3u8".
  if (isMaster(other) && !below && startsWithName(first, other.name) && !isPartial(first)) return soon || saysSize(other.name.slice(first.name.length));
  // One server has all of a video's playlists called "manifest", in folders named by the bitrate.
  if (isMaster(other)) return !!below && isMaster(first) && saysQuality(below);
  const rest = below + other.name;
  // "film.m3u8" with "film_720.m3u8" or "film/0/index.m3u8". But "film-2" may be the next film.
  if (startsWithName(first, rest)) {
    const tail = rest.slice(first.name.length);
    if (isNext(first, tail, entry.variants)) return false;
    return soon || tail[0] === "/" || saysVariant(tail) || wordsOf(tail).some((word) => BITRATE.test(word));
  }
  // "video-1" beside "video-2" may be a track, but one with folders below it is a video.
  const untitled = !!below && isUntitled(first);
  if (isVariant(first) && !untitled) return false;
  // "hls/video2" may be a quality of "video1" as well as the next video.
  if (isSibling(first, rest) && !(untitled && !isVariant(first) && isBareCount(rest))) return false;
  // Nor does a playlist belong to "video-1" or "track-1" only because one of "cats" is called so: "cats/track-1".
  const isTrack = isCountWord(serialOf(first.name)?.series) && carriesName(first, other);
  // But "streams/track-1/128" and "streams/720p/track-1" say more than such a name, so there the folder is one for qualities.
  if ((isVariant(first) || (isTrack && serialOf(rest))) && namesAnother(first, rest)) return false;
  if (serialOf(first.name) && isNumbered(rest) && !carriesName(first, other)) return false;
  // The root is everybody's folder, so being below it says nothing.
  const root = !!below && first.folder === "/";
  if (isMaster(first) && !ownPart(first.name) && !root) return true;
  // Such a name says nothing about the video, so its folder has to: it is the video's own.
  if (isPlaylist(first) && !!below && !root) return true;
  // "2500/film.m3u8", "en/film.m3u8" or "rendition_0/index.m3u8" beside "film.m3u8".
  const folders = below.split("/").slice(0, -1);
  if (folders.length && !root) {
    if (other.name === first.name && (ownPart(first.name) || untitled) && folders.every(isCalledQuality)) return true;
    if (PLAIN.test(other.name.toLowerCase()) && folders.every((folder) => RENDITION.test(folder))) return true;
  }
  const [mine, theirs] = [ownPart(first.name), ownPart(rest)];
  if (saysVariant(rest) && (!theirs || theirs === mine)) return !root || soon;
  // Neither of the two names a video: "/master.m3u8" and "/stream_0/playlist.m3u8".
  if (root && !theirs && !mine && (isMaster(first) || PLAIN.test(first.name.toLowerCase()))) return soon;
  if (!soon || root) return false;
  return !!below || saysVariant(rest) || isMaster(first) || !mine;
}

/**
 * Whether the playlist `url` stands to the master `master` as `variant` does,
 * a playlist known to be the master's: then it is one more of its qualities,
 * whenever it is asked for.
 */
export const isLike = (master, variant, url) => resembles(master, variant, url) && !isOfNext(master, variant, url);

/** Whether it would be one, but is called like the next video of a series: as "hls/auto/film-2" beside "film-1". */
export const isLikeOfNext = (master, variant, url) => resembles(master, variant, url) && isOfNext(master, variant, url);

/**
 * Where the known one is called like a sibling as well, its number does not
 * count the videos. And "hls/track-2" is one more track of "track-1", as long
 * as nothing else in it names a quality.
 */
function isOfNext(master, variant, url) {
  const [first, known, other] = [place(master), place(variant), place(url)];
  const path = (one) => pathBelow(first, one) ?? one.folder;
  const there = path(other) + other.name;
  return isSibling(first, there) && !isSibling(first, path(known) + known.name) && !(isCalledLikeParts(first) && isBareCount(there));
}

/** The folders between a master's own one and a playlist's, or `null` if that lies elsewhere. */
const pathBelow = (first, one) => (one.origin === first.origin && one.folder.startsWith(first.folder) ? one.folder.slice(first.folder.length) : null);

function resembles(master, variant, url) {
  const [first, known, other] = [place(master), place(variant), place(url)];
  if (!first || !known || !other) return false;
  // Another master is another video, unless it is one of a single quality.
  const isOne = isPartial(other) || (isPartial(known) && (saysLevel(other.name, known.name) || saysLevel(other.inside ?? "", known.inside ?? "")));
  if (isMaster(other) && !isOne) return false;
  const [mine, theirs] = [pathBelow(first, known), pathBelow(first, other)];
  if ((mine === null) !== (theirs === null)) return false;
  // "film1_720p.m3u8" is a quality of "film1.m3u8", and "film2.m3u8" is the next film.
  const named = mine !== null && startsWithName(first, mine + known.name);
  if (named && !startsWithName(first, theirs + other.name)) return false;
  if (named && isNext(first, (theirs + other.name).slice(first.name.length), [variant])) return false;
  if (carriesName(first, known) && !carriesName(first, other)) return false;
  // The master's folder is the video's own, for a quality lies below it. The root is nobody's.
  if (mine && theirs && first.folder !== "/") {
    return named || isKindOf(mine.split("/"), theirs.split("/"));
  }
  if (mine === null && known.origin === first.origin) {
    const [at, there] = [insertedAt(first, known), insertedAt(first, other)];
    if (at > 0 && at === there && nameOf(known, known) === nameOf(other, known)) return true;
  }
  return isAlike(known, other);
}

/** Whether `rest`, a path from the master's folder on, begins with the master's name and goes on behind it. */
const startsWithName = ({ name }, rest) => !!name && rest.startsWith(name) && /^[^\p{L}\p{N}]/u.test(rest.slice(name.length));

/** Whether a folder or the name of a playlist is called like the video of a master, wherever the playlist lies. */
function carriesName(master, { folder, name }) {
  // "video-1" has no words of its own. Beside "video-1-master" it is a track as "audio-1" is, so there it says nothing.
  const read = ownPart(master.name) || isMaster(master) ? ownPart : (text) => untitledOf(text)?.series;
  const own = read(master.name);
  if (!own) return false;
  return [...folder.split("/"), name].some((part) => part === master.name || startsWithName(master, part) || read(part) === own);
}

/**
 * Whether a number behind a master's name counts the videos, for a known
 * quality has its size or its bitrate there: "film-2" beside "film_720p".
 */
function isNext(master, tail, variants) {
  const tails = variants.map(place).filter((one) => one.origin === master.origin && one.folder === master.folder && startsWithName(master, one.name)).map(({ name }) => name.slice(master.name.length));
  const isSized = tails.some(saysSize);
  const isRated = !isSized && tails.some((one) => wordsOf(one).some((word) => BITRATE.test(word)));
  const isCounted = (text) => {
    const word = wordsOf(text)[0] ?? "";
    return /^0?[1-9]\d?$/.test(word) && !(isRated && SOUND_RATE.test(word));
  };
  return tail[0] !== "/" && (isSized || isRated) && isCounted(tail) && !tails.some(isCounted);
}

/** The length of a master's name if a folder or the name of the playlist `url` begins with it, else 0. */
export function sharedName(master, url) {
  const [first, other] = [place(master), place(url)];
  if (!first || !other || isPlaylist(first)) return 0;
  return [...other.folder.split("/"), other.name].some((part) => part === first.name || startsWithName(first, part)) ? first.name.length : 0;
}

/** Whether folders below a master name what the `known` ones name: a quality, a number, or something else. */
function isKindOf(known, folders) {
  if (known.length !== folders.length) return folders.some((part) => saysLevel(part, known.join(" ")));
  const isNumber = (part) => wordsOf(part).some((word) => NUMBER.test(word));
  return known.every((part, i) => {
    if (part === folders[i] || saysLevel(folders[i], part)) return true;
    return !saysLevel(part, part) && (!isNumber(part) || isNumber(folders[i]));
  });
}

/** Where `other`'s folder has one part more than that of `first`, being the same otherwise; 0 if it does not. */
function insertedAt(first, other) {
  const [short, long] = [first.folder.split("/").slice(1, -1), other.folder.split("/").slice(1, -1)];
  if (long.length !== short.length + 1) return 0;
  const at = short.findIndex((part, i) => part !== long[i]);
  return at > 0 && short.slice(at).every((part, i) => part === long[at + 1 + i]) ? at : 0;
}

const nameOf = ({ name }, known) => (LANGUAGE.test(name) && !saysLevel(name, known.name) ? "language" : pattern(name, known.name));

/** Whether a quality is named in the one and not in the other. A token names one only if chance can't have made it. */
function losesQuality(known, other) {
  const sure = [/^\d{3,4}(?:p\d{0,3}|x\d{3,4})$/, TRACK, LEVEL];
  const says = (part) => (isToken(part) ? wordsOf(part).some((word) => sure.some((one) => one.test(word))) : saysLevel(part, known));
  return says(known) && !says(other);
}

/** Whether a folder or a name is nothing but a quality or a track, as "720p60" and "audio_only" are. "video" may as well hold all videos. */
const isBare = (text, known) =>
  !/^(?:video|media)?$/i.test(text) && wordsOf(text).every((word) => isLevel(word, known) || word === "only");

/** The same place on the same server, or on one with another number, but for the quality and one number or token among the folders. */
function isAlike(known, other) {
  const server = ({ origin }) => origin.replace(/\d+/g, "0");
  const [mine, theirs] = [known.folder.split("/"), other.folder.split("/")];
  if (server(known) !== server(other) || mine.length !== theirs.length) return false;
  if (nameOf(known, known) !== nameOf(other, known) && !isBare(other.name, known.name)) return false;
  if ([...mine, known.name].some((part, i) => losesQuality(part, [...theirs, other.name][i]))) return false;
  const others = mine.flatMap((part, i) => (part === theirs[i] || isBare(theirs[i], part) ? [] : [[pattern(part, part), pattern(theirs[i], part)]]));
  return others.every(([one, two]) => one === two) && others.filter(([one]) => one.includes("#")).length <= 1;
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
  // "0" beside "1234" is a quality of it, but "99" beside "105" may as well be the next video.
  const isCount = COUNT.test(other.name) && !COUNT.test(first.name);
  const isSound = SOUND_RATE.test(other.name) && /^\d+00$/.test(first.name);
  if (isCount && (INDEX.test(other.name) || isSound || other.folder !== first.folder)) return true;
  return saysVariant(other.name) || saysVariant(other.inside ?? "") || alike(first.name) !== alike(other.name);
}

/**
 * Whether the playlist `variant`, taken for one of `master`, proves that this
 * is a master: it is named after it, or lies elsewhere. One that merely lies
 * beside a language, a number or a word may have the same master as that.
 */
export function provesMaster(master, variant) {
  const [first, other] = [place(master), place(variant)];
  if (!first || !other) return false;
  const elsewhere = other.origin !== first.origin || other.folder !== first.folder;
  return elsewhere || isMaster(first) || isPlaylist(first) || (!isVariant(first) && startsWithName(first, other.name));
}

/** Whether a playlist is called like a part of a video, by a language, a number or a word for a quality, and not like a video. */
export function isCalledPart(url) {
  const one = place(url);
  if (!one || isMaster(one) || isPlaylist(one)) return false;
  return LANGUAGE.test(one.name) || wordsOf(one.name).every((word) => [QUALITY, TRACK, LEVEL, PLAIN, COUNTED, /^[a-z]?\d{1,2}$/].some((kind) => kind.test(word)));
}

/** Whether a playlist may have others for its parts: one called "quality-1" may be a video as well. */
export const mayHaveParts = (url) => !isCalledPart(url) || isCountWord(serialOf(place(url).name)?.series);

/** Whether a file lies in the folder of the manifest `manifest`, or below it. */
export function liesBy(manifest, url) {
  const [one, other] = [place(manifest), place(url)];
  return !!one && !!other && one.origin === other.origin && other.folder.startsWith(one.folder);
}

/** Whether two files lie in the same folder. */
export function isBeside(url, another) {
  const [one, other] = [place(url), place(another)];
  return !!one && !!other && one.origin === other.origin && one.folder === other.folder;
}
