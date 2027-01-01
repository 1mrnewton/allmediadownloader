//! The copy itself: tracks out of one or more inputs into one plain MP4 or M4A
//! file, sample for sample, with nothing decoded.
//!
//! Every operation this backend takes is this one job with different
//! inputs. A merge reads two files, a join reads the pieces of a stream as
//! one file, a remux reads one file, and taking the audio out reads one
//! file and keeps one track.
//!
//! # Times
//!
//! Picture and sound that were shown together in an input are shown together
//! in the output, within one frame or one packet of sound. Two rules keep it
//! so. [`Clock`] says for every file of an input what is taken off its times
//! to put them on the output's clock, and corrects a break in the input's
//! clock by one amount for all tracks. For that the first times of a file
//! are read when the copy reaches it, before any of its samples is copied.
//! [`Track`] then puts the sample there. A plain MP4 stores no times, only
//! lengths, so the one way to move a sample is to change the length of the
//! one before it, which is why one sample per track is kept back. Its length
//! is the distance to the time the next sample is due, and at least one tick.
//! What one sample is too short to take up is therefore still owed when the
//! next one comes, and is taken from that one.

use std::rc::Rc;

use allmedia_media::{
    Container, MediaError, MediaOutput, Output, Progress, StreamDesc, StreamKind,
};
use cutlass_isobmff::{
    CodecId, Edit, Error, FileBrand, Gapless, IsoBmffMux, Mux as _, MuxOptions, Packet,
    StreamParams,
};
use cutlass_ogg::packet_samples;

use crate::{
    NAME,
    clock::{Clock, StartsAgain},
    entry::{self, Addition, Look},
    fault,
    files::{Scratch, Sink, Watch, WriteFault},
    gapless,
    input::{self, Found, Input, Known, Opened, Samples, Step, Stop},
    job::Control,
    language, opus,
    tags::{Said, list},
    timing::{self, Cut, Span},
    ts::Place,
};

/// A whole copy: what is read and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Job {
    pub(crate) inputs: Vec<Input>,
    pub(crate) out: Output,
}

/// Inputs are read in turns of this many seconds of media, so that the
/// sound for a stretch of picture lies next to it in the file.
const TURN_SECONDS: f64 = 0.5;

/// The shortest a sample may last, in ticks, so that every sample keeps a
/// decode time of its own.
const SHORTEST_SAMPLE: i64 = 1;

/// One track on its way from an input to the output.
struct Track {
    /// The track's id in the output.
    to: u32,
    timescale: u32,
    /// The track as the input describes it.
    params: StreamParams,
    /// What of it is played, and in how many ticks a second that is.
    edits: Vec<Cut>,
    edit_timescale: u32,
    /// The note that says so, if it is one.
    gapless: Option<Gapless>,
    /// How much of its start is decoded and not heard, whatever its edits say.
    /// Opus alone says so in its settings.
    lead: i64,
    /// How many samples the shortest packet of Opus has.
    shortest: Option<u32>,
    look: Option<Look>,
    /// What the output is told about the track.
    wrote: StreamDesc,
    /// The decode time of the first sample: the one the input gave it, less
    /// the correction of the input's clock at that point.
    first_decode: Option<i64>,
    /// The output decode time of the next sample written.
    clock: i64,
    /// The last sample taken, kept back until the next one says how long it
    /// lasts.
    held: Option<Packet>,
    first_shown: i64,
    last_shown_end: i64,
    samples: u64,
}

impl Track {
    fn new(found: Found, movie_timescale: u32) -> Self {
        let (edits, edit_timescale) = found.played(movie_timescale);
        let lead = match found.params.codec {
            CodecId::Opus => opus::pre_skip(&found.params.extradata).unwrap_or(0).into(),
            _ => 0,
        };
        Self {
            to: 0,
            timescale: found.params.timescale.get(),
            params: found.params,
            edits,
            edit_timescale,
            gapless: found.gapless,
            lead,
            shortest: None,
            look: found.look,
            wrote: found.wrote,
            first_decode: None,
            clock: 0,
            held: None,
            first_shown: 0,
            last_shown_end: 0,
            samples: 0,
        }
    }

    /// A track as the output is told about it: everything the input said,
    /// with a new number and, where the operation names one, a language.
    fn outgoing(&self) -> StreamParams {
        let mut params = self.params.clone();
        params.track_id = self.to;
        if let Some(code) = self.wrote.language.as_deref().and_then(language::code) {
            params.language = code;
        }
        params
    }

    /// Takes the next sample of the track and returns the one before it,
    /// ready to write. `correction` is what the input's clock takes off the
    /// sample's decode time.
    ///
    /// The sample before is made to last until this one is due. When it
    /// cannot, because this one is due before it or too long after it, the
    /// output is late or early here, and the samples that follow make up for
    /// it: when they are due does not depend on where this one went.
    fn take(&mut self, packet: Packet, correction: i64) -> Option<Packet> {
        let decode = packet.dts.saturating_sub(correction);
        let first = *self.first_decode.get_or_insert(decode);
        let due = decode.saturating_sub(first);
        let ready = self.held.replace(packet);
        ready.map(|mut held| {
            let lasts = due.saturating_sub(self.clock).max(SHORTEST_SAMPLE);
            held.duration = u32::try_from(lasts).unwrap_or(u32::MAX);
            self.stamp(held)
        })
    }

    /// The sample kept back, at the end of the input.
    fn last(&mut self) -> Option<Packet> {
        let held = self.held.take()?;
        Some(self.stamp(held))
    }

    /// Gives a sample its place in the output: the decode time that follows
    /// the sample before it, and its own distance from decode to show.
    fn stamp(&mut self, mut packet: Packet) -> Packet {
        let offset = packet.pts.saturating_sub(packet.dts);
        packet.track_id = self.to;
        if self.params.codec == CodecId::Opus {
            let samples = packet_samples(&packet.payload).unwrap_or(1);
            self.shortest = Some(self.shortest.map_or(samples, |least| least.min(samples)));
        }
        packet.dts = self.clock;
        packet.pts = self.clock.saturating_add(offset);
        self.clock = self.clock.saturating_add(i64::from(packet.duration));
        let end = packet.pts.saturating_add(i64::from(packet.duration));
        if self.samples == 0 {
            self.first_shown = packet.pts;
            self.last_shown_end = end;
        } else {
            self.first_shown = self.first_shown.min(packet.pts);
            self.last_shown_end = self.last_shown_end.max(end);
        }
        self.samples += 1;
        packet
    }

    /// The note of the track, if the output has all that it speaks of.
    fn whole(&self) -> Option<Gapless> {
        let total = u64::try_from(self.clock).ok()?;
        let is_at_start = self.first_decode == Some(0);
        self.gapless?.fitting(total).filter(|_| is_at_start)
    }

    fn span(&self) -> Option<Span> {
        let first_decode = self.first_decode?;
        (self.samples > 0).then_some(Span {
            first_decode,
            first_shown: self.first_shown.saturating_add(self.lead),
            last_shown_end: self.last_shown_end,
        })
    }

    /// Whether it has an edit even where that leaves nothing out.
    ///
    /// Apple's reader leaves out 2112 samples of AAC that says nothing, and then
    /// plays the rest that much too early. So it is told not to where the sound
    /// has something to be in time with, and where its input said so. Sound on
    /// its own whose input said nothing is left to every player as it was.
    fn is_spelled_out(&self, are_several: bool) -> bool {
        self.goes_by_roll() && (are_several || !self.edits.is_empty())
    }

    /// Whether it is AAC of a kind that is played by its edit if it is marked.
    fn goes_by_roll(&self) -> bool {
        self.params.codec == CodecId::Aac && gapless::goes_by_roll(&self.params.extradata)
    }

    /// What its samples need to be decoded right from a place in the middle, as
    /// boxes for its table. `is_edited` is that it has an edit.
    fn roll(&self, is_edited: bool) -> Option<Vec<u8>> {
        let samples = u32::try_from(self.samples).unwrap_or(u32::MAX);
        match self.shortest {
            Some(shortest) => Some(gapless::roll(samples, opus::roll(shortest))),
            None => (is_edited && self.goes_by_roll()).then(|| gapless::roll(samples, 1)),
        }
    }
}

/// A sample that has been read and not yet copied.
struct Next {
    /// The place of its track in [`Reading::tracks`].
    track: usize,
    packet: Packet,
    /// What the clock takes off its decode time.
    correction: i64,
}

/// One input while it is read.
struct Reading<'a> {
    samples: Box<dyn Samples + 'a>,
    tracks: Vec<Track>,
    clock: Clock,
    /// The sample read ahead, to tell whose turn it is.
    next: Option<Next>,
}

impl<'a> Reading<'a> {
    fn new(opened: Opened<'a>) -> Self {
        let movie_timescale = opened.movie_timescale;
        let tracks = opened.tracks.into_iter();
        let tracks: Vec<Track> = tracks
            .map(|found| Track::new(found, movie_timescale))
            .collect();
        Self {
            samples: opened.samples,
            clock: Clock::new(tracks.iter().map(|track| track.timescale)),
            tracks,
            next: None,
        }
    }

    /// Reads ahead until the next sample to copy is there or the input has
    /// ended.
    fn advance(&mut self, control: &Control) -> Result<(), Stop> {
        while self.next.is_none() {
            if control.stopped() {
                return Err(MediaError::Cancelled.into());
            }
            let (track, mut packet) = match self.samples.next(control)? {
                None => break,
                Some(Step::File(heads)) => {
                    self.clock.enter(&heads);
                    continue;
                }
                Some(Step::Sample { track, packet }) => (track, packet),
            };
            let taken = self
                .clock
                .sample(track, packet.dts, packet.pts, packet.duration)
                .map_err(|StartsAgain| {
                    MediaError::unfit(
                        self.samples.path(),
                        "the times inside it start again part-way, so its picture and sound can't be kept together",
                        Vec::new(),
                    )
                })?;
            packet.dts = packet.dts.saturating_add(taken.later);
            if taken.later > 0 {
                packet.pts = packet.pts.max(packet.dts);
            }
            self.next = Some(Next {
                track,
                packet,
                correction: taken.off,
            });
        }
        Ok(())
    }

    /// Hands the next sample to its track, and returns the one of that
    /// track that is ready to write. Call [`Self::advance`] before and
    /// after.
    fn take(&mut self) -> Option<Packet> {
        let next = self.next.take()?;
        self.tracks[next.track].take(next.packet, next.correction)
    }

    /// The turn the next sample belongs to: how far into its track it is,
    /// in steps of [`TURN_SECONDS`]. `None` when there is no next sample.
    fn turn(&self) -> Option<u64> {
        let next = self.next.as_ref()?;
        let track = &self.tracks[next.track];
        let decode = next.packet.dts.saturating_sub(next.correction);
        let since = decode.saturating_sub(track.first_decode.unwrap_or(decode));
        let seconds = since.max(0) as f64 / f64::from(track.timescale.max(1));
        Some((seconds / TURN_SECONDS) as u64)
    }
}

/// Runs the copy on the calling thread.
pub(crate) fn run(job: &Job, control: &Control) -> Result<MediaOutput, MediaError> {
    let watch = Watch::new(control);
    // Nearly always the parameter sets of the pictures stay as they are, and
    // belong into the description of the track, and all tracks are there from
    // the start. That it is not so shows only on the way, and then it is all
    // done again, knowing it. No attempt stops for a reason it knows.
    let mut known = Known {
        place: Place::Description,
        late: false,
    };
    loop {
        match attempt(job, known, &watch) {
            Ok(output) => return Ok(output),
            Err(Stop::Failed(error)) => return Err(error),
            Err(Stop::SetsChange) if known.place == Place::Description => {
                known.place = Place::Pictures;
            }
            Err(Stop::LateTrack) if !known.late => known.late = true,
            Err(Stop::SetsChange | Stop::LateTrack) => {
                return Err(MediaError::backend(NAME, "it stopped twice for one reason"));
            }
        }
    }
}

/// Does the whole copy, with what is known of the inputs.
fn attempt(job: &Job, known: Known, watch: &Watch<'_>) -> Result<MediaOutput, Stop> {
    let control = watch.control;
    if control.stopped() {
        return Err(MediaError::Cancelled.into());
    }

    // Every input is opened and understood before anything is written, so
    // an input that is missing or is not what was promised leaves the
    // output's folder as it was.
    let mut readings = Vec::with_capacity(job.inputs.len());
    let mut said = Vec::with_capacity(job.inputs.len());
    for input in &job.inputs {
        let mut opened = input::open(input, job.out.container, known, watch)?;
        said.push(std::mem::take(&mut opened.said));
        readings.push(Reading::new(opened));
    }
    let said = Said::pick(said);
    number(&mut readings);
    let total: u64 = readings.iter().map(|reading| reading.samples.len()).sum();
    watch.expect(total);

    let scales: Vec<(u32, bool)> = tracks(&readings)
        .map(|track| (track.timescale, track.wrote.kind() == StreamKind::Video))
        .collect();
    let movie_timescale = timing::movie_timescale(&scales);

    let (scratch, file) = Scratch::beside(&job.out.path)?;
    let write_fault = WriteFault::default();
    let write_failed =
        |error: &Error| fault::write_failed(&write_fault, &job.out.path, control, error);
    let mut mux = IsoBmffMux::new(
        Sink::new(file, Rc::clone(&write_fault)),
        MuxOptions {
            brand: match job.out.container {
                Container::M4a => FileBrand::M4a,
                _ => FileBrand::Mp4,
            },
            // The index goes after the media: the file is written in one
            // pass, however large it is.
            moov_at_end: true,
            movie_timescale: Some(movie_timescale),
            ..MuxOptions::default()
        },
    );
    for reading in &readings {
        for track in &reading.tracks {
            let id = mux
                .add_stream(&track.outgoing())
                .map_err(|e| write_failed(&e))?;
            if id != track.to {
                return Err(MediaError::backend(NAME, "the tracks were numbered apart").into());
            }
        }
    }

    for reading in &mut readings {
        reading.advance(control)?;
    }
    // The input that is furthest behind goes next; among equals, the one
    // named first.
    while let Some(index) = readings
        .iter()
        .enumerate()
        .filter_map(|(index, reading)| Some((reading.turn()?, index)))
        .min()
        .map(|(_, index)| index)
    {
        let reading = &mut readings[index];
        if let Some(ready) = reading.take() {
            mux.write_packet(&ready).map_err(|e| write_failed(&e))?;
        }
        reading.advance(control)?;
    }
    for reading in &mut readings {
        for track in &mut reading.tracks {
            if let Some(ready) = track.last() {
                mux.write_packet(&ready).map_err(|e| write_failed(&e))?;
            }
        }
    }
    if tracks(&readings).all(|track| track.samples == 0) {
        let path = job.inputs.first().and_then(|input| input.paths.first());
        return Err(MediaError::unfit(
            path.cloned().unwrap_or_default(),
            "it holds no media",
            Vec::new(),
        )
        .into());
    }

    let are_several = tracks(&readings).filter(|track| track.samples > 0).count() > 1;
    let shapes: Vec<timing::Track> = readings
        .iter()
        .flat_map(|reading| {
            reading.tracks.iter().map(|track| timing::Track {
                timescale: track.timescale,
                movie_timescale: track.edit_timescale,
                edits: track.edits.clone(),
                is_spelled_out: track.is_spelled_out(are_several),
                span: track.span(),
            })
        })
        .collect();
    let edits = timing::plan(&shapes, movie_timescale).map_err(|_| {
        let path = job.inputs.first().and_then(|input| input.paths.first());
        MediaError::unfit(
            path.cloned().unwrap_or_default(),
            "it plays its media in several cuts or at a changed speed, which can't be carried over yet",
            Vec::new(),
        )
    })?;
    // In an MP4 Apple's reader does not take from it where the sound ends.
    let is_noted = shapes.len() == 1 && job.out.container == Container::M4a;
    let mut additions = Vec::new();
    let mut words = Vec::new();
    for (track, cuts) in tracks(&readings).zip(edits) {
        if let Some(note) = track.whole().filter(|_| is_noted) {
            words = gapless::note(note);
            continue;
        }
        if let Some(roll) = track.roll(!cuts.is_empty()) {
            additions.push(Addition::Table(track.to, roll));
        }
        if cuts.is_empty() {
            continue;
        }
        let edits = cuts
            .into_iter()
            .map(|cut| Edit {
                segment_duration: cut.duration,
                media_time: cut.media_time,
                media_rate: cut.rate,
            })
            .collect();
        mux.set_edits(track.to, edits)
            .map_err(|e| write_failed(&e))?;
    }

    let words = list::change(&words, &said)
        .map_err(|_| MediaError::backend(NAME, "the tags could not be written"))?;
    if !words.is_empty() {
        additions.push(Addition::Movie(words));
    }

    for reading in &readings {
        for (track, settings) in reading.tracks.iter().zip(reading.samples.settings()) {
            if let Some(settings) = settings {
                mux.set_extradata(track.to, settings)
                    .map_err(|e| write_failed(&e))?;
            }
        }
    }

    let sink = mux.finish_into().map_err(|e| write_failed(&e))?;
    let mut file = sink.into_file().map_err(|error| {
        if control.stopped() {
            MediaError::Cancelled
        } else {
            MediaError::io(&job.out.path, error)
        }
    })?;
    additions.extend(
        tracks(&readings).filter_map(|track| Some(Addition::Look(track.to, track.look.as_ref()?))),
    );
    entry::write(&mut file, &additions).map_err(|error| MediaError::io(&job.out.path, error))?;
    drop(file);
    let streams: Vec<StreamDesc> = tracks(&readings)
        .map(|track| track.wrote.clone().in_container(job.out.container))
        .collect();
    // The inputs are closed before the output takes its name: it may be
    // one of them.
    drop(readings);
    if control.stopped() {
        return Err(MediaError::Cancelled.into());
    }
    scratch.rename_onto(&job.out.path)?;
    control.report(Progress::Fraction(1.0));
    Ok(MediaOutput::of(&job.out, streams))
}

fn tracks<'r>(readings: &'r [Reading<'_>]) -> impl Iterator<Item = &'r Track> {
    readings.iter().flat_map(|reading| reading.tracks.iter())
}

/// Numbers the output's tracks from one, in the order they are named.
fn number(readings: &mut [Reading<'_>]) {
    let tracks = readings
        .iter_mut()
        .flat_map(|reading| reading.tracks.iter_mut());
    for (number, track) in (1u32..).zip(tracks) {
        track.to = number;
    }
}

#[cfg(test)]
mod tests {
    use allmedia_media::VideoCodec;
    use cutlass_isobmff::Timescale;

    use super::*;
    use crate::heads::Head;

    fn track() -> Track {
        let found = Found {
            params: StreamParams::video(CodecId::H264, Timescale(1000), 64, 48),
            edits: vec![],
            gapless: None,
            look: None,
            wrote: StreamDesc::video(VideoCodec::H264),
        };
        let mut track = Track::new(found, 1000);
        track.to = 1;
        track
    }

    /// A 40 ms sample decoded at `dts` and shown `offset` later.
    fn packet(dts: i64, offset: i64) -> Packet {
        Packet {
            track_id: 7,
            payload: vec![0; 4],
            dts,
            pts: dts + offset,
            duration: 40,
            timescale: Timescale(1000),
            keyframe: offset == 0,
        }
    }

    /// Feeds samples through a track and returns what is written, as
    /// (decode time, show time, length).
    fn written(track: &mut Track, packets: Vec<Packet>) -> Vec<(i64, i64, u32)> {
        let mut clock = Clock::new([track.timescale]);
        let mut out: Vec<Packet> = packets
            .into_iter()
            .filter_map(|packet| {
                // Every sample as a file of its own.
                clock.enter(&[Some(Head::At(packet.dts))]);
                let taken = clock.sample(0, packet.dts, packet.pts, packet.duration);
                let taken = taken.expect("a file does not start again");
                track.take(packet, taken.off)
            })
            .collect();
        out.extend(track.last());
        out.iter()
            .inspect(|packet| assert_eq!(packet.track_id, 1))
            .map(|packet| (packet.dts, packet.pts, packet.duration))
            .collect()
    }

    #[test]
    fn decode_times_start_at_zero_wherever_the_input_starts() {
        let mut track = track();
        let out = written(
            &mut track,
            vec![packet(90_000, 80), packet(90_040, 0), packet(90_080, 40)],
        );
        assert_eq!(out, [(0, 80, 40), (40, 40, 40), (80, 120, 40)]);
        assert_eq!(
            track.span(),
            Some(Span {
                first_decode: 90_000,
                first_shown: 40,
                last_shown_end: 160,
            })
        );
    }

    #[test]
    fn a_hole_is_bridged_by_the_sample_before_it() {
        let mut track = track();
        // Two samples, a piece of 400 ms missing, two more.
        let out = written(
            &mut track,
            vec![packet(0, 0), packet(40, 0), packet(480, 0), packet(520, 0)],
        );
        assert_eq!(
            out,
            [(0, 0, 40), (40, 40, 440), (480, 480, 40), (520, 520, 40)],
            "everything after the hole keeps its time"
        );
    }

    #[test]
    fn a_break_in_the_clock_is_closed_up() {
        // A jump of an hour is no hole: the samples follow on.
        let mut far = track();
        let out = written(&mut far, vec![packet(0, 0), packet(3_600_000, 0)]);
        assert_eq!(out, [(0, 0, 40), (40, 40, 40)]);

        // So does a clock that starts again from zero.
        let mut back = track();
        let out = written(
            &mut back,
            vec![
                packet(5000, 0),
                packet(5040, 0),
                packet(0, 0),
                packet(40, 0),
            ],
        );
        assert_eq!(
            out,
            [(0, 0, 40), (40, 40, 40), (80, 80, 40), (120, 120, 40)]
        );
    }

    #[test]
    fn an_overlap_shortens_the_sample_before_it() {
        let mut track = track();
        // The third sample starts 5 ms before the second ends.
        let out = written(&mut track, vec![packet(0, 0), packet(40, 0), packet(75, 0)]);
        assert_eq!(out, [(0, 0, 40), (40, 40, 35), (75, 75, 40)]);
    }

    #[test]
    fn what_a_sample_is_too_short_for_is_taken_from_the_next() {
        let mut track = track();
        let short = Packet {
            duration: 2,
            ..packet(40, 0)
        };
        // The third is due 6 ms before the second starts. The second keeps
        // one tick, the third is 7 ms late, the fourth is on time again.
        let out = written(
            &mut track,
            vec![packet(0, 0), short, packet(34, 0), packet(74, 0)],
        );
        assert_eq!(out, [(0, 0, 40), (40, 40, 1), (41, 41, 33), (74, 74, 40)]);
    }

    #[test]
    fn a_wait_too_long_for_one_sample_is_shared_with_the_next() {
        let mut track = track();
        track.take(packet(0, 0), 0);
        let far = i64::from(u32::MAX) + 100;
        let first = track.take(packet(far, 0), 0).expect("the first");
        assert_eq!((first.dts, first.duration), (0, u32::MAX));
        let second = track.take(packet(far + 40, 0), 0).expect("the second");
        assert_eq!((second.dts, second.duration), (i64::from(u32::MAX), 140));
        assert_eq!(track.last().expect("the third").dts, far + 40);
    }

    #[test]
    fn a_track_without_samples_has_no_span() {
        let mut track = track();
        assert_eq!(track.last(), None);
        assert_eq!(track.span(), None);
    }
}
