//! One clock for all tracks of an input.
//!
//! The samples of an input carry the times the input's clock gave them, and
//! picture and sound belong together because they were stamped by that one
//! clock. A copy has to keep that: samples that were shown together stay
//! together, however many files the input was cut into and however badly
//! their times join up. This module says what is taken off the times of
//! every sample to get its place on the output's clock.
//!
//! A stream's clock can break only between two of its pieces, and each piece
//! is a file of its own. So the clock is looked at **once per file, where the
//! file starts, from the first samples of all its tracks** ([`Clock::enter`]).
//! What is found holds for all tracks and for the whole file:
//!
//! - **The clock goes on** when one of the tracks goes on: its new samples
//!   start at or after the end of its old ones, or earlier by no more than
//!   [`ROUNDING`], or while the last of them was still shown, whose length
//!   was then overstated. Nothing is corrected. The copy makes the sample
//!   before the step shorter or longer to fit, and because it works from the
//!   given time, never from the sum of the lengths, nothing adds up. A track
//!   that steps back by up to [`LONGEST_OVERLAP`] while another goes on is
//!   left where it is too: the samples of that overlap, for which the output
//!   has no room, pass by in an instant.
//! - **A stretch with nothing in it is held**, up to [`LONGEST_HOLE`]: a
//!   piece is missing, and everything after it keeps its time. What counts
//!   is the stretch in which *no* track has a sample. It is held however long
//!   it is when the file has one track alone and a later file shows that the
//!   other goes on from where it was ([`Head::Passes`]).
//! - **Anything else is a break in the clock**: a jump back, or a longer
//!   stretch with nothing in it. It is closed up by one correction for all
//!   tracks, those that are not in the file included. It is the largest that
//!   puts no track's new samples before the end of its old ones.
//!
//! A picture may be decoded long before it is shown, when others are shown
//! before it that stand for long. Until it is shown nothing has ended: the
//! time up to there is no hole, and after a break nothing is shown before it.
//!
//! The same goes for the first picture of a file. An encoder that puts pictures
//! between others has it decoded one or two whole pictures early, which is many
//! seconds when they stand for long. So where a file says when its first samples
//! are shown, tracks belong together when these times are near each other, and
//! a break is closed up by them where the decode times would leave a gap. Such
//! a picture is then due to be decoded before the end of what is there already.
//! It is decoded later, and shown when it should be ([`Taken::later`]).
//!
//! Only a track that was in the file before can say that the clock goes on.
//! One that was away and comes back at the very time it left is no sign of
//! anything: the clock may have been set back meanwhile.
//!
//! **Inside a file the times are trusted as they are.** The one thing that is
//! looked for is a track that starts again there, because it could only be
//! copied out of step ([`Clock::sample`]).
//!
//! # Limits
//!
//! - **Tracks on clocks of their own.** When one track jumps back and another
//!   goes on, more than [`LONGEST_HOLE`] away from it, each goes by its own
//!   correction until their times are near each other again.
//! - **Files that hold one track each, cut at different moments.** The first
//!   file after a break says how it is closed up. If the next one holds the
//!   other track from before the break, the two are out of step, by up to
//!   the length of the break, in everything that is read until both tracks
//!   are past it.
//!
//! Times here are whole picoseconds, fine enough that no timescale a file
//! can state loses a tick on the way there and back.
//!
//! Like [`crate::timing`] this is arithmetic on plain numbers, with no file
//! and no Cutlass type.

use crate::heads::Head;

/// A moment or a length of time, in picoseconds.
type Time = i128;

const SECOND: Time = 1_000_000_000_000;

/// The longest stretch without a sample of any track that is taken as a
/// hole and held. A longer one is a break in the clock. Tracks further apart
/// than this may also have clocks of their own.
///
/// It is the same for pictures alone, where nothing says whether one stood for
/// that long between two files or the clock jumped: the gap is closed up, and
/// the picture before it lasts no longer than its file says.
const LONGEST_HOLE: Time = 10 * SECOND;

/// A step back of up to this much is rounding in the input's times.
const ROUNDING: Time = SECOND / 20;

/// The longest step back in one track that is taken as an overlap in that
/// track when another track goes on.
const LONGEST_OVERLAP: Time = SECOND;

/// Where a track is on the output's clock.
#[derive(Debug, Clone, Copy)]
struct Place {
    /// When its first sample since the last correction starts.
    first: Time,
    /// When its last sample starts.
    last: Time,
    /// When its last sample ends.
    end: Time,
    /// The furthest it got in any file, the one that is being read left out
    /// until it is over. In each its last sample's end counts, because the
    /// length of an earlier one was overstated if that ends later.
    furthest: Time,
}

#[derive(Debug)]
struct Track {
    timescale: u32,
    /// What is taken off its times at present.
    correction: Time,
    place: Option<Place>,
    /// Whether the correction is new, and no sample has been placed by it.
    corrected: bool,
    /// When its first sample in the file that is being read starts, on the
    /// output's clock.
    began: Option<Time>,
    /// How long after its start its first sample is shown.
    delay: Option<Time>,
    /// When the sample that is shown last would start with that delay, on the
    /// output's clock. This is after the track's end when a picture is still to
    /// be shown long after all that were decoded.
    waits: Option<Time>,
    /// When the sample that is shown last is shown, and until when, on the
    /// output's clock.
    shown: Option<(Time, Time)>,
    /// Whether the way from decode to show became another in a file since the
    /// last break. Then samples may be due to be decoded too early.
    by_show: bool,
    /// How much later the last sample is decoded than it is due.
    late: Time,
}

/// A track at the start of a file.
struct Arrival {
    track: usize,
    /// The time of its first sample there, on the input's clock.
    at: Time,
    /// When that is shown.
    show: Time,
    /// How far that is from the end of its last sample; negative for a step
    /// back. `None` for a track that had no sample before.
    step: Option<Time>,
    /// Whether the track goes on from where it was.
    goes_on: bool,
}

/// When a track starts in a file, on the input's clock.
#[derive(Debug, Clone, Copy)]
struct Start {
    decode: Time,
    /// When its first sample is shown, if the file says so.
    show: Option<Time>,
}

/// What the clock does to the times of a sample, in the track's ticks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Taken {
    /// What is taken off both.
    pub(crate) off: i64,
    /// How much later it is decoded. It is not shown before that.
    pub(crate) later: i64,
}

/// The times of a track start again inside a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StartsAgain;

/// The clock of one input.
#[derive(Debug)]
pub(crate) struct Clock {
    tracks: Vec<Track>,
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
                    correction: 0,
                    place: None,
                    corrected: true,
                    began: None,
                    delay: None,
                    waits: None,
                    shown: None,
                    by_show: false,
                    late: 0,
                })
                .collect(),
        }
    }

    /// Goes on to the next file of the input, and decides what happened to
    /// the clock between the two. `heads` holds the first sample of each
    /// track in the new file. Every sample of the files before must have been
    /// given to [`Self::sample`].
    pub(crate) fn enter(&mut self, heads: &[Option<Head>]) {
        if heads.iter().all(Option::is_none) {
            return;
        }
        for track in &mut self.tracks {
            if let Some(place) = track.place.as_mut() {
                let end = track.waits.map_or(place.end, |waits| waits.max(place.end));
                place.furthest = place.furthest.max(end);
            }
        }
        let is_told = heads.contains(&Some(Head::Passes));
        let heads: Vec<Option<Start>> = self
            .tracks
            .iter()
            .zip(heads)
            .map(|(track, head)| {
                let (decode, show) = match (*head)? {
                    Head::At(decode) => (time(decode, track.timescale), None),
                    Head::Shown { decode, show } => {
                        let show = time(show, track.timescale);
                        (time(decode, track.timescale), Some(show))
                    }
                    Head::FollowsOn => {
                        let end = track.place.map_or(0, |place| place.end + track.correction);
                        (end, None)
                    }
                    Head::Passes => return None,
                };
                Some(Start { decode, show })
            })
            .collect();
        for (number, head) in heads.iter().enumerate() {
            let step = head.and_then(|head| self.step(number, head));
            self.tracks[number].by_show |= step.is_some_and(|(_, by_show)| by_show);
        }
        self.correct(&heads, is_told);
        for track in &mut self.tracks {
            track.began = None;
        }
    }

    /// Takes the next sample of a track and says what to take off its times.
    /// `show` is when it is shown.
    ///
    /// The times inside a file may step back by [`ROUNDING`], and further
    /// when the length of the sample before was overstated: up to the whole
    /// of it. A sample that is due earlier than that, or not after the first
    /// of its track in the file, starts the track again.
    pub(crate) fn sample(
        &mut self,
        track: usize,
        decode: i64,
        show: i64,
        duration: u32,
    ) -> Result<Taken, StartsAgain> {
        let track = &mut self.tracks[track];
        let on_output = |ticks: i64| time(ticks, track.timescale) - track.correction;
        let due = on_output(decode);
        let shown = on_output(show);
        // The first one that can still be decoded in its turn.
        let next = track.place.map(|place| {
            let after = place.last + time(1, track.timescale);
            if track.corrected { place.end } else { after }
        });
        // One that says it is shown before that comes in its turn all the same,
        // as long as the times to decode at go on.
        let is_in_order = |place: Place| due > place.last - track.late;
        let is_past = |place: Place| shown < place.last - ROUNDING;
        let is_moved = track
            .place
            .is_some_and(|place| is_in_order(place) && is_past(place));
        let later = match next {
            Some(next) if track.by_show && is_moved => ticks(next - due, track.timescale).max(0),
            Some(next) if track.by_show => ticks(next.min(shown) - due, track.timescale).max(0),
            _ => 0,
        };
        track.late = time(later, track.timescale);
        let starts = due + track.late;
        let shown = shown.max(starts);
        let end = starts + time(i64::from(duration), track.timescale);
        if let (Some(began), Some(place)) = (track.began, track.place)
            && starts < place.end
            && (starts <= began || starts < place.last - ROUNDING)
        {
            return Err(StartsAgain);
        }
        track.began.get_or_insert(starts);
        let waits = shown - *track.delay.get_or_insert(shown - due);
        track.waits = track.waits.max(Some(waits));
        if track.shown.is_none_or(|(last, _)| shown >= last) {
            track.shown = Some((shown, shown + end - starts));
        }
        track.place = Some(Place {
            first: match track.place {
                Some(place) if !track.corrected => place.first,
                _ => starts,
            },
            last: starts,
            end,
            furthest: track.place.map_or(end, |place| place.furthest),
        });
        track.corrected = false;
        Ok(Taken {
            off: ticks(track.correction, track.timescale),
            later,
        })
    }

    /// Corrects the clock where a file starts, if it broke there. `heads`
    /// says when each track starts in it. `is_told` is that a track which is
    /// not in it says that the clock goes on.
    fn correct(&mut self, heads: &[Option<Start>], is_told: bool) {
        let places = self.tracks.iter().filter_map(|track| track.place);
        let Some(reached) = places.map(|place| place.furthest).max() else {
            return;
        };
        // Until when something is shown. A picture that is there already may be
        // shown long after the last one that was decoded.
        let shown = self.tracks.iter().filter_map(|track| track.shown);
        let seen = shown.fold(reached, |seen, (_, end)| seen.max(end));
        let here: Vec<Arrival> = heads
            .iter()
            .enumerate()
            .filter_map(|(track, head)| Some(self.arrival(track, (*head)?)))
            .collect();

        // Those that were in the file before say whether the clock goes on;
        // when there is none, any track that has been here.
        let recent = |arrival: &Arrival| self.tracks[arrival.track].began.is_some();
        let any_recent = here.iter().any(recent);
        let mut witnesses = here
            .iter()
            .filter(|arrival| arrival.step.is_some() && (recent(arrival) || !any_recent))
            .peekable();
        let unheard = witnesses.peek().is_none();
        let going: Vec<&Arrival> = witnesses.filter(|arrival| arrival.goes_on).collect();

        // How long nothing is there. A picture alone that is decoded in its turn
        // says that the clock went on, however late it is shown. So does one that
        // is decoded right when the last ends, unless the sound starts when it is
        // shown: that is how a clip begins. But not when the sound had stopped
        // long before the pictures. Then it only comes back.
        let holes = here.iter().map(|arrival| {
            let is_next = arrival.step.is_some_and(|step| step.abs() <= ROUNDING);
            let opens = |other: &Arrival| {
                let place = self.tracks[other.track].place;
                let was_away = place.is_some_and(|place| seen - place.end > LONGEST_HOLE);
                other.track != arrival.track
                    && (other.show - arrival.show).abs() <= SECOND
                    && !was_away
            };
            let (at, after) = if here.len() == 1 || (is_next && !here.iter().any(opens)) {
                (arrival.at, reached)
            } else {
                (arrival.show, seen)
            };
            at - self.tracks[arrival.track].correction - after
        });
        let too_long = !is_told && holes.min().is_some_and(|hole| hole > LONGEST_HOLE);
        // Tracks that had clocks of their own and are near each other again.
        let near = |a: &Arrival, b: &Arrival| {
            (a.at - b.at).abs().min((a.show - b.show).abs()) <= LONGEST_HOLE
        };
        let reunited = here.iter().any(|a| {
            here.iter().any(|b| {
                near(a, b) && self.tracks[a.track].correction != self.tracks[b.track].correction
            })
        });
        if too_long || reunited || (going.is_empty() && !unheard) {
            self.close_up(heads, |_| true);
            return;
        }

        let jumped: Vec<&Arrival> = here
            .iter()
            .filter(|arrival| {
                !arrival.goes_on && arrival.step.is_some_and(|step| step < -LONGEST_OVERLAP)
            })
            .collect();
        if jumped.is_empty() {
            return;
        }
        if going.iter().any(|a| jumped.iter().any(|b| near(a, b))) {
            self.close_up(heads, |_| true);
            return;
        }
        // The ones that go on are left where they are, and the ones that
        // jumped take those with them that are near.
        let moves: Vec<usize> = here
            .iter()
            .filter(|a| jumped.iter().any(|b| near(a, b)))
            .map(|arrival| arrival.track)
            .collect();
        self.close_up(heads, |track| moves.contains(&track));
    }

    fn arrival(&self, track: usize, start: Start) -> Arrival {
        let at = start.decode;
        let Track {
            correction,
            place,
            late,
            ..
        } = self.tracks[track];
        // One that is due after the last was is in order, also when that one
        // is decoded later than it was due.
        let starts = at - correction + late;
        let step = place.map(|place| starts - place.end);
        let goes_on = place.is_some_and(|place| {
            let step = starts - place.end;
            // Back where the track came in is a restart, however short the
            // time since was.
            step >= 0 || (starts > place.first && (step >= -ROUNDING || starts > place.last))
        });
        Arrival {
            track,
            at,
            show: start.show.unwrap_or(at),
            step,
            goes_on,
        }
    }

    /// Gives the tracks that `moves` picks the largest correction that puts
    /// none of them before its own end. A track that is not here counts as
    /// starting with the first that is.
    fn close_up(&mut self, heads: &[Option<Start>], moves: impl Fn(usize) -> bool) {
        let picked = |number: &usize| moves(*number);
        // By how much each track would have to move, and whether its first
        // sample is then shown when the last one ends.
        let steps: Vec<Option<(Time, bool)>> = (0..heads.len())
            .map(|number| self.step(number, heads[number]?))
            .collect();
        let begins = |number: usize| {
            let by_show = steps[number].is_some_and(|(_, by_show)| by_show);
            let start = heads[number]?;
            Some(start.show.filter(|_| by_show).unwrap_or(start.decode))
        };
        let Some(earliest) = (0..heads.len()).filter(picked).filter_map(begins).min() else {
            return;
        };
        let correction = (0..heads.len())
            .filter(picked)
            .filter_map(|number| match steps[number] {
                Some((step, _)) => Some(step),
                None => {
                    let begins = begins(number).unwrap_or(earliest);
                    Some(begins - self.tracks[number].place?.furthest)
                }
            })
            .min();
        let Some(correction) = correction else { return };
        for (number, track) in self.tracks.iter_mut().enumerate() {
            if moves(number) {
                track.correction = correction;
                track.corrected = true;
                track.by_show = steps[number].is_some_and(|(_, by_show)| by_show);
            }
        }
    }

    /// The largest correction that puts a track that starts like this after
    /// its own end, and whether that goes by when its samples are shown. It
    /// does when the way from decode to show is another now than it was at the
    /// end. Otherwise both come to the same, but for a few pictures that are
    /// shown before the first.
    fn step(&self, track: usize, start: Start) -> Option<(Time, bool)> {
        let track = &self.tracks[track];
        let by_decode = start.decode - track.place?.furthest;
        let by_show = start.show.zip(track.shown);
        let by_show = by_show.map(|(show, (_, end))| show - end);
        let by_show = by_show.filter(|by_show| (by_show - by_decode).abs() > SECOND);
        Some(by_show.map_or((by_decode, false), |by_show| (by_show, true)))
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
    const SCALES: [i64; 2] = [90, 48];

    /// What is taken off, and nothing decoded later.
    fn off(by: i64) -> Result<Taken, StartsAgain> {
        Ok(Taken { off: by, later: 0 })
    }

    fn clock() -> Clock {
        Clock::new([90_000, 48_000])
    }

    /// Reads one file: a run of samples of each of these tracks from one
    /// time to another, in tenths of the run or samples of 10 ms. Returns
    /// what is taken off each track from there on.
    fn file(clock: &mut Clock, runs: &[(usize, i64, i64)]) -> [i64; 2] {
        let mut heads = [None; 2];
        for (track, from, _) in runs {
            heads[*track] = Some(Head::At(from * SCALES[*track]));
        }
        clock.enter(&heads);
        let off = [PICTURE, SOUND].map(|track| {
            let Track {
                correction,
                timescale,
                ..
            } = clock.tracks[track];
            ticks(correction, timescale) / SCALES[track]
        });
        for (track, from, to) in runs {
            let step = ((to - from) / 10).max(10);
            for at in (*from..*to).step_by(usize::try_from(step).expect("a length")) {
                let taken = sample(clock, *track, at, step.min(to - at));
                assert_eq!(taken, Ok(off[*track]), "one amount for the whole file");
            }
        }
        off
    }

    /// Reads one sample.
    fn sample(clock: &mut Clock, track: usize, at: i64, length: i64) -> Result<i64, StartsAgain> {
        let scale = SCALES[track];
        let length = u32::try_from(length * scale).expect("a length");
        let taken = clock.sample(track, at * scale, at * scale, length)?;
        assert_eq!(taken.later, 0);
        Ok(taken.off / scale)
    }

    /// A file with both tracks from one time to another.
    fn both(clock: &mut Clock, from: i64, to: i64) -> [i64; 2] {
        file(clock, &[(PICTURE, from, to), (SOUND, from, to)])
    }

    #[test]
    fn a_long_hole_is_held_when_the_other_track_goes_on_after_it() {
        for (says, off) in [(None, 12_000), (Some(Head::Passes), 0)] {
            let mut clock = clock();
            both(&mut clock, 0, 4000);
            let slide = Some(Head::At(16_000 * SCALES[PICTURE]));
            clock.enter(&[slide, says]);
            assert_eq!(sample(&mut clock, PICTURE, 16_000, 40), Ok(off));
            // The sound goes on where it was, before the next slide.
            let slide = Some(Head::At(28_000 * SCALES[PICTURE]));
            clock.enter(&[slide, Some(Head::At(4000 * SCALES[SOUND]))]);
            assert_eq!(sample(&mut clock, SOUND, 4000, 40), Ok(0));
        }
    }

    #[test]
    fn small_steps_change_nothing() {
        let mut clock = clock();
        for number in 0..300 {
            let start = 1000 + number * 100;
            // Every file starts 5 ms before the stated end of the last in
            // the picture, and 5 ms after it in the sound.
            let runs = [(PICTURE, start, start + 105), (SOUND, start, start + 95)];
            assert_eq!(file(&mut clock, &runs), [0; 2], "{number}");
        }
    }

    #[test]
    fn a_picture_that_waits_to_be_shown_ends_no_file() {
        // Pictures of 100 ms, each shown 100 ms after it is decoded, but for
        // the last of the file. Then one that is decoded this late.
        let enter = |last: i64, next: i64| {
            let mut clock = Clock::new([1000]);
            for (decode, show) in [(0, 100), (100, 200), (200, last)] {
                assert_eq!(clock.sample(0, decode, show, 100), off(0));
            }
            clock.enter(&[Some(Head::At(next))]);
            clock.sample(0, next, next + 100, 100)
        };
        // Nothing is shown for more than ten seconds.
        assert_eq!(enter(300, 10_300), off(0));
        assert_eq!(enter(300, 10_301), off(10_001));
        // One is still to be shown shortly before that, or then.
        for last in [500, 5000, 20_000] {
            assert_eq!(enter(last, 10_301), off(0), "{last}");
        }
        // After a break none is shown before it.
        assert_eq!(enter(20_000, -50_000), off(-50_000 - 19_900));
        assert_eq!(enter(300, -50_000), off(-50_000 - 300));
    }

    /// Reads a file of pictures, given as (decode, show, length), and sound
    /// from one time to another. Returns when each picture is decoded and
    /// shown on the output, and when the sound starts there.
    fn early(
        clock: &mut Clock,
        pictures: &[(i64, i64, i64)],
        sound: (i64, i64),
    ) -> (Vec<(i64, i64)>, i64) {
        let [picture_scale, sound_scale] = SCALES;
        let (decode, show, _) = pictures[0];
        clock.enter(&[
            Some(Head::Shown {
                decode: decode * picture_scale,
                show: show * picture_scale,
            }),
            Some(Head::At(sound.0 * sound_scale)),
        ]);
        let mut placed = Vec::new();
        for (decode, show, length) in pictures {
            let length = u32::try_from(length * picture_scale).expect("a length");
            let (decode, show) = (decode * picture_scale, show * picture_scale);
            let taken = clock.sample(PICTURE, decode, show, length).expect("fits");
            let decode = decode - taken.off + taken.later;
            assert!(decode <= show - taken.off, "decoded before it is shown");
            placed.push((decode / picture_scale, (show - taken.off) / picture_scale));
        }
        let sounds = (sound.0..sound.1).step_by(20);
        let sounds = sounds.map(|at| at - sample(clock, SOUND, at, 20).expect("fits"));
        (placed, sounds.min().expect("sound"))
    }

    #[test]
    fn a_first_picture_that_is_decoded_long_before_it_is_shown_leaves_no_gap() {
        // A clip of moving pictures, then one whose first picture stands for
        // 20 s and is decoded that early, with its sound from when it is
        // shown. The clock starts anew, further back or further on.
        for start in [0, 9000, 100_000] {
            for length in [6000, 30_000] {
                let mut clock = clock();
                let moving = [(0, 80, 40), (40, 120, length - 40)];
                early(&mut clock, &moving, (80, length + 80));
                let still = [
                    (start, start + 20_040, 40),
                    (start + 20_000, start + 40_040, 40),
                    (start + 20_040, start + 40_080, 40),
                ];
                let (placed, sound) = early(&mut clock, &still, (start + 20_040, start + 41_000));
                let from = length + 80;
                assert_eq!(sound, from, "{start}, {length}");
                let shown: Vec<i64> = placed.iter().map(|(_, show)| *show).collect();
                assert_eq!(shown, [from, from + 20_000, from + 20_040]);
                assert_eq!(placed[0].0, length, "decoded in its turn");
                assert!(placed.is_sorted_by(|a, b| a.0 < b.0), "{placed:?}");
            }
        }
    }

    #[test]
    fn a_picture_that_is_decoded_right_after_the_last_leaves_no_break() {
        // Pictures that stand for 7 s and are decoded 14 s early or, where two
        // are put before one, 28 s. The sound is away until long after that one
        // is decoded.
        let mut clock = clock();
        let before = [
            (0, 14_000, 7000),
            (7000, 35_000, 7000),
            (14_000, 21_000, 7000),
            (21_000, 28_000, 7000),
        ];
        early(&mut clock, &before, (14_000, 16_000));
        let after = [(28_000, 56_000, 7000), (35_000, 42_000, 7000)];
        let (placed, sound) = early(&mut clock, &after, (50_000, 52_000));
        assert_eq!(placed, [(28_000, 56_000), (35_000, 42_000)]);
        assert_eq!(sound, 50_000);

        // Nor does it when the sound comes back just when that one is shown.
        let mut clock = self::clock();
        early(&mut clock, &before, (14_000, 16_000));
        let (placed, sound) = early(&mut clock, &after, (55_500, 57_500));
        assert_eq!(placed, [(28_000, 56_000), (35_000, 42_000)]);
        assert_eq!(sound, 55_500);

        // A clip that begins there, its sound with its first picture, does.
        let mut clock = self::clock();
        early(&mut clock, &[(0, 0, 7000), (7000, 7000, 7000)], (0, 14_000));
        let (placed, sound) = early(&mut clock, &[(14_000, 28_000, 7000)], (28_000, 30_000));
        assert_eq!((placed[0].1, sound), (14_000, 14_000));
    }

    #[test]
    fn a_hole_starts_when_the_last_picture_has_been_shown() {
        // The second picture is shown until 42 s, after two that are decoded
        // later. The sound is back 6 s after that, and 20 s after the last of
        // those was decoded.
        let before = [
            (0, 14_000, 7000),
            (7000, 35_000, 7000),
            (14_000, 21_000, 7000),
            (21_000, 28_000, 7000),
        ];
        let mut clock = clock();
        early(&mut clock, &before, (14_000, 16_000));
        let (placed, sound) = early(&mut clock, &[(35_000, 49_000, 7000)], (48_000, 50_000));
        assert_eq!((placed[0], sound), ((35_000, 49_000), 48_000));
    }

    #[test]
    fn pictures_alone_follow_on_from_when_the_last_was_shown() {
        // Each stands for 12 s and is decoded 24 s early, and moving pictures
        // come after them, on a clock of their own.
        let mut clock = Clock::new([1000]);
        let mut shown = Vec::new();
        for (first, from, delay, step) in [
            (true, 0, 24_000, 12_000),
            (false, 1000, 80, 40),
            (false, 0, 24_000, 12_000),
        ] {
            if !first {
                clock.enter(&[Some(Head::Shown {
                    decode: from,
                    show: from + delay,
                })]);
            }
            for number in 0..4 {
                let decode = from + number * step;
                let length = u32::try_from(step).expect("a length");
                let taken = clock.sample(0, decode, decode + delay, length);
                shown.push(decode + delay - taken.expect("fits").off);
            }
        }
        let still = [24_000, 36_000, 48_000, 60_000];
        let moving = [72_000, 72_040, 72_080, 72_120];
        let again = still.map(|at| at + 72_160 - 24_000);
        assert_eq!(shown, [still, moving, again].concat());
    }

    #[test]
    fn an_overlap_in_one_track_only_is_not_a_break() {
        for (stepping, going) in [(PICTURE, SOUND), (SOUND, PICTURE)] {
            let mut clock = clock();
            // Files of 500 ms that start 200 ms early, against files of
            // 500 ms that do not, until they are 60 s apart.
            for number in 0..300 {
                let runs = [
                    (stepping, number * 300, number * 300 + 500),
                    (going, number * 500, number * 500 + 500),
                ];
                assert_eq!(file(&mut clock, &runs), [0; 2], "{number}");
            }
        }
        // The same step in both is a break.
        let mut clock = clock();
        both(&mut clock, 0, 500);
        assert_eq!(both(&mut clock, 300, 800), [-200; 2]);
    }

    #[test]
    fn tracks_on_both_sides_of_a_limit_get_one_correction() {
        // (step of the picture, step of the sound, what is taken off)
        for (picture, sound, wanted) in [
            (-49, -51, 0),
            (-51, -49, 0),
            (-51, -52, -52),
            (-990, -1010, -1010),
            (-1010, -990, -1010),
            (0, -990, 0),
            (0, -1010, -1010),
            (9900, 10_100, 0),
            (10_100, 9900, 0),
            (10_001, 10_100, 10_001),
        ] {
            let mut clock = clock();
            both(&mut clock, 50_000, 50_400);
            let runs = [
                (PICTURE, 50_400 + picture, 50_800 + picture),
                (SOUND, 50_400 + sound, 50_800 + sound),
            ];
            let steps = format!("{picture} and {sound}");
            assert_eq!(file(&mut clock, &runs), [wanted; 2], "{steps}");
            // A restart in the next file moves both by one amount too.
            let [picture, sound] = both(&mut clock, 0, 400);
            assert_eq!(picture, sound, "{steps}");
            assert!(picture < -48_000, "{steps}");
        }
    }

    #[test]
    fn an_overstated_length_is_not_a_break() {
        let mut clock = clock();
        file(&mut clock, &[(PICTURE, 0, 40)]);
        assert_eq!(sample(&mut clock, PICTURE, 40, 2960), Ok(0));
        assert_eq!(file(&mut clock, &[(PICTURE, 80, 120)]), [0; 2]);
    }

    #[test]
    fn a_hole_is_measured_from_the_end_of_all_tracks() {
        // 9.9 s in the picture and 10.1 s in the sound. The stretch in
        // which there is neither is 9.9 s.
        let mut clock = clock();
        file(&mut clock, &[(PICTURE, 0, 1200), (SOUND, 0, 1000)]);
        assert_eq!(both(&mut clock, 11_100, 12_000), [0; 2]);
    }

    #[test]
    fn a_break_forward_is_closed_up_by_one_amount() {
        let mut clock = clock();
        both(&mut clock, 0, 1000);
        // The sound comes back 200 ms before the picture.
        let runs = [(PICTURE, 12_200, 13_000), (SOUND, 12_000, 13_000)];
        assert_eq!(file(&mut clock, &runs), [11_000; 2]);
    }

    #[test]
    fn a_break_back_puts_no_track_before_its_end() {
        // The sound is 300 ms before the picture, or after it. It follows on
        // directly and so does the picture. When they end 80 ms further
        // apart, the picture waits for as long.
        for offset in [-300, 300] {
            let mut clock = clock();
            let run = |from: i64, longer: i64| {
                [
                    (PICTURE, from, from + 1000),
                    (SOUND, from + offset, from + offset + 1000 + longer),
                ]
            };
            assert_eq!(file(&mut clock, &run(5000, 0)), [0; 2]);
            assert_eq!(file(&mut clock, &run(1000, 80)), [-5000; 2]);
            assert_eq!(file(&mut clock, &run(1000, 0)), [-6080; 2]);
        }
    }

    #[test]
    fn a_track_that_pauses_ends_or_starts_late_is_no_break() {
        let mut clock = clock();
        let mut off = vec![file(&mut clock, &[(PICTURE, 0, 1000)])];
        // The sound starts late, the picture pauses for a minute.
        for second in 5..70 {
            off.push(file(
                &mut clock,
                &[(SOUND, second * 1000, (second + 1) * 1000)],
            ));
        }
        // The sound has ended; the picture goes on alone.
        for second in 70..90 {
            off.push(file(
                &mut clock,
                &[(PICTURE, second * 1000, (second + 1) * 1000)],
            ));
        }
        assert!(off.iter().all(|off| *off == [0; 2]), "{off:?}");
        // After a restart nothing of the picture is put before its end.
        assert_eq!(both(&mut clock, 0, 1000), [-90_000; 2]);
    }

    #[test]
    fn a_track_that_is_not_in_a_file_is_moved_with_the_others() {
        // The clock steps back where there is no sound. The sound is longer
        // than the picture, which waits for its end.
        let mut clock = clock();
        file(&mut clock, &[(PICTURE, 0, 2000), (SOUND, 0, 2100)]);
        assert_eq!(file(&mut clock, &[(PICTURE, 0, 2000)]), [-2100; 2]);
        assert_eq!(both(&mut clock, 2000, 4000), [-2100; 2]);
        // A file with neither track changes nothing.
        assert_eq!(file(&mut clock, &[]), [-2100; 2]);
        assert_eq!(both(&mut clock, 4000, 5000), [-2100; 2]);
    }

    #[test]
    fn a_track_that_comes_back_has_no_say_in_whether_the_clock_goes_on() {
        // The sound is away for a second and a half and comes back at its
        // own old end, where the clock has been set back to.
        for back in [900, 1500] {
            let mut clock = clock();
            both(&mut clock, 0, 1000);
            for start in [1000, 1500, 2000] {
                file(&mut clock, &[(PICTURE, start, start + 500)]);
            }
            assert_eq!(both(&mut clock, 2500 - back, 3000 - back), [-back; 2]);
        }
    }

    #[test]
    fn a_track_that_misses_a_whole_stretch_comes_back_in_step() {
        let mut clock = clock();
        both(&mut clock, 0, 100_000);
        // Thirty seconds of picture alone on another clock, then the first
        // clock again.
        assert_eq!(file(&mut clock, &[(PICTURE, 0, 30_000)]), [-100_000; 2]);
        assert_eq!(both(&mut clock, 100_000, 102_000), [-30_000; 2]);
    }

    #[test]
    fn a_track_that_never_had_a_sample_has_no_say() {
        let mut clock = clock();
        file(&mut clock, &[(PICTURE, 0, 1000)]);
        assert_eq!(file(&mut clock, &[(PICTURE, 0, 1000)]), [-1000; 2]);
    }

    #[test]
    fn a_restart_is_seen_however_short_the_time_before_it_was() {
        let mut clock = Clock::new([1000]);
        for number in 0..5 {
            clock.enter(&[Some(Head::At(500))]);
            assert_eq!(clock.sample(0, 500, 500, 40), off(-40 * number));
        }
    }

    #[test]
    fn a_track_that_states_no_time_follows_on() {
        let mut clock = Clock::new([1000]);
        for (head, decode, by) in [
            (Head::At(700), 700, 0),
            (Head::FollowsOn, 740, 0),
            (Head::At(0), 0, -780),
            (Head::FollowsOn, 40, -780),
        ] {
            clock.enter(&[Some(head)]);
            assert_eq!(clock.sample(0, decode, decode, 40), off(by), "{head:?}");
        }
    }

    #[test]
    fn tracks_on_clocks_of_their_own_go_their_own_way() {
        let mut clock = clock();
        both(&mut clock, 0, 60_000);
        // The picture starts again from zero, the sound plays on.
        for second in 0..5 {
            let (picture, sound) = (second * 1000, 60_000 + second * 1000);
            let runs = [
                (PICTURE, picture, picture + 1000),
                (SOUND, sound, sound + 1000),
            ];
            assert_eq!(file(&mut clock, &runs), [-60_000, 0]);
        }
        // Then the sound starts again as well: one clock for both.
        assert_eq!(both(&mut clock, 5000, 6000), [-60_000; 2]);
    }

    #[test]
    fn files_of_one_track_each_are_in_step_when_cut_at_the_same_moments() {
        for offset in [-300, 0, 300] {
            let mut clock = clock();
            let mut apart = |picture: i64| {
                let sound = picture + offset;
                let first = file(&mut clock, &[(PICTURE, picture, picture + 500)]);
                let second = file(&mut clock, &[(SOUND, sound, sound + 500)]);
                assert_eq!(first, second, "{offset} ms, {picture}");
                first
            };
            assert_eq!([5000, 5500, 6000].map(&mut apart), [[0; 2]; 3]);
            // The clock steps back by five seconds and a half. The picture
            // waits for the sound that is still to come.
            let off = -5500 - offset.max(0);
            assert_eq!([1000, 1500].map(&mut apart), [[off; 2]; 2]);
        }
    }

    #[test]
    fn files_of_one_track_each_cut_apart_are_out_of_step_around_a_break() {
        // The clock steps back by 5 s. The sound that follows the first
        // picture after it is still from before.
        let files = [
            (PICTURE, 10_000),
            (SOUND, 9500),
            (PICTURE, 5500),
            (SOUND, 10_000),
            (PICTURE, 6000),
            (SOUND, 5500),
            (PICTURE, 6500),
            (SOUND, 6000),
            (PICTURE, 7000),
            (SOUND, 6500),
        ];
        let mut clock = clock();
        let off = files.map(|(track, from)| file(&mut clock, &[(track, from, from + 500)])[track]);
        // How much later the sound of a moment is placed than its picture.
        let apart = |picture: usize, sound: usize| {
            assert_eq!(files[picture].1, files[sound].1, "the same moment");
            off[picture] - off[sound]
        };
        assert_eq!(apart(0, 3), 5000, "the last before the break");
        assert_eq!(apart(2, 5), 5000, "the first after it");
        assert_eq!(apart(4, 7), 5000, "read before the sound was past it");
        assert_eq!(apart(6, 9), 0, "read after that");
    }

    #[test]
    fn inside_a_file_the_times_are_trusted() {
        let mut clock = clock();
        both(&mut clock, 0, 1000);
        // A minute forwards, 50 ms back, and further back into a sample
        // whose length was overstated.
        for (at, length) in [(61_000, 100), (61_100, 100), (61_150, 500), (61_160, 100)] {
            assert_eq!(sample(&mut clock, SOUND, at, length), Ok(0), "{at}");
        }
        // The overstated length is not what the track reached.
        assert_eq!(file(&mut clock, &[(SOUND, 0, 1000)]), [-61_260; 2]);
    }

    #[test]
    fn a_track_that_starts_again_inside_a_file_is_noticed() {
        for (track, other) in [(PICTURE, SOUND), (SOUND, PICTURE)] {
            for back in [100, 151, 400, 800, 1000, 5000] {
                let mut clock = clock();
                both(&mut clock, 9000, 10_000);
                assert_eq!(sample(&mut clock, other, 10_000, 100), Ok(0));
                let again = sample(&mut clock, track, 10_000 - back, 100);
                // Its last sample starts 100 ms before the end.
                let wanted = if back <= 150 { Ok(0) } else { Err(StartsAgain) };
                assert_eq!(again, wanted, "{back} ms back");
            }
        }
        // A file with nothing but its first sample over and over.
        let mut clock = clock();
        assert_eq!(sample(&mut clock, SOUND, 700, 20), Ok(0));
        assert_eq!(sample(&mut clock, SOUND, 700, 20), Err(StartsAgain));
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
