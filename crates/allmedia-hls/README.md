# allmedia-hls

An HLS playlist parser: the text of an `.m3u8` in, typed data out. Written
from [RFC 8216](https://www.rfc-editor.org/rfc/rfc8216).

- **No I/O, no async.** You fetch the playlist; this crate reads its text. It
  works the same in sync code, in any async runtime and in WASM. The only
  dependency is `url`.
- **Master playlists**: every variant with its bandwidth, resolution, frame
  rate and codecs, joined with the audio, video, subtitle and caption tracks
  of its groups. I-frame variants are kept apart from playable ones.
- **Media playlists**: every segment with its sequence number, duration, byte
  range, initialization section and keys; the keys of each initialization
  section itself; live or ended; total duration.
- **Links are resolved** against the playlist's own URL: relative paths,
  absolute paths and full links, query strings kept.
- **Protection is one call**: clear, ordinary AES-128 (with the key link and
  the IV for each segment, the default IV included), or DRM with the system
  named. This crate decrypts nothing.
- **Built for text you do not trust**: it never panics, never sizes an
  allocation from a number in the text, and stops at limits you can set.

## A master playlist

```rust
use allmedia_hls::{Playlist, Url, parse};

let text = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="English",LANGUAGE="en",DEFAULT=YES,URI="audio/en.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="Deutsch",LANGUAGE="de",URI="audio/de.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720,FRAME-RATE=50,CODECS="avc1.64001f,mp4a.40.2",AUDIO="aac"
720p/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="aac"
360p/index.m3u8
"#;
let base = Url::parse("https://media.example/show/master.m3u8")?;

let Playlist::Master(master) = parse(text, &base)? else {
    return Err("expected a master playlist".into());
};
for variant in &master.variants {
    println!("{:?} {:?} {:?}", variant.resolution, variant.bandwidth, variant.codecs);
    println!("  {}", variant.uri); // https://media.example/show/720p/index.m3u8
    for track in master.renditions_for(variant).audio {
        println!("  audio: {:?} {:?} default={}", track.name, track.language, track.default);
    }
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

## A media playlist

```rust
use allmedia_hls::{Playlist, Protection, Url, parse};

let text = r#"#EXTM3U
#EXT-X-TARGETDURATION:4
#EXT-X-MEDIA-SEQUENCE:120
#EXT-X-MAP:URI="init.mp4"
#EXT-X-KEY:METHOD=AES-128,URI="keys/a.bin"
#EXTINF:4.0,
segment-120.m4s
#EXTINF:3.5,
segment-121.m4s
#EXT-X-ENDLIST
"#;
let base = Url::parse("https://media.example/show/720p/index.m3u8")?;

let Playlist::Media(media) = parse(text, &base)? else {
    return Err("expected a media playlist".into());
};
println!("{} s, live: {}", media.total_duration(), media.is_live());

match media.protection() {
    Protection::Clear => println!("not encrypted"),
    Protection::Aes128 => println!("encrypted, the key is served openly"),
    Protection::Drm(system) => println!("DRM-protected ({system}): cannot be downloaded"),
}

for segment in &media.segments {
    println!("#{} {} s {}", segment.sequence, segment.duration, segment.uri);
    if let Some(aes) = segment.aes128() {
        // Fetch 16 bytes from `aes.key_uri`; decrypt AES-128-CBC with `aes.iv`.
        println!("  key {} iv {:02x?}", aes.key_uri, aes.iv);
    }
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

## What is refused, and what is let through

Real playlists are sloppy, so the parser is strict only where a mistake would
end in wrong bytes on disk. This is every refusal. Each is an `HlsError` that
names the line, except where no single line is at fault: a missing header, a
header with nothing telling after it, and the two size limits.

- **Not a playlist**: text that does not start with `#EXTM3U`; a header with
  nothing after it that tells the kind; master and media tags in one
  playlist.
- **Links**: a segment or variant whose link is missing; a link no tag
  introduces; a link that cannot be resolved, for a segment, a variant, a
  rendition, an `EXT-X-MAP` or an AES-128 key.
- **`EXTINF`**: a duration that is not a number of seconds.
- **`EXT-X-BYTERANGE`**: anything but `length[@offset]` in whole numbers; a
  range that ends past what 64 bits can count; no offset, when an earlier
  segment is a range of the same file and the segment just before is not.
- **`EXT-X-MAP`**: no `URI`; a `BYTERANGE` that is not `length[@offset]` or
  ends past 64 bits; an AES-128 key in force that has no `IV`.
- **`EXT-X-KEY`**: no `METHOD`; an AES-128 key with no `URI`, or with an `IV`
  that is not a 128-bit hexadecimal number; more than 8 key formats in force
  at once (`Limits::MAX_KEYS_PER_SEGMENT`).
- **`EXT-X-MEDIA-SEQUENCE`, `EXT-X-DISCONTINUITY-SEQUENCE`**: a value that is
  not a whole number of at most 64 bits; segment numbers that run past 64
  bits.
- **Size**: more than `Limits::max_segments` segments (100 000 unless you say
  otherwise); more than `Limits::max_entries` variants, I-frame variants,
  renditions and session keys together (10 000).

Everything else is let through:

- **Read as if it were right**: a byte-order mark, CRLF or LF, blank lines,
  comments, spaces around lines, tags in any order, unknown tags and
  attributes.
- **Read as absent**: descriptive values that are missing or malformed (a
  `BANDWIDTH` that is not a number), and what cannot be read in a DRM key,
  which is only reported and never used.
- **Left out, the rest of the playlist is read**: a rendition without `TYPE`
  or `GROUP-ID`, an I-frame variant without a link that resolves, and a
  session key that cannot be read. No download depends on any of them: such a
  rendition belongs to no group, I-frame variants are for scrubbing, and
  every media playlist states its own keys.

Two choices are more forgiving than the letter of the RFC. An
`EXT-X-BYTERANGE` with no offset starts at byte 0 instead of failing the
playlist, when no earlier segment is a range of the same file. (When one is,
and it is not the segment just before, the playlist is refused: the range
could carry on from there or start at the top, and one of the two is the
wrong bytes.) An `IV` with fewer than 32 digits is read as the number it
writes, with zeros in front.

## Protection

Only `METHOD=AES-128` with the default (`identity`) key format counts as
ordinary encryption: the key is served to every player from the link in the
playlist. `SAMPLE-AES` and its variants, a FairPlay, Widevine or PlayReady key
format, a FairPlay `skd://` link, and any method or key format this crate
does not know are all reported as `Protection::Drm`. A segment that carries a
DRM key beside an ordinary one is reported as DRM too.

An initialization section has keys of its own. An `EXT-X-KEY` applies to
every `EXT-X-MAP` after it as well as to every segment, so a key written
before the map encrypts the section, and a key written after the map leaves
it clear while the segments under it are encrypted. `Map::keys`,
`Map::protection()` and `Map::aes128()` say which, the same way a segment
does:

```rust
use allmedia_hls::{Playlist, Protection, Url, parse};

let text = r#"#EXTM3U
#EXT-X-TARGETDURATION:4
#EXT-X-KEY:METHOD=AES-128,URI="keys/a.bin",IV=0x0000000000000000000000000000002A
#EXT-X-MAP:URI="init.mp4"
#EXTINF:4.0,
segment-0.m4s
"#;
let base = Url::parse("https://media.example/show/720p/index.m3u8")?;
let Playlist::Media(media) = parse(text, &base)? else {
    return Err("expected a media playlist".into());
};

let map = media.segments[0].map.as_deref().ok_or("no map")?;
assert_eq!(map.protection(), Protection::Aes128);
let aes = map.aes128().ok_or("the section is not AES-128")?;
assert_eq!(aes.key_uri.as_str(), "https://media.example/show/720p/keys/a.bin");
assert_eq!(aes.iv[15], 0x2a);
# Ok::<(), Box<dyn std::error::Error>>(())
```

A segment whose key writes no `IV` uses its sequence number. A section has no
number, and RFC 8216 requires the `IV` there, so a playlist with an AES-128
key over an `EXT-X-MAP` and no `IV` is refused.

## Try it

```text
cargo run -p allmedia-hls --example hls-info -- playlist.m3u8 https://media.example/show/playlist.m3u8
```

prints the variants of a master playlist or the segments of a media playlist.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
