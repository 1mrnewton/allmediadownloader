//! Files made to hurt: a megabyte of whatever is most work for its length.
//!
//! Work is counted and not timed. Every reader tells the sink how many bytes
//! it looked at, as often as it did, so a loop inside a loop shows as a count
//! that grows faster than the file.

use crate::error::{Error, ErrorKind};
use crate::sink::{Limits, Sink};
use crate::ttml::Within;
use crate::{Clock, Joiner, Mp4Track, srt, ttml, webvtt};

const MEGABYTE: usize = 1024 * 1024;

/// Nothing is too much, so that all of a file is read.
const NO_LIMITS: Limits = Limits {
    max_cues: usize::MAX,
    max_cue_bytes: usize::MAX,
    max_depth: usize::MAX,
    max_memory: usize::MAX,
};

/// This many bytes of a pattern, cut off wherever it ends.
fn repeated(pattern: &str, length: usize) -> String {
    let mut text = pattern.repeat(length / pattern.len() + 1);
    while !text.is_char_boundary(length) {
        text.push('.');
        text.remove(0);
    }
    text.truncate(length);
    text
}

/// The same bytes on every run, with the signs that mean something in between.
fn random(length: usize) -> String {
    let mut state = 0x5eed_0005_u64;
    let bytes: Vec<u8> = (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let signs = b"<>&;{}\\/-->:.,\"'=0123456789 \n\r\t";
            match state % 3 {
                0 => (state >> 8) as u8,
                _ => signs[(state >> 8) as usize % signs.len()],
            }
        })
        .collect();
    repeated(&String::from_utf8_lossy(&bytes), length)
}

type Read = fn(&str, &mut Sink) -> Result<(), Error>;

/// The readers, and for each what it needs in front of a file to go on at all,
/// or to be in the middle of something.
const READERS: [(&str, Read, &[&str]); 3] = [
    (
        "WebVTT",
        |text, sink| webvtt::read(text, sink).map(|_| ()),
        &["WEBVTT\n\n", "WEBVTT\n\n00:00.000 --> 00:01.000\n"],
    ),
    (
        "SRT",
        srt::read,
        &["", "1\n00:00:00,000 --> 00:00:01,000\n"],
    ),
    (
        "TTML",
        |text, sink| ttml::read(text, Within::File, sink),
        &[
            "",
            "<tt><head>",
            "<tt><body>",
            "<tt><body><p begin='0s' end='1s'>",
            "<tt><body><p begin='0s' end='1s",
        ],
    ),
];

const PATTERNS: [&str; 43] = [
    "<",
    "&",
    "{",
    "{\\",
    "\n",
    "\r",
    " ",
    "a",
    "é",
    "\0",
    "9",
    "-->",
    "-->\n",
    "\n-->\n\n",
    "1\n",
    "1\n\n",
    "x\n\n",
    "<b>",
    "<i",
    "</",
    "<b>a</b>",
    "<v Ann>a<b>b</b>",
    "<ruby><rt>",
    "<span>",
    "<span>a",
    "<p>",
    "<p begin='1s' end='2s'>a",
    "<p \"",
    "<p 'a' b='",
    "<!--",
    "<![CDATA[",
    "<!DOCTYPE [",
    "<?x",
    "<!x",
    "<!--<![CDATA[<?x<!x",
    "<!-- x --><![CDATA[x]]><?x?>",
    "<!--</p",
    "<![CDATA[<p>",
    "<!DOCTYPE [ ] ]",
    "</tt><tt>",
    "<div begin='1s' end='2s'>",
    "<style id='a' style='a a a a'/>",
    "00:00:01,000 --> 00:00:02.000\na\n\n",
];

fn steps(read: Read, text: &str) -> usize {
    let mut sink = Sink::new(&NO_LIMITS);
    // Some are refused. That is less work, and not more.
    let _ = read(text, &mut sink);
    sink.steps
}

/// Twice the file is twice the work, and no byte is looked at many times.
#[test]
fn work_grows_with_the_length() {
    // Enough to see it. A loop in a loop makes it four times as much.
    const LENGTH: usize = 32 * 1024;
    let files = PATTERNS
        .iter()
        .map(|pattern| (*pattern, repeated(pattern, 2 * LENGTH)))
        .chain([("random", random(2 * LENGTH))]);
    for (pattern, long) in files {
        for (name, read, beginnings) in READERS {
            for beginning in beginnings {
                let twice = format!("{beginning}{long}");
                let half = &twice[..beginning.len() + repeated(pattern, LENGTH).len()];
                let (one, two) = (steps(read, half), steps(read, &twice));
                let what = format!("{name}, {beginning:?} and then {pattern:?}: {one}, {two}");
                assert!(two <= one * 21 / 10 + 100, "{what}");
                assert!(two <= 8 * twice.len() + 100, "{what}");
            }
        }
    }
}

/// Marks that are opened and never closed, as many as fit into five megabytes.
/// None of them may look for its end through all the others.
#[test]
fn five_megabytes_of_openings() {
    let (_, read, _) = READERS[2];
    for opening in [
        "<!--",
        "<![CDATA[",
        "<?x",
        "<!x",
        "<!--<![CDATA[<?x<!x",
        "<!-- x\n",
    ] {
        for (beginning, end) in [
            ("<tt><body>", ""),
            ("<tt><body><p begin='0s' end='1s'>", ""),
            // This closes the last one only.
            ("<tt><body>", "-->]]>?>"),
        ] {
            let steps = |length: usize| {
                let text = format!("{beginning}{}{end}", repeated(opening, length));
                (steps(read, &text), text.len())
            };
            // The short ones first: if each did look through all the others,
            // the long one would take hours to say so.
            for length in [64 * 1024, 5 * MEGABYTE] {
                let ((one, _), (two, bytes)) = (steps(length / 2), steps(length));
                let what = format!("{beginning:?} and then {opening:?}: {one}, {two} of {bytes}");
                assert!(two >= length, "{what}");
                assert!(two <= one * 21 / 10 + 100, "{what}");
                assert!(two <= 4 * bytes, "{what}");
            }
        }
    }
}

/// With the limits that everybody gets, a megabyte of anything is read or
/// refused for one of the limits, and what is kept stays within them.
#[test]
fn a_megabyte_of_anything() {
    let limits = Limits::default();
    let files = PATTERNS
        .iter()
        .map(|pattern| (*pattern, repeated(pattern, MEGABYTE)))
        .chain([("random", random(MEGABYTE))]);
    for (pattern, long) in files {
        for (name, read, beginnings) in READERS {
            for beginning in beginnings {
                let text = format!("{beginning}{long}");
                let mut sink = Sink::new(&limits);
                let what = format!("{name}, {beginning:?} and then {pattern:?}");
                if let Err(error) = read(&text, &mut sink) {
                    let is_expected = matches!(
                        error.kind,
                        ErrorKind::NotWebVtt
                            | ErrorKind::NotSrt
                            | ErrorKind::NotTtml
                            | ErrorKind::TooManyCues { limit: 200_000 }
                            | ErrorKind::CueTooLong { limit: 16_384 }
                            | ErrorKind::TooDeep { limit: 64 }
                            | ErrorKind::TooLarge { limit: 134_217_728 }
                    );
                    assert!(is_expected, "{what}: {error}");
                    continue;
                }
                assert!(sink.found.len() <= limits.max_cues, "{what}");
                assert!(sink.tally.memory <= limits.max_memory, "{what}");
                let kept: usize = sink.found.iter().map(|cue| cue.text.memory()).sum();
                assert!(kept <= sink.tally.memory, "{what}");
            }
        }
    }
}

/// Each limit is named, and so is the line.
#[test]
fn an_error_names_the_limit() {
    let [vtt, srt, ttml] = READERS.map(|(_, read, _)| read);
    let head = "WEBVTT\n\n00:00.000 --> 00:01.000\n";
    let paragraph = "<tt><body>\n<p begin='0s' end='1s'>";
    let long = "a cue is longer than 16384 bytes";
    let deep = "tags are nested more than 64 deep";
    let short_cue = "00:00.000 --> 00:01.000\n<b>a<i>b</i></b>c<i>d</i>e\n\n";
    let marks = "<b>a</b>b".repeat(1800);
    let cases: [(Read, String, String); 13] = [
        (
            vtt,
            head.to_owned() + &"<".repeat(MEGABYTE),
            format!("line 3: {long}"),
        ),
        (
            vtt,
            head.to_owned() + &"<b>".repeat(65),
            format!("line 3: {deep}"),
        ),
        (
            vtt,
            head.to_owned() + &random_words(),
            format!("line 3: {long}"),
        ),
        (
            srt,
            format!("1\n00:00:00,000 --> 00:00:01,000\n{}", "<".repeat(MEGABYTE)),
            format!("line 2: {long}"),
        ),
        (
            srt,
            format!("1\n00:00:00,000 --> 00:00:01,000\n{}", "<i>".repeat(65)),
            format!("line 2: {deep}"),
        ),
        (
            ttml,
            paragraph.to_owned() + &"<".repeat(MEGABYTE),
            format!("line 2: {long}"),
        ),
        (
            ttml,
            paragraph.to_owned() + &"<span>".repeat(MEGABYTE / 6),
            format!("line 2: {deep}"),
        ),
        (
            ttml,
            paragraph.to_owned() + &random_words(),
            format!("line 2: {long}"),
        ),
        (
            vtt,
            format!(
                "WEBVTT\n\n{}",
                "00:00.000 --> 00:01.000\na\n\n".repeat(200_001)
            ),
            "line 600003: more than 200000 cues".to_owned(),
        ),
        (
            srt,
            "00:00:00,000 --> 00:00:01,000\na\n".repeat(200_001),
            "line 400001: more than 200000 cues".to_owned(),
        ),
        (
            ttml,
            format!("<tt>{}", "<p end='1s'>a</p>\n".repeat(200_001)),
            "line 200001: more than 200000 cues".to_owned(),
        ),
        (
            vtt,
            format!(
                "WEBVTT\n\n{}",
                format!("00:00.000 --> 00:01.000\n{marks}\n\n").repeat(600)
            ),
            String::new(),
        ),
        (
            vtt,
            format!("WEBVTT\n\n{}", short_cue.repeat(199_000)),
            String::new(),
        ),
    ];
    for (read, text, wanted) in cases {
        let mut sink = Sink::new(&Limits::default());
        let error = read(&text, &mut sink).unwrap_err();
        if wanted.is_empty() {
            assert_eq!(
                error.kind,
                ErrorKind::TooLarge {
                    limit: Limits::MEMORY
                }
            );
            assert!(
                error
                    .to_string()
                    .ends_with("the cues take more than 134217728 bytes")
            );
        } else {
            assert_eq!(error.to_string(), wanted);
        }
    }
}

fn random_words() -> String {
    random(MEGABYTE).replace(['<', '\n', '\r', '-'], "a")
}

/// The same words all the time are the most work to join: each cue could be
/// any of those before it.
#[test]
fn joining_grows_with_the_number_of_cues() {
    let joined = |pieces: usize, start: fn(usize) -> usize| {
        let mut joiner = Joiner::with_limits(Clock::Stream { first_picture: 0 }, &NO_LIMITS);
        for piece in 0..pieces {
            let mut text = "WEBVTT\n\n".to_owned();
            for cue in 0..20 {
                let start = start(piece * 20 + cue);
                let (seconds, millis) = (start / 1000 % 60, start % 1000);
                let minutes = start / 60_000;
                text +=
                    &format!("{minutes:04}:00:{seconds:02}.{millis:03} --> 9999:00:00.000\na\n\n");
            }
            joiner.push_webvtt(&text, 0).unwrap();
        }
        let before = joiner.sink.steps;
        let (cues, steps) = joiner.join_counted();
        assert!(cues > 0);
        steps - before
    };
    let orders: [fn(usize) -> usize; 3] = [
        |number| number * 7,
        |number| 10_000_000 - number * 7,
        |number| number * 7_919 % 1_000_003,
    ];
    for order in orders {
        let (one, two) = (joined(200, order), joined(400, order));
        assert!(two <= one * 21 / 10 + 100, "{one}, {two}");
        // Putting them in order takes a little more for each when there are
        // more, but never as many steps as there are cues.
        assert!(two <= 400 * 20 * 200, "{two}");
    }
}

/// The boxes of a piece can promise far more samples than there are, and let
/// all of them be the same bytes.
#[test]
fn samples_that_are_not_there() {
    let track = |default_size: u32| Mp4Track::made_up(1000, default_size);
    let boxed = |kind: &[u8; 4], content: &[u8]| {
        let mut out = (content.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(content);
        out
    };
    let numbers = |numbers: &[u32]| -> Vec<u8> {
        numbers
            .iter()
            .flat_map(|number| number.to_be_bytes())
            .collect()
    };
    let piece = |runs: &[Vec<u8>]| {
        let mut fragment = boxed(b"tfhd", &numbers(&[0, 1]));
        fragment.extend(runs.concat());
        let mut out = boxed(b"moof", &boxed(b"traf", &fragment));
        out.extend(boxed(b"mdat", &boxed(b"vtte", &[]).repeat(10)));
        out
    };
    let endless = piece(&[boxed(b"trun", &numbers(&[0, u32::MAX]))]);
    // Every run begins at the same place again.
    let same = piece(&vec![boxed(b"trun", &numbers(&[1, 10, 0])); 1000]);
    let short = piece(&[boxed(b"trun", &numbers(&[0x300, 1000, 8, 8]))]);
    let too_much = "byte 40: not readable as MP4: its samples are larger than itself";
    for (default_size, piece, wanted) in [
        (0, &endless, Some(too_much)),
        (8, &endless, Some(too_much)),
        (u32::MAX, &endless, Some(too_much)),
        (8, &same, None),
        (
            8,
            &short,
            Some("byte 40: not readable as MP4: a trun box is cut off"),
        ),
    ] {
        let mut joiner = Joiner::new(Clock::Piece);
        let error = joiner.push_mp4(&track(default_size), piece, 0).err();
        let error = error.map(|error| error.to_string());
        if let Some(wanted) = wanted {
            assert_eq!(error.as_deref(), Some(&*format!("piece 0, {wanted}")));
        }
        assert!(
            joiner.sink.steps <= 100 * piece.len(),
            "{}",
            joiner.sink.steps
        );
    }
}
