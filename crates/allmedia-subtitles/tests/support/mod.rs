//! What the tests share.

#![allow(dead_code, clippy::unwrap_used)]

use std::sync::Arc;

use allmedia_subtitles::{Cue, Span, Style, Subtitles, Text, Track};

/// Every cue on a line of its own: `1000-2000 words`. Words with marks or a
/// speaker stand in brackets: `[bi Ann|words]`. A line break is a `/`.
pub(crate) fn show(track: &Track) -> Vec<String> {
    track
        .cues
        .iter()
        .map(|cue| format!("{}-{} {}", cue.start, cue.end, show_text(&cue.text)))
        .collect()
}

fn show_text(text: &Text) -> String {
    let mut out = String::new();
    for span in text.spans() {
        let words = span.text.replace('\n', "/");
        let mut look = String::new();
        for (is_set, mark) in [
            (span.style.bold, 'b'),
            (span.style.italic, 'i'),
            (span.style.underline, 'u'),
        ] {
            if is_set {
                look.push(mark);
            }
        }
        if let Some(speaker) = &span.speaker {
            look.push(' ');
            look.push_str(speaker);
        }
        if look.is_empty() {
            out.push_str(&words);
        } else {
            out.push_str(&format!("[{look}|{words}]"));
        }
    }
    out
}

/// A case of a table: what it is about, the file, the cues it must give and
/// how many are left out.
pub(crate) type Case<'a> = (&'a str, &'a str, &'a [&'a str], usize);

pub(crate) fn check(
    cases: &[Case<'_>],
    read: impl Fn(&str) -> Result<Subtitles, allmedia_subtitles::Error>,
) {
    for (name, text, cues, left_out) in cases {
        let subtitles = read(text).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(show(&subtitles.track), *cues, "{name}");
        assert_eq!(subtitles.left_out, *left_out, "{name}: left out");
        assert_eq!(subtitles.first_left_out.is_some(), *left_out > 0, "{name}");
    }
}

/// A xorshift generator: the same numbers on every run.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number below `bound`, which is not 0.
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    pub(crate) fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Words that a format could take for something else.
const WORDS: &[&str] = &[
    "a",
    "Yes.",
    "é漢字\u{1f600}",
    "12",
    "1",
    "<",
    ">",
    "&",
    "<i>",
    "</b>",
    "<b",
    "i>",
    "&amp;",
    "&lt;",
    "&#65;",
    "&",
    ";",
    "amp;",
    "{\\an8}",
    "{\\",
    "an8}",
    "{",
    "}",
    "-->",
    "--",
    "->",
    "-",
    "00:00:01,000 --> 00:00:02,000",
    "00:00:01,000 -> 00:00:02,000",
    "00:00:01,000",
    "x0:00:01,000 -> 00:00:0",
    "00:01.000",
    "NOTE",
    "STYLE",
    "WEBVTT",
    "\0",
    "\u{a0}",
    "\u{feff}",
    "\u{2028}",
    "\\N",
    "\"",
    "'",
    "<v Ann>",
    "<br>",
    "]]>",
];

const NAMES: &[&str] = &[
    "Ann", "Old  Man", "A > B", "<i>", "R&amp;B", "\0", "\n", "-->",
];

/// A track with everything in it that a track can have. Times are sorted, and
/// overlap often. Two cues with the same words are far apart.
pub(crate) fn random_track(random: &mut Random, speakers: bool) -> Track {
    let mut cues = Vec::new();
    let mut start = 0;
    for number in 0..random.below(12) {
        start += [0, 1, 40, 999, 3_700_000][random.below(5)] + random.next() % 1500;
        let mut spans: Vec<Span> = Vec::new();
        for _ in 0..=random.below(6) {
            let mut text = String::new();
            for _ in 0..=random.below(4) {
                text.push_str(random.pick(WORDS));
                text.push_str(random.pick(&["", " ", " ", "\n", "  "]));
            }
            spans.push(Span {
                text,
                style: Style {
                    bold: random.below(4) == 0,
                    italic: random.below(3) == 0,
                    underline: random.below(5) == 0,
                },
                speaker: (speakers && random.below(3) == 0).then(|| Arc::from(*random.pick(NAMES))),
            });
        }
        // No two alike.
        spans.push(Span {
            text: format!("\n#{number}"),
            ..Span::default()
        });
        cues.push(Cue {
            start,
            end: start + 1 + random.next() % 9000,
            text: spans.into_iter().collect(),
        });
    }
    Track { cues }
}

/// The boxes of a fragmented MP4 file.
pub(crate) mod mp4 {
    pub(crate) fn boxed(kind: &[u8; 4], content: &[&[u8]]) -> Vec<u8> {
        let content = content.concat();
        let mut out = (content.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(content);
        out
    }

    pub(crate) fn numbers(numbers: &[u32]) -> Vec<u8> {
        numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    /// The initialization section of a track with this kind of samples.
    pub(crate) fn init(kind: &[u8; 4], timescale: u32) -> Vec<u8> {
        let entry = boxed(kind, &[&numbers(&[0, 1])]);
        let table = boxed(b"stbl", &[&boxed(b"stsd", &[&numbers(&[0, 1]), &entry])]);
        let media = boxed(
            b"mdia",
            &[
                &boxed(b"mdhd", &[&numbers(&[0, 0, 0, timescale, 0, 0])]),
                &boxed(b"hdlr", &[&numbers(&[0, 0])]),
                &boxed(b"minf", &[&table]),
            ],
        );
        let header = boxed(b"tkhd", &[&numbers(&[7, 0, 0, 3, 0, 0])]);
        let defaults = boxed(b"trex", &[&numbers(&[0, 3, 1, 0, 0, 0])]);
        [
            boxed(b"ftyp", &[b"iso6"]),
            boxed(
                b"moov",
                &[
                    &boxed(b"mvhd", &[&[0; 100]]),
                    &boxed(b"trak", &[&header, &media]),
                    &boxed(b"mvex", &[&defaults]),
                ],
            ),
        ]
        .concat()
    }

    /// A piece with these samples: how long each is, in units of time, and
    /// what is in it.
    pub(crate) fn piece(start: u64, samples: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let fragment = |offset: u32| {
            let mut run = numbers(&[0x301, samples.len() as u32, offset]);
            for (duration, data) in samples {
                run.extend(numbers(&[*duration, data.len() as u32]));
            }
            let time = numbers(&[1 << 24, (start >> 32) as u32, start as u32]);
            boxed(
                b"moof",
                &[
                    &boxed(b"mfhd", &[&numbers(&[0, 1])]),
                    &boxed(
                        b"traf",
                        &[
                            &boxed(b"tfhd", &[&numbers(&[0x20000, 3])]),
                            &boxed(b"tfdt", &[&time]),
                            &boxed(b"trun", &[&run]),
                        ],
                    ),
                ],
            )
        };
        let data: Vec<&[u8]> = samples.iter().map(|(_, data)| data.as_slice()).collect();
        let offset = fragment(0).len() as u32 + 8;
        [
            boxed(b"styp", &[b"msdh"]),
            fragment(offset),
            boxed(b"mdat", &data),
        ]
        .concat()
    }

    /// A sample of `wvtt` with these cues on the screen.
    pub(crate) fn wvtt(cues: &[String]) -> Vec<u8> {
        if cues.is_empty() {
            return boxed(b"vtte", &[]);
        }
        cues.iter()
            .flat_map(|cue| {
                boxed(
                    b"vttc",
                    &[
                        &boxed(b"vsid", &[&[0, 0, 0, 9]]),
                        &boxed(b"sttg", &[b"line:0"]),
                        &boxed(b"payl", &[cue.as_bytes()]),
                    ],
                )
            })
            .collect()
    }
}
