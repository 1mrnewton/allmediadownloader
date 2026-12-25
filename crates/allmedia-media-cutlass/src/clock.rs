//! One clock for all tracks of an input.
//!
//! The samples of an input carry the times the input's clock gave them, and
//! picture and sound belong together because they were stamped by that one
//! clock. A copy has to keep that: samples that were shown together stay
//! together, however many pieces the input was cut into and however badly
//! their times join up. This module says what is taken off the times of
//! every sample to get its place on the output's clock.
//!
//! The clock is looked at where a new piece of the input starts, because
//! inside one it runs on. What is found there is decided **once for the
//! piece, from the first samples of all its tracks**, and holds for all of
//! them. So the tracks of a piece can't end up on different sides of a
//! limit, and the order in which they lie in the file does not matter. The
//! rule:
//!
//! - **The clock goes on** when one of the tracks goes on: its new samples
//!   start at or after the end of its old ones, or earlier by no more than
//!   [`ROUNDING`], or while the last of them was still shown, whose length
//!   was then overstated. Nothing is corrected, and every sample keeps the
//!   time the input gave it. That covers pieces that start a few
//!   milliseconds before or after the stated end of the one before: the
//!   copy makes the sample before the step shorter or longer to fit, and
//!   because it works from the given time, never from the sum of the
//!   lengths, nothing adds up. It also covers a track that steps back by up
//!   to [`LONGEST_OVERLAP`] while another goes on. The samples of that
//!   overlap, for which the output has no room, pass by in an instant.
//! - **A stretch with nothing in it is held**, up to [`LONGEST_HOLE`]: a
//!   piece is missing, and everything after it keeps its time. What counts
//!   is the stretch in which *no* track has a sample. A track that stops
//!   for a minute while another plays on, one that ends early and one that
//!   starts late say nothing about the clock.
//! - **Anything else is a break in the clock**: a jump back, or a longer
//!   stretch with nothing in it. It is closed up, by one correction for all
//!   tracks. The correction is the largest that puts no track's new samples
//!   before the end of its old ones. So one track follows on directly and
//!   the others keep their distance from it.
//!
//! Only a track that was in the piece before can say that the clock goes
//! on. One that was away and comes back at the very time it left is no
//! sign of anything: the clock may have been set back meanwhile.
//!
//! One kind of input has more than one clock: a track starts again from
//! zero, say, and the other plays on, more than [`LONGEST_HOLE`] away from
//! it. Then each goes by its own correction, until their times are near
//! each other again.
//!
//! Some files put each track into a piece of its own, one after the other.
//! Such pieces are taken together, one of each track. Which ones belong to
//! each other is found anew every time, because the order of the tracks may
//! change on the way and the first piece may lack one:
//!
//! - Pieces from different files of the input are never taken together.
//! - Inside a file, a piece goes with the one before it or with the one after
//!   it, whichever starts nearer to it in time, and with the one before it
//!   when there is little between them. Both look the same where a piece
//!   lacks a track and the clock steps back by just the length of a piece
//!   ([`ROUNDING`] more or less) at the next. Then the wrong one may be
//!   taken, until the clock goes on or steps by another length.
//!
//! If the tracks are not cut at the same moment, samples from before a break
//! can be taken together with samples from after it, and get one correction
//! although they need two. A break of one to ten seconds is then closed up
//! in two steps. **The pieces around it are out of step** by up to the
//! length of the break, the output gets a pause as long, and from the next
//! piece that starts after the break in both tracks on they are in step
//! again. To do better, the copy would have to read on to where the other
//! track breaks.
//!
//! The first sample of every track in a piece has to be known, so the copy
//! keeps samples in memory until it is, or until the piece is over. When it
//! will not wait longer, a track that has not come counts as starting with
//! the piece. That can cost a short pause or an overlap; the correction is
//! still one for all tracks.
//!
//! Times here are whole picoseconds, fine enough that no timescale a file
//! can state loses a tick on the way there and back.
//!
//! Like [`crate::timing`] this is arithmetic on plain numbers, with no file
//! and no Cutlass type.

use std::collections::VecDeque;

/// A moment or a length of time, in picoseconds.
type Time = i128;

const SECOND: Time = 1_000_000_000_000;

/// The longest stretch without a sample of any track that is taken as a
/// hole and held. A longer one is a break in the clock. Tracks further apart
/// than this may also have clocks of their own.
const LONGEST_HOLE: Time = 10 * SECOND;

/// A step back of up to this much is rounding in the input's times.
const ROUNDING: Time = SECOND / 20;

/// The longest step back in one track that is taken as an overlap in that
/// track when another track goes on.
const LONGEST_OVERLAP: Time = SECOND;

/// The samples of one track in one piece, on the input's clock.
#[derive(Debug, Clone, Copy)]
struct Part {
    /// When the first sample starts.
    first: Time,
    /// When the last sample starts.
    last: Time,
    /// When the last sample ends.
    end: Time,
}

/// A piece of the input, inside which the clock runs on.
#[derive(Debug)]
struct Piece {
    /// What each track has in it, as far as it has been read.
    parts: Vec<Option<Part>>,
    /// What is taken off the times of each track, once it is decided.
    corrections: Option<Vec<Time>>,
    /// The number of the file it starts in.
    file: usize,
}

/// Where a track is on the output's clock.
#[derive(Debug, Clone, Copy)]
struct Place {
    /// When its first sample since the last correction starts.
    first: Time,
    /// When its last sample starts.
    last: Time,
    /// When its last sample ends.
    end: Time,
    /// The furthest end of any of its samples.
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
    /// Whether it was in the pieces decided on last.
    recent: bool,
}

/// A track at the start of a piece.
struct Arrival {
    track: usize,
    /// The time of its first sample there, on the input's clock.
    at: Time,
    /// How far that is from the end of its last sample; negative for a step
    /// back. `None` for a track that had no sample before.
    step: Option<Time>,
    /// Whether the track goes on from where it was.
    goes_on: bool,
}

/// The clock of one input.
#[derive(Debug)]
pub(crate) struct Clock {
    tracks: Vec<Track>,
    /// The pieces that may still be asked about, and those not decided yet.
    pieces: VecDeque<Piece>,
    /// How many pieces came before the first of them.
    dropped: usize,
    /// The number of the first piece that is not decided.
    decided: usize,
    /// The number of the first piece that [`Track::place`] does not cover.
    placed: usize,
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
                    recent: false,
                })
                .collect(),
            pieces: VecDeque::new(),
            dropped: 0,
            decided: 0,
            placed: 0,
        }
    }

    /// Takes the next sample in reading order and returns the number of the
    /// piece it is in. When a new piece starts with it, `opens` is the number
    /// of the file that piece starts in.
    pub(crate) fn place(
        &mut self,
        track: usize,
        decode: i64,
        duration: u32,
        opens: Option<usize>,
    ) -> usize {
        let timescale = self.tracks[track].timescale;
        let at = time(decode, timescale);
        let end = at + time(i64::from(duration), timescale);
        if opens.is_some() || self.pieces.is_empty() {
            self.pieces.push_back(Piece {
                parts: vec![None; self.tracks.len()],
                corrections: None,
                file: opens.unwrap_or(0),
            });
        }
        if let Some(piece) = self.pieces.back_mut() {
            let part = piece.parts[track].get_or_insert(Part {
                first: at,
                last: at,
                end,
            });
            part.last = at;
            part.end = end;
        }
        self.known() - 1
    }

    /// How many pieces have been seen.
    fn known(&self) -> usize {
        self.dropped + self.pieces.len()
    }

    /// What to take off the decode times of `track` in `piece`, in the
    /// track's ticks. `None` while a track may still come that has a say in
    /// it; with `now` the answer is given from what is known. Pieces have to
    /// be asked about in order.
    pub(crate) fn correction(&mut self, piece: usize, track: usize, now: bool) -> Option<i64> {
        if piece == 0 {
            // There is nothing yet that it has to follow. A file that is
            // not cut into pieces has no other.
            return Some(0);
        }
        while self.decided <= piece {
            let to = self.together(now)?;
            self.decide(to);
        }
        while self.dropped < piece.min(self.placed) {
            self.pieces.pop_front();
            self.dropped += 1;
        }
        let corrections = self.piece(piece)?.corrections.as_ref()?;
        Some(ticks(corrections[track], self.tracks[track].timescale))
    }

    fn piece(&self, number: usize) -> Option<&Piece> {
        self.pieces.get(number.checked_sub(self.dropped)?)
    }

    /// Up to which piece, not counting it, the next ones are decided
    /// together. `None` while that, or the first sample of one of their
    /// tracks, is not known.
    fn together(&self, now: bool) -> Option<usize> {
        // A piece is read to its end when another follows it.
        let whole = |number: usize| now || number + 1 < self.known();
        let first = self.piece(self.decided)?;
        let mut heads = first.heads();
        let mut to = self.decided + 1;
        let all = heads.iter().all(Option::is_some);
        if all || first.only_track().is_none() {
            return (all || whole(self.decided)).then_some(to);
        }
        // It has one track so far. Those that follow in the same file with
        // one other track each may belong to it.
        if !whole(self.decided) {
            return None;
        }
        while !heads.iter().all(Option::is_some) {
            let Some(next) = self.piece(to) else {
                return now.then_some(to);
            };
            match next.only_track() {
                Some(track) if heads[track].is_none() && next.file == first.file => {
                    if !whole(to) {
                        return None;
                    }
                    if self.goes_with_later(&heads, to, now)? {
                        break;
                    }
                    heads[track] = next.heads()[track];
                    to += 1;
                }
                _ => break,
            }
        }
        Some(to)
    }

    /// Whether a piece with one track belongs to those that come after it
    /// and not to those before it, whose tracks start at `heads`. It is
    /// nearer in time to the ones it belongs to. Compared are the two pieces
    /// around it that have the same track. `None` while the later one is not
    /// known.
    fn goes_with_later(&self, heads: &[Option<Time>], number: usize, now: bool) -> Option<bool> {
        let piece = self.piece(number)?;
        let track = piece.only_track()?;
        let at = piece.heads()[track]?;
        let mut passed = vec![false; heads.len()];
        passed[track] = true;
        for number in number + 1.. {
            let Some(later) = self.piece(number) else {
                return now.then_some(false);
            };
            let Some(other) = later.only_track() else {
                return Some(false);
            };
            if later.file != piece.file || passed[other] {
                return Some(false);
            }
            if let (Some(before), Some(after)) = (heads[other], later.heads()[other]) {
                // When it is about as near to both, the order decides.
                return Some((after - at).abs() + ROUNDING < (at - before).abs());
            }
            passed[other] = true;
        }
        Some(false)
    }

    /// Decides on the pieces from the first undecided one up to `to`.
    fn decide(&mut self, to: usize) {
        self.settle();
        let pieces = self.decided - self.dropped..to - self.dropped;
        let mut heads = vec![None; self.tracks.len()];
        for piece in self.pieces.range(pieces.clone()) {
            for (head, first) in heads.iter_mut().zip(piece.heads()) {
                *head = head.or(first);
            }
        }
        self.correct(&heads);
        let corrections: Vec<Time> = self.tracks.iter().map(|track| track.correction).collect();
        for piece in self.pieces.range_mut(pieces) {
            piece.corrections = Some(corrections.clone());
        }
        self.decided = to;
    }

    /// Moves every track to its end in the pieces decided on last, which
    /// have been read to theirs by now.
    fn settle(&mut self) {
        if self.placed == self.decided {
            return;
        }
        for track in &mut self.tracks {
            track.recent = false;
        }
        let pieces = self.placed - self.dropped..self.decided - self.dropped;
        for piece in self.pieces.range(pieces) {
            for (track, part) in self.tracks.iter_mut().zip(&piece.parts) {
                let Some(part) = part else { continue };
                let on_output = |at: Time| at - track.correction;
                let end = on_output(part.end);
                let before = track.place;
                track.place = Some(Place {
                    first: match before {
                        Some(before) if !track.corrected => before.first,
                        _ => on_output(part.first),
                    },
                    last: on_output(part.last),
                    end,
                    furthest: before.map_or(end, |before| before.furthest.max(end)),
                });
                track.corrected = false;
                track.recent = true;
            }
        }
        self.placed = self.decided;
    }

    /// Corrects the clock where a piece starts, if it broke there. `heads`
    /// holds the time of each track's first sample in it.
    fn correct(&mut self, heads: &[Option<Time>]) {
        let places = self.tracks.iter().filter_map(|track| track.place);
        let Some(reached) = places.map(|place| place.furthest).max() else {
            return;
        };
        let here: Vec<Arrival> = heads
            .iter()
            .enumerate()
            .filter_map(|(track, head)| Some(self.arrival(track, (*head)?)))
            .collect();

        // Those that were here just before say whether the clock goes on;
        // when there is none, any track that has been here.
        let recent = |arrival: &Arrival| self.tracks[arrival.track].recent;
        let any_recent = here.iter().any(recent);
        let mut witnesses = here
            .iter()
            .filter(|arrival| arrival.step.is_some() && (recent(arrival) || !any_recent))
            .peekable();
        let unheard = witnesses.peek().is_none();
        let going: Vec<&Arrival> = witnesses.filter(|arrival| arrival.goes_on).collect();

        let starts = here
            .iter()
            .map(|arrival| arrival.at - self.tracks[arrival.track].correction)
            .min();
        let too_long = starts.is_some_and(|starts| starts - reached > LONGEST_HOLE);
        // Tracks that had clocks of their own and are near each other again.
        let near = |a: &Arrival, b: &Arrival| (a.at - b.at).abs() <= LONGEST_HOLE;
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

    fn arrival(&self, track: usize, at: Time) -> Arrival {
        let Track {
            correction, place, ..
        } = self.tracks[track];
        let starts = at - correction;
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
            step,
            goes_on,
        }
    }

    /// Gives the tracks that `moves` picks the largest correction that puts
    /// none of them before its own end. A track that is not here counts as
    /// starting with the first that is.
    fn close_up(&mut self, heads: &[Option<Time>], moves: impl Fn(usize) -> bool) {
        let picked = |number: &usize| moves(*number);
        let Some(earliest) = (0..heads.len())
            .filter(picked)
            .filter_map(|number| heads[number])
            .min()
        else {
            return;
        };
        let correction = (0..heads.len())
            .filter(picked)
            .filter_map(|number| {
                let place = self.tracks[number].place?;
                Some(heads[number].unwrap_or(earliest) - place.furthest)
            })
            .min();
        let Some(correction) = correction else { return };
        for (number, track) in self.tracks.iter_mut().enumerate() {
            if moves(number) {
                track.correction = correction;
                track.corrected = true;
            }
        }
    }
}

impl Piece {
    /// When the first sample of each track in it starts.
    fn heads(&self) -> Vec<Option<Time>> {
        let first = |part: &Option<Part>| part.map(|part| part.first);
        self.parts.iter().map(first).collect()
    }

    /// The one track that has samples in it, if there is only one.
    fn only_track(&self) -> Option<usize> {
        let mut tracks = (0..self.parts.len()).filter(|track| self.parts[*track].is_some());
        let first = tracks.next()?;
        tracks.next().is_none().then_some(first)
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

    /// Reads one piece: runs of samples of a track from one time to
    /// another, in samples of 10 ms or, over a tenth of a second, of a tenth
    /// of the run. Returns the piece's number.
    fn piece(clock: &mut Clock, runs: &[(usize, i64, i64)]) -> usize {
        piece_in(clock, 0, runs)
    }

    /// The same for a piece that starts in this file.
    fn piece_in(clock: &mut Clock, file: usize, runs: &[(usize, i64, i64)]) -> usize {
        let mut number = 0;
        let mut opens = Some(file);
        for (track, from, to) in runs {
            let step = ((to - from) / 10).max(10);
            let mut at = *from;
            while at < *to {
                let length = u32::try_from(step.min(to - at) * scale(*track)).expect("a length");
                number = clock.place(*track, at * scale(*track), length, opens);
                opens = None;
                at += step;
            }
        }
        number
    }

    /// A piece with both tracks from one time to another.
    fn both(clock: &mut Clock, from: i64, to: i64) -> usize {
        piece(clock, &[(PICTURE, from, to), (SOUND, from, to)])
    }

    /// What is known of a correction, in milliseconds.
    fn off(clock: &mut Clock, piece: usize, now: bool) -> Option<i64> {
        let [picture, sound] = each(clock, piece, now)?;
        assert_eq!(picture, sound, "one amount of time for both");
        Some(picture)
    }

    /// The same where the tracks may have corrections of their own.
    fn each(clock: &mut Clock, piece: usize, now: bool) -> Option<[i64; 2]> {
        let picture = clock.correction(piece, PICTURE, now)?;
        let sound = clock.correction(piece, SOUND, now)?;
        Some([picture / 90, sound / 48])
    }

    #[test]
    fn small_steps_change_nothing() {
        let mut clock = clock();
        for number in 0..300 {
            let start = 1000 + number * 100;
            // Every piece starts 5 ms before the stated end of the last in
            // the picture, and 5 ms after it in the sound.
            let runs = [(PICTURE, start, start + 105), (SOUND, start, start + 95)];
            let number = piece(&mut clock, &runs);
            assert_eq!(off(&mut clock, number, false), Some(0), "{number}");
        }
        assert!(clock.pieces.len() < 4, "old pieces are let go");
    }

    #[test]
    fn an_overlap_in_one_track_only_is_not_a_break() {
        for (stepping, going) in [(PICTURE, SOUND), (SOUND, PICTURE)] {
            let mut clock = clock();
            // Pieces of 500 ms that start 200 ms early, against pieces of
            // 500 ms that do not, until they are 60 s apart.
            for number in 0..300 {
                let runs = [
                    (stepping, number * 300, number * 300 + 500),
                    (going, number * 500, number * 500 + 500),
                ];
                let number = piece(&mut clock, &runs);
                assert_eq!(off(&mut clock, number, false), Some(0), "{number}");
            }
        }
        // The same step in both is a break.
        let mut clock = clock();
        both(&mut clock, 0, 500);
        both(&mut clock, 300, 800);
        assert_eq!(off(&mut clock, 1, false), Some(-200));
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
            for sound_first in [false, true] {
                let mut clock = clock();
                both(&mut clock, 50_000, 50_400);
                let mut runs = [
                    (PICTURE, 50_400 + picture, 50_800 + picture),
                    (SOUND, 50_400 + sound, 50_800 + sound),
                ];
                if sound_first {
                    runs.reverse();
                }
                piece(&mut clock, &runs);
                let steps = format!("{picture} and {sound}, sound first: {sound_first}");
                assert_eq!(off(&mut clock, 1, false), Some(wanted), "{steps}");
                // A restart in the next piece moves both by one amount too.
                both(&mut clock, 0, 400);
                assert!(off(&mut clock, 2, false) < Some(-48_000), "{steps}");
            }
        }
    }

    #[test]
    fn an_overstated_length_is_not_a_break() {
        let mut clock = clock();
        piece(&mut clock, &[(PICTURE, 0, 40)]);
        let length = u32::try_from(2960 * scale(PICTURE)).expect("a length");
        clock.place(PICTURE, 40 * scale(PICTURE), length, None);
        piece(&mut clock, &[(PICTURE, 80, 120)]);
        assert_eq!(off(&mut clock, 1, true), Some(0));
    }

    #[test]
    fn a_hole_is_measured_from_the_end_of_all_tracks() {
        // 9.9 s in the picture and 10.1 s in the sound. The stretch in
        // which there is neither is 9.9 s.
        let mut clock = clock();
        piece(&mut clock, &[(PICTURE, 0, 1200), (SOUND, 0, 1000)]);
        both(&mut clock, 11_100, 12_000);
        assert_eq!(off(&mut clock, 1, false), Some(0));
    }

    #[test]
    fn a_break_forward_is_closed_up_by_one_amount() {
        for order in [[PICTURE, SOUND], [SOUND, PICTURE]] {
            let mut clock = clock();
            both(&mut clock, 0, 1000);
            // The sound comes back 200 ms before the picture.
            let from = |track| if track == SOUND { 12_000 } else { 12_200 };
            piece(&mut clock, &order.map(|track| (track, from(track), 13_000)));
            assert_eq!(off(&mut clock, 1, false), Some(11_000));
        }
    }

    #[test]
    fn a_piece_waits_for_every_track() {
        let mut clock = clock();
        piece(&mut clock, &[(PICTURE, 0, 1000), (SOUND, 60, 1080)]);
        assert_eq!(off(&mut clock, 0, false), Some(0), "the first never does");
        piece(&mut clock, &[(PICTURE, 0, 500)]);
        assert_eq!(off(&mut clock, 1, false), None, "the sound may be first");
        for at in (60..500).step_by(10) {
            clock.place(SOUND, at * scale(SOUND), 480, None);
        }
        // The sound follows on directly, the picture 20 ms after its end.
        assert_eq!(off(&mut clock, 1, false), Some(-1020));
        // A second restart is counted from the first.
        piece(&mut clock, &[(SOUND, 60, 500), (PICTURE, 0, 500)]);
        assert_eq!(off(&mut clock, 2, false), Some(-1520));
    }

    #[test]
    fn a_track_that_pauses_ends_or_starts_late_is_no_break() {
        let mut clock = clock();
        piece(&mut clock, &[(PICTURE, 0, 1000)]);
        // The sound starts late, the picture pauses for a minute.
        for second in 5..70 {
            piece(&mut clock, &[(SOUND, second * 1000, (second + 1) * 1000)]);
        }
        piece(&mut clock, &[(PICTURE, 70_000, 71_000)]);
        // The sound has ended; the picture goes on alone.
        for second in 71..90 {
            piece(&mut clock, &[(PICTURE, second * 1000, (second + 1) * 1000)]);
        }
        let restart = both(&mut clock, 0, 1000);
        for number in 0..restart {
            assert_eq!(off(&mut clock, number, false), Some(0), "{number}");
        }
        // After a restart nothing of the picture is put before its end.
        assert_eq!(off(&mut clock, restart, false), Some(-90_000));
    }

    #[test]
    fn a_track_that_comes_back_has_no_say_in_whether_the_clock_goes_on() {
        // The sound is away for a second and a half and comes back at its
        // own old end, where the clock has been set back to.
        for back in [900, 1500] {
            let mut clock = clock();
            both(&mut clock, 0, 1000);
            for start in [1000, 1500, 2000] {
                piece(&mut clock, &[(PICTURE, start, start + 500)]);
            }
            both(&mut clock, 2500 - back, 3000 - back);
            assert_eq!(off(&mut clock, 4, false), Some(-back));
        }
    }

    #[test]
    fn a_track_that_does_not_come_is_not_waited_for_when_asked_now() {
        let mut clock = clock();
        piece(&mut clock, &[(PICTURE, 0, 2000), (SOUND, 0, 2100)]);
        piece(&mut clock, &[(PICTURE, 0, 2000)]);
        assert_eq!(off(&mut clock, 1, false), None);
        // The new picture waits for the end of the sound.
        assert_eq!(off(&mut clock, 1, true), Some(-2100));
        // The sound that comes after all goes by the same correction.
        clock.place(SOUND, 600 * scale(SOUND), 480, None);
        assert_eq!(off(&mut clock, 1, false), Some(-2100));
        // When the piece is over, nothing more can come.
        piece(&mut clock, &[(PICTURE, 0, 2000)]);
        both(&mut clock, 0, 2000);
        assert_eq!(off(&mut clock, 2, false), Some(-4100));
    }

    #[test]
    fn a_restart_is_seen_however_short_the_time_before_it_was() {
        let mut clock = Clock::new([1000]);
        for number in 0..5 {
            assert_eq!(clock.place(0, 500, 40, Some(0)), number);
            let wanted = -40 * i64::try_from(number).expect("small");
            assert_eq!(clock.correction(number, 0, false), Some(wanted));
        }
    }

    #[test]
    fn a_track_that_misses_a_whole_stretch_comes_back_in_step() {
        let mut clock = clock();
        both(&mut clock, 0, 100_000);
        // Thirty seconds of picture alone on another clock, then the first
        // clock again.
        piece(&mut clock, &[(PICTURE, 0, 30_000)]);
        both(&mut clock, 100_000, 102_000);
        assert_eq!(off(&mut clock, 1, false), Some(-100_000));
        assert_eq!(off(&mut clock, 2, false), Some(-30_000));
    }

    #[test]
    fn a_track_that_never_had_a_sample_has_no_say() {
        let mut clock = clock();
        piece(&mut clock, &[(PICTURE, 0, 1000)]);
        piece(&mut clock, &[(PICTURE, 0, 1000)]);
        assert_eq!(off(&mut clock, 1, true), Some(-1000));
    }

    #[test]
    fn one_track_alone_on_a_broken_clock_does_not_stop_the_other() {
        let mut clock = clock();
        both(&mut clock, 0, 60_000);
        // The picture starts again from zero, the sound plays on.
        for second in 0..5 {
            let (picture, sound) = (second * 1000, 60_000 + second * 1000);
            let runs = [
                (PICTURE, picture, picture + 1000),
                (SOUND, sound, sound + 1000),
            ];
            let number = piece(&mut clock, &runs);
            assert_eq!(each(&mut clock, number, false), Some([-60_000, 0]));
        }
        // Then the sound starts again as well: one clock for both.
        let number = both(&mut clock, 5000, 6000);
        assert_eq!(off(&mut clock, number, false), Some(-60_000));
    }

    #[test]
    fn pieces_of_one_track_each_are_decided_together() {
        let mut clock = clock();
        let apart = |clock: &mut Clock, picture: i64, sound: i64| {
            piece(clock, &[(PICTURE, picture, picture + 500)]);
            piece(clock, &[(SOUND, sound, sound + 500)])
        };
        apart(&mut clock, 0, 0);
        // One side of the limit each, then a restart.
        apart(&mut clock, 451, 449);
        assert_eq!(off(&mut clock, 2, false), None, "the sound is not whole");
        apart(&mut clock, 0, 0);
        assert_eq!(off(&mut clock, 2, false), Some(0));
        assert_eq!(off(&mut clock, 3, false), Some(0));
        // A piece without sound, and one without a picture, leave the next
        // ones paired as they were.
        piece(&mut clock, &[(PICTURE, 500, 1000)]);
        assert_eq!(off(&mut clock, 4, false), Some(-951));
        piece(&mut clock, &[(SOUND, 1000, 1500)]);
        apart(&mut clock, 0, 0);
        piece(&mut clock, &[(PICTURE, 500, 1000)]);
        let restarted = off(&mut clock, 8, false).expect("known");
        assert_eq!(off(&mut clock, 9, false), Some(restarted));
        assert!(restarted < -951, "{restarted}");
    }

    /// Reads pieces of 500 ms with one track each, given as (file, track,
    /// start), and returns what is taken off each of them.
    fn one_by_one(pieces: &[(usize, usize, i64)]) -> Vec<i64> {
        let mut clock = clock();
        for (file, track, from) in pieces {
            piece_in(&mut clock, *file, &[(*track, *from, from + 500)]);
        }
        let corrections = (0..pieces.len()).map(|number| off(&mut clock, number, true));
        corrections.collect::<Option<_>>().expect("known")
    }

    #[test]
    fn pieces_of_one_track_from_different_files_are_not_taken_together() {
        for (first, second) in [(PICTURE, SOUND), (SOUND, PICTURE)] {
            // The clock starts again in every file. The first has the tracks
            // in the other order, or has one of them only.
            let others = [(1, second, 0), (1, first, 0), (2, second, 0), (2, first, 0)];
            let turned = [&[(0, first, 0), (0, second, 0)], &others[..]].concat();
            assert_eq!(one_by_one(&turned), [0, 0, -500, -500, -1000, -1000]);
            let alone = [&[(0, first, 0)], &others[..]].concat();
            assert_eq!(one_by_one(&alone), [0, -500, -500, -1000, -1000]);
        }
    }

    #[test]
    fn pieces_of_one_track_in_one_file_go_with_the_nearest() {
        for (first, second) in [(PICTURE, SOUND), (SOUND, PICTURE)] {
            // After a first piece with one track only, the other track comes
            // first. The clock steps back by 5 s at the fourth.
            let pieces = [
                (0, first, 9000),
                (0, second, 9500),
                (0, first, 9500),
                (0, second, 10_000),
                (0, first, 10_000),
                (0, second, 5500),
                (0, first, 5500),
                (0, second, 6000),
                (0, first, 6000),
            ];
            let wanted = [0, 0, 0, 0, 0, -5000, -5000, -5000, -5000];
            assert_eq!(one_by_one(&pieces), wanted);
        }
    }

    #[test]
    fn a_piece_of_one_track_waits_to_see_which_is_nearer() {
        let mut clock = clock();
        piece(&mut clock, &[(PICTURE, 0, 500)]);
        piece(&mut clock, &[(PICTURE, 500, 1000)]);
        piece(&mut clock, &[(SOUND, 0, 500)]);
        assert_eq!(off(&mut clock, 1, false), None, "the sound is not whole");
        clock.place(PICTURE, 0, 900, Some(0));
        // The sound belongs to the picture that has just come.
        assert_eq!(off(&mut clock, 1, false), Some(0));
        assert_eq!(off(&mut clock, 2, false), None);
        assert_eq!(off(&mut clock, 2, true), Some(-1000));
        assert_eq!(off(&mut clock, 3, true), Some(-1000));
    }

    #[test]
    fn pieces_of_one_track_cut_apart_are_out_of_step_around_a_break() {
        // The clock steps back by 5 s. The sound that follows the first
        // picture after it is still from before.
        let pieces = [
            (0, PICTURE, 10_000),
            (0, SOUND, 9500),
            (0, PICTURE, 5500),
            (0, SOUND, 10_000),
            (0, PICTURE, 6000),
            (0, SOUND, 5500),
            (0, PICTURE, 6500),
            (0, SOUND, 6000),
            (0, PICTURE, 7000),
            (0, SOUND, 6500),
        ];
        let found = one_by_one(&pieces);
        // Closed up in two steps, ten seconds in all.
        let [before, between, after] = [0, -5000, -10_000];
        assert_eq!(found[..2], [before; 2]);
        assert_eq!(found[2..4], [between; 2]);
        assert_eq!(found[4..], [after; 6]);

        // How much later the sound of a moment is placed than its picture.
        let apart = |picture: usize, sound: usize| {
            assert_eq!(pieces[picture].2, pieces[sound].2, "the same moment");
            found[picture] - found[sound]
        };
        assert_eq!(apart(0, 3), 5000, "the last before the break");
        assert_eq!(apart(2, 5), 5000, "the first after it");
        assert_eq!(apart(4, 7), 0);
        assert_eq!(apart(6, 9), 0);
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
