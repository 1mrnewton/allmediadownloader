//! Picture and sound stay in step, whatever the times in a stream do.
//!
//! Each test makes a stream out of the fixtures' samples, moves the decode
//! times of its pieces, joins it, and compares when the output shows every
//! sample with when the input's clock said it is shown. The difference
//! between the two, the sample's *shift*, has to be the same for picture and
//! sound.

mod support;

use allmedia_media::{Container, MediaOp, Output};

use support::{
    Layout, Movie, ONE_FRAME, PICTURE, PICTURE_SCALE, PIECE_SECONDS, SOUND, SOUND_SCALE, Stream,
    aac, h264, listing, read, stream,
};

/// One packet of the fixtures' sound: 1024 samples at 44.1 kHz.
const ONE_PACKET: f64 = 1024.0 / 44_100.0;

/// The rounding of a tick or two, in seconds.
const EXACT: f64 = 0.0005;

/// Milliseconds as ticks of a track.
fn ticks(track: u32, milliseconds: i64) -> i64 {
    let scale = if track == PICTURE {
        PICTURE_SCALE
    } else {
        SOUND_SCALE
    };
    milliseconds * scale / 1000
}

/// What a join gave, next to what went in.
struct Joined {
    input: Movie,
    output: Movie,
}

/// Joins a stream and checks what must hold in every case: the same samples
/// byte for byte in the same order, decode times that follow on from zero,
/// no sample without a length, and no file but the output added.
fn join(name: &str, stream: &Stream) -> Joined {
    let dir = support::scratch(name);
    let paths = stream.write(&dir);
    let mp4 = Container::Mp4;
    let op = MediaOp::JoinSegments {
        init: Some(paths[0].clone()),
        segments: paths[1..].to_vec(),
        streams: vec![h264(mp4), aac(mp4)],
        out: Output::new(dir.join("out.mp4"), mp4),
    };
    let result = support::run(op).expect("joined");
    support::plain_layout(&result.path, b"isom").expect("a plain file");
    assert_eq!(listing(&dir).len(), paths.len() + 1);

    let input = stream.read(stream.pieces.len());
    let output = read(&result.path).expect("read back");
    assert_eq!(output.tracks.len(), 2);
    for (got, want) in output.tracks.iter().zip(&input.tracks) {
        assert_eq!(got.samples.len(), want.samples.len());
        let mut clock = 0;
        for (number, (got, want)) in got.samples.iter().zip(&want.samples).enumerate() {
            assert_eq!(got.payload, want.payload, "sample {number}");
            assert_eq!(got.keyframe, want.keyframe, "sample {number}");
            assert_eq!(got.pts - got.dts, want.pts - want.dts, "sample {number}");
            assert_eq!(got.dts, clock, "sample {number}");
            assert!(got.duration > 0, "sample {number}");
            clock += i64::from(got.duration);
        }
    }
    Joined { input, output }
}

impl Joined {
    /// Every sample's shift, picture then sound: how much later the output
    /// shows it than the input's clock said, in seconds.
    fn shifts(&self) -> [Vec<f64>; 2] {
        let of = |got: &support::Track, want: &support::Track| {
            got.shown()
                .into_iter()
                .zip(want.shown())
                .map(|(got, want)| got - want)
                .collect()
        };
        [
            of(self.output.video(), self.input.video()),
            of(self.output.audio(), self.input.audio()),
        ]
    }

    /// Checks that every sample of both tracks is shown by the input's own
    /// clock, less one start for the whole file.
    fn keeps_the_clock(&self, name: &str) {
        let [picture, sound] = self.shifts();
        let start = picture[0];
        // A track's step can only be taken up by the sample before it,
        // which is never shorter than one tick: off by a packet at most.
        for (shift, slack) in picture
            .iter()
            .map(|shift| (shift, ONE_FRAME))
            .chain(sound.iter().map(|shift| (shift, ONE_PACKET)))
        {
            assert!(
                (shift - start).abs() < slack,
                "{name}: {shift}, not {start}"
            );
        }
        for last in [picture.last(), sound.last()] {
            let last = last.expect("a sample");
            assert!((last - start).abs() < EXACT, "{name}: {last}, not {start}");
        }
        let (got, want) = (self.output.ends(), self.input.ends() + start);
        assert!(
            (got - want).abs() < ONE_FRAME,
            "{name}: ends at {got}, not {want}"
        );
    }
}

/// The number of the first sample of piece `piece`, of each track.
fn first_of(stream: &Stream, piece: usize) -> [usize; 2] {
    let movie = stream.read(piece);
    [movie.video().samples.len(), movie.audio().samples.len()]
}

/// [`first_of`] for every piece, and for the one after the last.
fn firsts(stream: &Stream) -> Vec<[usize; 2]> {
    let mut firsts = vec![[0; 2]];
    for piece in &stream.pieces {
        let piece = Stream {
            init: stream.init.clone(),
            pieces: vec![piece.clone()],
        };
        let [pictures, sounds] = first_of(&piece, 1);
        let [before_pictures, before_sounds] = firsts[firsts.len() - 1];
        firsts.push([before_pictures + pictures, before_sounds + sounds]);
    }
    firsts
}

fn everywhere(_: usize) -> bool {
    true
}

#[test]
fn a_hole_on_both_sides_of_the_limit_keeps_picture_and_sound_in_step() {
    // The picture jumps by 9.9 s and the sound by 10.1 s, and the other way
    // round. In both cases no track has a sample for less than ten seconds,
    // so the hole is held, whichever track comes first in a piece.
    for (picture, sound) in [(9900, 10_100), (10_100, 9900)] {
        let name = format!("hole-held-{picture}");
        let mut held = stream(6, everywhere);
        held.retime(|piece, track, time| {
            let hole = if track == PICTURE { picture } else { sound };
            time + if piece >= 3 { ticks(track, hole) } else { 0 }
        });
        let joined = join(&name, &held);
        joined.keeps_the_clock(&name);
        assert!(joined.output.ends() > 12.0);
    }

    // Past the limit in both, the break is closed up by one amount.
    let mut closed = stream(6, everywhere);
    closed.retime(|piece, track, time| {
        let hole = if track == PICTURE { 10_300 } else { 10_100 };
        time + if piece >= 3 { ticks(track, hole) } else { 0 }
    });
    let after = first_of(&closed, 3);
    let joined = join("hole-closed", &closed);
    let [picture, sound] = joined.shifts();
    let start = picture[0];
    assert!(
        picture[..after[0]]
            .iter()
            .all(|s| (s - start).abs() < EXACT)
    );
    assert!(sound[..after[1]].iter().all(|s| (s - start).abs() < EXACT));
    let shift = picture[after[0]];
    assert!(shift < start - 9.0, "closed up: {shift}");
    assert!(
        picture[after[0]..]
            .iter()
            .all(|s| (s - shift).abs() < EXACT)
    );
    assert!(sound[after[1]..].iter().all(|s| (s - shift).abs() < EXACT));
    // Nothing is added but the 0.2 s between the two tracks' jumps.
    let length = 6.0 * PIECE_SECONDS;
    let got = joined.output.ends();
    assert!((length..length + 0.3).contains(&got), "{got}");
}

/// How far the start of each piece is from the stated end of the one before
/// it, in milliseconds: one to five, by turns.
fn step(piece: usize) -> i64 {
    [0, 3, 1, 5, 2, 4][if piece == 0 { 0 } else { 1 + piece % 5 }]
}

/// The steps of every piece up to and including `piece`, added up.
fn steps(piece: usize) -> i64 {
    (0..=piece).map(step).sum()
}

#[test]
fn hundreds_of_small_overlaps_do_not_add_up() {
    let mut overlaps = stream(320, everywhere);
    overlaps.retime(|piece, track, time| time - ticks(track, steps(piece)));
    let joined = join("overlaps", &overlaps);
    joined.keeps_the_clock("overlaps");
    // The input is that much shorter than its samples' lengths added up.
    let short = 320.0 * PIECE_SECONDS - joined.output.ends();
    assert!((0.8..1.1).contains(&short), "{short}");
}

#[test]
fn hundreds_of_small_gaps_do_not_add_up() {
    let mut gaps = stream(320, everywhere);
    gaps.retime(|piece, track, time| time + ticks(track, steps(piece)));
    join("gaps", &gaps).keeps_the_clock("gaps");
}

#[test]
fn small_steps_in_one_track_only_do_not_move_the_other() {
    for (name, stepping, sign) in [
        ("overlaps-picture", PICTURE, -1),
        ("overlaps-sound", SOUND, -1),
        ("gaps-picture", PICTURE, 1),
        ("gaps-sound", SOUND, 1),
    ] {
        let mut stream = stream(320, everywhere);
        stream.retime(|piece, track, time| {
            time + if track == stepping {
                sign * ticks(track, steps(piece))
            } else {
                0
            }
        });
        join(name, &stream).keeps_the_clock(name);
    }
}

#[test]
fn a_clock_that_starts_again_is_closed_up_for_both_tracks() {
    // Eight pieces; the clock is back at zero at the fourth, and the whole
    // stream starts an hour in.
    for (name, start) in [("restart", 0), ("restart-late", 3_600_000)] {
        let mut stream = stream(8, everywhere);
        // Where the picture of the fourth piece starts, in milliseconds.
        let back = 4 * 480;
        stream.retime(|piece, track, time| {
            if piece < 4 {
                time + ticks(track, start)
            } else {
                time - ticks(track, back)
            }
        });
        let after = first_of(&stream, 4);
        let joined = join(name, &stream);
        let [picture, sound] = joined.shifts();
        let before = picture[0];
        assert!(
            picture[..after[0]]
                .iter()
                .all(|s| (s - before).abs() < EXACT)
        );
        assert!(sound[..after[1]].iter().all(|s| (s - before).abs() < EXACT));
        let shift = picture[after[0]];
        let wanted = 4.0 * PIECE_SECONDS;
        assert!((shift - wanted).abs() < ONE_FRAME, "{name}: {shift}");
        assert!(
            picture[after[0]..]
                .iter()
                .all(|s| (s - shift).abs() < EXACT)
        );
        assert!(sound[after[1]..].iter().all(|s| (s - shift).abs() < EXACT));
        let length = 8.0 * PIECE_SECONDS;
        let got = joined.output.ends();
        assert!((got - length).abs() < 3.0 * ONE_FRAME, "{name}: {got}");
    }
}

#[test]
fn a_track_that_is_away_for_a_while_is_not_a_break() {
    // Twenty-four pieces without sound, eleven and a half seconds, in the
    // middle and at the end.
    for (name, silent) in [("middle", 4..28), ("end", 8..32)] {
        let mut stream = stream(32, |piece| !silent.contains(&piece));
        // The writer put the sound end to end: it goes back to its place.
        stream.retime(|piece, track, time| {
            let missing = silent.clone().filter(|silent| *silent < piece).count();
            time + if track == PICTURE {
                0
            } else {
                ticks(track, 480 * missing as i64)
            }
        });
        join(&format!("away-{name}"), &stream).keeps_the_clock(name);
    }

    // The sound starts twelve seconds after the picture, and ends as long
    // after it.
    let mut late = stream(32, everywhere);
    late.retime(|_, track, time| {
        time + if track == PICTURE {
            0
        } else {
            ticks(track, 12_000)
        }
    });
    join("away-start", &late).keeps_the_clock("start");
}

#[test]
fn larger_overlaps_leave_picture_and_sound_in_step() {
    const PIECES: usize = 60;
    for back in [60, 200] {
        // In both tracks the clock itself steps back. Every step is closed
        // up, by the same amount in both, and every sample plays in full.
        let mut both = stream(PIECES, everywhere);
        both.retime(|piece, track, time| time - ticks(track, back * piece as i64));
        let firsts: Vec<[usize; 2]> = (0..PIECES).map(|piece| first_of(&both, piece)).collect();
        let joined = join(&format!("larger-both-{back}"), &both);
        let [picture, sound] = joined.shifts();
        for (piece, [first_picture, first_sound]) in firsts.iter().enumerate() {
            let apart = picture[*first_picture] - sound[*first_sound];
            assert!(apart.abs() < EXACT, "{back} ms, piece {piece}: {apart}");
        }
        let length = PIECES as f64 * PIECE_SECONDS;
        let got = joined.output.ends();
        assert!((got - length).abs() < 3.0 * ONE_FRAME, "{back} ms: {got}");

        // In one track the other says that the clock went on. Where a piece
        // ends, every sample is back at its own time.
        for stepping in [PICTURE, SOUND] {
            let mut one = stream(PIECES, everywhere);
            one.retime(|piece, track, time| {
                time + ticks(track, 100)
                    - if track == stepping {
                        ticks(track, back * piece as i64)
                    } else {
                        0
                    }
            });
            let joined = join(&format!("larger-{stepping}-{back}"), &one);
            let [picture, sound] = joined.shifts();
            let start = picture[0];
            for piece in 1..=PIECES {
                let [pictures, sounds] = first_of(&one, piece);
                for last in [picture[pictures - 1], sound[sounds - 1]] {
                    assert!(
                        (last - start).abs() < EXACT,
                        "track {stepping} by {back} ms, piece {piece}: {last}"
                    );
                }
            }
            let (got, want) = (joined.output.ends(), joined.input.ends() + start);
            assert!((got - want).abs() < EXACT, "ends at {got}, not {want}");
        }
    }
}

const LAYOUTS: [Layout; 7] = [
    Layout::PictureFirst,
    Layout::SoundFirst,
    Layout::Apart,
    Layout::ApartAfterSound,
    Layout::ApartAfterPicture,
    Layout::ApartAfterSoundAlone,
    Layout::ApartAfterPictureAlone,
];

/// Makes a stream in which each piece starts `steps(piece, track)`
/// milliseconds from the end of the one before it, joins it in every
/// layout, and checks that picture and sound are in step in every piece.
fn stays_in_step(name: &str, pieces: usize, steps: impl Fn(usize, u32) -> i64) {
    let made = stepped(pieces, steps);
    for layout in LAYOUTS {
        for one_file in [false, true] {
            in_step(name, &made, layout, one_file);
        }
    }
}

/// A stream in which each piece starts `steps(piece, track)` milliseconds
/// from the end of the one before it.
fn stepped(pieces: usize, steps: impl Fn(usize, u32) -> i64) -> Stream {
    // Far enough in that no step leads to before zero.
    let start = 1000 * 1000;
    let moved = |piece: usize, track| start + (1..=piece).map(|n| steps(n, track)).sum::<i64>();
    let mut made = stream(pieces, everywhere);
    let times: Vec<[i64; 2]> = (0..pieces)
        .map(|piece| [moved(piece, PICTURE), moved(piece, SOUND)])
        .collect();
    made.retime(|piece, track, time| time + ticks(track, times[piece][track as usize - 1]));
    made
}

/// Joins a stream in one layout, each piece a file of its own or all in one
/// file, and checks that picture and sound are in step in every piece.
/// Returns the length of the output.
fn in_step(name: &str, made: &Stream, layout: Layout, one_file: bool) -> f64 {
    let pieces = made.pieces.len();
    let mut stream = Stream {
        init: made.init.clone(),
        pieces: made.pieces.clone(),
    };
    stream.lay_out(layout);
    let firsts = firsts(&stream);
    if one_file {
        stream.in_one_file();
    }
    let name = format!(
        "{name}-{layout:?}{}",
        if one_file { "-one-file" } else { "" }
    );
    let joined = join(&name, &stream);
    let [picture, sound] = joined.shifts();
    for piece in 0..pieces {
        if (0..2).any(|track| firsts[piece][track] == firsts[piece + 1][track]) {
            // Only one track is in it.
            continue;
        }
        // The middle and the end of the piece.
        for part in [2, 1] {
            let at = |track: usize| {
                let (from, to) = (firsts[piece][track], firsts[piece + 1][track]);
                from + (to - from - 1) / part
            };
            let apart = sound[at(1)] - picture[at(0)];
            assert!(
                apart.abs() < ONE_FRAME,
                "{name}, piece {piece}: {apart} s apart"
            );
        }
    }
    joined.output.ends()
}

/// A restart: how far back it is from the end of piece `piece - 1` to the
/// start of the stream, in milliseconds.
fn restart(piece: usize) -> i64 {
    -480 * piece as i64
}

#[test]
fn steps_on_both_sides_of_a_limit_keep_picture_and_sound_in_step() {
    // The fourth piece steps back by a little less than a limit in one
    // track and by a little more in the other. The fifth breaks the clock.
    for (limit, less, more) in [("rounding", 49, 51), ("overlap", 990, 1010)] {
        for (way, picture, sound) in [("less", less, more), ("more", more, less)] {
            let first = |track| if track == PICTURE { -picture } else { -sound };
            for (what, second, every) in [
                ("restart", restart(4), 0),
                ("back", -10_000, 0),
                ("forward", 30_000, 0),
                ("steps", -200, -200),
                ("small-steps", -60, -60),
            ] {
                let name = format!("sides-{limit}-{way}-{what}");
                stays_in_step(&name, 12, |piece, track| match piece {
                    ..3 => 0,
                    3 => first(track),
                    4 => second,
                    _ => every,
                });
            }
        }
    }
}

#[test]
fn a_first_piece_laid_out_unlike_the_others_changes_nothing() {
    const PIECES: usize = 20;
    let back_at = |at: usize, by: i64| move |piece: usize| if piece == at { by } else { 0 };
    let every = |by: i64| move |_: usize| by;
    // How far the clock steps at each piece, and how many breaks that is.
    let cases: [(&str, Box<dyn Fn(usize) -> i64>, usize); 9] = [
        ("steady", Box::new(every(0)), 0),
        ("restart-once", Box::new(back_at(8, restart(8))), 1),
        ("back-1s", Box::new(back_at(8, -1000)), 1),
        ("back-2s", Box::new(back_at(8, -2000)), 1),
        ("back-5s", Box::new(back_at(8, -5000)), 1),
        ("back-10s", Box::new(back_at(8, -10_000)), 1),
        ("back-60ms", Box::new(every(-60)), PIECES - 1),
        ("back-200ms", Box::new(every(-200)), PIECES - 1),
        ("restarts", Box::new(every(restart(1))), PIECES - 1),
    ];
    for (name, steps, breaks) in cases {
        let made = stepped(PIECES, |piece, _| steps(piece));
        for layout in LAYOUTS {
            for one_file in [false, true] {
                // Pieces that all start at the same time look the same
                // whichever two neighbours are taken for a pair. Only files
                // tell them apart.
                let alone = matches!(
                    layout,
                    Layout::ApartAfterSoundAlone | Layout::ApartAfterPictureAlone
                );
                if name == "restarts" && alone && one_file {
                    continue;
                }
                let got = in_step(&format!("first-{name}"), &made, layout, one_file);
                // Every break is closed up, to within the packet by which
                // one track ends after the other. The last picture is shown
                // two frames after it is decoded.
                let most = PIECES as f64 * PIECE_SECONDS
                    + 2.0 * ONE_FRAME
                    + (breaks + 1) as f64 * ONE_PACKET;
                assert!(
                    got < most,
                    "{name}, {layout:?}, one file: {one_file}: {got} s, not {most}"
                );
            }
        }
    }
}

#[test]
fn steps_of_any_size_keep_picture_and_sound_in_step() {
    // A small generator of numbers that look random and are the same in
    // every run.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |from: i64, to: i64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        from + (state % (to - from + 1) as u64) as i64
    };
    for (name, from, to, pieces) in [
        ("around-rounding", -55, -45, 300),
        ("larger", -200, -51, 300),
        ("around-overlap", -1005, -995, 100),
        ("around-hole", 9990, 10_010, 60),
        ("mixed", -1500, 1500, 200),
    ] {
        // Both tracks step together, but for a few milliseconds.
        let steps: Vec<[i64; 2]> = (0..pieces)
            .map(|_| {
                let step = next(from, to);
                [step, step + next(-3, 3)]
            })
            .collect();
        // What one track is off by is put right in the next piece.
        stays_in_step(&format!("random-{name}"), pieces, |piece, track| {
            let [picture, sound] = steps[piece];
            let owed = steps[piece - 1][0] - steps[piece - 1][1];
            if track == PICTURE || piece == 1 {
                if track == PICTURE { picture } else { sound }
            } else {
                sound + owed
            }
        });
    }
}

#[test]
fn a_track_that_comes_back_at_a_break_is_in_step() {
    // No sound in the pieces two to four. The clock steps back at the
    // fifth, by as much as the sound was away for, or nearly.
    const PIECES: usize = 12;
    for back in [500, 940, 1200, 1400, 1440, 1480, 1700, 2400] {
        for layout in LAYOUTS {
            // A piece without sound can only be laid out one way.
            let mut stream = stream(PIECES, |piece| !(2..5).contains(&piece));
            stream.retime(|piece, track, time| {
                let away = if track == SOUND && piece >= 5 {
                    1440
                } else {
                    0
                };
                let step = if piece >= 5 { back } else { 0 };
                time + ticks(track, 5000 + away - step)
            });
            stream.lay_out(layout);
            let joined = join(&format!("comes-back-{back}-{layout:?}"), &stream);
            let [picture, sound] = joined.shifts();
            for piece in 5..PIECES {
                let [pictures, sounds] = first_of(&stream, piece);
                let apart = sound[sounds] - picture[pictures];
                assert!(
                    apart.abs() < ONE_FRAME,
                    "{back} ms, {layout:?}, piece {piece}: {apart} s apart"
                );
            }
        }
    }
}
