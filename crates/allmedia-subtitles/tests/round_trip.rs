//! What is written is read back to the same track.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_subtitles::{
    Cue, ErrorKind, Limits, Span, Style, Text, Track, read_srt, read_webvtt, read_webvtt_with,
};
use support::{Random, random_track};

#[test]
fn a_thousand_tracks_in_webvtt() {
    let mut random = Random(0x5eed_0001);
    let mut cues = 0;
    for number in 0..1000 {
        let track = random_track(&mut random, true);
        let written = track.to_webvtt();
        let read = read_webvtt(&written).unwrap();
        assert_eq!(read.track, track, "track {number}:\n{written}");
        assert_eq!(read.left_out, 0, "track {number}:\n{written}");
        cues += track.cues.len();
    }
    assert!(cues > 4000, "{cues}");
}

#[test]
fn a_thousand_tracks_in_srt() {
    let mut random = Random(0x5eed_0002);
    let mut cues = 0;
    for number in 0..1000 {
        let track = random_track(&mut random, false);
        let written = track.to_srt();
        let read = read_srt(&written).unwrap();
        assert_eq!(read.track, track, "track {number}:\n{written}");
        assert_eq!(read.left_out, 0, "track {number}:\n{written}");
        cues += track.cues.len();
    }
    assert!(cues > 4000, "{cues}");
}

/// SRT has no place for a speaker, and nothing else is lost.
#[test]
fn srt_loses_the_speakers_only() {
    let mut random = Random(0x5eed_0003);
    for _ in 0..200 {
        let track = random_track(&mut random, true);
        let mut wanted = track.clone();
        for cue in &mut wanted.cues {
            cue.text = cue
                .text
                .spans()
                .iter()
                .map(|span| Span {
                    speaker: None,
                    ..span.clone()
                })
                .collect();
        }
        assert_eq!(read_srt(&track.to_srt()).unwrap().track, wanted);
    }
}

fn styled(text: &str, bold: bool, italic: bool, speaker: Option<&str>) -> Span {
    Span {
        text: text.to_owned(),
        style: Style {
            bold,
            italic,
            underline: false,
        },
        speaker: speaker.map(Into::into),
    }
}

/// The one thing that is not read back with the limits that everybody gets, as
/// the README says.
#[test]
fn a_cue_that_is_too_long_once_it_is_written() {
    let bare = format!("WEBVTT\n\n00:00.000 --> 00:01.000\n{}\n", "&".repeat(5000));
    let track = read_webvtt(&bare).unwrap().track;
    let written = track.to_webvtt();
    let limit = Limits::CUE_BYTES;
    assert_eq!(
        read_webvtt(&written).unwrap_err().kind,
        ErrorKind::CueTooLong { limit }
    );
    let limits = Limits {
        max_cue_bytes: 5 * limit,
        ..Limits::default()
    };
    assert_eq!(read_webvtt_with(&written, &limits).unwrap().track, track);
}

/// Words that begin like the times of a cue whose arrow is damaged.
#[test]
fn words_that_are_times() {
    for spans in [
        vec![styled("00:00:01,000 00:00:02,000", false, false, None)],
        vec![styled("a\n00:00:01.5 -- 00:00:02\nb", false, true, None)],
        vec![styled("00:00:01,000 --> 00:00:02,000", true, false, None)],
        vec![styled("at 0:00:01,000 -> 0:00:02", false, false, None)],
        vec![
            styled("a\nx0:00:01,000 -", false, false, None),
            styled("> b", false, true, None),
        ],
        vec![
            styled("00:00:01,000 ", false, false, None),
            styled("00:00:02", false, true, None),
        ],
        vec![
            styled("00:00:01", false, false, None),
            styled(",000 00:00:02", false, true, None),
        ],
        // The mark in between cuts a time out of a number that is none.
        vec![
            styled("123456789", false, false, None),
            styled("00:00:01,000 -> x", true, false, None),
        ],
        vec![
            styled("-> 123456789", false, false, None),
            styled("00:00:01,000", true, false, None),
        ],
    ] {
        let cue = |start| Cue {
            start,
            end: start + 500,
            text: spans.iter().cloned().collect(),
        };
        let track = Track {
            cues: vec![cue(0), cue(1000)],
        };
        for read in [
            read_srt(&track.to_srt()).unwrap(),
            read_webvtt(&track.to_webvtt()).unwrap(),
        ] {
            assert_eq!((read.track, read.left_out), (track.clone(), 0));
        }
    }
}

/// Words put together from parts of times, arrows, marks and references, with a
/// style of its own for each part.
#[test]
fn words_made_of_parts_of_times() {
    const PARTS: &[&str] = &[
        "00:00:01,000",
        "00:00:02",
        "0:0:1.5",
        "123456789",
        "1",
        "7",
        "00:",
        ",000",
        ":",
        "-",
        "--",
        "->",
        "-->",
        ">",
        " ",
        "\n",
        "x",
        "<",
        "<b>",
        "</i>",
        "&",
        "&gt;",
        "&#48;",
        "{\\i1}",
        "\u{feff}",
    ];
    let mut random = Random(0x5eed_000c);
    for _ in 0..40_000 {
        let text = (0..1 + random.below(8))
            .map(|_| {
                let part = *random.pick(PARTS);
                styled(part, random.below(3) == 0, random.below(3) == 0, None)
            })
            .collect::<Text>();
        if text.is_empty() {
            continue;
        }
        let cue = |start| Cue {
            start,
            end: start + 500,
            text: text.clone(),
        };
        let track = Track {
            cues: vec![cue(0), cue(1000)],
        };
        let (srt, webvtt) = (track.to_srt(), track.to_webvtt());
        for (read, written) in [
            (read_srt(&srt).unwrap(), &srt),
            (read_webvtt(&webvtt).unwrap(), &webvtt),
        ] {
            assert_eq!((&read.track, read.left_out), (&track, 0), "{written}");
        }
    }
}

#[test]
fn how_it_looks() {
    let first: Text = [
        styled("Who's ", false, false, Some("Ann")),
        styled("there?\n", false, true, Some("Ann")),
        styled("R&B <3", true, true, Some("Bob")),
    ]
    .into_iter()
    .collect();
    let track = Track {
        cues: vec![
            Cue {
                start: 1500,
                end: 2000,
                text: first,
            },
            // Neither can be seen.
            Cue {
                start: 2000,
                end: 2000,
                text: Text::plain("x"),
            },
            Cue {
                start: 2000,
                end: 3000,
                text: Text::default(),
            },
            Cue {
                start: 360_000_000,
                end: 360_000_001,
                text: Text::plain("a <i> b\n1 --> 2"),
            },
        ],
    };
    assert_eq!(
        track.to_webvtt(),
        "WEBVTT\n\n\
         00:00:01.500 --> 00:00:02.000\n\
         <v Ann>Who's <i>there?</i></v>\n<v Bob><b><i>R&amp;B &lt;3</i></b></v>\n\n\
         100:00:00.000 --> 100:00:00.001\n\
         a &lt;i&gt; b\n1 --&gt; 2\n"
    );
    assert_eq!(
        track.to_srt(),
        "1\n00:00:01,500 --> 00:00:02,000\n\
         Who's <i>there?</i>\n<b><i>R&B <3</i></b>\n\n\
         2\n100:00:00,000 --> 100:00:00,001\n\
         a &lt;i> b\n1 --&gt; 2\n"
    );
    assert_eq!(Track::default().to_webvtt(), "WEBVTT\n");
    assert_eq!(Track::default().to_srt(), "");
}
