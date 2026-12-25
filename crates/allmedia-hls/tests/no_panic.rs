//! Thousands of broken playlists and plain noise. The parser may refuse
//! them or read them; the only thing it may not do is panic.
//!
//! The inputs come from a small generator with a fixed seed, so a failure
//! can be reproduced: the failing input's number is in the panic message.

#![allow(clippy::unwrap_used)]

use allmedia_hls::{HlsError, Limits, Playlist, parse_with};
use url::Url;

/// A xorshift generator: enough for shuffling bytes, and the same on every
/// run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number below `bound`, or 0 when `bound` is 0.
    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() % bound as u64) as usize
        }
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const SEEDS: &[&str] = &[
    include_str!("playlists/master.m3u8"),
    include_str!("playlists/vod.m3u8"),
    include_str!("playlists/live.m3u8"),
    // An encrypted and a clear initialization section.
    include_str!("playlists/encrypted.m3u8"),
    // Byte ranges, a map and key changes.
    "#EXTM3U\n\
     #EXT-X-VERSION:7\n\
     #EXT-X-TARGETDURATION:4\n\
     #EXT-X-MEDIA-SEQUENCE:120\n\
     #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"812@0\"\n\
     #EXT-X-KEY:METHOD=AES-128,URI=\"keys/a.bin\",IV=0x000102030405060708090a0b0c0d0e0f\n\
     #EXTINF:4.000,first\n\
     #EXT-X-BYTERANGE:40000@812\n\
     all.mp4\n\
     #EXTINF:4.000,\n\
     #EXT-X-BYTERANGE:38000\n\
     all.mp4\n\
     #EXT-X-DISCONTINUITY\n\
     #EXT-X-KEY:METHOD=AES-128,URI=\"keys/b.bin\"\n\
     #EXT-X-PROGRAM-DATE-TIME:2026-12-03T10:00:00Z\n\
     #EXTINF:3.500,\n\
     next.m4s\n\
     #EXT-X-KEY:METHOD=NONE\n\
     #EXTINF:2,\n\
     last.m4s\n\
     #EXT-X-ENDLIST\n",
    // Session keys and keys of DRM systems.
    "#EXTM3U\r\n\
     #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/a\",KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\r\n\
     #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\r\n\
     #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Akan\",LANGUAGE=\"ak\",DEFAULT=YES,URI=\"a/ak.m3u8\"\r\n\
     #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"a\"\r\n\
     v/360.m3u8\r\n\
     #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=90000,URI=\"v/360-iframes.m3u8\"\r\n",
    "#EXTM3U\n\
     #EXT-X-TARGETDURATION:6\n\
     #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/a\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
     #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,BBBB\",KEYFORMAT=\"com.microsoft.playready\"\n\
     #EXTINF:6,\n\
     p-1.m4s\n\
     #EXTINF:6,\n\
     p-2.m4s\n",
];

/// Pieces a mutation drops into a playlist: tags, attributes, numbers that
/// do not fit, links that do not resolve, and marks that confuse a reader.
const PIECES: &[&str] = &[
    "#EXTM3U",
    "#EXTINF:",
    "#EXTINF:4,\n",
    "#EXTINF:-1,",
    "#EXT-X-VERSION:",
    "#EXT-X-TARGETDURATION:",
    "#EXT-X-MEDIA-SEQUENCE:",
    "#EXT-X-DISCONTINUITY-SEQUENCE:",
    "#EXT-X-DISCONTINUITY\n",
    "#EXT-X-ENDLIST\n",
    "#EXT-X-PLAYLIST-TYPE:VOD\n",
    "#EXT-X-I-FRAMES-ONLY\n",
    "#EXT-X-BYTERANGE:",
    "#EXT-X-BYTERANGE:100\n",
    "#EXT-X-MAP:URI=\"",
    "#EXT-X-MAP:URI=\"i.mp4\"\n",
    "#EXT-X-MAP:BYTERANGE=\"",
    "#EXT-X-KEY:METHOD=",
    "#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=",
    "#EXT-X-KEY:METHOD=NONE\n",
    "#EXT-X-SESSION-KEY:METHOD=",
    "#EXT-X-STREAM-INF:",
    "#EXT-X-STREAM-INF:BANDWIDTH=1\n",
    "#EXT-X-I-FRAME-STREAM-INF:",
    "#EXT-X-MEDIA:TYPE=",
    "#EXT-X-PROGRAM-DATE-TIME:",
    "#EXT-X-SOMETHING-ELSE:",
    "#EXT",
    "#",
    "METHOD=SAMPLE-AES",
    "KEYFORMAT=\"",
    "KEYFORMAT=\"com.widevine\"",
    "KEYFORMAT=\"identity\"",
    "BANDWIDTH=",
    "RESOLUTION=",
    "FRAME-RATE=",
    "CODECS=\"",
    "GROUP-ID=\"",
    "AUDIO=\"",
    "URI=\"",
    "URI=\"skd://",
    "BYTERANGE=\"",
    "IV=0x",
    "0x",
    "0X",
    "18446744073709551615",
    "18446744073709551616",
    "99999999999999999999999999999999999999999999999999",
    "340282366920938463463374607431768211456",
    "-1",
    "0",
    "1e999",
    "1.7976931348623157e308",
    "0.0000000000000000000000001",
    "inf",
    "NaN",
    "4294967296x4294967296",
    "0x0",
    "@",
    "@18446744073709551615",
    ",",
    ",,,,",
    "=",
    "==",
    "\"",
    "\"\"",
    ":",
    "\n",
    "\n\n\n",
    "\r",
    "\r\n",
    "\t",
    " ",
    "\u{feff}",
    "\0",
    "\u{7f}",
    "é",
    "漢字",
    "\u{1f600}",
    "\u{202e}",
    "https://[::1/x.ts",
    "http://",
    "//",
    "../../../../..",
    "?",
    "#fragment",
    "file:///etc/hosts",
    "data:,",
    "segment.ts\n",
    "YES",
    "NO",
    "NONE",
];

const BASES: &[&str] = &[
    "https://media.test/vod/show/index.m3u8?token=abc",
    "http://127.0.0.1:8080/",
    "file:///tmp/list.m3u8",
    "data:application/vnd.apple.mpegurl,x",
];

/// Changes `text` in place, a few bytes or lines at a time.
fn mutate(text: &mut Vec<u8>, random: &mut Random) {
    match random.below(10) {
        // Overwrite a byte with any byte.
        0 => {
            if !text.is_empty() {
                let at = random.below(text.len());
                text[at] = random.next() as u8;
            }
        }
        // Cut a stretch out.
        1 => {
            let start = random.below(text.len());
            let end = (start + random.below(40)).min(text.len());
            text.drain(start..end);
        }
        // Write a stretch twice.
        2 => {
            let start = random.below(text.len());
            let end = (start + random.below(60)).min(text.len());
            let copy = text[start..end].to_vec();
            let at = random.below(text.len() + 1);
            text.splice(at..at, copy);
        }
        // Drop a piece in anywhere.
        3 | 4 => {
            let piece = random.pick(PIECES).as_bytes().to_vec();
            let at = random.below(text.len() + 1);
            text.splice(at..at, piece);
        }
        // Cut the end off.
        5 => {
            let keep = random.below(text.len() + 1);
            text.truncate(keep);
        }
        // Put the lines in another order.
        6 => {
            let mut lines: Vec<Vec<u8>> = text
                .split(|byte| *byte == b'\n')
                .map(<[u8]>::to_vec)
                .collect();
            for index in (1..lines.len()).rev() {
                lines.swap(index, random.below(index + 1));
            }
            *text = lines.join(&b'\n');
        }
        // Swap a run of digits for a number that does not fit, or for a
        // piece that is no number at all.
        7 => {
            if let Some(start) = text.iter().position(|byte| byte.is_ascii_digit()) {
                let skip = random.below(text.len() - start);
                let start = text[start + skip..]
                    .iter()
                    .position(|byte| byte.is_ascii_digit())
                    .map_or(start, |found| start + skip + found);
                let end = text[start..]
                    .iter()
                    .position(|byte| !byte.is_ascii_digit())
                    .map_or(text.len(), |found| start + found);
                let piece = random.pick(PIECES).as_bytes().to_vec();
                text.splice(start..end, piece);
            }
        }
        // Remove one whole line.
        8 => {
            let lines: Vec<&[u8]> = text.split(|byte| *byte == b'\n').collect();
            let gone = random.below(lines.len());
            let kept: Vec<&[u8]> = lines
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != gone)
                .map(|(_, line)| *line)
                .collect();
            *text = kept.join(&b'\n');
        }
        // Splice in the tail of another playlist.
        _ => {
            let other = random.pick(SEEDS).as_bytes();
            let from = random.below(other.len());
            let at = random.below(text.len() + 1);
            text.truncate(at);
            text.extend_from_slice(&other[from..]);
        }
    }
}

/// A playlist-shaped text made of random pieces.
fn pieces(random: &mut Random) -> Vec<u8> {
    let mut text = Vec::new();
    if random.below(8) != 0 {
        text.extend_from_slice(b"#EXTM3U\n");
    }
    for _ in 0..random.below(60) {
        text.extend_from_slice(random.pick(PIECES).as_bytes());
        if random.below(3) == 0 {
            text.push(b'\n');
        }
    }
    text
}

/// Bytes with no shape at all.
fn noise(random: &mut Random) -> Vec<u8> {
    let mut text = Vec::new();
    if random.below(2) == 0 {
        text.extend_from_slice(b"#EXTM3U\n");
    }
    for _ in 0..random.below(400) {
        text.push(match random.below(6) {
            0 => b'\n',
            1 => b'#',
            2 => *random.pick(b"EXT-X:=,\"@0123456789"),
            _ => random.next() as u8,
        });
    }
    text
}

/// Parses one input and walks everything the result offers, so the
/// accessors are held to the same rule as the parser.
fn exercise(input: &[u8], random: &mut Random) -> Result<(), HlsError> {
    let text = String::from_utf8_lossy(input);
    let base = Url::parse(random.pick(BASES)).unwrap();
    let limits = match random.below(4) {
        0 => Limits {
            max_segments: random.below(4),
            max_entries: random.below(4),
        },
        _ => Limits::default(),
    };
    let playlist = parse_with(&text, &base, &limits)?;
    let _ = playlist.protection();
    match &playlist {
        Playlist::Master(master) => {
            let _ = master.protection();
            for variant in &master.variants {
                let joined = master.renditions_for(variant);
                for rendition in joined.audio.iter().chain(&joined.subtitles) {
                    let _ = rendition.channel_count();
                }
            }
            for key in &master.session_keys {
                let _ = key.protection();
            }
        }
        Playlist::Media(media) => {
            let _ = media.total_duration();
            let _ = media.is_live();
            for segment in &media.segments {
                let _ = segment.protection();
                let _ = segment.aes128();
                let _ = segment.byte_range.map(|range| range.end());
            }
        }
    }
    let _ = format!("{playlist:?}");
    Ok(())
}

#[test]
fn nothing_makes_the_parser_panic() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut inputs: Vec<Vec<u8>> = Vec::new();

    // Every seed as it is, and cut off at every length.
    for seed in SEEDS {
        inputs.push(seed.as_bytes().to_vec());
        for length in 0..seed.len().min(600) {
            inputs.push(seed.as_bytes()[..length].to_vec());
        }
    }
    // Seeds with one to eight mutations stacked.
    for _ in 0..12_000 {
        let mut text = random.pick(SEEDS).as_bytes().to_vec();
        for _ in 0..=random.below(8) {
            mutate(&mut text, &mut random);
        }
        inputs.push(text);
    }
    // Playlist-shaped text made of random pieces, and plain noise.
    for _ in 0..4_000 {
        inputs.push(pieces(&mut random));
    }
    for _ in 0..4_000 {
        inputs.push(noise(&mut random));
    }
    assert!(inputs.len() >= 20_000, "{} inputs", inputs.len());

    let (mut read, mut refused) = (0, 0);
    for (number, input) in inputs.iter().enumerate() {
        let outcome = std::panic::catch_unwind(|| {
            // Its own generator, so input N behaves the same on every run.
            exercise(input, &mut Random(0x51ed_270b_0000_0001 + number as u64))
        });
        match outcome {
            Ok(Ok(())) => read += 1,
            Ok(Err(error)) => {
                // Every refusal can be shown to a person.
                assert!(!error.to_string().is_empty());
                refused += 1;
            }
            Err(_) => panic!(
                "input {number} made the parser panic:\n{}",
                String::from_utf8_lossy(input).escape_debug()
            ),
        }
    }

    println!("{} inputs: {read} read, {refused} refused", inputs.len());

    // The inputs must be worth something: plenty still parse, and plenty
    // are refused.
    assert!(read > 2_000, "only {read} inputs were read");
    assert!(refused > 2_000, "only {refused} inputs were refused");
}

#[test]
fn one_very_long_line_of_every_kind_is_survived() {
    let base = Url::parse(BASES[0]).unwrap();
    let long = "A=\"x,\",".repeat(20_000);
    for tag in [
        "#EXT-X-STREAM-INF:",
        "#EXT-X-MEDIA:",
        "#EXT-X-I-FRAME-STREAM-INF:",
        "#EXT-X-SESSION-KEY:",
        "#EXT-X-KEY:",
        "#EXT-X-MAP:",
        "#EXTINF:",
        "#EXT-X-BYTERANGE:",
        "#EXT-X-TARGETDURATION:",
        "#EXT-X-PROGRAM-DATE-TIME:",
        "#EXT-X-UNKNOWN:",
        "",
    ] {
        let text = format!("#EXTM3U\n{tag}{long}\n#EXTINF:1,\n{long}\n");
        let _ = parse_with(&text, &base, &Limits::default());
    }
    // Quotes that never close, and nothing but separators.
    for filler in ["\"", ",", "=", "@", "0x", "#", ":"] {
        let text = format!("#EXTM3U\n#EXT-X-KEY:METHOD={}\n", filler.repeat(50_000));
        let _ = parse_with(&text, &base, &Limits::default());
    }
}
