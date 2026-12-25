//! One clock for all tracks of an input.
//!
//! The samples of an input carry the times the input's clock gave them, and
//! picture and sound belong together because they were stamped by that one
//! clock. A copy has to keep that: samples that were shown together stay
//! together, however many pieces the input was cut into and however badly
//! their times join up. This module decides where every sample goes on the
//! output's clock. The rule:
//!
//! - **A step that is rounding is left to the samples.** Pieces often start
//!   a few milliseconds before or after the stated end of the piece before.
//!   The clock did not change, so neither does anything here: every sample
//!   keeps the time the input gave it. The copy makes the sample before the
//!   step shorter or longer to fit, and because it always works from the
//!   given time, never from the sum of the lengths, nothing adds up. A step
//!   back counts as rounding up to [`ROUNDING`], or when the sample is still
//!   decoded after the one before it, whose length was then overstated.
//! - **An overlap in one track is that track's own.** When a track steps
//!   back by up to [`LONGEST_OVERLAP`] and another carries on where it was,
//!   the clock did not break. All samples keep their times, and those of the
//!   overlap, for which the output has no room, pass by in an instant.
//! - **A stretch with nothing in it is held**, up to [`LONGEST_HOLE`]: a
//!   piece is missing, and everything after it keeps its time. What counts
//!   is the stretch in which *no* track has a sample. A track that stops
//!   for a minute while another plays on, one that ends early and one that
//!   starts late say nothing about the clock.
//! - **Anything else is a break in the clock**: a jump back, or a longer
//!   stretch with nothing in it. It is closed up. The input is seen as
//!   *stretches*, each with one correction that is taken off the times of
//!   every track. The correction is the largest that leaves no track's
//!   first sample after the break before the end of what that track played
//!   before it. So one track follows on directly and the others keep their
//!   distance from it.
//!
//! The tracks do not reach a break together: in the file, the samples of
//! one come before those of the other. The first sample past a break opens
//! the new stretch; another track moves to it with its first sample that
//! fits the new stretch and no longer carries on the old one. The
//! correction needs the first sample of every track, so it is known only
//! once the last track has moved, and the copy keeps the samples in memory
//! until then. A track may never come (a stretch without sound). When the
//! copy will not wait longer, such a track counts as starting with the
//! stretch, which can cost a short pause and never makes tracks overlap.
//!
//! Times here are whole picoseconds, fine enough that no timescale a file
//! can state loses a tick on the way there and back.
//!
//! Like [`crate::timing`] this is arithmetic on plain numbers, with no file
//! and no Cutlass type.

/// A moment or a length of time, in picoseconds.
type Time = i128;

const SECOND: Time = 1_000_000_000_000;

/// The longest stretch without a sample of any track that is taken as a
/// hole and held. A longer one is a break in the clock.
const LONGEST_HOLE: Time = 10 * SECOND;

/// A step back of up to this much is rounding in the input's times.
const ROUNDING: Time = SECOND / 20;

/// The longest step back in one track that is taken as an overlap in that
/// track when another track carries on.
const LONGEST_OVERLAP: Time = SECOND;

/// How far past the end of a stretch a track may still carry it on, when
/// another track has moved to the next one already. Tracks do not end at
/// the same instant.
const LONGEST_TAIL: Time = SECOND / 2;

/// Where a track is in its input.
#[derive(Debug, Clone, Copy)]
struct Position {
    /// The stretch its last sample belongs to.
    stretch: usize,
    /// The time of its first sample in that stretch.
    first: Time,
    /// The time of its last sample.
    last: Time,
    /// The furthest end of any of its samples in the stretch.
    end: Time,
}

#[derive(Debug, Clone, Copy)]
struct Track {
    timescale: u32,
    position: Option<Position>,
    /// The last stretch this track passed by: it played on by the clock it
    /// had, which the stretch's own times are far from.
    apart_from: Option<usize>,
}

/// A part of the input in which the clock runs without a break.
#[derive(Debug)]
struct Stretch {
    /// The time of the sample that opened it.
    first: Time,
    /// The track that sample is of.
    opened_by: usize,
    /// The furthest end of any sample while this is the newest stretch.
    reach: Time,
    /// How far back the clock jumped to get here; negative for a jump
    /// forward.
    back: Time,
    /// What each track had to say about the break before this stretch.
    crossings: Vec<Crossing>,
    /// What is taken off the times of this stretch, once it is known.
    correction: Option<Time>,
}

/// One track at the break before a stretch.
#[derive(Debug, Clone, Copy, Default)]
struct Crossing {
    /// The stretch the track came from and its end there. `None` until the
    /// track moves on, and for a track that had no sample before.
    from: Option<(usize, Time)>,
    /// The time of its first sample in the new stretch, if it has one.
    head: Option<Time>,
}

/// What a sample says about the clock.
enum Verdict {
    /// It carries on the stretch its track is in.
    Stay,
    /// The same, although the newest stretch is somewhere else entirely.
    StayApart,
    /// It belongs to the newest stretch.
    Join,
    /// The clock broke and jumped this far back.
    Break(Time),
}

/// The clock of one input.
#[derive(Debug)]
pub(crate) struct Clock {
    tracks: Vec<Track>,
    stretches: Vec<Stretch>,
    /// How many stretches, from the first, have their correction.
    settled: usize,
}

impl Clock {
    /// A clock for tracks with these timescales. Tracks are named by their
    /// place in the list from here on.
    pub(crate) fn new(timescales: impl IntoIterator<Item = u32>) -> Self {
        Self {
            tracks: timescales
                .into_iter()
                .map(|timescale| Track {
                    timescale: timescale.max(1),
                    position: None,
                    apart_from: None,
                })
                .collect(),
            stretches: Vec::new(),
            settled: 0,
        }
    }

    /// Takes the next sample in reading order and says which stretch it
    /// belongs to.
    pub(crate) fn place(&mut self, track: usize, decode: i64, duration: u32) -> usize {
        let timescale = self.tracks[track].timescale;
        let at = time(decode, timescale);
        let end = at + time(i64::from(duration), timescale);

        let verdict = match self.tracks[track].position {
            None if self.stretches.is_empty() => Verdict::Break(0),
            None => Verdict::Join,
            Some(position) => self.judge(position, at),
        };
        let stretch = match verdict {
            Verdict::Break(back) => {
                // After a short step back the other tracks may well be past
                // it already.
                let reached = self
                    .stretches
                    .last()
                    .filter(|_| (0..=LONGEST_OVERLAP).contains(&back))
                    .map_or(end, |before| before.reach);
                self.stretches.push(Stretch {
                    first: at,
                    opened_by: track,
                    reach: end.max(reached),
                    back,
                    crossings: vec![Crossing::default(); self.tracks.len()],
                    correction: None,
                });
                self.enter(track, at)
            }
            Verdict::Join => self.enter(track, at),
            Verdict::Stay | Verdict::StayApart => {
                if matches!(verdict, Verdict::StayApart) {
                    self.tracks[track].apart_from = Some(self.newest());
                }
                self.tracks[track]
                    .position
                    .map_or(0, |position| position.stretch)
            }
        };

        if stretch == self.newest() {
            let reach = &mut self.stretches[stretch].reach;
            *reach = (*reach).max(end);
        }
        let entry = self.tracks[track].position.get_or_insert(Position {
            stretch,
            first: at,
            last: at,
            end,
        });
        if entry.stretch == stretch {
            entry.last = at;
            entry.end = entry.end.max(end);
        } else {
            *entry = Position {
                stretch,
                first: at,
                last: at,
                end,
            };
        }
        stretch
    }

    fn newest(&self) -> usize {
        self.stretches.len().saturating_sub(1)
    }

    /// Notes that a track moves to the newest stretch with a sample at
    /// `head`, and returns that stretch.
    fn enter(&mut self, track: usize, head: Time) -> usize {
        let newest = self.newest();
        if let Some(position) = self.tracks[track].position {
            for stretch in &mut self.stretches[position.stretch + 1..] {
                stretch.crossings[track].from = Some((position.stretch, position.end));
            }
        }
        self.stretches[newest].crossings[track].head = Some(head);
        newest
    }

    /// What a sample at `at` says, for a track that has had samples before.
    fn judge(&self, position: Position, at: Time) -> Verdict {
        let back = position.end - at;
        let follows = back <= 0
            // Back where the track came in is a restart, however short the
            // stretch was.
            || (at > position.first && (back <= ROUNDING || at > position.last));
        let newest = self.newest();
        let current = &self.stretches[newest];

        if position.stretch == newest {
            return if follows && at <= current.reach + LONGEST_HOLE {
                Verdict::Stay
            } else {
                Verdict::Break(back)
            };
        }

        // Another track has moved on. This one may still have samples from
        // before the break to come.
        let before = &self.stretches[newest - 1];
        let tail = LONGEST_TAIL.min(current.back.abs() / 2);
        if position.stretch + 1 == newest
            && follows
            && back.abs() <= ROUNDING
            && at <= before.reach + tail
        {
            return Verdict::Stay;
        }
        if (current.first - LONGEST_HOLE..=current.reach + LONGEST_HOLE).contains(&at) {
            return Verdict::Join;
        }
        if follows && -back <= LONGEST_HOLE {
            return Verdict::StayApart;
        }
        Verdict::Break(back)
    }

    /// What to take off the decode times of `track` in `stretch`, in the
    /// track's ticks. `None` while a track may still come that has a say in
    /// it; with `now` the answer is given from what is known.
    pub(crate) fn correction(&mut self, stretch: usize, track: usize, now: bool) -> Option<i64> {
        while self.settled <= stretch {
            let correction = self.settle(self.settled, now)?;
            self.stretches[self.settled].correction = Some(correction);
            self.settled += 1;
        }
        let correction = self.stretches[stretch].correction?;
        Some(ticks(correction, self.tracks[track].timescale))
    }

    /// The correction of a stretch, when every one before it has its own.
    fn settle(&self, index: usize, now: bool) -> Option<Time> {
        let stretch = &self.stretches[index];
        // Where a track counts as starting that has no sample here.
        let earliest = stretch
            .crossings
            .iter()
            .filter_map(|crossing| crossing.head)
            .min()
            .unwrap_or(stretch.first);
        // Whether the step is short enough to be one track's own overlap,
        // if another track says so.
        let overlap = (0..=LONGEST_OVERLAP).contains(&stretch.back);
        let mut smallest: Option<Time> = None;
        for (number, (track, crossing)) in self.tracks.iter().zip(&stretch.crossings).enumerate() {
            let from = match (crossing.from, track.position) {
                (Some(from), _) => from,
                // It has had no sample yet, or its first one is here.
                (None, None) => continue,
                (None, Some(position)) if position.stretch >= index => continue,
                (None, Some(_)) if track.apart_from >= Some(index) => continue,
                (None, Some(_)) if !now => return None,
                // It was there when the step came and has not made it.
                (None, Some(position))
                    if overlap && position.end >= stretch.first + stretch.back - ROUNDING =>
                {
                    return self.stretches[position.stretch].correction;
                }
                (None, Some(position)) => (position.stretch, position.end),
            };
            if let Some(head) = crossing.head
                && overlap
                && number != stretch.opened_by
                && head - from.1 >= -ROUNDING
            {
                // The clock went on for this track. The step was an overlap
                // in another one, whose samples are to keep their times.
                return self.stretches[from.0].correction;
            }
            let ended = from.1 - self.stretches[from.0].correction.unwrap_or(0);
            let room = crossing.head.unwrap_or(earliest) - ended;
            smallest = Some(smallest.map_or(room, |smallest| smallest.min(room)));
        }
        Some(smallest.unwrap_or(0))
    }
}

/// `ticks` of a timescale as a time, to the nearest picosecond.
fn time(ticks: i64, timescale: u32) -> Time {
    rounded(Time::from(ticks) * SECOND, Time::from(timescale.max(1)))
}

/// A time in the ticks of a timescale, to the nearest tick.
fn ticks(time: Time, timescale: u32) -> i64 {
    let ticks = rounded(time.saturating_mul(Time::from(timescale)), SECOND);
    i64::try_from(ticks).unwrap_or(if ticks < 0 { i64::MIN } else { i64::MAX })
}

/// `value / by` to the nearest whole number, halves away from zero.
fn rounded(value: Time, by: Time) -> Time {
    let half = if value < 0 { -(by / 2) } else { by / 2 };
    value.saturating_add(half) / by
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: usize = 0;
    const SOUND: usize = 1;

    /// Picture in 90000ths and sound in 48000ths of a second. Times below
    /// are in milliseconds, which both hold exactly.
    fn clock() -> Clock {
        Clock::new([90_000, 48_000])
    }

    fn scale(track: usize) -> i64 {
        [90, 48][track]
    }

    /// Places a run of one track from `from` to `to`, in samples of 10 ms
    /// or, over a tenth of a second, of a tenth of the run. Returns the
    /// stretch of the last.
    fn run(clock: &mut Clock, track: usize, from: i64, to: i64) -> usize {
        let step = ((to - from) / 10).max(10);
        let mut stretch = 0;
        let mut at = from;
        while at < to {
            let length = u32::try_from(step.min(to - at) * scale(track)).expect("a length");
            stretch = clock.place(track, at * scale(track), length);
            at += step;
        }
        stretch
    }

    /// What is known of a correction, in milliseconds.
    fn off(clock: &mut Clock, stretch: usize, now: bool) -> Option<i64> {
        let picture = clock.correction(stretch, PICTURE, now)?;
        let sound = clock.correction(stretch, SOUND, now)?;
        assert_eq!(picture * 48, sound * 90, "one amount of time for both");
        Some(picture / 90)
    }

    #[test]
    fn small_steps_change_nothing() {
        let mut clock = clock();
        let mut start = 1000;
        for piece in 0..300 {
            // Every piece starts 5 ms before the stated end of the last in
            // the picture, and 5 ms after it in the sound.
            assert_eq!(run(&mut clock, PICTURE, start, start + 105), 0, "{piece}");
            assert_eq!(run(&mut clock, SOUND, start, start + 95), 0, "{piece}");
            start += 100;
        }
        assert_eq!(off(&mut clock, 0, false), Some(0));
    }

    #[test]
    fn an_overlap_in_one_track_only_is_not_a_break() {
        for (stepping, going) in [(PICTURE, SOUND), (SOUND, PICTURE)] {
            let mut clock = clock();
            // Pieces of 500 ms that start 200 ms early, against pieces of
            // 500 ms that do not, until they are 60 s apart.
            for piece in 0..300 {
                let stepped = run(&mut clock, stepping, piece * 300, piece * 300 + 500);
                let went = run(&mut clock, going, piece * 500, piece * 500 + 500);
                assert_eq!(off(&mut clock, stepped, false), Some(0), "{piece}");
                assert_eq!(off(&mut clock, went, false), Some(0), "{piece}");
            }
        }
        // The same step in both is a break.
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 500);
        run(&mut clock, SOUND, 0, 500);
        run(&mut clock, PICTURE, 300, 800);
        run(&mut clock, SOUND, 300, 800);
        assert_eq!(off(&mut clock, 1, false), Some(-200));
    }

    #[test]
    fn an_overstated_length_is_not_a_break() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 40);
        let length = u32::try_from(2960 * scale(PICTURE)).expect("a length");
        assert_eq!(clock.place(PICTURE, 40 * scale(PICTURE), length), 0);
        assert_eq!(run(&mut clock, PICTURE, 80, 120), 0);
    }

    #[test]
    fn a_hole_is_measured_from_the_end_of_all_tracks() {
        // 9.9 s in the picture and 10.1 s in the sound, either one first.
        // The stretch in which there is neither is 9.9 s in both cases.
        let mut held = clock();
        run(&mut held, PICTURE, 0, 1200);
        run(&mut held, SOUND, 0, 1000);
        assert_eq!(run(&mut held, PICTURE, 11_100, 12_000), 0);
        assert_eq!(run(&mut held, SOUND, 11_100, 12_000), 0);

        let mut held = clock();
        run(&mut held, PICTURE, 0, 1200);
        run(&mut held, SOUND, 0, 1000);
        assert_eq!(run(&mut held, SOUND, 11_100, 12_000), 0);
        assert_eq!(run(&mut held, PICTURE, 11_100, 12_000), 0);
    }

    #[test]
    fn a_break_forward_is_closed_up_by_one_amount() {
        for order in [[PICTURE, SOUND], [SOUND, PICTURE]] {
            let mut clock = clock();
            run(&mut clock, PICTURE, 0, 1000);
            run(&mut clock, SOUND, 0, 1000);
            for track in order {
                // The sound comes back 200 ms before the picture.
                let from = if track == SOUND { 12_000 } else { 12_200 };
                assert_eq!(run(&mut clock, track, from, 13_000), 1);
            }
            assert_eq!(off(&mut clock, 1, false), Some(11_000));
        }
        // One jump on either side of the limit: the first to cross decides
        // for both.
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 1000);
        run(&mut clock, SOUND, 0, 1000);
        assert_eq!(run(&mut clock, SOUND, 11_100, 12_000), 1);
        assert_eq!(run(&mut clock, PICTURE, 10_900, 12_000), 1);
        assert_eq!(off(&mut clock, 1, false), Some(9900));
    }

    #[test]
    fn a_restart_waits_for_every_track() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 1000);
        run(&mut clock, SOUND, 60, 1080);
        assert_eq!(run(&mut clock, PICTURE, 0, 500), 1);
        assert_eq!(off(&mut clock, 1, false), None, "the sound may be first");
        assert_eq!(off(&mut clock, 0, false), Some(0));
        assert_eq!(run(&mut clock, SOUND, 60, 500), 1);
        // The sound follows on directly, the picture 20 ms after its end.
        assert_eq!(off(&mut clock, 1, false), Some(-1020));
        // A second restart is counted from the first.
        assert_eq!(run(&mut clock, SOUND, 60, 500), 2);
        assert_eq!(run(&mut clock, PICTURE, 0, 500), 2);
        assert_eq!(off(&mut clock, 2, false), Some(-1520));
    }

    #[test]
    fn samples_from_before_the_break_may_still_come() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 1000);
        run(&mut clock, SOUND, 0, 500);
        assert_eq!(run(&mut clock, PICTURE, 0, 500), 1);
        assert_eq!(run(&mut clock, SOUND, 500, 990), 0);
        assert_eq!(run(&mut clock, SOUND, 990, 1010), 0);
        assert_eq!(run(&mut clock, SOUND, 1010, 1030), 0);
        assert_eq!(off(&mut clock, 1, false), None);
        assert_eq!(run(&mut clock, SOUND, 0, 500), 1);
        assert_eq!(off(&mut clock, 1, false), Some(-1030));
    }

    #[test]
    fn a_track_that_pauses_ends_or_starts_late_is_no_break() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 1000);
        // The sound starts late, the picture pauses for a minute.
        for second in 5..70 {
            assert_eq!(
                run(&mut clock, SOUND, second * 1000, (second + 1) * 1000),
                0
            );
        }
        assert_eq!(run(&mut clock, PICTURE, 70_000, 71_000), 0);
        // The sound has ended; the picture goes on alone.
        for second in 71..90 {
            assert_eq!(
                run(&mut clock, PICTURE, second * 1000, (second + 1) * 1000),
                0
            );
        }
        // After a restart nothing of the picture is put before its end.
        assert_eq!(run(&mut clock, PICTURE, 0, 1000), 1);
        assert_eq!(run(&mut clock, SOUND, 0, 1000), 1);
        assert_eq!(off(&mut clock, 1, false), Some(-90_000));
    }

    #[test]
    fn a_track_that_does_not_come_is_not_waited_for_when_asked_now() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 2000);
        run(&mut clock, SOUND, 0, 2100);
        run(&mut clock, PICTURE, 0, 2000);
        assert_eq!(off(&mut clock, 1, false), None);
        // The new picture waits for the end of the sound.
        assert_eq!(off(&mut clock, 1, true), Some(-2100));
        // The sound that comes after all goes by the same correction.
        assert_eq!(run(&mut clock, SOUND, 600, 1000), 1);
        assert_eq!(off(&mut clock, 1, false), Some(-2100));

        // After a short step it is taken to have gone on, if it was there.
        for (sound_ends, wanted) in [(2000, 0), (1000, -200)] {
            let mut clock = self::clock();
            run(&mut clock, PICTURE, 0, 2000);
            run(&mut clock, SOUND, 0, sound_ends);
            run(&mut clock, PICTURE, 1800, 2400);
            assert_eq!(off(&mut clock, 1, true), Some(wanted));
        }
    }

    #[test]
    fn a_restart_is_seen_however_short_the_stretch_was() {
        let mut clock = Clock::new([1000]);
        for piece in 0..5 {
            assert_eq!(clock.place(0, 500, 40), piece);
            let wanted = -40 * i64::try_from(piece).expect("small");
            assert_eq!(clock.correction(piece, 0, false), Some(wanted));
        }
    }

    #[test]
    fn a_track_that_misses_a_whole_stretch_comes_back_in_step() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 100_000);
        run(&mut clock, SOUND, 0, 100_000);
        // Thirty seconds of picture alone on another clock, then the first
        // clock again.
        assert_eq!(run(&mut clock, PICTURE, 0, 30_000), 1);
        assert_eq!(run(&mut clock, PICTURE, 100_000, 102_000), 2);
        assert_eq!(run(&mut clock, SOUND, 100_000, 102_000), 2);
        assert_eq!(off(&mut clock, 1, false), Some(-100_000));
        assert_eq!(off(&mut clock, 2, false), Some(-30_000));
    }

    #[test]
    fn a_track_that_never_had_a_sample_has_no_say() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 1000);
        run(&mut clock, PICTURE, 0, 1000);
        assert_eq!(off(&mut clock, 1, false), Some(-1000));
    }

    #[test]
    fn one_track_alone_on_a_broken_clock_does_not_stop_the_other() {
        let mut clock = clock();
        run(&mut clock, PICTURE, 0, 60_000);
        run(&mut clock, SOUND, 0, 60_000);
        // The picture starts again from zero, the sound plays on.
        assert_eq!(run(&mut clock, PICTURE, 0, 2000), 1);
        assert_eq!(run(&mut clock, SOUND, 60_000, 61_000), 0);
        assert_eq!(run(&mut clock, SOUND, 61_000, 62_000), 0);
        assert_eq!(off(&mut clock, 1, false), Some(-60_000));
        assert_eq!(run(&mut clock, PICTURE, 2000, 4000), 1);
        assert_eq!(run(&mut clock, SOUND, 62_000, 64_000), 0);
    }

    #[test]
    fn no_timescale_loses_a_tick() {
        for scale in [1, 1000, 44_100, 90_000, 10_000_000, u32::MAX] {
            for value in [0, 1, 7, 44_099, i64::from(u32::MAX) * 3 + 1, i64::MAX] {
                assert_eq!(ticks(time(value, scale), scale), value, "{value} / {scale}");
                assert_eq!(ticks(time(-value, scale), scale), -value);
            }
        }
        assert_eq!(ticks(Time::MAX, u32::MAX), i64::MAX);
        assert_eq!(ticks(Time::MIN, u32::MAX), i64::MIN);
    }
}
