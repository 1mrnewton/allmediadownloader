//! Joining the pieces of a track, for each clock that they can have.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_subtitles::{
    At, Clock, Cue, ErrorKind, Joiner, Limits, Mp4Track, Subtitles, Text, Track, read_webvtt,
};
use support::{Random, mp4, random_track, show};

/// Ticks until the clock of MPEG-2 starts again.
const WRAP: u64 = 1 << 33;

fn time(millis: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1000 % 60,
        millis % 1000
    )
}

/// The words of every cue as WebVTT has them, marks included.
fn payloads(track: &Track) -> Vec<String> {
    track
        .cues
        .iter()
        .map(|cue| {
            let one = Track {
                cues: vec![cue.clone()],
            };
            let file = one.to_webvtt();
            let (_, words) = file.split_once(" --> ").unwrap();
            words.split_once('\n').unwrap().1.trim_end().to_owned()
        })
        .collect()
}

/// A track of 100 seconds, where many cues are on the screen at a border.
fn unsplit() -> Track {
    let mut cues = Vec::new();
    for number in 0..48_u64 {
        let start = number * 2050 + 300;
        cues.push(Cue {
            start,
            end: start + 1900,
            text: Text::plain(&format!("line {number}\nsecond")),
        });
        // One that is there for three pieces.
        if number == 11 {
            cues.push(Cue {
                start,
                end: start + 25_000,
                text: Text::plain("a sign"),
            });
        }
        // The same words again and again, and never at once.
        cues.push(Cue {
            start: start + 1000,
            end: start + 1500,
            text: Text::plain("- No!"),
        });
    }
    let track = Track { cues };
    // As a file of its own gives it.
    let read = read_webvtt(&track.to_webvtt()).unwrap();
    assert_eq!(read.track.cues.len(), 97);
    read.track
}

/// The cues that are on the screen from `from` to `to`.
fn shown(track: &Track, from: u64, to: u64) -> impl Iterator<Item = (usize, &Cue)> {
    track
        .cues
        .iter()
        .enumerate()
        .filter(move |(_, cue)| cue.start < to && cue.end > from)
}

/// How a packager writes a cue that is on the screen at a border.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cut {
    /// Whole, in every piece.
    Repeated,
    /// Only the part that is in the piece.
    Parted,
}

/// A WebVTT piece. `local` gives a time in it for one in the track.
fn webvtt_piece(
    track: &Track,
    (from, to): (u64, u64),
    cut: Cut,
    map: &str,
    local: impl Fn(u64) -> u64,
) -> String {
    let words = payloads(track);
    let mut out = format!("WEBVTT\n{map}\n");
    for (number, cue) in shown(track, from, to) {
        let (start, end) = match cut {
            Cut::Repeated => (cue.start, cue.end),
            Cut::Parted => (cue.start.max(from), cue.end.min(to)),
        };
        out += &format!(
            "{number}\n{} --> {}\n{}\n\n",
            time(local(start)),
            time(local(end)),
            words[number]
        );
    }
    out
}

/// The samples of `wvtt` from `from` to `to`: a new one whenever the cues on
/// the screen change.
fn wvtt_samples(track: &Track, from: u64, to: u64, timescale: u64) -> Vec<(u32, Vec<u8>)> {
    let words = payloads(track);
    let mut borders = vec![from, to];
    for (_, cue) in shown(track, from, to) {
        borders.extend(
            [cue.start, cue.end]
                .iter()
                .filter(|t| (from..to).contains(t)),
        );
    }
    borders.sort_unstable();
    borders.dedup();
    let ticks = |millis: u64| (millis * timescale + 500) / 1000;
    borders
        .windows(2)
        .map(|border| {
            let cues: Vec<_> = shown(track, border[0], border[1])
                .map(|(number, _)| words[number].clone())
                .collect();
            let duration = ticks(border[1]) - ticks(border[0]);
            (duration as u32, mp4::wvtt(&cues))
        })
        .collect()
}

/// A TTML document with the cues of a piece.
fn ttml(track: &Track, (from, to): (u64, u64), cut: Cut, local: impl Fn(u64) -> u64) -> String {
    let mut out =
        "<?xml version='1.0'?><tt xmlns='http://www.w3.org/ns/ttml'><body><div>".to_owned();
    for (_, cue) in shown(track, from, to) {
        let (start, end) = match cut {
            Cut::Repeated => (cue.start, cue.end),
            Cut::Parted => (cue.start.max(from), cue.end.min(to)),
        };
        let words = cue.text.words().replace('\n', "<br/>");
        out += &format!(
            "<p begin='{}' end='{}'>{words}</p>",
            time(local(start)),
            time(local(end))
        );
    }
    out + "</div></body></tt>"
}

const TEN: std::ops::Range<u64> = 0..10;
const LENGTH: u64 = 10_000;

fn whole(subtitles: &Subtitles) -> &Track {
    assert_eq!((subtitles.left_out, subtitles.before_start), (0, 0));
    &subtitles.track
}

/// Every piece counts from its own beginning, and its map says when that is.
/// The clock starts again in the middle of the track.
#[test]
fn ten_webvtt_pieces_with_a_map_that_wraps_around() {
    let track = unsplit();
    let first_picture = WRAP - 47 * 90_000;
    for cut in [Cut::Repeated, Cut::Parted] {
        for known in [Some(first_picture), None] {
            let mut joiner = Joiner::new(Clock::Hls {
                first_picture: known,
            });
            let mut wrapped = false;
            for number in TEN {
                let start = number * LENGTH;
                // Cues that began in the piece before need times in front of
                // the piece, so the time that is mapped is not 0.
                let local = |time: u64| time + 100_000 - start;
                let mpegts = (first_picture + start * 90) % WRAP;
                wrapped |= mpegts < first_picture;
                let map = format!("X-TIMESTAMP-MAP=MPEGTS:{mpegts},LOCAL:{}\n", time(100_000));
                let piece = webvtt_piece(&track, (start, start + LENGTH), cut, &map, local);
                joiner.push_webvtt(&piece, start).unwrap();
            }
            assert!(wrapped);
            assert_eq!(whole(&joiner.finish()), &track, "{cut:?} {known:?}");
        }
    }
}

/// One map for all pieces, and times that go on: the other way HLS has it.
/// After the clock has started again, the map still names the first round.
#[test]
fn a_map_that_never_changes() {
    let track = unsplit();
    for first in [900_000, WRAP - 1] {
        for late in [0, 30 * 3_600_000] {
            let later = Track {
                cues: track
                    .cues
                    .iter()
                    .map(|cue| Cue {
                        start: cue.start + late,
                        end: cue.end + late,
                        ..cue.clone()
                    })
                    .collect(),
            };
            let mut joiner = Joiner::new(Clock::Hls {
                first_picture: Some(first),
            });
            let map = format!("X-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:{first}\n");
            for number in TEN {
                let start = late + number * LENGTH;
                let range = (start, start + LENGTH);
                let piece = webvtt_piece(&later, range, Cut::Repeated, &map, |time| time);
                joiner.push_webvtt(&piece, start).unwrap();
            }
            assert_eq!(whole(&joiner.finish()), &later);
        }
    }
}

/// RFC 8216, 3.5: without a map, 0 is the 0 of the clock.
#[test]
fn hls_pieces_without_a_map() {
    let track = unsplit();
    for (first_picture, shift) in [(Some(900_000), 10_000), (None, 0)] {
        let mut joiner = Joiner::new(Clock::Hls { first_picture });
        for number in TEN {
            let range = (number * LENGTH, (number + 1) * LENGTH);
            let piece = webvtt_piece(&track, range, Cut::Repeated, "", |time| time + shift);
            joiner.push_webvtt(&piece, range.0).unwrap();
        }
        assert_eq!(whole(&joiner.finish()), &track);
    }
}

/// All the clocks that a DASH track can have, with the caller who knows which
/// it is and the one who does not.
fn dash_clocks(first_picture: u64) -> [(Clock, bool); 4] {
    let first_picture = i64::try_from(first_picture).unwrap();
    [
        (Clock::Stream { first_picture }, false),
        (Clock::Piece, true),
        (Clock::StreamOrPiece { first_picture }, false),
        (Clock::StreamOrPiece { first_picture }, true),
    ]
}

#[test]
fn ten_dash_pieces_of_wvtt() {
    let track = unsplit();
    for timescale in [1000, 90_000, 10_000_000] {
        let init = Mp4Track::read(&mp4::init(b"wvtt", timescale as u32)).unwrap();
        for (clock, in_piece) in dash_clocks(7_200_000) {
            let mut joiner = Joiner::new(clock);
            for number in TEN {
                let (from, to) = (number * LENGTH, (number + 1) * LENGTH);
                let begins = if in_piece { 0 } else { 7_200_000 + from };
                let samples = wvtt_samples(&track, from, to, timescale);
                let piece = mp4::piece(begins * timescale / 1000, &samples);
                joiner.push_mp4(&init, &piece, from).unwrap();
            }
            assert_eq!(whole(&joiner.finish()), &track, "{timescale} {clock:?}");
        }
    }
}

#[test]
fn ten_dash_pieces_of_stpp() {
    let track = unsplit();
    let init = Mp4Track::read(&mp4::init(b"stpp", 1000)).unwrap();
    for (clock, in_piece) in dash_clocks(7_200_000) {
        // A time in front of the piece cannot be written when it is 0 there.
        let cuts: &[Cut] = if in_piece {
            &[Cut::Parted]
        } else {
            &[Cut::Repeated, Cut::Parted]
        };
        for cut in cuts {
            for samples_in_piece in [1, 4] {
                let mut joiner = Joiner::new(clock);
                for number in TEN {
                    let from = number * LENGTH;
                    let length = LENGTH / samples_in_piece;
                    let samples: Vec<_> = (0..samples_in_piece)
                        .map(|sample| {
                            let from = from + sample * length;
                            let zero = |time: u64| {
                                if in_piece {
                                    time - from
                                } else {
                                    time + 7_200_000
                                }
                            };
                            let text = ttml(&track, (from, from + length), *cut, zero);
                            (length as u32, text.into_bytes())
                        })
                        .collect();
                    let piece = mp4::piece(7_200_000 + from, &samples);
                    joiner.push_mp4(&init, &piece, from).unwrap();
                }
                assert_eq!(whole(&joiner.finish()), &track, "{clock:?} {cut:?}");
            }
        }
    }
}

/// Pieces that are text and not MP4, on the same clocks.
#[test]
fn ten_dash_pieces_of_text() {
    let track = unsplit();
    for (clock, in_piece) in dash_clocks(7_200_000) {
        let mut webvtt = Joiner::new(clock);
        let mut documents = Joiner::new(clock);
        for number in TEN {
            let range = (number * LENGTH, (number + 1) * LENGTH);
            let zero = |time: u64| {
                if in_piece {
                    time - range.0
                } else {
                    time + 7_200_000
                }
            };
            let piece = webvtt_piece(&track, range, Cut::Parted, "", zero);
            webvtt.push_webvtt(&piece, range.0).unwrap();
            let piece = ttml(&track, range, Cut::Parted, zero);
            documents.push_ttml(&piece, range.0).unwrap();
        }
        assert_eq!(whole(&webvtt.finish()), &track, "{clock:?}");
        assert_eq!(whole(&documents.finish()), &track, "{clock:?}");
    }
}

/// A few words that are said again and again, overlapping or without a pause,
/// and every cue is repeated whole in each piece it is on the screen in.
#[test]
fn the_same_words_all_the_time() {
    let mut random = Random(0x5eed_000c);
    for number in 0..300 {
        let mut cues = Vec::new();
        let mut start = 0;
        for _ in 0..30 {
            let length = 1000 + random.next() % 9000;
            cues.push(Cue {
                start,
                end: start + length,
                text: Text::plain(random.pick(&["a", "b"])),
            });
            // Far enough apart not to be taken for the same.
            start += *random.pick(&[length, length / 2, length + 500]);
        }
        let track = Track { cues };
        let mut joiner = Joiner::new(Clock::Stream { first_picture: 0 });
        let mut from = 0;
        while from < start + LENGTH {
            let range = (from, from + LENGTH);
            let piece = webvtt_piece(&track, range, Cut::Repeated, "", |time| time);
            joiner.push_webvtt(&piece, from).unwrap();
            from += LENGTH;
        }
        assert_eq!(show(&joiner.finish().track), show(&track), "track {number}");
    }
}

/// Which clock it is, is for the many cues to say and not for a single one.
#[test]
fn odd_cues_do_not_decide_about_the_clock() {
    /// The piece it is in, and its times as they are written there.
    type Odd = (u64, u64, u64);
    let clock = Clock::StreamOrPiece { first_picture: 0 };
    let odd: [(&str, Option<Odd>); 5] = [
        ("none", None),
        ("over as its piece begins", Some((3, 28_000, 30_000))),
        ("over just before", Some((3, 28_000, 29_980))),
        ("over long before", Some((9, 0, 1000))),
        ("far behind", Some((2, 9_000_000, 9_001_000))),
    ];
    // By how much the pieces really begin earlier or later than is said.
    for shift in [0, 300, -300, 2000, -2000_i64] {
        for (name, odd) in odd {
            for in_piece in [false, true] {
                let mut joiner = Joiner::new(clock);
                let mut wanted = Vec::new();
                for number in TEN {
                    let from = number * LENGTH;
                    let base = if in_piece { 0 } else { from };
                    let mut piece = "WEBVTT\n\n".to_owned();
                    // One right behind the cut, and one until the next.
                    for (begin, end) in [(100, 1100), (LENGTH - 900, LENGTH)] {
                        let Some(begin) = (base + begin).checked_add_signed(shift) else {
                            continue;
                        };
                        let end = (base + end).saturating_add_signed(shift);
                        piece += &format!("{} --> {}\nline {number}\n\n", time(begin), time(end));
                        let back = if in_piece { from } else { 0 };
                        wanted.push(format!("{}-{} line {number}", begin + back, end + back));
                    }
                    if let Some((_, start, end)) = odd.filter(|(piece, ..)| *piece == number) {
                        piece += &format!("{} --> {}\nodd\n", time(start), time(end));
                    }
                    joiner.push_webvtt(&piece, from).unwrap();
                }
                let subtitles = joiner.finish();
                let mut cues = show(&subtitles.track);
                cues.retain(|cue| !cue.ends_with("odd"));
                assert_eq!(cues, wanted, "{name}, {shift}, {in_piece}");
                assert_eq!(subtitles.left_out, 0);
            }
        }
    }
}

/// Few cues in few pieces are enough.
#[test]
fn a_clock_is_known_from_little() {
    for (name, pieces, wanted) in [
        (
            "one in the second piece",
            vec![(0, vec![]), (1, vec![(12, 14)])],
            12,
        ),
        ("at its end", vec![(0, vec![]), (1, vec![(18, 20)])], 18),
        ("in it, from 0", vec![(0, vec![]), (1, vec![(8, 10)])], 18),
        (
            "a live stream",
            vec![(500, vec![(4999, 5002), (5003, 5005)])],
            4999,
        ),
        ("the same, from 0", vec![(500, vec![(1, 2), (3, 5)])], 5001),
        ("a gap", vec![(1, vec![(11, 12)]), (7, vec![(71, 72)])], 11),
        (
            "a gap, from 0",
            vec![(1, vec![(9, 10)]), (7, vec![(1, 2)])],
            19,
        ),
    ] {
        let mut joiner = Joiner::new(Clock::StreamOrPiece { first_picture: 0 });
        for (number, cues) in pieces {
            let mut piece = "WEBVTT\n\n".to_owned();
            for (start, end) in cues {
                piece += &format!("{} --> {}\na\n\n", time(start * 1000), time(end * 1000));
            }
            joiner.push_webvtt(&piece, number * LENGTH).unwrap();
        }
        let track = joiner.finish().track;
        assert_eq!(track.cues[0].start, wanted * 1000, "{name}");
    }
}

/// Tracks with everything in them, in pieces of any length.
#[test]
fn random_tracks_in_random_pieces() {
    let mut random = Random(0x5eed_0004);
    let init = Mp4Track::read(&mp4::init(b"wvtt", 90_000)).unwrap();
    for number in 0..300 {
        let track = random_track(&mut random, true);
        let end = track.cues.iter().map(|cue| cue.end).max().unwrap_or(0);
        // The clock starts again somewhere in the track.
        let first = (WRAP - random.next() % (end * 90 + 1)) % WRAP;
        let mut hls = Joiner::new(Clock::Hls {
            first_picture: Some(first),
        });
        let mut dash = Joiner::new(Clock::Stream { first_picture: 0 });
        let length = (end / 40).max(500) + random.next() % 5000;
        let mut from = 0;
        while from < end {
            let to = from + length;
            let mpegts = (first + from * 90) % WRAP;
            let map = format!("X-TIMESTAMP-MAP=LOCAL:{},MPEGTS:{mpegts}\n", time(from));
            let cut = *random.pick(&[Cut::Repeated, Cut::Parted]);
            let piece = webvtt_piece(&track, (from, to), cut, &map, |time| time);
            hls.push_webvtt(&piece, from).unwrap();
            let samples = wvtt_samples(&track, from, to, 90_000);
            dash.push_mp4(&init, &mp4::piece(from * 90, &samples), from)
                .unwrap();
            from = to;
        }
        assert_eq!(
            show(&hls.finish().track),
            show(&track),
            "track {number}, HLS"
        );
        // Samples have the cues in the order they stand in the track.
        assert_eq!(
            show(&dash.finish().track),
            show(&track),
            "track {number}, DASH"
        );
    }
}

/// Joins pieces that begin at 0, 10, 20 seconds and so on, with times that
/// go on.
fn join(pieces: &[&str]) -> Vec<String> {
    let mut joiner = Joiner::new(Clock::Stream { first_picture: 0 });
    for (number, cues) in pieces.iter().enumerate() {
        let piece = format!("WEBVTT\n\n{cues}");
        joiner.push_webvtt(&piece, number as u64 * 10_000).unwrap();
    }
    show(&joiner.finish().track)
}

#[test]
fn what_is_one_cue() {
    for (name, pieces, wanted) in [
        (
            "the same in two pieces",
            vec![
                "00:08.000 --> 00:12.000\na\n",
                "00:08.000 --> 00:12.000\na\n",
            ],
            vec!["8000-12000 a"],
        ),
        (
            "two parts that touch",
            vec![
                "00:08.000 --> 00:10.000\na\n",
                "00:10.000 --> 00:12.000\na\n",
            ],
            vec!["8000-12000 a"],
        ),
        (
            "two parts, rounded",
            vec![
                "00:08.000 --> 00:09.999\na\n",
                "00:10.001 --> 00:12.000\na\n",
            ],
            vec!["8000-12000 a"],
        ),
        (
            "the same, rounded",
            vec![
                "00:08.000 --> 00:12.000\na\n",
                "00:07.999 --> 00:12.001\na\n",
            ],
            vec!["7999-12001 a"],
        ),
        (
            "two parts that overlap",
            vec![
                "00:08.000 --> 00:11.000\na\n",
                "00:09.000 --> 00:12.000\na\n",
            ],
            vec!["8000-12000 a"],
        ),
        (
            "over four pieces",
            vec![
                "00:08.000 --> 00:10.000\na\n",
                "00:10.000 --> 00:20.000\na\n",
                "00:20.000 --> 00:30.000\na\n",
                "00:30.000 --> 00:31.000\na\n",
            ],
            vec!["8000-31000 a"],
        ),
        (
            "two at once with the same words, in both pieces",
            vec![
                "00:08.000 --> 00:12.000\na\n\n00:08.000 --> 00:12.000\na\n",
                "00:08.000 --> 00:12.000\na\n\n00:08.000 --> 00:12.000\na\n",
            ],
            vec!["8000-12000 a", "8000-12000 a"],
        ),
        (
            "one after the other in one piece, and the second repeated",
            vec![
                "00:07.000 --> 00:08.000\na\n\n00:08.000 --> 00:12.000\na\n",
                "00:08.000 --> 00:12.000\na\n",
            ],
            vec!["7000-8000 a", "8000-12000 a"],
        ),
        (
            "two that overlap, both repeated",
            vec![
                "00:04.000 --> 00:11.000\na\n\n00:06.000 --> 00:12.000\na\n",
                "00:04.000 --> 00:11.000\na\n\n00:06.000 --> 00:12.000\na\n",
            ],
            vec!["4000-11000 a", "6000-12000 a"],
        ),
        (
            "one after the other, both repeated twice",
            vec![
                "00:01.000 --> 00:02.000\na\n\n00:02.000 --> 00:03.000\na\n",
                "00:01.000 --> 00:02.000\na\n\n00:02.000 --> 00:03.000\na\n",
                "00:01.000 --> 00:02.000\na\n\n00:02.000 --> 00:03.000\na\n",
            ],
            vec!["1000-2000 a", "2000-3000 a"],
        ),
        (
            "two that overlap in the middle one of three pieces",
            vec![
                "00:04.000 --> 00:25.000\na\n",
                "00:04.000 --> 00:25.000\na\n\n00:12.000 --> 00:26.000\na\n",
                "00:04.000 --> 00:25.000\na\n\n00:12.000 --> 00:26.000\na\n",
            ],
            vec!["4000-25000 a", "12000-26000 a"],
        ),
        (
            "all of the last piece repeated",
            vec![
                "00:01.000 --> 00:02.000\na\n\n00:03.000 --> 00:04.000\na\n",
                "00:01.000 --> 00:02.000\na\n\n00:03.000 --> 00:04.000\na\n\n00:11.000 --> 00:12.000\na\n",
            ],
            vec!["1000-2000 a", "3000-4000 a", "11000-12000 a"],
        ),
        (
            "other words, other marks, or a while between",
            vec![
                "00:08.000 --> 00:10.000\na\n\n00:08.000 --> 00:10.000\nb\n",
                "00:10.000 --> 00:12.000\n<i>a</i>\n\n00:10.010 --> 00:12.000\nb\n",
            ],
            vec![
                "8000-10000 a",
                "8000-10000 b",
                "10000-12000 [i|a]",
                "10010-12000 b",
            ],
        ),
    ] {
        assert_eq!(join(&pieces), wanted, "{name}");
    }
}

#[test]
fn what_is_before_the_first_picture() {
    let mut joiner = Joiner::new(Clock::Stream {
        first_picture: 5000,
    });
    let piece = "WEBVTT\n\n00:01.000 --> 00:02.000\na\n\n00:04.000 --> 00:06.000\nb\n";
    joiner.push_webvtt(piece, 0).unwrap();
    let subtitles = joiner.finish();
    assert_eq!(show(&subtitles.track), ["0-1000 b"]);
    assert_eq!((subtitles.before_start, subtitles.left_out), (1, 0));
}

/// Behind a discontinuity the pictures have another clock.
#[test]
fn another_clock_from_here_on() {
    let map = |mpegts: u64| format!("X-TIMESTAMP-MAP=MPEGTS:{mpegts},LOCAL:00:00:00.000\n");
    let piece = |mpegts, words| {
        let map = map(mpegts);
        format!("WEBVTT\n{map}\n00:01.000 --> 00:02.000\n{words}\n")
    };
    let mut joiner = Joiner::new(Clock::Hls {
        first_picture: Some(900_000),
    });
    joiner.push_webvtt(&piece(900_000, "a"), 0).unwrap();
    // Ten seconds on, the pictures begin at 50 000 ticks.
    joiner.set_clock(Clock::Hls {
        first_picture: Some((50_000 + WRAP - 10 * 90_000) % WRAP),
    });
    joiner.push_webvtt(&piece(50_000, "b"), 10_000).unwrap();
    let track = joiner.finish().track;
    assert_eq!(show(&track), ["1000-2000 a", "11000-12000 b"]);
}

/// Two periods can come from different packagers, so what one does says nothing
/// about the other.
#[test]
fn each_clock_is_found_out_on_its_own() {
    for kinds in [[false, true], [true, false], [true, true], [false, false]] {
        for lengths in [[10, 3], [3, 10], [1, 1]] {
            let clock = Clock::StreamOrPiece { first_picture: 0 };
            let mut joiner = Joiner::new(clock);
            let mut wanted = Vec::new();
            let mut number = 0;
            for (period, (in_piece, length)) in kinds.into_iter().zip(lengths).enumerate() {
                if period > 0 {
                    joiner.set_clock(clock);
                }
                for _ in 0..length {
                    let from = number * LENGTH;
                    let base = if in_piece { 0 } else { from };
                    let (start, end) = (time(base + 1000), time(base + 2000));
                    let piece = format!("WEBVTT\n\n{start} --> {end}\nline {number}\n");
                    joiner.push_webvtt(&piece, from).unwrap();
                    wanted.push(format!("{}-{} line {number}", from + 1000, from + 2000));
                    number += 1;
                }
            }
            let subtitles = joiner.finish();
            assert_eq!(show(&subtitles.track), wanted, "{kinds:?}, {lengths:?}");
            assert_eq!(subtitles.left_out, 0);
        }
    }
}

/// A period that begins after ten seconds, and whose clock says 3 there.
#[test]
fn a_period_that_counts_from_its_own_start() {
    let offset = 3000 - 10_000;
    for (clock, base) in [
        (
            Clock::Stream {
                first_picture: offset,
            },
            3000,
        ),
        (
            Clock::StreamOrPiece {
                first_picture: offset,
            },
            3000,
        ),
        (
            Clock::StreamOrPiece {
                first_picture: offset,
            },
            0,
        ),
    ] {
        let mut joiner = Joiner::new(Clock::Stream { first_picture: 0 });
        let push = |joiner: &mut Joiner, begin: u64, from: u64| {
            let (start, end) = (time(begin + 1000), time(begin + 2000));
            let piece = format!("WEBVTT\n\n{start} --> {end}\nat {from}\n");
            joiner.push_webvtt(&piece, from).unwrap();
        };
        push(&mut joiner, 0, 0);
        joiner.set_clock(clock);
        push(&mut joiner, base, 10_000);
        // Times that go on, or that start again.
        push(
            &mut joiner,
            if base > 0 { base + 10_000 } else { 0 },
            20_000,
        );
        assert_eq!(
            show(&joiner.finish().track),
            [
                "1000-2000 at 0",
                "11000-12000 at 10000",
                "21000-22000 at 20000"
            ],
            "{clock:?}, {base}"
        );
    }
    // As far off as a number can be, and nothing overflows.
    for first_picture in [i64::MIN, i64::MAX] {
        let mut joiner = Joiner::new(Clock::StreamOrPiece { first_picture });
        joiner
            .push_webvtt("WEBVTT\n\n00:01.000 --> 00:02.000\na\n", u64::MAX)
            .unwrap();
        joiner.finish();
    }
}

/// A document in a sample need not say what the sample says already.
#[test]
fn a_sample_gives_its_times_to_a_document_without() {
    let init = Mp4Track::read(&mp4::init(b"stpp", 1000)).unwrap();
    for clock in [
        Clock::Stream { first_picture: 500 },
        Clock::Piece,
        Clock::StreamOrPiece { first_picture: 500 },
    ] {
        let mut joiner = Joiner::new(clock);
        for (number, words) in ["a", "b"].into_iter().enumerate() {
            let text = format!("<tt><body><div><p>{words}</p></div></body></tt>");
            let samples = [
                (1000, text.clone().into_bytes()),
                (1000, text.into_bytes()),
                (500, Vec::new()),
                (500, b"no document".to_vec()),
            ];
            let start = number as u64 * 3000;
            joiner
                .push_mp4(&init, &mp4::piece(500 + start, &samples), start)
                .unwrap();
        }
        let subtitles = joiner.finish();
        assert_eq!(
            show(&subtitles.track),
            ["0-2000 a", "3000-5000 b"],
            "{clock:?}"
        );
        assert_eq!(subtitles.left_out, 2);
    }
}

/// A byte that is no UTF-8 costs a letter, or the cue whose time it is in.
#[test]
fn a_stray_byte_in_a_document() {
    let init = Mp4Track::read(&mp4::init(b"stpp", 1000)).unwrap();
    let read = |mark: &str, behind: &[u8]| {
        let mut text = "<tt><head><title>TITLE</title></head><body>".to_owned();
        for number in 0..100 {
            let next = number + 1;
            text += &format!("<p begin='{number}s' end='{next}s'>line {number}.</p>");
        }
        let mut bytes = (text + "</body></tt>").into_bytes();
        let at = bytes
            .windows(mark.len())
            .position(|window| window == mark.as_bytes())
            .unwrap();
        bytes[at] = 0xe9;
        bytes.extend(behind);
        let mut joiner = Joiner::new(Clock::Stream { first_picture: 0 });
        let piece = mp4::piece(0, &[(100_000, bytes)]);
        joiner.push_mp4(&init, &piece, 0).unwrap();
        joiner.finish()
    };
    // The last is the beginning of a picture behind the document.
    for (mark, behind, left_out) in [
        ("line 40.", &b""[..], 0),
        ("TITLE", b"", 0),
        ("40s' end", b"", 1),
        ("TITLE", b"\x89PNG\r\n\x1a\n\0\0<p>", 0),
    ] {
        let subtitles = read(mark, behind);
        assert_eq!(subtitles.left_out, left_out, "{mark}");
        assert_eq!(subtitles.track.cues.len(), 100 - left_out, "{mark}");
        assert_eq!(subtitles.track.cues[99 - left_out].text.words(), "line 99.");
    }
    let letter = &read("line 40.", b"").track.cues[40];
    assert_eq!(letter.text.words(), "\u{fffd}ine 40.");
}

/// The same at every byte of one cue of a hundred. The others are all there,
/// and the cue itself is there at its time or counted.
#[test]
fn a_stray_byte_anywhere_in_a_cue() {
    const DAMAGED: usize = 40;
    let init = Mp4Track::read(&mp4::init(b"stpp", 1000)).unwrap();
    let mut text = "<tt><body><div>".to_owned();
    let mut damaged = 0..0;
    for number in 0..100 {
        let from = text.len();
        text += &format!(
            "<p begin='{number}s' end='{}s'><span>line</span> {number}</p>",
            number + 1
        );
        if number == DAMAGED {
            damaged = from..text.len();
        }
    }
    let bytes = (text + "</div></body></tt>").into_bytes();
    for at in damaged {
        let mut bytes = bytes.clone();
        bytes[at] = 0xe9;
        let mut joiner = Joiner::new(Clock::Stream { first_picture: 0 });
        let piece = mp4::piece(0, &[(100_000, bytes)]);
        joiner.push_mp4(&init, &piece, 0).unwrap();
        let mut subtitles = joiner.finish();
        let cues = &mut subtitles.track.cues;
        assert_eq!(cues.len() + subtitles.left_out, 100, "{at}");
        if subtitles.left_out == 0 {
            let own = cues.remove(DAMAGED);
            assert_eq!((own.start, own.end), (40_000, 41_000), "{at}");
        }
        let others = (0..100).filter(|number| *number != DAMAGED);
        for (cue, number) in cues.iter().zip(others) {
            assert_eq!(cue.start, number as u64 * 1000, "{at}");
            assert_eq!(cue.text.words(), format!("line {number}"), "{at}");
        }
    }
}

#[test]
fn an_error_says_which_piece_and_where() {
    let limits = Limits {
        max_cues: 3,
        ..Limits::default()
    };
    let hls = Clock::Hls {
        first_picture: None,
    };
    let cue = "00:01.000 --> 00:02.000\na\n\n";
    let mut joiner = Joiner::with_limits(hls, &limits);
    joiner
        .push_webvtt(&format!("WEBVTT\n\n{cue}00:0x.000 --> 1\nx\n"), 0)
        .unwrap();
    for (piece, message) in [
        (
            "<html>".to_owned(),
            "piece 1, line 1: not WebVTT: it does not begin with WEBVTT",
        ),
        (
            format!("WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:x\n\n{cue}"),
            "piece 2, line 2: X-TIMESTAMP-MAP cannot be read",
        ),
        (
            format!("WEBVTT\n\n{cue}00:0x.000 --> 1\nx\n\n{cue}{cue}"),
            "piece 3, line 12: more than 3 cues",
        ),
    ] {
        let error = joiner.push_webvtt(&piece, 0).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
    let init = Mp4Track::read(&mp4::init(b"wvtt", 1000)).unwrap();
    let error = joiner.push_mp4(&init, b"junk", 0).unwrap_err();
    assert_eq!(
        error.to_string(),
        "piece 4, byte 0: not readable as MP4: it has no moof box"
    );

    // Nothing is left of the pieces that were refused, and the next is read.
    let last = format!("WEBVTT\n\n{}", cue.replace("\na", "\nb").repeat(2));
    joiner.push_webvtt(&last, 0).unwrap();
    let subtitles = joiner.finish();
    assert_eq!(
        show(&subtitles.track),
        ["1000-2000 a", "1000-2000 b", "1000-2000 b"]
    );
    assert_eq!(subtitles.left_out, 1);
    let place = subtitles.first_left_out.unwrap();
    assert_eq!((place.piece, place.at), (Some(0), At::Line(6)));
}

/// A piece of two fragments that ends too early is no complete piece, wherever
/// it ends. Only between two boxes it cannot be seen.
#[test]
fn a_piece_that_is_cut_off() {
    let init = Mp4Track::read(&mp4::init(b"wvtt", 1000)).unwrap();
    let one = |start, words: &str| mp4::piece(start, &[(1000, mp4::wvtt(&[words.to_owned()]))]);
    let read = |piece: &[u8]| {
        let mut joiner = Joiner::new(Clock::Stream { first_picture: 0 });
        joiner.push_mp4(&init, piece, 0)?;
        let subtitles = joiner.finish();
        Ok::<_, allmedia_subtitles::Error>((show(&subtitles.track), subtitles.left_out))
    };
    let (first, second) = (one(0, "a"), one(1000, "b"));
    let whole = [first.clone(), second].concat();
    // Where the boxes of the piece begin and end.
    let mut borders = vec![0];
    while let Some(size) = whole[borders[borders.len() - 1]..].first_chunk() {
        borders.push(borders[borders.len() - 1] + u32::from_be_bytes(*size) as usize);
    }
    assert_eq!(borders.len(), 7);
    let a = || vec!["0-1000 a".to_owned()];
    for end in 0..=whole.len() {
        let result = read(&whole[..end]);
        match borders.iter().position(|border| *border == end) {
            // Nothing, or the box in front of the first fragment.
            Some(0 | 1) => assert!(result.is_err()),
            // The samples of a fragment are missing, and that is counted.
            Some(2) => assert_eq!(result.unwrap(), (vec![], 1)),
            Some(3 | 4) => assert_eq!(result.unwrap(), (a(), 0)),
            Some(5) => assert_eq!(result.unwrap(), (a(), 1)),
            Some(_) => {
                let both = vec!["0-1000 a".to_owned(), "1000-2000 b".to_owned()];
                assert_eq!(result.unwrap(), (both, 0));
            }
            None => {
                let error = result.unwrap_err();
                assert!(matches!(error.kind, ErrorKind::InvalidMp4(_)), "{error}");
                if end > first.len() {
                    let begins = borders.iter().rfind(|border| **border < end).unwrap();
                    assert_eq!(
                        error.to_string(),
                        format!("piece 0, byte {begins}: not readable as MP4: a box is cut off")
                    );
                }
            }
        }
    }
}

/// A box that says it is longer than what it is in.
#[test]
fn a_box_that_does_not_fit() {
    let init = mp4::init(b"wvtt", 1000);
    let track = Mp4Track::read(&init).unwrap();
    let piece = mp4::piece(0, &[(1000, mp4::wvtt(&["a".to_owned(), "b".to_owned()]))]);
    let longer = |file: &[u8], kind: &[u8; 4]| {
        let mut file = file.to_vec();
        let at = file.windows(4).position(|name| name == kind).unwrap() - 4;
        file[at + 3] += 4;
        (file, at)
    };
    for kind in [b"traf", b"tfhd", b"tfdt", b"trun", b"mdat"] {
        let (piece, _) = longer(&piece, kind);
        let mut joiner = Joiner::new(Clock::Piece);
        let error = joiner.push_mp4(&track, &piece, 0).unwrap_err();
        assert!(matches!(error.kind, ErrorKind::InvalidMp4(_)), "{error}");
        if matches!(kind, b"trun" | b"mdat") {
            assert!(error.to_string().ends_with("a box is cut off"), "{error}");
        }
    }
    for kind in [b"trak", b"mvex"] {
        assert!(Mp4Track::read(&longer(&init, kind).0).is_err());
    }
    // Inside a sample it is one cue that is damaged.
    let (piece, at) = longer(&piece, b"payl");
    let mut joiner = Joiner::new(Clock::Piece);
    joiner.push_mp4(&track, &piece, 0).unwrap();
    let subtitles = joiner.finish();
    assert_eq!(show(&subtitles.track), ["0-1000 b"]);
    assert_eq!(subtitles.left_out, 1);
    assert_eq!(subtitles.first_left_out.unwrap().at, At::Byte(at));
}

#[test]
fn initialization_sections() {
    for kind in [b"wvtt", b"stpp"] {
        assert!(Mp4Track::read(&mp4::init(kind, 90_000)).is_ok());
    }
    for (kind, wanted) in [
        (b"mp4a", ErrorKind::OtherTrack(*b"mp4a")),
        (b"enct", ErrorKind::Encrypted),
    ] {
        let error = Mp4Track::read(&mp4::init(kind, 90_000)).unwrap_err();
        assert_eq!(error.kind, wanted);
    }
    assert_eq!(
        Mp4Track::read(&mp4::init(b"tx3g", 0))
            .unwrap_err()
            .to_string(),
        "byte 136: not a subtitle track: tx3g"
    );
    for section in [&mp4::init(b"wvtt", 0)[..], b"", b"WEBVTT\n\nx"] {
        let error = Mp4Track::read(section).unwrap_err();
        assert!(matches!(error.kind, ErrorKind::InvalidMp4(_)), "{error}");
    }
}

/// A cue whose words are all in a tag that does not end is counted here too.
#[test]
fn a_damaged_cue_in_mp4() {
    let track = Mp4Track::read(&mp4::init(b"wvtt", 1000)).unwrap();
    let words = ["a", "<v Ann\u{fffd}line</v>", "<c></c>"].map(str::to_owned);
    let piece = mp4::piece(0, &[(1000, mp4::wvtt(&words))]);
    let mut joiner = Joiner::new(Clock::Piece);
    joiner.push_mp4(&track, &piece, 0).unwrap();
    let subtitles = joiner.finish();
    assert_eq!(show(&subtitles.track), ["0-1000 a"]);
    assert_eq!(subtitles.left_out, 1);
}
