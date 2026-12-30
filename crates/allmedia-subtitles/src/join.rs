//! Joining the pieces of a segmented track.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use crate::Subtitles;
use crate::error::{At, Error, Place};
use crate::model::{Cue, Text, Track};
use crate::mp4::{self, Format, Mp4Track};
use crate::sink::{Found, LATEST, Limits, Sink, Tally};
use crate::ttml::{self, Within};
use crate::webvtt::{self, TimestampMap};

/// How the times in the pieces of a track are to be read.
///
/// The pictures begin at 0 in the joined track, whatever their own clock says
/// there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Clock {
    /// HLS: `X-TIMESTAMP-MAP` ties the times in a WebVTT piece to the clock
    /// of MPEG-2, which has 90 000 ticks in a second and starts again at 0
    /// after 2^33 of them, a good 26 hours.
    ///
    /// A piece without the line counts on that clock itself, as RFC 8216
    /// says in section 3.5. So do pieces in MP4.
    Hls {
        /// What the clock says at the first picture: its presentation time
        /// stamp.
        ///
        /// When it is not known, the first piece with a map is taken to
        /// begin at the moment that `LOCAL` names, which is how packagers
        /// write it. Pieces without a map then count from the first picture.
        first_picture: Option<u64>,
    },
    /// The times go on from piece to piece: they count from the start of the
    /// period, or on the clock of the whole stream.
    Stream {
        /// What that clock says at the first picture, in milliseconds.
        /// `presentationTimeOffset` in a DASH manifest, turned into
        /// milliseconds. Below 0 in a later period whose clock starts again:
        /// see [`Joiner::set_clock`].
        first_picture: i64,
    },
    /// The times start again at 0 in every piece.
    Piece,
    /// One of the last two, and nothing says which: there is no word for it
    /// in a manifest, and both are in use. The cues decide, all together: read
    /// the wrong way, most are not on the screen while their piece is. A few
    /// that are odd, or pieces that begin a little earlier or later than the
    /// caller was told, change nothing. The pieces behind each
    /// [`Joiner::set_clock`] are decided about on their own.
    StreamOrPiece {
        /// As in [`Clock::Stream`].
        first_picture: i64,
    },
}

/// Puts the pieces of a segmented track together.
///
/// The pieces are given in their order. A packager that cuts a track into
/// pieces writes a cue that is on the screen at a cut into both pieces,
/// whole or in two parts. Both become one cue again: cues with the same words
/// in different pieces are one if they overlap or touch. Two such cues in
/// one piece, or in one sample of an MP4 file, stay two, also when both are
/// repeated in the next.
///
/// ```
/// use allmedia_subtitles::{Clock, Joiner};
///
/// let mut joiner = Joiner::new(Clock::Hls { first_picture: Some(900_000) });
/// let map = "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n\n";
/// joiner.push_webvtt(&format!("{map}00:04.000 --> 00:08.000\nHello\n"), 0)?;
/// joiner.push_webvtt(&format!("{map}00:04.000 --> 00:08.000\nHello\n"), 6000)?;
/// let subtitles = joiner.finish();
/// assert_eq!(subtitles.track.cues.len(), 1);
/// # Ok::<(), allmedia_subtitles::Error>(())
/// ```
#[derive(Debug)]
pub struct Joiner {
    clock: Clock,
    /// How often the clock was changed.
    changes: usize,
    pub(crate) sink: Sink,
    pieces: usize,
    /// Pieces, and the samples in them: what a cue can be repeated in.
    parts: usize,
    parted: Vec<Parted>,
    /// When each piece begins, also of those without cues.
    begins: Vec<i64>,
}

/// A cue and the part it was found in.
#[derive(Debug)]
struct Parted {
    place: Place,
    part: usize,
    /// Which clock it was read with: how often that had been changed.
    clock: usize,
    /// When the piece begins.
    piece: i64,
    times: (i64, i64),
    /// The times if the clock starts again in every piece, when that is to be
    /// found out.
    in_piece: Option<(i64, i64)>,
    text: Text,
}

/// What a piece has on its own clocks. All in milliseconds.
#[derive(Debug, Clone, Copy)]
struct Source {
    /// When the piece begins on the screen.
    piece: i64,
    /// The sample that the cues are in: when it begins and ends on the clock
    /// of the track, and how far into the piece it begins.
    sample: Option<(i64, i64, i64)>,
    map: Option<TimestampMap>,
    /// Where the sample is, or the text begins.
    at: At,
}

/// Ticks of MPEG-2 in a millisecond.
const TICKS: i64 = 90;
/// Ticks until its clock starts again at 0.
const WRAP: i64 = 1 << 33;

/// How far two times may be apart, in milliseconds, and still be the same one.
/// Each has been rounded once by the packager, and once more when units of
/// time were turned into milliseconds.
const ROUNDING: i64 = 2;

/// How many cues with the same words are looked at to find the one that goes
/// on. More than a few are on the screen together only in a made-up file.
const ALIKE: usize = 8;

impl Joiner {
    /// A joiner with the default [`Limits`].
    pub fn new(clock: Clock) -> Self {
        Self::with_limits(clock, &Limits::default())
    }

    /// A joiner with limits of the caller's choosing. They count for all the
    /// pieces together.
    pub fn with_limits(clock: Clock, limits: &Limits) -> Self {
        Self {
            clock,
            changes: 0,
            sink: Sink::new(limits),
            pieces: 0,
            parts: 0,
            parted: Vec::new(),
            begins: Vec::new(),
        }
    }

    /// Changes how the pieces from here on are read.
    ///
    /// Behind an `EXT-X-DISCONTINUITY`, or in another DASH period, the clock
    /// is another one. What it would have said at the first picture of the
    /// whole stream is what it says at the first picture behind the change,
    /// less the time that has passed until there. So a period that begins
    /// after 100 seconds and counts from 0 has a first picture at -100 000
    /// milliseconds. The clock of MPEG-2 has nothing below 0: add 2^33 ticks.
    ///
    /// Only for a clock that is another one. With [`Clock::StreamOrPiece`] the
    /// pieces from here on are looked at without those before.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
        self.changes += 1;
    }

    /// Adds a piece of WebVTT that begins at `start`, in milliseconds from
    /// the first picture.
    ///
    /// # Errors
    ///
    /// When the piece is not WebVTT, its `X-TIMESTAMP-MAP` cannot be read, or
    /// a limit is passed. Nothing of the piece is then kept. The next one can
    /// be added all the same, and counts as the next.
    pub fn push_webvtt(&mut self, text: &str, start: u64) -> Result<(), Error> {
        self.push(start, |joiner| {
            let map = webvtt::read(text, &mut joiner.sink)?;
            // Only this clock has a use for the map.
            let map = match joiner.clock {
                Clock::Hls { .. } => map?,
                _ => None,
            };
            joiner.sort_in(Source {
                piece: whole(start),
                sample: None,
                map,
                at: At::Line(1),
            });
            Ok(())
        })
    }

    /// Adds a TTML document that is a piece on its own and begins at `start`,
    /// in milliseconds from the first picture.
    ///
    /// # Errors
    ///
    /// When the piece is not TTML, or a limit is passed. As with
    /// [`push_webvtt`](Self::push_webvtt), nothing of it is then kept.
    pub fn push_ttml(&mut self, text: &str, start: u64) -> Result<(), Error> {
        self.push(start, |joiner| {
            ttml::read(text, Within::File, &mut joiner.sink)?;
            joiner.sort_in(Source {
                piece: whole(start),
                sample: None,
                map: None,
                at: At::Line(1),
            });
            Ok(())
        })
    }

    /// Adds a piece of fragmented MP4 that begins at `start`, in milliseconds
    /// from the first picture. `track` is what its initialization section
    /// says.
    ///
    /// # Errors
    ///
    /// When the piece cannot be read as MP4, or a limit is passed. As with
    /// [`push_webvtt`](Self::push_webvtt), nothing of it is then kept. A
    /// single sample that cannot be read is left out.
    pub fn push_mp4(&mut self, track: &Mp4Track, piece: &[u8], start: u64) -> Result<(), Error> {
        self.push(start, |joiner| {
            let samples = track.samples(piece, &mut joiner.sink)?;
            let first = samples.first().map_or(0, |sample| sample.start);
            for sample in samples {
                match track.format() {
                    Format::WebVtt => mp4::read_webvtt(&sample, &mut joiner.sink)?,
                    Format::Ttml => joiner.read_ttml(&sample)?,
                }
                joiner.sort_in(Source {
                    piece: whole(start),
                    sample: Some((sample.start, sample.end, sample.start - first)),
                    map: None,
                    at: At::Byte(sample.at),
                });
            }
            Ok(())
        })
    }

    fn read_ttml(&mut self, sample: &mp4::Sample<'_>) -> Result<(), Error> {
        let within = Within::Sample(sample.at);
        // A byte that is no UTF-8 costs a letter and not the document. Behind
        // that there may be pictures, but nothing is read there.
        let text = String::from_utf8_lossy(sample.data);
        if text.trim().is_empty() {
            return Ok(());
        }
        match ttml::read(&text, within, &mut self.sink) {
            // One sample is not the piece.
            Err(error) if error.kind == crate::ErrorKind::NotTtml => {
                self.sink.leave_out(At::Byte(sample.at));
                Ok(())
            }
            other => other,
        }
    }

    /// Reads a piece, or takes back what was read of it.
    fn push(
        &mut self,
        start: u64,
        read: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        // True of a piece that is refused as well.
        self.begins.push(whole(start));
        let Self {
            clock,
            parts,
            sink: Sink { tally, .. },
            ..
        } = *self;
        let before: (Clock, usize, Tally, usize) = (clock, parts, tally, self.parted.len());
        self.sink.piece = Some(self.pieces);
        self.pieces += 1;
        let result = read(self);
        if result.is_err() {
            self.sink.found.clear();
            (self.clock, self.parts, self.sink.tally) = (before.0, before.1, before.2);
            self.parted.truncate(before.3);
        }
        result
    }

    /// Gives the cues that were found in one part their times on the screen.
    fn sort_in(&mut self, source: Source) {
        self.parts += 1;
        if let (Clock::Hls { first_picture }, Some(map)) = (&mut self.clock, source.map) {
            first_picture.get_or_insert_with(|| {
                let ticks = in_one_round(map.mpegts) - source.piece * TICKS;
                ticks.rem_euclid(WRAP).unsigned_abs()
            });
        }
        for cue in self.sink.found.drain(..) {
            let (times, in_piece) = match self.clock {
                Clock::Hls { first_picture } => (hls(&cue, source, first_picture), None),
                Clock::Stream { first_picture } => (stream(&cue, source, first_picture), None),
                Clock::Piece => (in_piece(&cue, source), None),
                Clock::StreamOrPiece { first_picture } => (
                    stream(&cue, source, first_picture),
                    Some(in_piece(&cue, source)),
                ),
            };
            self.parted.push(Parted {
                place: Place {
                    piece: self.sink.piece,
                    at: source.at,
                },
                part: self.parts,
                clock: self.changes,
                piece: source.piece,
                times,
                in_piece,
                text: cue.text,
            });
        }
    }

    /// The whole track.
    ///
    /// What is over before the first picture is not in it, and is counted in
    /// [`Subtitles::before_start`].
    pub fn finish(mut self) -> Subtitles {
        self.settle_clock();
        self.join()
    }

    /// How many cues the track has, and the count of all work until then.
    #[cfg(test)]
    pub(crate) fn join_counted(mut self) -> (usize, usize) {
        let cues = self.join().track.cues.len();
        (cues, self.sink.steps)
    }

    /// Finds out whether the times go on from piece to piece, for each clock
    /// on its own: two periods can come from different packagers.
    fn settle_clock(&mut self) {
        self.begins.sort_unstable();
        self.begins.dedup();
        for cues in self.parted.chunk_by_mut(|a, b| a.clock == b.clock) {
            settle(cues, &self.begins);
        }
    }

    fn join(&mut self) -> Subtitles {
        /// A cue that may go on in the next part.
        struct Run {
            cue: usize,
            start: i64,
            end: i64,
            /// The one before it with the same words.
            before: Option<usize>,
        }

        let cues = &self.parted;
        let mut order: Vec<usize> = (0..cues.len()).collect();
        let sink = &mut self.sink;
        order.sort_by(|a, b| {
            sink.step(1);
            let key = |cue: &Parted| (cue.times.0, cue.part);
            key(&cues[*a]).cmp(&key(&cues[*b])).then(a.cmp(b))
        });

        let mut runs: Vec<Run> = Vec::new();
        let mut latest: HashMap<&Text, usize> = HashMap::new();
        // The runs and the parts that have given a cue to them. A second cue
        // of the same part is another one.
        let mut given: HashSet<(usize, usize)> = HashSet::new();
        for index in order {
            let cue = &cues[index];
            let (start, end) = cue.times;
            // The document gave one of the two and the sample the other, or the
            // sample has no length.
            if end <= start {
                sink.tally.left_out += 1;
                sink.tally.first_left_out.get_or_insert(cue.place);
                continue;
            }
            sink.step(cue.text.memory());
            let entry = latest.entry(&cue.text);
            let before = match &entry {
                Entry::Occupied(entry) => Some(*entry.get()),
                Entry::Vacant(_) => None,
            };

            // Those that may go on, the latest first. The one with the same
            // times is meant before any other.
            let mut goes_on = None;
            let mut next = before;
            for _ in 0..ALIKE {
                let Some(candidate) = next else {
                    break;
                };
                sink.step(1);
                let run = &runs[candidate];
                next = run.before;
                if start > run.end + ROUNDING || given.contains(&(candidate, cue.part)) {
                    continue;
                }
                let is_same = start - run.start <= ROUNDING && (end - run.end).abs() <= ROUNDING;
                if is_same {
                    goes_on = Some(candidate);
                    break;
                }
                goes_on.get_or_insert(candidate);
            }
            if let Some(number) = goes_on {
                given.insert((number, cue.part));
                let run = &mut runs[number];
                run.end = run.end.max(end);
                continue;
            }
            given.insert((runs.len(), cue.part));
            entry.insert_entry(runs.len());
            runs.push(Run {
                cue: index,
                start,
                end,
                before,
            });
        }
        drop((latest, given));

        let mut before_start = 0;
        let mut track = Track::default();
        for run in runs {
            if run.end <= 0 {
                before_start += 1;
                continue;
            }
            track.cues.push(Cue {
                start: run.start.max(0).unsigned_abs(),
                end: run.end.unsigned_abs(),
                text: std::mem::take(&mut self.parted[run.cue].text),
            });
        }
        Subtitles {
            track,
            before_start,
            left_out: self.sink.tally.left_out,
            first_left_out: self.sink.tally.first_left_out,
        }
    }
}

/// Picks one of the two readings for all cues of one clock.
fn settle(cues: &mut [Parted], begins: &[i64]) {
    // How far the cues reach out of their pieces, on both sides and all
    // together, and then how far from the beginning of its piece each begins.
    // One cue adds about as much to the wrong reading as any other, so it is
    // the many that decide.
    let mut stream = (0_u128, 0_u128);
    let mut in_piece = (0_u128, 0_u128);
    for cue in &*cues {
        let Some(other) = cue.in_piece else {
            continue;
        };
        let piece_end = piece_end(begins, cue.piece);
        for (sum, (start, end)) in [(&mut stream, cue.times), (&mut in_piece, other)] {
            let before = (cue.piece - start).max(0).unsigned_abs();
            let behind = (end - piece_end).max(0).unsigned_abs();
            sum.0 += u128::from(before) + u128::from(behind);
            sum.1 += u128::from(start.abs_diff(cue.piece));
        }
    }
    if in_piece < stream {
        for cue in cues {
            cue.times = cue.in_piece.unwrap_or(cue.times);
        }
    }
}

/// When a piece ends: where the next begins. The last is taken to be as long as
/// the one before it. Of a single piece only the beginning is known.
///
/// `begins` is in order and has `piece` in it.
fn piece_end(begins: &[i64], piece: i64) -> i64 {
    let next = begins.partition_point(|begin| *begin <= piece);
    match (begins.get(next), next.checked_sub(2)) {
        (Some(end), _) => *end,
        (None, Some(before)) => piece + (piece - begins[before]),
        (None, None) => piece,
    }
}

/// A time of the caller's as the others are. One that is too late for any
/// cue is held at a time that adds up with all others.
fn whole(time: u64) -> i64 {
    i64::try_from(time).unwrap_or(i64::MAX).min(LATEST)
}

fn in_one_round(ticks: u64) -> i64 {
    // Fits: what is left is below 2^33.
    (ticks % WRAP.unsigned_abs()).cast_signed()
}

/// The times of a cue on the clock they are written for. A document in a
/// sample may leave them out; they are then those of the sample.
fn own_times(cue: &Found, sample: Option<(i64, i64)>) -> (i64, i64) {
    let (start, end) = sample.unwrap_or_default();
    (cue.start.unwrap_or(start), cue.end.unwrap_or(end))
}

/// The times go on from piece to piece.
fn stream(cue: &Found, source: Source, first_picture: i64) -> (i64, i64) {
    let sample = source.sample.map(|(start, end, _)| (start, end));
    let (start, end) = own_times(cue, sample);
    // Held at a time that adds up with all others, as in `whole`.
    let first = first_picture.clamp(-LATEST, LATEST);
    (start - first, end - first)
}

/// The times start again at 0 in every piece, and those in a document with
/// every sample.
fn in_piece(cue: &Found, source: Source) -> (i64, i64) {
    let Some((start, end, into_piece)) = source.sample else {
        let (start, end) = own_times(cue, None);
        return (source.piece + start, source.piece + end);
    };
    let begins = source.piece + into_piece;
    let (from, to) = own_times(cue, Some((0, end - start)));
    (begins + from, begins + to)
}

/// The times are tied to a clock that starts again. Of all the moments one can
/// mean, it is the one closest to the piece it is in.
fn hls(cue: &Found, source: Source, first_picture: Option<u64>) -> (i64, i64) {
    let sample = source.sample.map(|(start, end, _)| (start, end));
    let (start, end) = own_times(cue, sample);
    let Some(first_picture) = first_picture else {
        return (start, end);
    };
    let map = source.map.unwrap_or(TimestampMap {
        local: 0,
        mpegts: 0,
    });
    let since_first = in_one_round(map.mpegts) - in_one_round(first_picture);
    let ticks = (start - map.local) * TICKS + since_first;
    let piece = source.piece * TICKS;
    let half = WRAP / 2;
    let from_piece = (ticks - piece + half).rem_euclid(WRAP) - half;
    let start_there = (piece + from_piece + TICKS / 2).div_euclid(TICKS);
    (start_there, start_there + (end - start))
}
