//! Sound that is missing leaves a hole where it was.
//!
//! A packet is lost, or a writer left some of the sound out. What there is of
//! it keeps its time, the first sound of a stream or of a clip included, and
//! so do the pictures. The streams here are the fixtures' samples, with the
//! sound in PES packets of any size. Each frame of sound in the output is
//! looked up in the input by its place in time, and has to be the same.

mod support;

use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use support::{
    ONE_FRAME, read,
    ts::{self, Pieces},
};

const FIXTURES: [&str; 3] = ["plain", "h264", "hevc"];

/// How many frames of sound a PES packet has: few, as many as the fixtures
/// have, many, and all of a piece.
const PACKED: [usize; 5] = [2, 8, 16, 60, usize::MAX];

/// Checks many cases, a few at a time.
fn each<T: Sync>(cases: &[T], check: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    check(case);
                }
            });
        }
    });
}

/// A clip with moving pictures and sound for so many seconds, in pieces of
/// `long`, whose first picture is shown when the clock says `clock`.
fn moving(fixture: &str, seconds: f64, long: f64, clock: f64, early: bool) -> Pieces {
    paced(fixture, 25.0, seconds, long, clock, early)
}

/// The same with so many pictures a second.
fn paced(fixture: &str, rate: f64, seconds: f64, long: f64, clock: f64, early: bool) -> Pieces {
    let count = (seconds * rate).round() as u32;
    let pictures: Vec<f64> = (0..count).map(|at| f64::from(at) / rate).collect();
    let mut pieces = Pieces::led(fixture, &pictures, seconds, 0.0, long, early);
    // The fixtures' clips start two seconds in.
    let by = ((clock - 2.0) * ts::SECOND as f64).round() as i64;
    pieces.retime(|_, time| time + by);
    pieces
}

/// What the clock says when a clip with a hole starts, in seconds.
const CLOCK: f64 = 60.0;

/// A clip as it was, and what is left of it.
struct Clip {
    whole: Pieces,
    left: Pieces,
    /// The most frames of sound that are missing.
    missing: usize,
}

impl Clip {
    fn whole(pieces: Pieces) -> Self {
        Self {
            left: pieces.clone(),
            whole: pieces,
            missing: 0,
        }
    }
}

/// Joins what is left of clips and says what is wrong with the result, if
/// anything is.
fn wrong(name: &str, clips: &[Clip]) -> Option<String> {
    let dir = support::scratch(name);
    let all = Pieces(clips.iter().flat_map(|clip| clip.left.0.clone()).collect());
    let output = match all.join(&dir) {
        Ok(output) => output,
        Err(error) => return Some(error.to_string()),
    };
    let got = read(&output.path).expect("read back");
    fs::remove_dir_all(&dir).expect("clean up");
    let second = |ticks: i64| ticks as f64 / ts::SECOND as f64;
    let (pictures, sounds) = (got.video().shown(), got.audio().shown());
    let mut pictures = &pictures[..];
    let mut heard = got.audio().samples.iter().zip(sounds).peekable();
    for (number, clip) in clips.iter().enumerate() {
        let shown = clip.whole.shown(ts::PICTURE);
        let Some((mine, after)) = pictures.split_at_checked(shown.len()) else {
            return Some(format!("clip {number}: pictures are missing"));
        };
        pictures = after;
        // The last is in step with what is before it, wherever the clip starts.
        let last = shown.len() - 1;
        let start = mine[last] - second(shown[last]);
        for (at, (got, want)) in mine.iter().zip(&shown).enumerate() {
            let off = got - second(*want) - start;
            if off.abs() > ONE_FRAME {
                return Some(format!("clip {number}: picture {at} is off by {off:.3}"));
            }
        }
        let mut missing = 0;
        for (time, bytes) in clip.whole.heard() {
            let due = second(time) + start;
            let is_it = |(sample, at): &(&support::Sample, f64)| {
                (at - due).abs() < ONE_FRAME / 2.0 && sample.payload == bytes
            };
            if heard.next_if(is_it).is_none() {
                missing += 1;
            }
        }
        if missing > clip.missing {
            return Some(format!(
                "clip {number}: {missing} frames of sound are missing, not {}",
                clip.missing
            ));
        }
    }
    if let Some((_, at)) = heard.next() {
        return Some(format!("the sound at {at:.3} is not where it was"));
    }
    (!pictures.is_empty()).then(|| "there are pictures too many".into())
}

/// Says at the end which cases are wrong.
fn none_wrong<T: Sync>(cases: &[T], check: impl Fn(&T) -> Option<String> + Sync) {
    let bad = std::sync::Mutex::new(Vec::new());
    each(cases, |case| {
        if let Some(wrong) = check(case) {
            bad.lock().expect("no panic").push(wrong);
        }
    });
    let mut bad = bad.into_inner().expect("no panic");
    bad.sort();
    let count = bad.len();
    bad.truncate(30);
    assert!(count == 0, "{count} of {}: {bad:#?}", cases.len());
}

/// What comes before the clip that has the hole.
#[derive(Debug, Clone, Copy)]
enum Before {
    Nothing,
    /// A clip whose clock is this many seconds ahead of it, or behind.
    Clip(f64),
}

const BEFORE: [Before; 4] = [
    Before::Nothing,
    Before::Clip(0.0),
    Before::Clip(3000.0),
    Before::Clip(-50.0),
];

/// The fixture, the frames in a PES packet, the length of a piece, what comes
/// before, and whether the first picture is decoded early.
type Shape = (&'static str, usize, f64, Before, bool);

fn shapes() -> Vec<Shape> {
    let mut shapes = Vec::new();
    for fixture in FIXTURES {
        for packed in PACKED {
            for long in [2.0, f64::MAX] {
                for before in BEFORE {
                    for early in [false, true] {
                        shapes.push((fixture, packed, long, before, early));
                    }
                }
            }
        }
    }
    shapes
}

/// Joins a clip after what comes before it.
fn wrong_after(
    name: &str,
    (fixture, packed): (&str, usize),
    before: Before,
    clip: Clip,
) -> Option<String> {
    let mut clips = vec![clip];
    if let Before::Clip(ahead) = before {
        let mut first = moving(fixture, 6.0, 2.0, CLOCK + ahead, false);
        first.pack_sound(packed, |_| true);
        clips.insert(0, Clip::whole(first));
    }
    Some(format!("{name}: {}", wrong(name, &clips)?))
}

#[test]
fn a_hole_after_the_first_sound_of_a_clock_stays_where_it_was() {
    none_wrong(&shapes(), |&(fixture, packed, long, before, early)| {
        let mut whole = moving(fixture, 6.0, long, CLOCK, early);
        whole.pack_sound(packed, |_| true);
        // All of a piece is no more than its first half here.
        let first = packed.min(40) as i64 * 2090;
        for hole in [0.1, 0.5, 1.0, 2.0, 3.0] {
            let from = CLOCK as i64 * ts::SECOND + first - 100;
            let to = from + (hole * ts::SECOND as f64) as i64;
            let mut left = whole.clone();
            left.pack_sound(packed, |time| !(from..to).contains(&time));
            let missing = whole.sounds() - left.sounds();
            assert!(missing > 0);
            let name = format!(
                "holes-{fixture}-{packed}-{}-{before:?}-{early}-{hole}",
                long < 9.0
            );
            let whole = whole.clone();
            let clip = Clip {
                whole,
                left,
                missing,
            };
            let wrong = wrong_after(&name, (fixture, packed), before, clip);
            if wrong.is_some() {
                return wrong;
            }
        }
        None
    });
}

#[test]
fn a_packet_lost_from_the_second_sound_of_a_clock_moves_nothing() {
    none_wrong(&shapes(), |&(fixture, packed, long, before, early)| {
        let mut whole = moving(fixture, 6.0, long, CLOCK, early);
        whole.pack_sound(packed, |_| true);
        for packet in [0, 1, 2, 5] {
            let mut left = whole.clone();
            if !left.lose(ts::SOUND, 1, packet) {
                continue;
            }
            let name = format!(
                "lost-{fixture}-{packed}-{}-{before:?}-{early}-{packet}",
                long < 9.0
            );
            // As much as the PES packet has.
            let clip = Clip {
                whole: whole.clone(),
                left,
                missing: packed.min(100),
            };
            let wrong = wrong_after(&name, (fixture, packed), before, clip);
            if wrong.is_some() {
                return wrong;
            }
        }
        None
    });
}

/// Random numbers that are the same in every run.
struct Random(u64);

impl Random {
    fn next(&mut self, most: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % most
    }

    /// Up to so many seconds, to the millisecond.
    fn seconds(&mut self, most: f64) -> f64 {
        self.next((most * 1000.0) as u64) as f64 / 1000.0
    }

    fn one_of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.next(all.len() as u64) as usize]
    }
}

#[test]
fn clips_with_a_stretch_of_sound_missing_keep_picture_and_sound_where_they_were() {
    let cases: Vec<u64> = (0..300).collect();
    none_wrong(&cases, |number| {
        let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ (number + 1) << 20);
        let fixture = FIXTURES[*number as usize % 3];
        let count = 2 + random.next(3);
        let holed = random.next(count);
        let mut ended = f64::MAX;
        let clips: Vec<Clip> = (0..count)
            .map(|at| {
                let length = 1.0 + random.next(8) as f64;
                // Two clocks that overlap by a second or less can't be told from
                // one.
                let mut clock = f64::MAX;
                while (clock - ended).abs() < 1.5 || clock == f64::MAX {
                    clock = match random.next(3) {
                        0 => 1.4,
                        1 => 1.4 + random.seconds(100.0),
                        _ => 1.4 + random.seconds(4000.0),
                    };
                }
                ended = clock + length;
                let long = random.one_of(&[2.0, 6.0, f64::MAX]);
                let is_early = random.next(2) == 0;
                let mut whole = moving(fixture, length, long, clock, is_early);
                let packed = random.one_of(&[2, 8, 16, 60, usize::MAX, usize::MAX]);
                whole.pack_sound(packed, |_| true);
                let mut left = whole.clone();
                if at == holed {
                    let from = clock + random.seconds(length);
                    let to = from + 0.05 + random.seconds(3.0);
                    let [from, to] = [from, to].map(|at| (at * ts::SECOND as f64) as i64);
                    left.pack_sound(packed, |time| !(from..to).contains(&time));
                }
                let missing = whole.sounds() - left.sounds();
                Clip {
                    whole,
                    left,
                    missing,
                }
            })
            .collect();
        let name = format!("holes-any-{number}");
        Some(format!("{name}: {}", wrong(&name, &clips)?))
    });
}

/// The clock of a clip, the bit of its first sound that is wrong, the fixture,
/// the pictures in a second, the frames in a PES packet, the length of a piece,
/// and whether the first picture is decoded early.
type Flip = (f64, u32, &'static str, f64, usize, f64, bool);

#[test]
fn a_wrong_bit_in_the_first_sound_of_a_clip_moves_none_of_its_pictures() {
    let mut cases: Vec<Flip> = Vec::new();
    for clock in [100.0, 7000.0, 40_000.0] {
        for bit in 15..33 {
            for fixture in FIXTURES {
                for (packed, long) in [(8, 2.0), (8, f64::MAX), (60, f64::MAX)] {
                    for early in [false, true] {
                        cases.push((clock, bit, fixture, 25.0, packed, long, early));
                    }
                }
                // With all sound of the clip in one packet no other sound says
                // that it is wrong by less than what tells clips apart.
                let is_far = bit > 20;
                for early in [false, true].into_iter().filter(|_| is_far) {
                    cases.push((clock, bit, fixture, 25.0, usize::MAX, f64::MAX, early));
                }
                for rate in [10.0, 50.0].into_iter().filter(|_| (20..25).contains(&bit)) {
                    cases.push((clock, bit, fixture, rate, 8, 2.0, false));
                    cases.push((clock, bit, fixture, rate, 8, f64::MAX, false));
                }
            }
        }
    }
    none_wrong(
        &cases,
        |&(clock, bit, fixture, rate, packed, long, early)| {
            let mut whole = paced(fixture, rate, 5.0, long, clock, early);
            whole.pack_sound(packed, |_| true);
            // As encoders have it: a picture says once when it is decoded and shown.
            whole.drop_same_times();
            let mut left = whole.clone();
            assert!(left.damage_time(ts::SOUND, 0, true, bit));
            let is_cut = long < 9.0;
            let name = format!("first-{fixture}-{clock}-{bit}-{rate}-{packed}-{is_cut}-{early}");
            // The clip before has another pace, so that says nothing of this one,
            // and a clock that is ahead or behind.
            for ahead in [50.0, -90.0] {
                let mut first = paced(fixture, 15.0, 5.0, 2.0, clock + ahead, false);
                first.pack_sound(packed, |_| true);
                let clip = Clip {
                    whole: whole.clone(),
                    left: left.clone(),
                    missing: 0,
                };
                if let Some(wrong) = wrong(&name, &[Clip::whole(first), clip]) {
                    return Some(format!("{name}-{ahead}: {wrong}"));
                }
            }
            None
        },
    );
}

#[test]
fn a_picture_shown_before_a_key_picture_goes_back_there() {
    let mut cases = Vec::new();
    for fixture in ["h264", "hevc"] {
        for picture in 8..50 {
            for bit in [20, 21, 23, 25, 29, 32] {
                cases.push((fixture, picture, bit));
            }
        }
    }
    none_wrong(&cases, |&(fixture, picture, bit)| {
        // Some of the pictures that follow a key picture are shown before it.
        let whole = moving(fixture, 3.0, f64::MAX, CLOCK, true);
        let mut left = whole.clone();
        assert!(left.damage_time(ts::PICTURE, picture, true, bit));
        let name = format!("shown-{fixture}-{picture}-{bit}");
        let clip = Clip {
            whole,
            left,
            missing: 0,
        };
        Some(format!("{name}: {}", wrong(&name, &[clip])?))
    });
}

/// Puts a clip whose first picture is shown at 2 s, as the fixtures' is, to
/// where the clock says `clock` then.
fn starts_at(pieces: &mut Pieces, clock: f64) {
    let by = ((clock - 2.0) * ts::SECOND as f64).round() as i64;
    pieces.retime(|_, time| time + by);
}

#[test]
fn pictures_at_any_times_stay_with_sound_in_long_packets() {
    let cases: Vec<u64> = (0..800).collect();
    none_wrong(&cases, |number| {
        let mut random = Random(0xA5A5_1234_9E37 ^ (number + 1) << 21);
        let fixture = FIXTURES[*number as usize % 3];
        let count = 1 + random.next(2);
        let clips: Vec<Clip> = (0..count)
            .map(|_| {
                let mut at = 0.0;
                let pictures = (0..8 + random.next(30)).map(|_| {
                    let now = at;
                    // Moving, or a still.
                    let most = random.one_of(&[0.001, 0.001, 0.001, 3.0, 12.0, 30.0]);
                    at += 0.04 + random.seconds(most);
                    now
                });
                let pictures: Vec<f64> = pictures.collect();
                let end = at + random.seconds(1.0);
                let ahead = random.one_of(&[0.0, 0.0, 0.5, 6.0]);
                let long = random.one_of(&[2.0, 6.0, f64::MAX]);
                let is_early = random.next(2) == 0;
                let mut whole = Pieces::led(fixture, &pictures, end, ahead, long, is_early);
                let packed = random.one_of(&[8, 60, 200, usize::MAX]);
                whole.pack_sound(packed, |_| true);
                starts_at(&mut whole, 1.4 + random.seconds(4000.0));
                Clip::whole(whole)
            })
            .collect();
        let name = format!("any-times-{number}");
        Some(format!("{name}: {}", wrong(&name, &clips)?))
    });
}

/// Takes the sound out of a clip for these stretches of time, in seconds by its
/// clock.
fn without(whole: Pieces, packed: usize, holes: &[(f64, f64)]) -> Clip {
    let ticks = |seconds: f64| (seconds * ts::SECOND as f64) as i64;
    let is_there = |time: i64| {
        let is_in = |(from, to): &(f64, f64)| (ticks(*from)..ticks(*to)).contains(&time);
        !holes.iter().any(is_in)
    };
    let mut left = whole.clone();
    left.pack_sound(packed, is_there);
    let missing = whole.sounds() - left.sounds();
    Clip {
        whole,
        left,
        missing,
    }
}

#[test]
fn long_packets_of_sound_stay_on_their_side_of_a_long_hole() {
    let cases: Vec<u64> = (0..1600).collect();
    none_wrong(&cases, |number| {
        let mut random = Random(0xB5A5_1234_9E37 ^ (number + 1) << 21);
        let fixture = FIXTURES[*number as usize % 3];
        let length = 36.0 + random.seconds(78.0);
        let rate = random.one_of(&[1.0, 0.1, 0.1, 0.1]);
        let clock = 1.4 + random.seconds(4000.0);
        let is_early = random.next(2) == 0;
        let whole = paced(fixture, rate, length, f64::MAX, clock, is_early);
        let mut at = clock + random.seconds(length / 2.0);
        let holes = (0..1 + random.next(3)).map(|_| {
            let hole = (at, at + random.one_of(&[1.0, 10.0]) + random.seconds(30.0));
            at = hole.1 + random.seconds(20.0);
            hole
        });
        let holes: Vec<(f64, f64)> = holes.collect();
        let clip = without(whole, 8 + random.next(1800) as usize, &holes);
        if clip.left.sounds() == 0 {
            return None;
        }
        let name = format!("long-packets-{number}");
        Some(format!("{name}: {}", wrong(&name, &[clip])?))
    });
}

#[test]
fn slides_go_on_while_their_sound_is_away() {
    let mut cases = Vec::new();
    for fixture in FIXTURES {
        for every in [5.0, 7.0, 9.0] {
            for early in [false, true] {
                for from in 0..14 {
                    for lasts in [11.0, 18.0, 29.5, 41.0] {
                        cases.push((fixture, every, early, f64::from(from) * 3.3, lasts));
                    }
                }
            }
        }
    }
    none_wrong(&cases, |&(fixture, every, early, from, lasts)| {
        let pictures: Vec<f64> = (0..12).map(|at| f64::from(at) * every).collect();
        let mut whole = Pieces::led(fixture, &pictures, 12.0 * every, 0.0, 14.0, early);
        starts_at(&mut whole, CLOCK);
        whole.pack_sound(8, |_| true);
        let from = CLOCK + 2.0 + from;
        let clip = without(whole, 8, &[(from, from + lasts)]);
        let name = format!("away-{fixture}-{every}-{early}-{from:.1}-{lasts}");
        Some(format!("{name}: {}", wrong(&name, &[clip])?))
    });
}
