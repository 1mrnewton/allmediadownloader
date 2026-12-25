//! The times in a transport stream: which of them hold, and where they are.
//!
//! The clock has 33 bits at 90 000 ticks a second and starts again from zero
//! after 26.5 hours, so two times are compared by the shorter way round, and
//! all are put on one line that goes on ([`Line`]).
//!
//! # A wrong one
//!
//! One damaged bit makes a time wrong by anything up to half a turn of the
//! clock. Taken as it is, it would move everything after it. A clock that
//! breaks between two pieces looks the same at first. What tells them apart is
//! the next time of the same stream: after a break it goes on from the new
//! place, and after a wrong one from the old. So every PES packet waits for
//! the next one that has a time ([`Times`]). When its own turns out to be
//! wrong, it gets the place between its neighbours.
//!
//! A time that is wrong by less than [`ROUNDING`] is not noticed. The copy
//! evens that out.

use std::collections::VecDeque;

use cutlass_mpegts::{es::Pes, pes::RawPes, time};

/// How far two times that follow each other may be apart to belong
/// together: ten seconds.
const NEAR: i64 = 900_000;

/// A step back of up to this much is rounding: 50 ms.
const ROUNDING: i64 = 4500;

/// Times that agree but for their own rounding: 2 ms.
const EXACT: i64 = 180;

const SECOND: i64 = 90_000;

/// The distance from one picture to the next while nothing says what it is.
const USUAL: i64 = 3000;

/// How many bytes, and PES packets, may wait for a time.
const WAITING: (usize, usize) = (4 * 1024 * 1024, 1024);

/// So many wrong times among [`RUN`] right ones are no damage. The writer has
/// put the times down in another order.
const WRONG: u32 = 3;
const RUN: u32 = 32;

/// Which of the two streams that are copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Picture,
    Sound,
}

/// What comes next in one of them.
#[derive(Debug)]
pub(crate) enum Part<P> {
    Pes {
        pes: P,
        /// Whether its end is missing.
        short: bool,
    },
    /// Something is missing here.
    Break,
}

/// The one line all times of a program are put on.
#[derive(Default)]
pub(crate) struct Line {
    /// Where the last time that holds is.
    at: Option<i64>,
    /// The last time each of the two streams had, whether it holds or not.
    heard: [Option<u64>; 2],
}

impl Line {
    /// Puts a time on the line, at the place that is nearest to the last.
    fn place(&mut self, raw: u64) -> i64 {
        // The line starts one turn in, so that what comes a little before
        // the first time is not below zero.
        let first = time::WRAP.saturating_add(i64::try_from(raw).unwrap_or(0));
        let at = time::unwrap(raw, self.at.unwrap_or(first));
        self.at = Some(at);
        at
    }
}

/// The times of one stream.
pub(crate) struct Times {
    which: Which,
    /// The last time that holds.
    at: Option<u64>,
    /// The file it was in.
    file: u64,
    /// How far from it the next is due.
    step: Option<i64>,
    /// What waits to be sure of a time: a PES packet that has one, and what
    /// came after it, with the length of its sound where that is known. Two
    /// may wait where a clock starts, because of two times that don't agree
    /// it takes a third to say which is wrong.
    waiting: VecDeque<(Part<RawPes>, Option<i64>)>,
    /// Wrong times, and how many held since the last of them.
    wrong: u32,
    held: u32,
}

impl Times {
    pub(crate) fn new(which: Which) -> Self {
        Self {
            which,
            at: None,
            file: 0,
            step: None,
            waiting: VecDeque::new(),
            wrong: 0,
            held: 0,
        }
    }

    /// The bytes that wait.
    pub(crate) fn waiting(&self) -> usize {
        let parts = self.waiting.iter();
        parts
            .map(|(part, _)| match part {
                Part::Pes { pes, .. } => pes.payload.len(),
                Part::Break => 0,
            })
            .sum()
    }

    /// Takes what comes next and adds what is ready to `out`. `lasts` is the
    /// length of the sound that starts in it.
    pub(crate) fn take(
        &mut self,
        part: Part<RawPes>,
        lasts: Option<i64>,
        line: &mut Line,
        out: &mut Vec<Part<Pes>>,
    ) -> Result<(), String> {
        if let Some(time) = stated(&part) {
            line.heard[self.which as usize] = Some(time);
            self.settle(Some(time), line, out)?;
        } else if self.waiting.is_empty() {
            out.push(part.map(|pes| with(pes, None, None)));
            return Ok(());
        }
        self.waiting.push_back((part, lasts));
        if self.waiting.len() > WAITING.1 || self.waiting() > WAITING.0 {
            self.settle(None, line, out)?;
        }
        Ok(())
    }

    /// Gives out what waits for a time. `next` is that time, or `None` when
    /// it isn't waited for any longer.
    pub(crate) fn settle(
        &mut self,
        next: Option<u64>,
        line: &mut Line,
        out: &mut Vec<Part<Pes>>,
    ) -> Result<(), String> {
        while let Some((part, lasts)) = self.waiting.pop_front() {
            let (Part::Pes { pes, short }, Some(time)) = (&part, stated(&part)) else {
                // It has no time, and that before it has been settled.
                out.push(part.map(|pes| with(pes, None, None)));
                continue;
            };
            let short = *short;
            let rival = self.waiting.iter().find_map(|(part, _)| stated(part));
            let untimed = self.waiting.iter();
            let untimed = untimed.take_while(|(part, _)| stated(part).is_none());
            let around = Around {
                time,
                next: rival.or(next),
                after: rival.and(next),
                over: next.is_none(),
                lasts: untimed.fold(lasts, |sum, (part, lasts)| match part {
                    Part::Pes { .. } => Some(sum?.saturating_add((*lasts)?)),
                    Part::Break => sum,
                }),
            };
            let Some(holds) = self.holds(&around, line) else {
                self.waiting.push_front((part, lasts));
                return Ok(());
            };
            if !holds {
                self.count_wrong()?;
                let Part::Pes { pes, .. } = part else {
                    continue;
                };
                out.push(self.mended(pes, short, &around, line));
                continue;
            }
            self.held = self.held.saturating_add(1);
            if self.held > RUN {
                self.wrong = 0;
            }
            let stepped = self.at.map(|at| distance(at, time));
            let stepped = stepped.filter(|step| (1..=NEAR).contains(step));
            self.step = match self.which {
                Which::Picture => stepped.or(self.step),
                Which::Sound => around.lasts,
            };
            self.at = Some(time);
            self.file = pes.position;
            let decode = line.place(time);
            let show = pes.pts.map(|raw| time::unwrap(raw, decode));
            out.push(part.map(|pes| with(pes, show, Some(decode))));
        }
        Ok(())
    }

    fn count_wrong(&mut self) -> Result<(), String> {
        self.held = 0;
        self.wrong += 1;
        // Sound comes in one order only.
        if self.which == Which::Picture && self.wrong >= WRONG {
            return Err(
                "the times of its video go back and forth, so its pictures can't be put in order"
                    .into(),
            );
        }
        Ok(())
    }

    /// Whether a time is right, by those before and after it in the same
    /// stream, and where they say nothing, by the other stream. `None` when
    /// one more is needed to tell.
    fn holds(&self, around: &Around, line: &Line) -> Option<bool> {
        let Around {
            time, next, after, ..
        } = *around;
        let other = line.heard[1 - self.which as usize];
        let beside = |to: u64| other.is_some_and(|other| distance(other, to).abs() <= NEAR);
        // How long until the next, as far as that is known.
        let lasts = match self.which {
            Which::Picture => self.step,
            Which::Sound => around.lasts,
        };
        Some(match (self.at, next) {
            (None, None) => true,
            (None, Some(next)) if follows(time, next) => true,
            (None, Some(next)) if beside(time) != beside(next) => beside(time),
            (None, Some(_)) if around.over => true,
            (None, Some(next)) => follows(time, after?) || !follows(next, after?),
            (Some(at), None) => {
                let as_due = self
                    .step
                    .is_some_and(|step| (distance(at, time) - step).abs() <= ROUNDING.max(step));
                match other.map(|other| distance(other, time)) {
                    // Not past everything the other has.
                    Some(past) => {
                        follows(at, time) && (as_due || past <= SECOND) || past.abs() <= SECOND
                    }
                    None => follows(at, time),
                }
            }
            (Some(at), Some(next)) => {
                // How far the next is from where it is due, if this one is
                // right and if it isn't.
                let step = self.step.unwrap_or(0);
                let late = (distance(at, time) - step).abs();
                let right = (distance(time, next) - lasts.unwrap_or(0)).abs();
                let wrong = (distance(at, next) - step - lasts.unwrap_or(0)).abs();
                // Sound says itself how long it lasts.
                let is_known = self.which == Which::Sound && lasts.is_some();
                if is_known && late > ROUNDING && right > ROUNDING && wrong <= ROUNDING {
                    return Some(false);
                }
                match (follows(at, time), follows(time, next), follows(at, next)) {
                    (true, true, _) | (true, false, false) => true,
                    // Right on time, so it is the next that is wrong.
                    (true, false, true) => late <= EXACT,
                    (false, true, false) => true,
                    (false, true, true) => right <= wrong,
                    (false, false, true) => false,
                    (false, false, false) if beside(time) || around.over => beside(time),
                    // The clock starts anew here, and this one is wrong or
                    // the next.
                    (false, false, false) => follows(time, after?),
                }
            }
        })
    }

    /// A PES packet whose time is wrong, with the one it may have had.
    fn mended(&mut self, pes: RawPes, short: bool, around: &Around, line: &mut Line) -> Part<Pes> {
        let step = self.step.unwrap_or(USUAL);
        let time = match (self.at, around.next) {
            (Some(at), None) => moved(at, step),
            (Some(at), Some(next)) if follows(at, next) => {
                let between = distance(at, next);
                let step = if step < between { step } else { between / 2 };
                moved(at, step)
            }
            // A clock starts anew where a file does.
            (Some(at), Some(_)) if self.file == pes.position => moved(at, step),
            (_, Some(next)) if self.which == Which::Picture => moved(next, -step),
            // Nothing says how long before the next this sound starts.
            _ => return Part::Break,
        };
        self.at = Some(time);
        self.file = pes.position;
        if self.which == Which::Sound {
            // It follows on from the sound before it.
            self.step = around.lasts;
            let pes = with(pes, None, None);
            return Part::Pes { pes, short };
        }
        let decode = line.place(time);
        // The time it is shown at may be right.
        let show = pes.pts.filter(|_| pes.dts.is_some());
        let show = show.map_or(decode, |raw| time::unwrap(raw, decode));
        let pes = with(pes, Some(show), Some(decode));
        Part::Pes { pes, short }
    }
}

impl<P> Part<P> {
    fn map<Q>(self, change: impl FnOnce(P) -> Q) -> Part<Q> {
        match self {
            Self::Pes { pes, short } => Part::Pes {
                pes: change(pes),
                short,
            },
            Self::Break => Part::Break,
        }
    }
}

/// A time and what comes after it.
struct Around {
    time: u64,
    next: Option<u64>,
    /// The one after that, if the first two did not suffice.
    after: Option<u64>,
    /// Whether no other will come.
    over: bool,
    /// How long what has this time lasts, where that is known.
    lasts: Option<i64>,
}

/// The time by which PES packets are in order: when their contents are
/// decoded.
fn stated(part: &Part<RawPes>) -> Option<u64> {
    match part {
        Part::Pes { pes, .. } => pes.dts.or(pes.pts),
        Part::Break => None,
    }
}

/// Whether one time may come next after another.
fn follows(from: u64, to: u64) -> bool {
    (-ROUNDING..=NEAR).contains(&distance(from, to))
}

fn with(pes: RawPes, show: Option<i64>, decode: Option<i64>) -> Pes {
    Pes {
        payload: pes.payload,
        pts: show,
        dts: decode,
        position: pes.position,
    }
}

/// How far it is from one time to another, the shorter way round.
fn distance(from: u64, to: u64) -> i64 {
    let from = i64::try_from(from).unwrap_or(0);
    time::unwrap(to, from) - from
}

fn moved(time: u64, by: i64) -> u64 {
    let time = i64::try_from(time).unwrap_or(0).saturating_add(by);
    u64::try_from(time.rem_euclid(time::WRAP)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TURN: u64 = time::WRAP as u64;

    /// Where the times of PES packets of one stream end up, counted from the
    /// start of the line. -1 for one without a time and -2 for a break.
    fn placed(which: Which, times: &[u64]) -> Vec<i64> {
        let mut line = Line::default();
        with_line(which, times, &mut line).expect("read")
    }

    fn with_line(which: Which, times: &[u64], line: &mut Line) -> Result<Vec<i64>, String> {
        let mut all = Times::new(which);
        let mut out = Vec::new();
        for time in times {
            let pes = RawPes {
                pts: Some(*time),
                ..RawPes::default()
            };
            let lasts = (which == Which::Sound).then_some(3000);
            all.take(Part::Pes { pes, short: false }, lasts, line, &mut out)?;
        }
        all.settle(None, line, &mut out)?;
        let at = |part: &Part<Pes>| match part {
            Part::Pes { pes, .. } => pes.dts.map_or(-1, |at| at - time::WRAP),
            Part::Break => -2,
        };
        Ok(out.iter().map(at).collect())
    }

    #[test]
    fn times_go_on_over_the_turn_of_the_clock() {
        let times = [TURN - 6000, TURN - 3000, 0, 3000];
        let turn = time::WRAP;
        let want = [turn - 6000, turn - 3000, turn, turn + 3000];
        assert_eq!(placed(Which::Picture, &times), want);
        assert_eq!(placed(Which::Sound, &times), want);
    }

    #[test]
    fn a_time_with_a_wrong_bit_gets_the_place_between_its_neighbours() {
        let right: Vec<u64> = (0..12).map(|number| 1_000_000 + number * 3000).collect();
        for bit in 0..33 {
            for wrong in 0..12 {
                let mut times = right.clone();
                times[wrong] ^= 1 << bit;
                for which in [Which::Picture, Which::Sound] {
                    let got = placed(which, &times);
                    for (number, at) in got.iter().enumerate() {
                        let off = match at {
                            // Nothing says when the first sound was.
                            -2 if number == 0 && wrong == 0 => 0,
                            // Sound goes on from the sound before it.
                            -1 => {
                                assert_eq!((which, number), (Which::Sound, wrong));
                                0
                            }
                            at => at - right[number] as i64,
                        };
                        // At the very end nothing comes that could tell, and
                        // nothing came before the start.
                        let allowed = match wrong {
                            0 | 11 if number == wrong => NEAR,
                            _ if number == wrong => ROUNDING + 3000,
                            0 if number == 1 => ROUNDING,
                            _ => 0,
                        };
                        assert!(
                            off.abs() <= allowed,
                            "{which:?}, bit {bit} of {wrong}: {got:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn two_times_that_do_not_agree_are_both_kept() {
        for which in [Which::Picture, Which::Sound] {
            let far = 4_200_000_000;
            assert_eq!(placed(which, &[3000, far])[0], 3000);
            assert_eq!(placed(which, &[3000, far]).len(), 2);
        }
    }

    #[test]
    fn a_wrong_first_time_does_not_count() {
        for far in [4_200_000_000, 2_000_000] {
            let got = placed(Which::Picture, &[far, 3000, 6000, 9000]);
            assert_eq!(got, [0, 3000, 6000, 9000]);
            let got = placed(Which::Sound, &[far, 3000, 6000, 9000]);
            assert_eq!(got, [-2, 3000, 6000, 9000]);
        }
    }

    #[test]
    fn a_jump_that_stays_is_followed() {
        let hours = 4_200_000_000;
        let times = [3000, 6000, hours, hours + 3000, 2 * hours, 2 * hours + 3000];
        for which in [Which::Picture, Which::Sound] {
            let want = times.map(|time| time as i64);
            assert_eq!(placed(which, &times), want, "{which:?}");
            // Back by a little, and by much.
            let times = [900_000, 903_000, 850_000, 853_000, 0, 3000];
            let want = times.map(|time| time as i64);
            assert_eq!(placed(which, &times), want, "{which:?}");
        }
    }

    #[test]
    fn a_wrong_time_beside_a_jump_is_told_from_it() {
        let hour = 324_000_000;
        // The last before the jump, the first after it, and the second.
        for wrong in 1..4 {
            let right = [3000, 6000, hour, hour + 3000, hour + 6000, hour + 9000];
            let mut times = right;
            times[wrong] ^= 1 << 31;
            let mut line = Line::default();
            let (mut all, mut out) = (Times::new(Which::Picture), Vec::new());
            for (number, time) in times.into_iter().enumerate() {
                let pes = RawPes {
                    pts: Some(time),
                    position: u64::from(number > 1),
                    ..RawPes::default()
                };
                let part = Part::Pes { pes, short: false };
                all.take(part, None, &mut line, &mut out).expect("read");
            }
            all.settle(None, &mut line, &mut out).expect("read");
            let at = |part: &Part<Pes>| match part {
                Part::Pes { pes, .. } => pes.dts.map_or(-1, |at| at - time::WRAP),
                Part::Break => -2,
            };
            let got: Vec<i64> = out.iter().map(at).collect();
            assert_eq!(got, right.map(|time| time as i64), "{wrong}");
        }
    }

    #[test]
    fn pictures_may_last_as_long_as_they_like() {
        let times = [0, 9000, 26_100, 27_000, 27_900, 400_000, 403_000, 700_000];
        let want = times.map(|time| time as i64);
        assert_eq!(placed(Which::Picture, &times), want);
    }

    #[test]
    fn at_the_end_the_other_stream_tells() {
        let hour = 324_000_000;
        // The picture has gone to the new place as well, or has not.
        for (picture, last) in [(hour + 10_000, hour as i64), (9000, -1)] {
            let mut line = Line::default();
            line.heard[Which::Picture as usize] = Some(picture);
            let got = with_line(Which::Sound, &[3000, 6000, hour], &mut line);
            assert_eq!(got.expect("read"), [3000, 6000, last]);
        }
    }

    #[test]
    fn times_in_another_order_are_refused() {
        // When pictures are shown, for want of when they are decoded.
        let times: Vec<u64> = (0..10)
            .flat_map(|run| [3, 1, 2].map(|at| (run * 3 + at) * 7200))
            .collect();
        let error = with_line(Which::Picture, &times, &mut Line::default()).expect_err("refused");
        assert!(error.contains("back and forth"), "{error}");
    }

    #[test]
    fn what_waits_is_bounded() {
        let mut times = Times::new(Which::Picture);
        let (mut line, mut out) = (Line::default(), Vec::new());
        for number in 0..5000 {
            let pes = RawPes {
                payload: vec![0; 10_000],
                pts: (number == 0).then_some(3000),
                ..RawPes::default()
            };
            let part = Part::Pes { pes, short: false };
            times.take(part, None, &mut line, &mut out).expect("read");
            assert!(times.waiting() <= WAITING.0 + 10_000);
        }
        assert_eq!(out.len(), 5000);
    }
}
