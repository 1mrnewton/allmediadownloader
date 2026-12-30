//! Picture and sound stay in step, whatever the times in a stream do.
//!
//! Each test makes a stream out of the fixtures' samples, moves the decode
//! times of its pieces, joins it, and compares when the output shows every
//! sample with when the input's clock said it is shown. The difference
//! between the two, the sample's *shift*, has to be the same for picture and
//! sound.

mod support;

use std::{
    fs,
    ops::{Range, RangeInclusive},
    path::Path,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use allmedia_media::{Container, Input, MediaError, MediaOp, Output};

use support::{
    Layout, Movie, ONE_FRAME, PICTURE, PICTURE_SCALE, PIECE_SECONDS, SOUND, SOUND_SCALE, Stream,
    aac, h264, listing, read, stream,
    ts::{self, Pieces},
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

/// Checks many cases, a few at a time. A join waits for the file system most
/// of its time, so this helps on any machine. Only one test does it at a time:
/// all of them at once take twice as long.
fn each<T: Sync>(cases: &[T], check: impl Fn(&T) + Sync) {
    static ONE: Mutex<()> = Mutex::new(());
    // One that failed says nothing of the next.
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    check(case);
                }
            });
        }
    });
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
    // Hundreds of folders are not left behind.
    fs::remove_dir_all(&dir).expect("clear up");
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

/// The random numbers of these tests: the same in every run.
struct Random(u64);

impl Random {
    fn new() -> Self {
        Self(0x2545_F491_4F6C_DD1D)
    }

    fn next(&mut self, range: RangeInclusive<i64>) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let count = (range.end() - range.start() + 1) as u64;
        range.start() + (self.0 % count) as i64
    }
}

/// The shift of each track's last sample in each piece, by which time what
/// the first ones had to give way for is made up for. `None` where the piece
/// does not have the track.
type Settled = Vec<[Option<f64>; 2]>;

/// Joins a stream laid out like this, each piece a file of its own, and
/// checks that **every sample** of the picture is as far from every sample of
/// the sound in its piece as in the input, to within one frame. `holds` says
/// whether a piece has a track.
fn in_step(
    name: &str,
    made: &Stream,
    layout: Layout,
    holds: impl Fn(usize, u32) -> bool,
) -> (Joined, Settled) {
    let mut stream = made.clone();
    stream.lay_out(layout, holds);
    let firsts = firsts(&stream);
    let joined = join(&format!("{name}-{layout:?}"), &stream);
    let shifts = joined.shifts();
    let settled = firsts.windows(2).enumerate().map(|(piece, ends)| {
        let of = |track: usize| &shifts[track][ends[0][track]..ends[1][track]];
        let [picture, sound] = [of(0), of(1)];
        for picture in picture {
            for sound in sound {
                let apart = sound - picture;
                assert!(
                    apart.abs() < ONE_FRAME,
                    "{name}, {layout:?}, piece {piece}: {apart} s apart"
                );
            }
        }
        [picture.last().copied(), sound.last().copied()]
    });
    let settled = settled.collect();
    (joined, settled)
}

/// Makes a stream in which each piece starts `steps(piece, track)`
/// milliseconds from the end of the one before it, joins it in every
/// layout, and checks that picture and sound are in step in every piece.
fn stays_in_step(name: &str, pieces: usize, steps: impl Fn(usize, u32) -> i64) {
    // Far enough in that no step leads to before zero.
    let start = 1000 * 1000;
    let moved = |piece: usize, track| start + (1..=piece).map(|n| steps(n, track)).sum::<i64>();
    let mut made = stream(pieces, everywhere);
    let times: Vec<[i64; 2]> = (0..pieces)
        .map(|piece| [moved(piece, PICTURE), moved(piece, SOUND)])
        .collect();
    made.retime(|piece, track, time| time + ticks(track, times[piece][track as usize - 1]));
    for layout in Layout::ALL {
        in_step(name, &made, layout, |_, _| true);
    }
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
fn steps_of_any_size_keep_picture_and_sound_in_step() {
    let mut random = Random::new();
    for (name, range, pieces) in [
        ("around-rounding", -55..=-45, 300),
        ("larger", -200..=-51, 300),
        ("around-overlap", -1005..=-995, 100),
        ("around-hole", 9990..=10_010, 60),
        ("mixed", -1500..=1500, 200),
    ] {
        // Both tracks step together, but for a few milliseconds.
        let steps: Vec<[i64; 2]> = (0..pieces)
            .map(|_| {
                let step = random.next(range.clone());
                [step, step + random.next(-3..=3)]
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
    for back in [500, 940, 1200, 1400, 1440, 1480, 1700, 2400] {
        let mut stream = stream(12, everywhere);
        stream.retime(|piece, track, time| {
            time + ticks(track, 5000 - if piece >= 5 { back } else { 0 })
        });
        for layout in Layout::ALL {
            in_step(
                &format!("comes-back-{back}"),
                &stream,
                layout,
                |piece, track| track == PICTURE || !(2..5).contains(&piece),
            );
        }
    }
}

/// What the clock does where a piece starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// It goes on this many milliseconds from the end of the piece before.
    By(i64),
    /// It is back at zero.
    ToZero,
}

/// A stream with one clock for picture and sound, as its pieces show it.
struct Clocked {
    /// When the picture of each piece starts, in milliseconds.
    starts: Vec<i64>,
    /// How much later than the picture the sound starts, everywhere.
    offset: i64,
}

impl Clocked {
    fn new(offset: i64, steps: &[Step]) -> Self {
        // No track starts before zero.
        let zero = (-offset).max(0);
        let mut starts: Vec<i64> = vec![100_000];
        for step in &steps[1..] {
            let goes_on = starts[starts.len() - 1] + 480;
            starts.push(match step {
                Step::By(step) => (goes_on + step).max(zero),
                Step::ToZero => zero,
            });
        }
        Self { starts, offset }
    }

    /// Joins the stream and checks that every sample is in step, that a
    /// piece keeps its time when the clock did not break before it, and that
    /// it follows on when it did. `made` is a stream of as many pieces or more.
    fn join(&self, name: &str, made: &Stream, layout: Layout, holds: impl Fn(usize, u32) -> bool) {
        let mut stream = made.clone();
        stream.pieces.truncate(self.starts.len());
        stream.retime(|piece, track, time| {
            let offset = if track == SOUND { self.offset } else { 0 };
            time + ticks(track, self.starts[piece] - 480 * piece as i64 + offset)
        });
        let (_, settled) = in_step(name, &stream, layout, holds);
        let shifts: Vec<f64> = settled
            .iter()
            .map(|[picture, sound]| picture.or(*sound).expect("a track"))
            .collect();
        for piece in 1..shifts.len() {
            let step = self.starts[piece] - self.starts[piece - 1] - 480;
            let moved = shifts[piece] - shifts[piece - 1];
            let what = format!("{name}, {layout:?}, piece {piece}, {step} ms: moved {moved} s");
            if (-50..=10_000).contains(&step) {
                assert!(moved.abs() < 2.0 * EXACT, "{what}");
            } else {
                // One of the tracks follows on. The other may have ended
                // before it by the offset and a packet.
                let pause = moved + step as f64 / 1000.0;
                let most = self.offset.abs() as f64 / 1000.0 + ONE_PACKET + EXACT;
                assert!((-EXACT..most).contains(&pause), "{what}");
            }
        }
    }
}

/// How much later than the picture the sound starts, in milliseconds.
const OFFSETS: [i64; 7] = [-400, -300, -40, 0, 200, 250, 300];

/// What can happen between two pieces.
const STEPS: [(&str, Step); 6] = [
    ("steady", Step::By(0)),
    ("small", Step::By(-30)),
    ("back", Step::By(-900)),
    ("zero", Step::ToZero),
    ("hole", Step::By(5000)),
    ("jump", Step::By(20_000)),
];

#[test]
fn sound_with_a_constant_offset_keeps_it_over_any_step() {
    const PIECES: usize = 8;
    let made = stream(PIECES, everywhere);
    let mut cases = Vec::new();
    for offset in OFFSETS {
        for (what, step) in STEPS {
            for (when, at) in [("once", 4..5), ("always", 1..PIECES)] {
                let steps: Vec<Step> = (0..PIECES)
                    .map(|piece| {
                        if at.contains(&piece) {
                            step
                        } else {
                            Step::By(0)
                        }
                    })
                    .collect();
                for layout in Layout::ALL {
                    let name = format!("offset-{offset}-{what}-{when}");
                    cases.push((name, Clocked::new(offset, &steps), layout));
                }
            }
        }
    }
    each(&cases, |(name, clocked, layout)| {
        clocked.join(name, &made, *layout, |_, _| true);
    });
}

#[test]
fn a_piece_without_one_track_changes_nothing() {
    const PIECES: usize = 8;
    let made = stream(PIECES, everywhere);
    let mut cases = Vec::new();
    // The piece without the track is the first, the one before the step, the
    // one with it, and the one after it.
    for (without, missing) in [PICTURE, SOUND]
        .into_iter()
        .flat_map(|track| [0, 3, 4, 5].map(|piece| (track, piece)))
    {
        for offset in OFFSETS {
            for (what, step) in STEPS {
                let steps: Vec<Step> = (0..PIECES)
                    .map(|piece| if piece == 4 { step } else { Step::By(0) })
                    .collect();
                let name = format!("without-{without}-{missing}-{offset}-{what}");
                cases.push((name, Clocked::new(offset, &steps), (missing, without)));
            }
        }
    }
    each(&cases, |(name, clocked, lacks)| {
        clocked.join(name, &made, Layout::Apart, |piece, track| {
            (piece, track) != *lacks
        });
    });
}

#[test]
fn a_thousand_random_streams_stay_in_step() {
    const MOST: usize = 10;
    let made = stream(MOST, everywhere);
    let mut random = Random::new();
    let mut cases = Vec::new();
    for number in 0..1000 {
        let pieces = random.next(3..=MOST as i64) as usize;
        let steps: Vec<Step> = (0..pieces)
            .map(|_| match random.next(0..=7) {
                0..=2 => Step::By(0),
                3 => Step::By(random.next(-45..=45)),
                4 => Step::By(random.next(-5000..=-60)),
                5 => Step::ToZero,
                6 => Step::By(random.next(100..=9000)),
                _ => Step::By(random.next(11_000..=60_000)),
            })
            .collect();
        // Which track a piece lacks. Two pieces in a row that have no track
        // in common say nothing about the clock between them.
        let mut lacks: Vec<Option<u32>> = Vec::new();
        for _ in 0..pieces {
            let before = lacks.last().copied().flatten();
            lacks.push(match random.next(0..=9) {
                0 if before != Some(SOUND) => Some(PICTURE),
                1 if before != Some(PICTURE) => Some(SOUND),
                _ => None,
            });
        }
        let offset = random.next(-400..=300);
        let layout = Layout::ALL[random.next(0..=3) as usize];
        let name = format!("random-{number}");
        cases.push((name, Clocked::new(offset, &steps), layout, lacks));
    }
    each(&cases, |(name, clocked, layout, lacks)| {
        clocked.join(name, &made, *layout, |piece, track| {
            lacks[piece] != Some(track)
        });
    });
}

#[test]
fn several_fragments_in_a_file_with_a_steady_clock_are_exact() {
    const PIECES: usize = 9;
    let made = stream(PIECES, everywhere);
    for offset in OFFSETS {
        for layout in Layout::ALL {
            // All pieces in one file, and three in each file.
            for pieces in [PIECES, 3] {
                let mut stream = made.clone();
                stream.lay_out(layout, |_, _| true);
                stream.retime(|_, track, time| {
                    time + ticks(track, 5000 + if track == SOUND { offset } else { 0 })
                });
                stream.in_files_of(pieces);
                let name = format!("steady-{offset}-{layout:?}-{pieces}");
                let joined = join(&name, &stream);
                for (got, want) in joined.output.tracks.iter().zip(&joined.input.tracks) {
                    let first = want.samples[0].dts;
                    for (got, want) in got.samples.iter().zip(&want.samples) {
                        assert_eq!(got.dts, want.dts - first, "{name}");
                        assert_eq!(got.duration, want.duration, "{name}");
                    }
                }
                let shifts = joined.shifts().concat();
                for shift in &shifts {
                    assert!((shift - shifts[0]).abs() < EXACT, "{name}: {shift}");
                }
            }
        }
    }
}

#[test]
fn a_break_between_files_of_several_fragments_is_closed_up() {
    // Three files of three pieces each. The clock is back at zero in the
    // second and half a minute further in the third.
    let made = stream(9, everywhere);
    for offset in OFFSETS {
        for layout in Layout::ALL {
            let mut stream = made.clone();
            stream.lay_out(layout, |_, _| true);
            stream.retime(|piece, track, time| {
                let start = [5000, 400 - 3 * 480, 30_000][piece / 3];
                time + ticks(track, start + if track == SOUND { offset } else { 0 })
            });
            let firsts = firsts(&stream);
            stream.in_files_of(3);
            let name = format!("files-{offset}-{layout:?}");
            let [picture, sound] = join(&name, &stream).shifts();
            for file in 0..3 {
                let [from, to] = [firsts[3 * file], firsts[3 * file + 3]];
                let wanted = picture[from[0]];
                for shift in picture[from[0]..to[0]].iter().chain(&sound[from[1]..to[1]]) {
                    assert!((shift - wanted).abs() < EXACT, "{name}, {file}: {shift}");
                }
            }
        }
    }
}

/// Runs an operation that must be refused because the times inside `file`
/// start again, and checks that the folder is as it was, an older output in
/// it included.
fn starts_again(op: MediaOp, dir: &Path, file: &Path) {
    let out = dir.join("out.mp4");
    fs::write(&out, b"an older download").expect("write");
    let before = listing(dir);
    let error = support::run(op).expect_err("refused");
    let MediaError::InputUnfit { path, reason, .. } = &error else {
        panic!("expected an unfit input, got {error:?}");
    };
    assert_eq!(path, file);
    assert!(
        reason.contains("the times inside it start again"),
        "{reason}"
    );
    assert_eq!(listing(dir), before);
    assert_eq!(fs::read(&out).expect("read"), b"an older download");
}

#[test]
fn a_file_whose_clock_starts_again_inside_is_refused() {
    let mp4 = Container::Mp4;
    let streams = || vec![h264(mp4), aac(mp4)];
    let made = stream(9, everywhere);
    for layout in Layout::ALL {
        for (what, restarts) in [
            ("both", &[PICTURE, SOUND][..]),
            ("picture", &[PICTURE]),
            ("sound", &[SOUND]),
        ] {
            // The fifth piece starts the clock again, or steps back a second.
            for (how, back) in [("zero", 4 * 480), ("second", 1000)] {
                let mut stream = made.clone();
                stream.lay_out(layout, |_, _| true);
                stream.retime(|piece, track, time| {
                    let restarted = piece >= 4 && restarts.contains(&track);
                    time - ticks(track, if restarted { back } else { 0 })
                });
                let dir = support::scratch(&format!("inside-{what}-{how}-{layout:?}"));
                let whole = dir.join("whole.mp4");
                fs::write(&whole, stream.as_one_file()).expect("write");

                // In the second of three files, and in the only one.
                for pieces in [3, 9] {
                    let mut stream = stream.clone();
                    stream.in_files_of(pieces);
                    let paths = stream.write(&dir);
                    let op = MediaOp::JoinSegments {
                        init: Some(paths[0].clone()),
                        segments: paths[1..].to_vec(),
                        streams: streams(),
                        out: Output::new(dir.join("out.mp4"), mp4),
                    };
                    starts_again(op, &dir, &paths[1 + 4 / pieces]);
                }

                let input = || Input::new(whole.clone(), streams());
                let out = || Output::new(dir.join("out.mp4"), mp4);
                let remux = MediaOp::Remux {
                    input: input(),
                    out: out(),
                };
                starts_again(remux, &dir, &whole);
                let sound = support::place("aac.m4a", &dir).expect("place");
                let merge = MediaOp::Merge {
                    video: Input::new(whole.clone(), vec![h264(mp4)]),
                    audio: vec![Input::new(sound, vec![aac(Container::M4a)])],
                    subtitles: vec![],
                    out: out(),
                };
                starts_again(merge, &dir, &whole);

                // Taking the sound out, only the sound counts.
                let extract = MediaOp::ExtractAudio {
                    input: input(),
                    out: Output::new(dir.join("out.mp4"), Container::M4a),
                    convert: None,
                };
                if restarts.contains(&SOUND) {
                    starts_again(extract, &dir, &whole);
                } else {
                    support::run(extract).expect("the sound is whole");
                }
            }
        }
    }
}

/// The pictures of each piece of a transport stream. The pieces start at a
/// key picture. In the one with HEVC some that are stored after it are shown
/// before it.
fn pictures_of(fixture: &str) -> [Range<usize>; 3] {
    match fixture {
        "hevc" => [0..22, 22..47, 47..75],
        _ => [0..25, 25..50, 50..75],
    }
}

/// Joins changed pieces of a transport stream and says how much later than
/// in the origin each sample is shown, picture by picture and sound by
/// sound. `pictures` and `sounds` are the samples that have to be there.
fn moved(
    name: &str,
    (fixture, pieces): (&str, &Pieces),
    pictures: Range<usize>,
    sounds: Range<usize>,
) -> [Vec<f64>; 2] {
    let dir = support::scratch(&format!("{name}-{fixture}"));
    let output = pieces.join(&dir).expect("joined");
    let (got, want) = (read(&output.path).expect("read back"), ts::origin(fixture));
    [
        (got.video(), want.video(), pictures),
        (got.audio(), want.audio(), sounds),
    ]
    .map(|(got, want, which)| {
        ts::same_samples(got, want, which.clone(), name);
        ts::shifts(got, want, which)
    })
}

#[test]
fn the_clock_of_a_transport_stream_may_turn_over() {
    for fixture in ["h264", "plain", "hevc"] {
        // The first time of the fixtures is 1.4 s. The turn comes in the
        // middle of the stream, between two pieces, and between the time a
        // picture is decoded and the time it is shown.
        for before in [2.9, 2.4, 1.48, 1.44] {
            let by = ts::TURN - (before * ts::SECOND as f64) as i64;
            let mut pieces = Pieces::of(fixture);
            pieces.retime(|_, time| time + by);
            let name = format!("ts-turn-{before}");
            let shifts = moved(&name, (fixture, &pieces), 0..75, 0..131).concat();
            for shift in &shifts {
                assert!((shift - shifts[0]).abs() < EXACT, "{name}: {shift}");
            }
        }
    }
}

#[test]
fn a_transport_stream_whose_clock_breaks_between_pieces_stays_in_step() {
    let hour = 3600 * ts::SECOND;
    // How far each piece is moved: ahead, back to where it started, over the
    // turn of the clock, and far more than half a turn.
    let cases = [
        [0, hour, 2 * hour],
        [hour, 0, 5 * hour],
        [0, -ts::SECOND, -2 * ts::SECOND],
        [20 * hour, 0, 26 * hour],
        [0, 14 * hour, 0],
    ];
    for fixture in ["h264", "plain", "hevc"] {
        for (number, by) in cases.iter().enumerate() {
            let mut pieces = Pieces::of(fixture);
            pieces.retime(|piece, time| time + by[piece]);
            let name = format!("ts-break-{number}");
            let [picture, sound] = moved(&name, (fixture, &pieces), 0..75, 0..131);
            // The sound starts a packet before the picture, and the pieces
            // start with the pictures' second.
            for (piece, pictures) in pictures_of(fixture).into_iter().enumerate() {
                let shift = picture[pictures.start];
                for other in &picture[pictures] {
                    assert!(
                        (other - shift).abs() < EXACT,
                        "{name}: {other}, not {shift}"
                    );
                }
                // Closed up, with no more than what one track runs over the
                // other left between.
                assert!((shift - picture[0]).abs() < 0.1, "{name}: moved by {shift}");
                // Sound from well inside the piece.
                let at = |second: f64| (second * 44_100.0 / 1024.0) as usize;
                let inside = at(piece as f64 + 0.2)..at(piece as f64 + 0.8);
                for other in &sound[inside] {
                    assert!(
                        (other - shift).abs() < EXACT,
                        "{name}: sound {other}, picture {shift}"
                    );
                }
            }
        }
    }
}

/// Pictures at a steady pace of 25 a second from `from` to `to` seconds.
fn moving(from: f64, to: f64) -> Vec<f64> {
    let count = ((to - from) * 25.0).round() as u32;
    (0..count).map(|at| from + f64::from(at) / 25.0).collect()
}

/// Pictures that stand for long, one every so many seconds.
fn standing(count: u32, seconds: f64) -> Vec<f64> {
    (0..count).map(|at| f64::from(at) * seconds).collect()
}

/// How long before the pictures that belong to it sound is written, in
/// seconds. An encoder that waits for many pictures before it gives out the
/// first has all the sound up to there written before.
const AHEADS: [f64; 7] = [-0.7, 0.0, 0.7, 10.0, 20.0, 30.0, 1000.0];

#[test]
fn pictures_of_a_transport_stream_may_stand_for_long() {
    let cases = [
        // One in the middle, and two.
        [moving(0.0, 1.0), vec![16.02], moving(28.06, 29.0)].concat(),
        [moving(0.0, 1.0), vec![16.02, 28.02], moving(40.06, 41.0)].concat(),
        // One at the start, one at the end, and one that stands for minutes.
        [vec![0.0], moving(12.0, 13.0)].concat(),
        [moving(0.0, 1.0), vec![14.0]].concat(),
        [moving(0.0, 1.0), vec![200.0], moving(420.0, 421.0)].concat(),
        // Nothing else.
        standing(2, 12.0),
        standing(6, 12.0),
        standing(6, 10.4),
        standing(6, 9.0),
        standing(12, 10.0),
        standing(4, 75.0),
        vec![0.0, 11.0, 40.0, 52.5, 130.0, 141.0],
    ];
    let cases: Vec<(usize, Vec<f64>)> = cases.into_iter().enumerate().collect();
    each(&cases, |(number, pictures)| {
        let end = pictures.last().expect("a picture") + 12.0;
        for (at, ahead) in AHEADS.into_iter().enumerate() {
            let early = at % 2 == 0;
            // Cut at every picture, in pieces as they usually are, and whole.
            for long in [0.01, 10.0, f64::MAX] {
                for fixture in ["plain", "h264", "hevc"] {
                    let name = format!("{fixture} {number}, {ahead}, {long}, {early}");
                    let pieces = Pieces::led(fixture, pictures, end, ahead, long, early);
                    let dir = support::scratch(&format!("ts-still-{number}"));
                    let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
                    let got = read(&output.path).expect("read back");
                    let sound = got.audio().shown();
                    for (number, at) in sound.iter().enumerate() {
                        let due = sound[0] + number as f64 * ONE_PACKET;
                        assert!((at - due).abs() < EXACT, "{name}: sound {number} at {at}");
                    }
                    let mut shown = got.video().shown();
                    shown.sort_by(f64::total_cmp);
                    assert_eq!(shown.len(), pictures.len(), "{name}");
                    for (got, want) in shown.iter().zip(pictures) {
                        let got = got - sound[0];
                        assert!((got - want).abs() < EXACT, "{name}: {got}, not {want}");
                    }
                }
            }
        }
    });
}

#[test]
fn a_clock_that_breaks_between_pictures_that_stand_for_long_is_closed_up() {
    let pictures = standing(6, 12.0);
    for ahead in [-0.7, 0.0, 0.7] {
        for by in [-1.0, 3600.0, -4000.0] {
            let mut pieces = Pieces::paced("plain", &pictures, 72.0, ahead, 10.0);
            pieces.retime(|piece, time| {
                let hours = 5000 * ts::SECOND;
                time + hours
                    + if piece >= 3 {
                        (by * ts::SECOND as f64) as i64
                    } else {
                        0
                    }
            });
            let dir = support::scratch("ts-still-break");
            let output = pieces.join(&dir).expect("joined");
            let shown = read(&output.path).expect("read back").video().shown();
            for (got, want) in shown.iter().zip(&pictures) {
                // What the sound is ahead is all that may be left out or in.
                assert!((got - want).abs() < 1.5, "{ahead}, {by}: {shown:?}");
            }
        }
    }
}

/// A part of a stream with a clock of its own.
struct Clip {
    /// When its pictures are shown, in seconds from its start, and when its
    /// sound ends.
    pictures: Vec<f64>,
    end: f64,
    /// What its clock says at its start, in seconds.
    clock: f64,
    /// How long its pieces are.
    long: f64,
    /// How long before the pictures that belong to it the sound is written.
    ahead: f64,
    /// Whether the first picture is decoded whole pictures early.
    early: bool,
}

/// Clips one after the other, and how many frames of sound each has.
fn pieces_of(fixture: &str, clips: &[Clip]) -> (Pieces, Vec<usize>) {
    let mut pieces = Vec::new();
    let mut sounds = Vec::new();
    for clip in clips {
        let Clip {
            pictures,
            end,
            clock,
            long,
            ahead,
            early,
        } = clip;
        let mut made = Pieces::led(fixture, pictures, *end, *ahead, *long, *early);
        // The clock of an encoder says this when the first is decoded.
        let start = match early {
            true => made.starts().min(2 * ts::SECOND),
            false => 2 * ts::SECOND,
        };
        let by = (clock * ts::SECOND as f64).round() as i64 - start;
        made.retime(|_, time| time + by);
        sounds.push(made.sounds());
        pieces.extend(made.0);
    }
    (Pieces(pieces), sounds)
}

/// Joins clips, one after the other, and says how far off each picture is.
/// That is how much further it is from the first sound of its clip than it
/// was there.
fn off(name: &str, fixture: &str, clips: &[Clip]) -> Vec<(f64, f64)> {
    let (pieces, sounds) = pieces_of(fixture, clips);
    off_in(name, &pieces, sounds, clips)
}

/// The same of clips that are pieces already.
fn off_in(name: &str, pieces: &Pieces, sounds: Vec<usize>, clips: &[Clip]) -> Vec<(f64, f64)> {
    let dir = support::scratch(name);
    let output = pieces.join(&dir);
    let output = output.unwrap_or_else(|e| panic!("{name}: {e}"));
    let got = read(&output.path).expect("read back");
    std::fs::remove_dir_all(&dir).expect("clean up");
    let (pictures, sound) = (got.video().shown(), got.audio().shown());
    let count: usize = clips.iter().map(|clip| clip.pictures.len()).sum();
    assert_eq!(pictures.len(), count, "{name}");
    assert_eq!(sound.len(), sounds.iter().sum::<usize>(), "{name}");
    let (mut pictures, mut sound) = (&pictures[..], &sound[..]);
    let (mut all, mut ended) = (Vec::new(), 0.0);
    for (clip, sounds) in clips.iter().zip(sounds) {
        let (mine, after) = pictures.split_at(clip.pictures.len());
        let (heard, later) = sound.split_at(sounds);
        (pictures, sound) = (after, later);
        for (number, at) in heard.iter().enumerate() {
            let due = heard[0] + number as f64 * ONE_PACKET;
            assert!((at - due).abs() < 0.1, "{name}: sound {number} at {at}");
        }
        // A clock that jumps ahead by less than ten seconds leaves a hole.
        assert!(
            (heard[0] - ended).abs() < 10.0 + 0.8,
            "{name}: {} at {ended}",
            heard[0]
        );
        ended = heard[sounds - 1] + ONE_PACKET;
        let mut mine = mine.to_vec();
        mine.sort_by(f64::total_cmp);
        let wanted = clip.pictures.iter().zip(mine);
        all.extend(wanted.map(|(want, got)| (*want, got - heard[0] - want)));
    }
    all
}

/// Joins pictures shown at these times, with no sound, and says when each is
/// shown. The first is shown when the file starts, and none before it.
fn alone(name: &str, fixture: &str, pictures: &[f64], long: f64) -> Vec<f64> {
    let pieces = Pieces::paced(fixture, pictures, 0.0, 0.0, long);
    let dir = support::scratch(name);
    let output = pieces.join_silent(&dir);
    let output = output.unwrap_or_else(|e| panic!("{name}: {e}"));
    let got = read(&output.path).expect("read back");
    std::fs::remove_dir_all(&dir).expect("clean up");
    let shown = got.video().shown();
    assert_eq!(shown.len(), pictures.len(), "{name}");
    assert!(shown[0].abs() < EXACT, "{name}: {}", shown[0]);
    assert!(shown.iter().all(|at| *at >= shown[0]), "{name}: {shown:?}");
    shown
}

#[test]
fn a_gap_between_pictures_alone_is_closed_up_and_leaves_them_in_order() {
    let paces = [
        vec![0.0, 0.04, 32.04],
        vec![0.0, 12.0, 28.0, 37.6, 50.0, 62.0],
        standing(12, 12.0),
        [moving(0.0, 1.0), moving(20.0, 21.0), moving(50.0, 52.0)].concat(),
    ];
    for (number, pictures) in paces.iter().enumerate() {
        for (long, each) in [(0.001, "one"), (5.0, "some"), (f64::MAX, "all")] {
            for fixture in ["plain", "h264", "hevc"] {
                let name = format!("ts-alone-{number}-{each}-{fixture}");
                let shown = alone(&name, fixture, pictures, long);
                let mut sorted = shown.clone();
                sorted.sort_by(f64::total_cmp);
                let steps = sorted.windows(2).zip(pictures.windows(2));
                for (got, want) in steps {
                    let (got, want) = (got[1] - got[0], want[1] - want[0]);
                    assert!(got > EXACT, "{name}: {shown:?}");
                    // In one file nothing is closed up, and where a picture is
                    // still to be shown there is no gap.
                    let is_held = (got - want).abs() < EXACT;
                    let may_close = fixture == "plain" && long < 9.0 && want > 10.0;
                    assert!(is_held || (may_close && got < 0.1), "{name}: {shown:?}");
                    assert!(!(is_held && may_close), "{name}: {shown:?}");
                }
            }
        }
    }
}

/// Joins clips and checks that no picture is out of step.
fn stay_in_step(name: &str, fixture: &str, clips: &[Clip]) {
    for (at, off) in off(name, fixture, clips) {
        assert!(
            off.abs() < 0.1,
            "{name}: the picture at {at} is off by {off}"
        );
    }
}

#[test]
fn a_clip_that_starts_with_a_still_picture_is_in_step() {
    let mut cases = Vec::new();
    for first in [6.0, 10.0, 15.0, 20.0] {
        for still in [11.0, 12.0, 15.0, 20.0, 25.0] {
            for fixture in ["plain", "h264", "hevc"] {
                for ahead in [-0.5, 0.0, 0.5, 10.0, 30.0] {
                    for early in [false, true] {
                        cases.push((first, still, fixture, ahead, early));
                    }
                }
            }
        }
    }
    each(&cases, |(first, still, fixture, ahead, early)| {
        for long in [6.0, f64::MAX] {
            let name = format!(
                "ts-clips-{fixture}-{first}-{still}-{ahead}-{}-{early}",
                long < 9.0
            );
            let clip = |pictures, end| Clip {
                pictures,
                end,
                clock: 1.4,
                long,
                ahead: *ahead,
                early: *early,
            };
            let second = [vec![0.0], moving(*still, still + 8.0)].concat();
            let clips = [clip(moving(0.0, *first), *first), clip(second, still + 8.0)];
            stay_in_step(&name, fixture, &clips);
        }
    });
}

#[test]
fn slides_whose_sound_is_written_long_before_them_are_in_step() {
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for ahead in AHEADS {
            for early in [false, true] {
                for seconds in [10.0, 15.0, 30.0] {
                    for count in 1..=4 {
                        cases.push((fixture, ahead, early, seconds, count));
                    }
                }
            }
        }
    }
    each(&cases, |(fixture, ahead, early, seconds, count)| {
        let clip = |pictures, end, clock| Clip {
            pictures,
            end,
            clock,
            long: 6.0,
            ahead: *ahead,
            early: *early,
        };
        let slides = |clock| {
            clip(
                standing(*count, *seconds),
                f64::from(*count) * seconds,
                clock,
            )
        };
        let moves = |clock| clip(moving(0.0, 6.0), 6.0, clock);
        for (place, clips) in [
            ("alone", vec![slides(1.4)]),
            ("after", vec![moves(1.4), slides(1.4)]),
            ("before", vec![slides(600.0), moves(1.4)]),
            ("around", vec![slides(1.4), moves(1.4), slides(1.4)]),
        ] {
            let name = format!("ts-slides-{fixture}-{ahead}-{early}-{seconds}-{count}-{place}");
            stay_in_step(&name, fixture, &clips);
        }
    });
}

#[test]
fn a_clock_that_goes_back_between_still_pictures_moves_none_of_them() {
    let mut cases = Vec::new();
    for back in (1..=12).chain((15..=60).step_by(5)) {
        for fixture in ["plain", "h264", "hevc"] {
            for seconds in [11.0, 12.0, 15.0, 20.0, 30.0] {
                for ahead in [-0.5, 0.0, 0.5] {
                    cases.push((f64::from(back), fixture, ahead, seconds, false));
                }
            }
            for (ahead, early) in [(0.0, true), (20.0, false), (20.0, true)] {
                for seconds in [12.0, 20.0] {
                    cases.push((f64::from(back), fixture, ahead, seconds, early));
                }
            }
        }
    }
    each(&cases, |(back, fixture, ahead, seconds, early)| {
        let name = format!("ts-back-{fixture}-{back}-{ahead}-{seconds}-{early}");
        let clip = |clock| Clip {
            pictures: standing(6, *seconds),
            end: 6.0 * seconds,
            clock,
            long: 10.0,
            ahead: *ahead,
            early: *early,
        };
        let first = clip(100.0);
        let second = clip(100.0 + first.end - back);
        stay_in_step(&name, fixture, &[first, second]);
    });
}

/// How long a clip on a clock of its own has to be, in seconds, for its place
/// to be told from an overlap.
const LEAST: f64 = 3.0;

#[test]
fn clips_of_any_pace_and_on_any_clock_stay_in_step() {
    let mut random = Random::new();
    let mut cases = Vec::new();
    for number in 0..1500 {
        let mut clock = random.next(0..=100_000) as f64 / 1000.0;
        let clips: Vec<Clip> = (0..random.next(2..=4))
            .map(|_| {
                // Runs of moving pictures and some that stand, at most as long
                // as this.
                let longest = [40, 500, 3000, 12_000, 30_000][random.next(0..=4) as usize];
                let (mut pictures, mut at) = (Vec::new(), 0);
                for _ in 0..random.next(1..=8) {
                    let count = [1, 2, 5, 30][random.next(0..=3) as usize];
                    for _ in 0..count {
                        pictures.push(at as f64 / 1000.0);
                        at += 40;
                    }
                    at += random.next(0..=longest);
                }
                let end = (at as f64 / 1000.0 + 0.5).max(LEAST);
                let clip = Clip {
                    pictures,
                    end,
                    clock,
                    long: [2.0, 6.0, 10.0, f64::MAX][random.next(0..=3) as usize],
                    ahead: match random.next(0..=2) {
                        0 => random.next(1000..=40_000) as f64 / 1000.0,
                        _ => random.next(-700..=700) as f64 / 1000.0,
                    },
                    early: random.next(0..=1) == 0,
                };
                // Back by a little or more, or to anywhere.
                clock = match random.next(0..=2) {
                    0 => clip.clock,
                    1 => (clock + end - random.next(1500..=60_000) as f64 / 1000.0).max(0.0),
                    _ => random.next(0..=4_000_000) as f64 / 1000.0,
                };
                clip
            })
            .collect();
        let fixture = ["plain", "h264", "hevc"][number % 3];
        cases.push((number, fixture, clips));
    }
    each(&cases, |(number, fixture, clips)| {
        stay_in_step(&format!("ts-any-{number}-{fixture}"), fixture, clips);
    });
}

/// The same for clips that have all sound of a piece in one PES packet.
fn stay_in_step_gathered(name: &str, fixture: &str, clips: &[Clip]) {
    let (mut pieces, sounds) = pieces_of(fixture, clips);
    pieces.gather_sound();
    for (at, off) in off_in(name, &pieces, sounds, clips) {
        assert!(
            off.abs() < 0.1,
            "{name}: the picture at {at} is off by {off}"
        );
    }
}

#[test]
fn a_clip_with_its_sound_in_one_packet_stays_with_it() {
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for seconds in [0.2, 0.5, 1.0, 2.0, 4.0, 6.0] {
            for clock in [1.4, 30.0, 51.4, 4000.0] {
                for early in [false, true] {
                    cases.push((fixture, seconds, clock, early));
                }
            }
        }
    }
    each(&cases, |(fixture, seconds, clock, early)| {
        let clip = |length, clock| Clip {
            pictures: moving(0.0, length),
            end: length,
            clock,
            long: if length < 6.0 { f64::MAX } else { 2.0 },
            ahead: 0.0,
            early: *early,
        };
        let short = || clip(*seconds, *clock);
        for (place, clips) in [
            ("before", vec![short(), clip(6.0, 1.4)]),
            ("after", vec![clip(6.0, 1.4), short()]),
            (
                "between",
                vec![clip(6.0, 1.4), short(), clip(6.0, 7.4), clip(6.0, 13.4)],
            ),
            // The main clip has gone on in the meantime.
            (
                "instead",
                vec![clip(6.0, 1.4), short(), clip(6.0, 7.4 + seconds)],
            ),
            ("twice", vec![short(), short(), clip(6.0, 1.4)]),
        ] {
            let name = format!("ts-one-{fixture}-{seconds}-{clock}-{early}-{place}");
            stay_in_step_gathered(&name, fixture, &clips);
        }
    });
}

#[test]
fn clips_with_their_sound_in_one_packet_stay_in_step_on_any_clock() {
    let mut random = Random::new();
    let mut cases = Vec::new();
    for number in 0..1500 {
        let mut ended = f64::MAX;
        let clips: Vec<Clip> = (0..random.next(2..=4))
            .map(|_| {
                let length = random.next(1..=8) as f64;
                let mut clock = 1.4;
                // No overlap of a second or so, which can't be told from one
                // clock.
                while clock == 1.4 || (clock - ended).abs() < 1.5 {
                    clock = random.next(0..=100_000) as f64 / 1000.0;
                    if random.next(0..=1) == 0 && (1.4 - ended).abs() > 1.5 {
                        clock = 1.4;
                        break;
                    }
                }
                ended = clock + length;
                Clip {
                    pictures: moving(0.0, length),
                    end: length,
                    clock,
                    long: [2.0, 6.0, f64::MAX][random.next(0..=2) as usize],
                    ahead: random.next(-500..=500) as f64 / 1000.0,
                    early: random.next(0..=1) == 0,
                }
            })
            .collect();
        let fixture = ["plain", "h264", "hevc"][number % 3];
        cases.push((number, fixture, clips));
    }
    each(&cases, |(number, fixture, clips)| {
        stay_in_step_gathered(&format!("ts-one-any-{number}"), fixture, clips);
    });
}

#[test]
fn clips_whose_clocks_go_round_the_circle_follow_on_from_each_other() {
    // The circle is 95443.7 s. From the first to the second and on to the third
    // is less than half of it each time, and together more.
    let clocks = [
        [50_122.8, 79.1, 20_000.0],
        [1.4, 40_000.0, 80_000.0],
        [80_000.0, 40_000.0, 1.4],
        [30_000.0, 95_440.0, 60_000.0],
    ];
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for (number, clocks) in clocks.into_iter().enumerate() {
            for seconds in [0.2, 2.0, 8.0] {
                for ahead in [-0.5, 0.0, 0.5] {
                    cases.push((fixture, number, clocks, seconds, ahead));
                }
            }
        }
    }
    each(&cases, |(fixture, number, clocks, seconds, ahead)| {
        let clip = |clock, length, long| Clip {
            pictures: moving(0.0, length),
            end: length,
            clock,
            long,
            ahead: *ahead,
            early: false,
        };
        let clips = [
            clip(clocks[0], 6.0, 2.0),
            clip(clocks[1], *seconds, f64::MAX),
            clip(clocks[2], 6.0, 2.0),
        ];
        // The sound of the one in the middle in one PES packet, or of all.
        for gathers in [1..2, 0..3] {
            let mut pieces = Vec::new();
            let mut sounds = Vec::new();
            for (at, clip) in clips.iter().enumerate() {
                let (mut made, sound) = pieces_of(fixture, std::slice::from_ref(clip));
                if gathers.contains(&at) {
                    made.gather_sound();
                }
                pieces.extend(made.0);
                sounds.extend(sound);
            }
            let name = format!("ts-circle-{fixture}-{number}-{seconds}-{ahead}-{gathers:?}");
            for (at, off) in off_in(&name, &Pieces(pieces), sounds, &clips) {
                assert!(
                    off.abs() < 0.1,
                    "{name}: the picture at {at} is off by {off}"
                );
            }
        }
    });
}

#[test]
fn a_wrong_time_of_sound_in_one_packet_moves_only_that() {
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for early in [false, true] {
            for long in [2.0, f64::MAX] {
                for clock in [1.4, 60.0] {
                    cases.push((fixture, early, long, clock));
                }
            }
        }
    }
    each(&cases, |(fixture, early, long, clock)| {
        let clip = |clock| Clip {
            pictures: moving(0.0, 6.0),
            end: 6.0,
            clock,
            long: *long,
            ahead: 0.0,
            early: *early,
        };
        let clips = [clip(1.4), clip(*clock), clip(1.4)];
        let (mut whole, _) = pieces_of(fixture, &clips);
        whole.gather_sound();
        let name = format!("ts-one-wrong-{fixture}-{early}-{}-{clock}", *long < 9.0);
        let shown = |name: &str, pieces: &Pieces| {
            let dir = support::scratch(name);
            let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
            let got = read(&output.path).expect("read back");
            std::fs::remove_dir_all(&dir).expect("clean up");
            [got.video().shown(), got.audio().shown()]
        };
        let want = shown(&name, &whole);
        for number in 0..whole.count_of(ts::SOUND) {
            // When the whole clip has one packet, nothing but its pictures says
            // where that is, to within ten seconds.
            for bit in if *long < 9.0 { 12 } else { 21 }..33 {
                let mut pieces = whole.clone();
                assert!(pieces.damage_time(ts::SOUND, number, true, bit));
                let name = format!("{name}-{number}-{bit}");
                let got = shown(&name, &pieces);
                for (got, want) in got.iter().zip(&want) {
                    assert_eq!(got.len(), want.len(), "{name}");
                    let off = got.iter().zip(want).map(|(got, want)| (got - want).abs());
                    let most = off.fold(0f64, f64::max);
                    assert!(most < 0.1, "{name}: off by {most}");
                }
            }
        }
    });
}

/// When pictures and sound are shown after a join.
fn shown(name: &str, pieces: &Pieces) -> [Vec<f64>; 2] {
    let dir = support::scratch(name);
    let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
    let got = read(&output.path).expect("read back");
    std::fs::remove_dir_all(&dir).expect("clean up");
    [got.video().shown(), got.audio().shown()]
}

/// How many pictures and packets of sound from these on are out of step, without
/// the picture with this number, and how far that one is.
fn out_of_step(
    got: &[Vec<f64>; 2],
    want: &[Vec<f64>; 2],
    [pictures, sounds]: [usize; 2],
    wrong: usize,
) -> (usize, f64) {
    let last = want[1].len() - 1;
    let start = got[1][last] - want[1][last];
    let off = |of: usize, at: usize| (got[of][at] - want[of][at] - start).abs();
    assert_eq!(
        [0, 1].map(|of| got[of].len()),
        [0, 1].map(|of| want[of].len())
    );
    let all = (pictures..want[0].len()).filter(|at| *at != wrong);
    let all = all.map(|at| off(0, at));
    let all = all.chain((sounds..=last).map(|at| off(1, at)));
    (all.filter(|off| *off > 0.1).count(), off(0, wrong))
}

#[test]
fn a_wrong_time_of_a_still_picture_moves_only_that() {
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for first in [0.0, 6.0, 10.0, 20.0] {
            for still in [2.0, 11.0, 12.0, 20.0, 40.0] {
                for long in [6.0, f64::MAX] {
                    for early in [false, true] {
                        // The second clip would go on where the first ends.
                        if !(early && first == still) {
                            cases.push((fixture, first, still, long, early));
                        }
                    }
                }
            }
        }
    }
    each(&cases, |(fixture, first, still, long, early)| {
        let clip = |pictures, end| Clip {
            pictures,
            end,
            clock: 1.4,
            long: *long,
            ahead: 0.0,
            early: *early,
        };
        let second = [vec![0.0], moving(*still, still + 4.0)].concat();
        let before = moving(0.0, *first).len();
        let mut clips = vec![clip(second, still + 4.0)];
        if *first > 0.0 {
            clips.insert(0, clip(moving(0.0, *first), *first));
        }
        let (mut whole, sounds) = pieces_of(fixture, &clips);
        let heard = sounds[..sounds.len() - 1].iter().sum();
        whole.drop_same_times();
        let name = format!(
            "ts-still-wrong-{fixture}-{first}-{still}-{}-{early}",
            *long < 9.0
        );
        let want = shown(&name, &whole);
        for (at_show, bit) in (12..33).flat_map(|bit| [(true, bit), (false, bit)]) {
            let mut pieces = whole.clone();
            if !pieces.damage_time(ts::PICTURE, before, at_show, bit) {
                continue;
            }
            let name = format!("{name}-{at_show}-{bit}");
            let got = shown(&name, &pieces);
            let from = [before, heard];
            let (rest, it) = out_of_step(&got, &want, from, before);
            assert_eq!(rest, 0, "{name}: out of step");
            // Less than ten seconds are not noticed beside a clock that starts
            // anew. Nor is that a picture is shown later while the sound goes
            // on, and one that is decoded early may be shown early.
            assert!(it < still.max(12.0) + 0.1, "{name}: off by {it}");
        }
    });
}

#[test]
fn a_wrong_time_of_the_first_slides_refuses_nothing() {
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for early in [false, true] {
            for seconds in [2.0, 5.0, 12.0, 30.0] {
                for ahead in [0.0, 30.0] {
                    for first in [0.0, 6.0] {
                        cases.push((fixture, early, seconds, ahead, first));
                    }
                }
            }
        }
    }
    each(&cases, |(fixture, early, seconds, ahead, first)| {
        let clip = |pictures: Vec<f64>, end| Clip {
            pictures,
            end,
            clock: 1.4,
            long: 6.0,
            ahead: *ahead,
            early: *early,
        };
        let mut clips = vec![clip(standing(6, *seconds), 6.0 * seconds)];
        if *first > 0.0 {
            clips.insert(0, clip(moving(0.0, *first), *first));
        }
        let before = moving(0.0, *first).len();
        let (mut whole, sounds) = pieces_of(fixture, &clips);
        let heard = sounds[..sounds.len() - 1].iter().sum();
        whole.drop_same_times();
        let name = format!("ts-slides-wrong-{fixture}-{early}-{seconds}-{ahead}-{first}");
        let want = shown(&name, &whole);
        for number in [0, 1, 2, 5] {
            // Half of the bits for each, and all of them for two that are alike.
            let bits = (12..33).filter(|bit| bit % 2 == number % 2);
            for (at_show, bit) in bits.flat_map(|bit| [(true, bit), (false, bit)]) {
                let mut pieces = whole.clone();
                if !pieces.damage_time(ts::PICTURE, before + number as usize, at_show, bit) {
                    continue;
                }
                let name = format!("{name}-{number}-{at_show}-{bit}");
                let got = shown(&name, &pieces);
                // Where it might as well be the next one that is wrong, that is
                // moved.
                let (rest, _) = out_of_step(&got, &want, [before, heard], before + number as usize);
                assert!(rest <= usize::from(number > 0), "{name}: {rest} are off");
            }
        }
    });
}

#[test]
fn a_wrong_time_at_the_end_of_a_clip_leaves_no_hole_up_to_the_next_clock() {
    // The clock of the next clip is so far ahead that a wrong time lies between
    // the two.
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for clock in [600.0, 3000.0] {
            for early in [false, true] {
                cases.push((fixture, clock, early));
            }
        }
    }
    each(&cases, |(fixture, clock, early)| {
        let clip = |clock| Clip {
            pictures: moving(0.0, 6.0),
            end: 6.0,
            clock,
            long: 2.0,
            ahead: 0.0,
            early: *early,
        };
        let (whole, _) = pieces_of(fixture, &[clip(1.4), clip(*clock)]);
        let name = format!("ts-last-{fixture}-{clock}-{early}");
        let want = shown(&name, &whole);
        for before in 1..=17 {
            for bit in 20..33 {
                let mut pieces = whole.clone();
                let number = moving(0.0, 6.0).len() - before;
                assert!(pieces.damage_time(ts::PICTURE, number, true, bit));
                let name = format!("{name}-{before}-{bit}");
                let got = shown(&name, &pieces);
                for of in [0, 1] {
                    assert_eq!(got[of].len(), want[of].len(), "{name}");
                    let off = got[of].iter().zip(&want[of]).map(|(got, want)| got - want);
                    let off = off.fold(0f64, |most, off| most.max(off.abs()));
                    assert!(off < 0.1, "{name}: {of} is off by {off}");
                }
            }
        }
    });
}

#[test]
fn a_wrong_time_moves_nothing_but_what_it_is_of() {
    // Pictures in the middle of a piece, and the last, first and second of
    // one; and all PES packets of sound but the last, after which nothing
    // tells.
    for fixture in ["h264", "plain", "hevc"] {
        let (whole, want) = (Pieces::of(fixture), ts::origin(fixture));
        let starts = |packet: &&[u8; ts::PACKET]| {
            ts::pid(packet.as_slice()) == ts::SOUND && ts::starts(packet.as_slice())
        };
        let bytes = whole.whole();
        let sounds = ts::packets_of(&bytes).iter().filter(starts).count();
        let pictures = [1, 12, 13, 14, 21, 22, 23, 24, 25, 26, 40, 73];
        let pictures = pictures.map(|number| (ts::PICTURE, number));
        let sounds = (1..sounds - 1).map(|number| (ts::SOUND, number));
        for (stream, number) in pictures.into_iter().chain(sounds) {
            for shown in [true, false] {
                for bit in (8..33).step_by(3).chain([19, 20, 31]) {
                    let mut pieces = whole.clone();
                    if !pieces.damage_time(stream, number, shown, bit) {
                        continue;
                    }
                    let name = format!("{fixture}: {stream}/{number}, bit {bit}, {shown}");
                    let dir = support::scratch("ts-wrong-time");
                    let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
                    let got = read(&output.path).expect("read back");
                    let mut start = None;
                    for (got, want, of) in [
                        (got.audio(), want.audio(), ts::SOUND),
                        (got.video(), want.video(), ts::PICTURE),
                    ] {
                        let all = 0..want.samples.len();
                        ts::same_samples(got, want, all.clone(), &name);
                        let shifts = ts::shifts(got, want, all);
                        let start = *start.get_or_insert(shifts[0]);
                        let off = shifts.iter().filter(|s| (**s - start).abs() > EXACT);
                        let (off, most) = off.fold((0, 0f64), |(count, most), shift| {
                            (count + 1, most.max((shift - start).abs()))
                        });
                        if of == stream {
                            // A picture, or one packet's sound, and a little
                            // when it is too little to be noticed.
                            let (few, near) = match (of, shown) {
                                (ts::SOUND, _) => (32, 0.051),
                                // A picture shown at a wrong time hides
                                // nothing else.
                                (_, true) => (2, 1.5),
                                (_, false) => (2, 0.2),
                            };
                            assert!(off <= few && most < near, "{name}: {off} by {most}");
                        } else {
                            assert_eq!(off, 0, "{name}: {most}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_wrong_time_inside_a_piece_is_noticed_beside_a_clock_that_starts_anew() {
    let clip = |pictures: Vec<f64>, end| Clip {
        pictures,
        end,
        clock: 1.4,
        long: f64::MAX,
        ahead: 0.0,
        early: false,
    };
    let still = [vec![0.0], moving(12.0, 16.0)].concat();
    let clips = [clip(moving(0.0, 10.0), 10.0), clip(still, 16.0)];
    let shown = |name: &str, pieces: &Pieces| {
        let dir = support::scratch(name);
        let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
        let got = read(&output.path).expect("read back");
        std::fs::remove_dir_all(&dir).expect("clean up");
        [got.video().shown(), got.audio().shown()]
    };
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        // In the first piece, and among the moving pictures of the second and
        // the sound of the still one.
        for (stream, number) in [(ts::PICTURE, 100), (ts::PICTURE, 300)]
            .into_iter()
            .chain([5, 20, 25, 36, 40].map(|number| (ts::SOUND, number)))
        {
            for at_show in [true, false] {
                cases.extend((13..33).map(|bit| (fixture, stream, number, at_show, bit)));
            }
        }
    }
    let whole = ["plain", "h264", "hevc"].map(|fixture| {
        let (pieces, _) = pieces_of(fixture, &clips);
        let want = shown(&format!("ts-beside-{fixture}"), &pieces);
        (fixture, pieces, want)
    });
    each(&cases, |(fixture, stream, number, at_show, bit)| {
        let of_fixture = whole.iter().find(|(name, ..)| name == fixture);
        let (_, pieces, want) = of_fixture.expect("the fixture");
        let mut pieces = pieces.clone();
        if !pieces.damage_time(*stream, *number, *at_show, *bit) {
            return;
        }
        let name = format!("ts-beside-{fixture}-{stream}-{number}-{at_show}-{bit}");
        let got = shown(&name, &pieces);
        let few = match *stream {
            ts::PICTURE => [2, 0],
            _ => [0, 32],
        };
        for ((got, want), few) in got.iter().zip(want).zip(few) {
            assert_eq!(got.len(), want.len(), "{name}");
            let off = got
                .iter()
                .zip(want)
                .filter(|(a, b)| (*a - *b).abs() > EXACT);
            let off = off.count();
            assert!(off <= few, "{name}: {off} are off");
        }
    });
}

#[test]
fn a_wrong_time_at_the_start_or_the_end_is_noticed() {
    for fixture in ["h264", "plain", "hevc"] {
        let (whole, want) = (Pieces::of(fixture), ts::origin(fixture));
        let sounds = want.audio().samples.len();
        let bytes = whole.whole();
        let packets = ts::packets_of(&bytes).iter();
        let last = packets
            .filter(|packet| ts::pid(packet.as_slice()) == ts::SOUND)
            .filter(|packet| ts::starts(packet.as_slice()))
            .count()
            - 1;
        for (stream, number) in [
            (ts::PICTURE, 0),
            (ts::PICTURE, 74),
            (ts::SOUND, 0),
            (ts::SOUND, last),
        ] {
            for (shown, bit) in [true, false]
                .into_iter()
                .flat_map(|s| [21, 26, 32].map(|b| (s, b)))
            {
                let mut pieces = whole.clone();
                if !pieces.damage_time(stream, number, shown, bit) {
                    continue;
                }
                let name = format!("{fixture}: {stream}/{number}, bit {bit}, {shown}");
                let dir = support::scratch("ts-wrong-end");
                let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
                let got = read(&output.path).expect("read back");
                assert!((got.ends() - want.ends()).abs() < 0.2, "{name}");
                ts::same_samples(got.video(), want.video(), 0..75, &name);
                let pictures = ts::shifts(got.video(), want.video(), 0..75);
                // The next sound says when the first was.
                assert_eq!(got.audio().samples.len(), sounds, "{name}");
                let sound = ts::shifts(got.audio(), want.audio(), 0..sounds);
                for (at, shift) in pictures.iter().chain(&sound).enumerate() {
                    // The first or the last picture may be off by a little.
                    let is_it = stream == ts::PICTURE && at == number;
                    let near = if is_it { 0.2 } else { EXACT };
                    assert!((shift - pictures[30]).abs() < near, "{name}: {at}, {shift}");
                }
            }
        }
    }
}

#[test]
fn one_wrong_bit_in_the_last_time_refuses_nothing() {
    let mut cases = Vec::new();
    for fixture in ["h264", "plain", "hevc"] {
        for stream in [ts::PICTURE, ts::SOUND] {
            for shown in [true, false] {
                cases.extend((12..33).map(|bit| (fixture, stream, shown, bit)));
            }
        }
    }
    each(&cases, |(fixture, stream, shown, bit)| {
        let mut pieces = Pieces::of(fixture);
        let last = pieces.count_of(*stream) - 1;
        if !pieces.damage_time(*stream, last, *shown, *bit) {
            return;
        }
        let name = format!("ts-last-{fixture}-{stream}-{shown}-{bit}");
        let dir = support::scratch(&name);
        let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (got, want) = (read(&output.path).expect("read back"), ts::origin(fixture));
        // The last picture, and the sound of the last PES packet.
        let sounds = want.audio().samples.len();
        for (got, want, rest) in [
            (got.video(), want.video(), 75 - 1),
            (got.audio(), want.audio(), sounds - 32),
        ] {
            let all = 0..want.samples.len();
            ts::same_samples(got, want, all.clone(), &name);
            let shifts = ts::shifts(got, want, all);
            for (number, shift) in shifts.iter().enumerate() {
                // One that is ahead by less than the other stream is not
                // noticed.
                let near = if number < rest { EXACT } else { 1.5 };
                let off = (shift - shifts[0]).abs();
                assert!(off < near, "{name}: {number} is off by {off}");
            }
        }
    });
}

#[test]
fn one_wrong_bit_where_a_piece_starts_refuses_nothing() {
    let mut cases = Vec::new();
    for fixture in ["h264", "plain", "hevc"] {
        let firsts = [0, 1, 2, 25, 26, 27, 50, 51, 52].map(|number| (ts::PICTURE, number));
        let sounds = [0, 1, 2].map(|number| (ts::SOUND, number));
        for (stream, number) in firsts.into_iter().chain(sounds) {
            for shown in [true, false] {
                cases.extend((12..33).map(|bit| (fixture, stream, number, shown, bit)));
            }
        }
    }
    each(&cases, |(fixture, stream, number, shown, bit)| {
        let mut pieces = Pieces::of(fixture);
        if !pieces.damage_time(*stream, *number, *shown, *bit) {
            return;
        }
        let name = format!("ts-first-{fixture}-{stream}-{number}-{shown}-{bit}");
        let dir = support::scratch(&name);
        let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (got, want) = (read(&output.path).expect("read back"), ts::origin(fixture));
        std::fs::remove_dir_all(&dir).expect("clean up");
        ts::same_samples(got.video(), want.video(), 0..75, &name);
        let pictures = ts::shifts(got.video(), want.video(), 0..75);
        let sounds = want.audio().samples.len();
        assert_eq!(got.audio().samples.len(), sounds, "{name}");
        let sound = ts::shifts(got.audio(), want.audio(), 0..sounds);
        let start = pictures[70];
        // The wrong one, and what makes room for it, by no more than is not
        // noticed. A picture that says it is shown late hides nothing else.
        let near = if *shown { 1.5 } else { 0.1 };
        let off = |shifts: &[f64]| {
            shifts
                .iter()
                .filter(|s| (**s - start).abs() > EXACT)
                .count()
        };
        let most = |shifts: &[f64]| {
            shifts
                .iter()
                .fold(0f64, |most, s| most.max((s - start).abs()))
        };
        let (few, none) = match *stream {
            ts::PICTURE => ((&pictures, 2), &sound),
            _ => ((&sound, 32), &pictures),
        };
        assert!(
            off(few.0) <= few.1 && most(few.0) < near,
            "{name}: {} off by {}",
            off(few.0),
            most(few.0)
        );
        assert_eq!(off(none), 0, "{name}: other off by {}", most(none));
    });
}

#[test]
fn a_missing_piece_of_a_transport_stream_leaves_a_hole() {
    for fixture in ["h264", "plain", "hevc"] {
        let mut pieces = Pieces::of(fixture);
        pieces.0.remove(1);
        let dir = support::scratch(&format!("ts-hole-{fixture}"));
        let output = pieces.join(&dir).expect("joined");
        let (got, want) = (read(&output.path).expect("read back"), ts::origin(fixture));
        let start = ts::shifts(got.audio(), want.audio(), 0..10)[0];
        // What there is has kept its time, picture and sound.
        let pictures = ts::missing(got.video(), want.video(), start, fixture);
        assert_eq!(pictures, Vec::from_iter(pictures_of(fixture)[1].clone()));
        let sounds = ts::missing(got.audio(), want.audio(), start, fixture);
        let (first, last) = (sounds[0], sounds[sounds.len() - 1]);
        assert_eq!(sounds, Vec::from_iter(first..=last));
        assert!((40..50).contains(&sounds.len()), "{sounds:?}");
    }
}

#[test]
fn a_wrong_time_is_noticed_where_the_sound_is_far_ahead() {
    // What is wrong, and how many pictures or packets of sound that moves.
    let few = [(ts::PICTURE, 2), (ts::SOUND, 32)];
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        for early in [false, true] {
            for ahead in [0.0, 20.0, 1000.0] {
                for is_still in [false, true] {
                    cases.push((fixture, early, ahead, is_still));
                }
            }
        }
    }
    each(&cases, |(fixture, early, ahead, is_still)| {
        let clip = |pictures: Vec<f64>| Clip {
            end: pictures.last().expect("a picture") + 0.5,
            pictures,
            clock: 1.4,
            long: 6.0,
            ahead: *ahead,
            early: *early,
        };
        let second = match is_still {
            true => [vec![0.0], moving(12.0, 15.0)].concat(),
            false => moving(0.0, 7.0),
        };
        let clips = [clip(moving(0.0, 7.0)), clip(second)];
        let (whole, sounds) = pieces_of(fixture, &clips);
        let first = clips[0].pictures.len();
        let shown = |name: &str, pieces: &Pieces| {
            let dir = support::scratch(name);
            let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
            let got = read(&output.path).expect("read back");
            std::fs::remove_dir_all(&dir).expect("clean up");
            [got.video().shown(), got.audio().shown()]
        };
        let name = format!("ts-ahead-{fixture}-{early}-{ahead}-{is_still}");
        let want = shown(&name, &whole);
        let heard = whole.count_of(ts::SOUND);
        let pictures = [50, first + 40].map(|number| (ts::PICTURE, number));
        let packets = [heard / 4, heard * 3 / 4].map(|number| (ts::SOUND, number));
        for (stream, number) in pictures.into_iter().chain(packets) {
            for (at_show, bit) in (12..33).map(|bit| (bit % 2 == 0, bit)) {
                let mut pieces = whole.clone();
                // Sound has one time only.
                let at_show = at_show || stream == ts::SOUND;
                if !pieces.damage_time(stream, number, at_show, bit) {
                    continue;
                }
                let name = format!("{name}-{stream}-{number}-{at_show}-{bit}");
                let got = shown(&name, &pieces);
                for (at, (of, few)) in few.into_iter().enumerate() {
                    assert_eq!(got[at].len(), want[at].len(), "{name}");
                    let steps = got[at].iter().zip(&want[at]);
                    let off = steps.filter(|(got, want)| (*got - *want).abs() > 0.1);
                    let most = if of == stream { few } else { 0 };
                    let off = off.count();
                    assert!(off <= most, "{name}: {off} of {of} are off");
                }
            }
        }
        assert_eq!(want[1].len(), sounds.iter().sum::<usize>());
    });
}
