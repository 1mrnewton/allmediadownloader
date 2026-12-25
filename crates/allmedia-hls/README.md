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
  range, initialization section and keys; live or ended; total duration.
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
end in wrong bytes on disk.

- **Refused** (`HlsError`, with the line): text that does not start with
  `#EXTM3U`; master and media tags in one playlist; a header with nothing
  after it that tells the kind; a segment or variant whose link is missing or
  cannot be resolved; a link no tag introduces; a malformed `EXTINF`,
  `EXT-X-BYTERANGE`, `EXT-X-MAP`, `EXT-X-KEY`, `EXT-X-MEDIA-SEQUENCE` or
  `EXT-X-DISCONTINUITY-SEQUENCE`; more than `Limits::max_segments` segments
  (100 000 unless you say otherwise).
- **Let through**: a byte-order mark, CRLF or LF, blank lines, comments,
  spaces around lines, tags in any order, unknown tags and attributes, and
  descriptive values that are missing or malformed (a `BANDWIDTH` that is not
  a number reads as absent).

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

## Try it

```text
cargo run -p allmedia-hls --example hls-info -- playlist.m3u8 https://media.example/show/playlist.m3u8
```

prints the variants of a master playlist or the segments of a media playlist.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
