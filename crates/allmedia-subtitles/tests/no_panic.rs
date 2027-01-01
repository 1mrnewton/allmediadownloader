//! Forty thousand broken files. The readers may refuse them or leave cues
//! out; they may not panic. And whatever they do read is a track like any
//! other: written and read back, it is the same.
//!
//! The files come from a small generator with a fixed seed, so a failure can
//! be repeated: the file is in the message.

#![allow(clippy::unwrap_used)]

mod support;

use std::panic::catch_unwind;

use allmedia_subtitles::{Clock, Joiner, Mp4Track, Subtitles, read_srt, read_ttml, read_webvtt};
use support::{Random, mp4};

const WEBVTT: &str = "\u{feff}WEBVTT - title\nX-TIMESTAMP-MAP=MPEGTS:8589934000,LOCAL:00:00:00.000\n\n\
    STYLE\n::cue { color: red }\n\nNOTE x\n\n1\n00:01.000 --> 01:00:02.000 line:0\n\
    <v.loud Ann &amp; Bob>a <i>b</i></v>\n<ruby>c<rt>d</rt></ruby> &#x41;\n\n\
    00:02.000 --> 00:03.000\r\n<c.x><b>é</b></c>\r\n\r\n00:03.000 --> 00:04.000\n- a\n- b\n";

const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\n{\\an8}<i>a</i> &amp; <font color=\"red\">b</font>\n\n\
    2\r\n00:00:02.5 --> 00:00:03\r\n<b>é</b>\r\n\r\nc\n\n\n00:00:04,000 --> 00:00:05,000 X1:1\n3\n\n\
    4\n00:00:05,000 --> 00:00:06,000\n{\\i1}d{\\i0} < e\n";

const TTML: &str = "<?xml version='1.0'?><!DOCTYPE tt [<!ENTITY a 'b'>]>\n\
    <tt xmlns='http://www.w3.org/ns/ttml' ttp:frameRate='24' ttp:frameRateMultiplier='1000 1001' \
    ttp:tickRate='10000'>\n<head><styling><style xml:id='s' tts:fontStyle='italic'/></styling></head>\n\
    <body begin='1s'><div timeContainer='seq'><p dur='00:00:01:12' style='s'>a<br/>b &amp; c</p>\n\
    <p begin='20t' end='2s'><![CDATA[d]]><span tts:fontWeight='bold'>é</span></p></div>\n\
    <div><p><span begin='1s' end='36f'>e</span></p></div></body></tt>";

/// What is dropped into a text.
const PIECES: &[&str] = &[
    "<",
    ">",
    "</",
    "/>",
    "&",
    ";",
    "{",
    "}",
    "\\",
    "\"",
    "'",
    "=",
    "\n",
    "\r",
    "\n\n",
    " ",
    "\0",
    "-->",
    "-",
    ":",
    ".",
    ",",
    "0",
    "9",
    "99999999999999999999",
    "18446744073709551615",
    "<b>",
    "</b>",
    "<p>",
    "</p>",
    "<span>",
    "<br/>",
    "<!--",
    "-->\n",
    "]]>",
    "<![CDATA[",
    "<?",
    "?>",
    "<!",
    "<v ",
    "<rt>",
    "&#0;",
    "&#x10ffff;",
    "&#1114112;",
    "WEBVTT",
    "NOTE",
    "00:00:01,000 --> 00:00:02,000",
    "é",
    "\u{feff}",
    "\u{2028}",
    "\u{1f600}",
    "begin='1s'",
    "end='999999999h'",
    "dur='9999999999999t'",
];

/// Breaks a file in one to six places.
fn broken(random: &mut Random, file: &[u8]) -> Vec<u8> {
    let mut file = file.to_vec();
    for _ in 0..=random.below(6) {
        let at = random.below(file.len() + 1);
        let to = (at + random.below(12)).min(file.len());
        match random.below(6) {
            0 => file.truncate(at),
            1 => drop(file.drain(at..to)),
            2 => {
                let copy = file[at..to].to_vec();
                file.splice(at..at, copy);
            }
            3 | 4 => {
                let piece = random.pick(PIECES).bytes();
                file.splice(at..at, piece);
            }
            _ => {
                for byte in &mut file[at..to] {
                    *byte = random.next() as u8;
                }
            }
        }
    }
    file
}

/// Writes over a few bytes, which leaves all others in their place. In MP4 one
/// byte more or less spoils every size around it, and little is read.
fn overwritten(random: &mut Random, file: &[u8]) -> Vec<u8> {
    let mut file = file.to_vec();
    for _ in 0..=random.below(4) {
        let at = random.below(file.len());
        file[at] = *random.pick(&[0, 1, 8, 0x7f, 0xff, random.0 as u8]);
    }
    if random.below(10) == 0 {
        file.truncate(random.below(file.len()));
    }
    file
}

/// Checks that a track is in its one form.
fn check(subtitles: &Subtitles, speakers: bool) {
    let track = &subtitles.track;
    assert!(track.cues.is_sorted_by_key(|cue| cue.start));
    assert!(
        track
            .cues
            .iter()
            .all(|cue| cue.start < cue.end && !cue.text.is_empty())
    );
    assert_eq!(&read_webvtt(&track.to_webvtt()).unwrap().track, track);
    if !speakers {
        assert_eq!(&read_srt(&track.to_srt()).unwrap().track, track);
    }
}

/// Runs `read` on many broken forms of a file.
fn try_all(
    seed: u64,
    count: usize,
    file: &[u8],
    damage: fn(&mut Random, &[u8]) -> Vec<u8>,
    read: fn(&[u8]) -> bool,
) {
    let mut random = Random(seed);
    let mut has_read = 0;
    for _ in 0..count {
        let file = damage(&mut random, file);
        match catch_unwind(|| read(&file)) {
            Ok(is_read) => has_read += usize::from(is_read),
            Err(_) => panic!("{:?}", String::from_utf8_lossy(&file)),
        }
    }
    // Enough still have something to read, or this would test nothing.
    assert!(has_read > count / 4, "{has_read} of {count}");
}

#[test]
fn broken_text() {
    try_all(0x5eed_0006, 10_000, WEBVTT.as_bytes(), broken, |file| {
        let text = String::from_utf8_lossy(file);
        let mut joiner = Joiner::new(Clock::Hls {
            first_picture: None,
        });
        if joiner.push_webvtt(&text, 6000).is_ok() {
            check(&joiner.finish(), true);
        }
        read_webvtt(&text).is_ok_and(|read| {
            check(&read, true);
            !read.track.cues.is_empty()
        })
    });
    try_all(0x5eed_0007, 10_000, SRT.as_bytes(), broken, |file| {
        read_srt(&String::from_utf8_lossy(file)).is_ok_and(|read| {
            check(&read, false);
            !read.track.cues.is_empty()
        })
    });
    try_all(0x5eed_0008, 10_000, TTML.as_bytes(), broken, |file| {
        read_ttml(&String::from_utf8_lossy(file)).is_ok_and(|read| {
            check(&read, false);
            !read.track.cues.is_empty()
        })
    });
}

#[test]
fn broken_mp4() {
    fn read(is_webvtt: bool, piece: &[u8]) -> bool {
        // The initialization section goes on to the first box of the piece.
        let border = piece.windows(4).position(|kind| kind == b"styp");
        let border = border.unwrap_or(4).saturating_sub(4);
        let (init, piece) = piece.split_at(border);
        let Ok(track) = Mp4Track::read(init) else {
            return false;
        };
        let mut joiner = Joiner::new(Clock::StreamOrPiece { first_picture: 10 });
        for start in [0, 3000] {
            let _ = joiner.push_mp4(&track, piece, start);
        }
        let read = joiner.finish();
        check(&read, is_webvtt);
        !read.track.cues.is_empty()
    }
    let samples = [
        (1000, mp4::wvtt(&["<v Ann>a".to_owned(), "b".to_owned()])),
        (1000, mp4::wvtt(&[])),
        (1000, mp4::wvtt(&["é".to_owned()])),
    ];
    let file = [mp4::init(b"wvtt", 1000), mp4::piece(0, &samples)].concat();
    try_all(0x5eed_0009, 5000, &file, overwritten, |file| {
        read(true, file)
    });

    let samples = [(3000, TTML.as_bytes().to_vec())];
    let file = [mp4::init(b"stpp", 1000), mp4::piece(0, &samples)].concat();
    try_all(0x5eed_000a, 5000, &file, overwritten, |file| {
        read(false, file)
    });
}

/// Nothing but noise, for every reader and in every place that takes bytes.
#[test]
fn random_bytes() {
    let mut random = Random(0x5eed_000b);
    let track = Mp4Track::read(&mp4::init(b"wvtt", 1000)).unwrap();
    for _ in 0..2000 {
        let length = random.below(300);
        let bytes: Vec<u8> = (0..length).map(|_| random.next() as u8).collect();
        let text = String::from_utf8_lossy(&bytes);
        for text in [
            text.to_string(),
            format!("WEBVTT\n\n00:01.000 --> 00:02.000\n{text}"),
            format!("1\n00:00:01,000 --> 00:00:02,000\n{text}"),
            format!("<tt><p end='1s'>{text}"),
        ] {
            let _ = read_webvtt(&text).map(|read| check(&read, true));
            let _ = read_srt(&text).map(|read| check(&read, false));
            let _ = read_ttml(&text).map(|read| check(&read, false));
        }
        assert!(Mp4Track::read(&bytes).is_err());
        let mut joiner = Joiner::new(Clock::Piece);
        let _ = joiner.push_mp4(&track, &bytes, 0);
        let sample = [(5, mp4::boxed(b"vttc", &[&bytes]))];
        joiner.push_mp4(&track, &mp4::piece(0, &sample), 0).unwrap();
        check(&joiner.finish(), true);
    }
}
