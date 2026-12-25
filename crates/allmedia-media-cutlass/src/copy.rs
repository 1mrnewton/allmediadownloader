//! The copy itself: tracks out of one or more MP4 inputs into one plain MP4
//! or M4A file, sample for sample, with nothing decoded.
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

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use allmedia_media::{
    AudioCodec, Container, MediaError, MediaOutput, Output, Progress, StreamDesc, StreamKind,
    VideoCodec,
};
use cutlass_isobmff::{
    CodecId, Demux as _, Edit, Error, FileBrand, IsoBmff, IsoBmffMux, MediaKind, Mux as _,
    MuxOptions, Packet, Stream, StreamParams,
};

use crate::{
    NAME,
    clock::{Clock, StartsAgain},
    fault,
    files::{Pieces, Scratch, Sink, Watch, WriteFault},
    heads::{self, Head},
    job::Control,
    language,
    timing::{self, Cut, Span},
};

/// Which tracks of an input go into the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Take {
    /// Every video and audio track.
    All,
    /// The first audio track and nothing else.
    FirstAudio,
}

/// One input: a file, or the pieces of a stream in playing order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Input {
    pub(crate) paths: Vec<PathBuf>,
    /// What the operation says the input holds.
    pub(crate) streams: Vec<StreamDesc>,
    pub(crate) take: Take,
    /// Whether the pieces of a stream came without the piece that describes
    /// them, which changes what is said when they cannot be read.
    pub(crate) bare_pieces: bool,
}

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
    /// The track's id in its input.
    from: u32,
    /// The track's id in the output.
    to: u32,
    timescale: u32,
    kind: StreamKind,
    edits: Vec<Cut>,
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

    fn span(&self) -> Option<Span> {
        let first_decode = self.first_decode?;
        (self.samples > 0).then_some(Span {
            first_decode,
            first_shown: self.first_shown,
            last_shown_end: self.last_shown_end,
        })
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
    pieces: Pieces<'a>,
    demux: IsoBmff,
    movie_timescale: u32,
    tracks: Vec<Track>,
    clock: Clock,
    /// The number of the file the samples come from at present.
    file: usize,
    /// How many files have been looked at for the times they start with.
    looked_at: usize,
    /// The sample read ahead, to tell whose turn it is.
    next: Option<Next>,
}

impl Reading<'_> {
    /// Reads ahead until the next sample to copy is there or the input has
    /// ended.
    fn advance(&mut self, control: &Control) -> Result<(), MediaError> {
        while self.next.is_none() {
            if control.stopped() {
                return Err(MediaError::Cancelled);
            }
            let packet = match self.demux.read_packet(&mut self.pieces) {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    // It may have stopped before the end.
                    self.look(self.pieces.files(), control)?;
                    break;
                }
                Err(error) => {
                    return Err(misread(&mut self.pieces, control, self.looked_at, &error));
                }
            };
            if let Some(file) = self.pieces.passed_fragment()
                && file != self.file
            {
                self.reach(file, control)?;
            }
            let track = self
                .tracks
                .iter()
                .position(|track| track.from == packet.track_id);
            let Some(track) = track else { continue };
            let correction = self
                .clock
                .sample(track, packet.dts, packet.duration)
                .map_err(|StartsAgain| {
                    MediaError::unfit(
                        self.pieces.path(self.file).unwrap_or(Path::new("")),
                        "the times inside it start again part-way, so its picture and sound can't be kept together",
                        Vec::new(),
                    )
                })?;
            self.next = Some(Next {
                track,
                packet,
                correction,
            });
        }
        Ok(())
    }

    /// Goes on to a later file of the input: reads when each track starts in
    /// it, and has the clock decide what happened between the two. The files
    /// in between hold no fragments, but have to end where they should.
    fn reach(&mut self, file: usize, control: &Control) -> Result<(), MediaError> {
        let heads = self.look(file + 1, control)?;
        self.clock.enter(&heads);
        self.file = file;
        Ok(())
    }

    /// Looks at the files before number `end` that have not been looked at.
    /// Returns when each track starts in the last of them.
    fn look(&mut self, end: usize, control: &Control) -> Result<Vec<Option<Head>>, MediaError> {
        let ids: Vec<u32> = self.tracks.iter().map(|track| track.from).collect();
        let mut heads = Vec::new();
        while self.looked_at < end {
            heads = heads::read(&mut self.pieces, control, self.looked_at, &ids)?;
            self.looked_at += 1;
        }
        Ok(heads)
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
    if control.stopped() {
        return Err(MediaError::Cancelled);
    }
    let watch = Watch::new(control);

    // Every input is opened and understood before anything is written, so
    // an input that is missing or is not what was promised leaves the
    // output's folder as it was.
    let mut readings = Vec::with_capacity(job.inputs.len());
    for input in &job.inputs {
        readings.push(open(input, &watch)?);
    }
    number(&mut readings);
    let total: u64 = readings.iter().map(|reading| reading.pieces.len()).sum();
    watch.expect(total);

    let scales: Vec<(u32, bool)> = tracks(&readings)
        .map(|track| (track.timescale, track.kind == StreamKind::Video))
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
            let params = reading
                .demux
                .streams()
                .iter()
                .find(|stream| stream.params.track_id == track.from)
                .map(|stream| outgoing(stream, track))
                .ok_or_else(|| MediaError::backend(NAME, "a track went missing"))?;
            let id = mux.add_stream(&params).map_err(|e| write_failed(&e))?;
            if id != track.to {
                return Err(MediaError::backend(NAME, "the tracks were numbered apart"));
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
        ));
    }

    let shapes: Vec<timing::Track> = readings
        .iter()
        .flat_map(|reading| {
            reading.tracks.iter().map(|track| timing::Track {
                timescale: track.timescale,
                movie_timescale: reading.movie_timescale,
                edits: track.edits.clone(),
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
    for (track, cuts) in tracks(&readings).zip(edits) {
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

    let sink = mux.finish_into().map_err(|e| write_failed(&e))?;
    let file = sink.into_file().map_err(|error| {
        if control.stopped() {
            MediaError::Cancelled
        } else {
            MediaError::io(&job.out.path, error)
        }
    })?;
    drop(file);
    let streams: Vec<StreamDesc> = tracks(&readings)
        .map(|track| track.wrote.clone().in_container(job.out.container))
        .collect();
    // The inputs are closed before the output takes its name: it may be
    // one of them.
    drop(readings);
    if control.stopped() {
        return Err(MediaError::Cancelled);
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

/// The error for a failure to read an input, naming the file that is at
/// fault. A file that does not end where its last box does fails only when
/// the demuxer is in a later one, so those from number `from` on are looked
/// at first.
fn misread(pieces: &mut Pieces<'_>, control: &Control, from: usize, error: &Error) -> MediaError {
    let reading = pieces.reading().unwrap_or(0);
    if !control.stopped() && !pieces.failed() {
        for file in from..reading {
            if let Err(error) = heads::read(pieces, control, file, &[]) {
                return error;
            }
        }
    }
    fault::read_failed(pieces, control, reading, error)
}

/// Opens one input and picks the tracks to copy from it.
fn open<'a>(input: &Input, watch: &'a Watch<'a>) -> Result<Reading<'a>, MediaError> {
    let mut pieces = Pieces::open(&input.paths, watch)?;
    let demux = match IsoBmff::open(&mut pieces) {
        Ok(demux) => demux,
        Err(error) => {
            let bare = input.bare_pieces
                && !watch.control.stopped()
                && matches!(
                    error,
                    Error::NotThisFamily
                        | Error::Missing {
                            what: "moov" | "ftyp"
                        }
                );
            if bare && let Some(path) = pieces.first_path() {
                return Err(MediaError::unfit(
                    path,
                    "it is a piece of a stream, and the piece that describes the stream is missing",
                    Vec::new(),
                ));
            }
            return Err(misread(&mut pieces, watch.control, 0, &error));
        }
    };
    let path = pieces
        .first_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let unfit = |reason: String| {
        let holds = demux.streams().iter().filter_map(described).collect();
        MediaError::unfit(&path, reason, holds)
    };

    if let Some(stream) = demux.streams().iter().find(|stream| protected(stream)) {
        return Err(MediaError::unreadable(
            &path,
            format!(
                "it is protected (DRM, \"{}\"), and protected media can't be copied",
                String::from_utf8_lossy(&stream.params.sample_entry)
            ),
        ));
    }

    let mut tracks = Vec::new();
    let mut seen = [0usize; 2];
    for stream in demux.streams() {
        let kind = match stream.params.kind {
            MediaKind::Video(_) => StreamKind::Video,
            MediaKind::Audio(_) => StreamKind::Audio,
            // Chapter, timecode and metadata tracks are left behind.
            MediaKind::Data => continue,
        };
        let nth = &mut seen[usize::from(kind == StreamKind::Audio)];
        let ordinal = *nth;
        *nth += 1;
        match input.take {
            Take::All => {}
            Take::FirstAudio if kind == StreamKind::Audio && ordinal == 0 => {}
            Take::FirstAudio => continue,
        }
        let codec = copyable(stream).map_err(&unfit)?;
        if stream.display != Default::default() {
            return Err(unfit(
                "its video is stored turned on its side, and the turn can't be carried over yet"
                    .into(),
            ));
        }
        // The operation's own word on the track's language comes first,
        // then the file's.
        let said = input
            .streams
            .iter()
            .filter(|desc| desc.kind() == kind)
            .nth(ordinal)
            .and_then(|desc| desc.language.clone());
        let language = said.or_else(|| language::tag(stream.params.language));
        let mut wrote = StreamDesc::new(codec);
        wrote.language = language;
        tracks.push(Track {
            from: stream.params.track_id,
            to: 0,
            timescale: stream.params.timescale.get(),
            kind,
            edits: stream
                .edits
                .iter()
                .map(|edit| Cut {
                    duration: edit.segment_duration,
                    media_time: edit.media_time,
                    rate: edit.media_rate,
                })
                .collect(),
            wrote,
            first_decode: None,
            clock: 0,
            held: None,
            first_shown: 0,
            last_shown_end: 0,
            samples: 0,
        });
    }

    // What the operation says the input holds has to be there.
    let wanted: &[StreamKind] = match input.take {
        Take::All => &[StreamKind::Video, StreamKind::Audio],
        Take::FirstAudio => &[StreamKind::Audio],
    };
    for kind in wanted {
        let promised =
            input.take == Take::FirstAudio || input.streams.iter().any(|desc| desc.kind() == *kind);
        if promised && !tracks.iter().any(|track| track.kind == *kind) {
            return Err(unfit(match kind {
                StreamKind::Video => "it has no video track".into(),
                _ => "it has no audio track".into(),
            }));
        }
    }
    if tracks.is_empty() {
        return Err(unfit("it has no video or audio track".into()));
    }

    let movie_timescale = demux.movie_timescale().get();
    // Opening the input went as far as its first fragment, and reading
    // samples starts there again.
    pieces.passed_fragment();
    let clock = Clock::new(tracks.iter().map(|track| track.timescale));
    Ok(Reading {
        pieces,
        demux,
        movie_timescale,
        tracks,
        clock,
        file: 0,
        looked_at: 0,
        next: None,
    })
}

/// Whether a track's samples are encrypted: its sample entry is one of the
/// `enc*` codes ISO/IEC 23001-7 wraps a protected track in.
fn protected(stream: &Stream) -> bool {
    matches!(
        &stream.params.sample_entry,
        b"encv" | b"enca" | b"encs" | b"enct" | b"encm" | b"encu"
    ) || matches!(stream.params.codec, CodecId::Unknown([b'e', b'n', b'c', _]))
}

/// The codec of a track that can be copied, or why it cannot.
fn copyable(stream: &Stream) -> Result<allmedia_media::Codec, String> {
    let entry = stream.params.sample_entry;
    let code = String::from_utf8_lossy(&entry).into_owned();
    let what = match stream.params.kind {
        MediaKind::Video(_) => "video",
        _ => "audio",
    };
    match (stream.params.codec, &entry) {
        // Without the decoder's settings the copy could not be played. A
        // sound track with none is also not known to be AAC at all: the
        // settings are where an "mp4a" track says what it is.
        (CodecId::H264 | CodecId::Hevc | CodecId::Av1 | CodecId::Aac, _)
            if stream.params.extradata.is_empty() =>
        {
            Err(format!(
                "its {what} (\"{code}\") comes without the settings a player needs to decode it"
            ))
        }
        (CodecId::H264, b"avc1" | b"avc3") => Ok(VideoCodec::H264.into()),
        (CodecId::Hevc, b"hvc1" | b"hev1") => Ok(VideoCodec::Hevc.into()),
        (CodecId::Hevc, b"dvh1" | b"dvhe") => Err(format!(
            "its video is Dolby Vision (\"{code}\"), which can't be copied yet"
        )),
        (CodecId::Av1, b"av01") => Ok(VideoCodec::Av1.into()),
        (CodecId::Aac, b"mp4a") => Ok(AudioCodec::Aac.into()),
        (codec, _) => {
            let name = match name(codec) {
                Some(name) => format!("{name} (\"{code}\")"),
                None => format!("\"{code}\""),
            };
            Err(format!("its {what} is {name}, which can't be copied yet"))
        }
    }
}

/// A track as the pipeline describes it, whether or not it can be copied.
/// `None` for one that is neither video nor audio.
fn described(stream: &Stream) -> Option<StreamDesc> {
    let codec = stream.params.codec;
    // Without its settings an "mp4a" track may be anything.
    let sure = codec != CodecId::Aac || !stream.params.extradata.is_empty();
    let desc = match stream.params.kind {
        MediaKind::Video(_) => StreamDesc::video(match codec {
            CodecId::H264 => Some(VideoCodec::H264),
            CodecId::Hevc => Some(VideoCodec::Hevc),
            CodecId::Av1 => Some(VideoCodec::Av1),
            CodecId::Vp9 => Some(VideoCodec::Vp9),
            _ => None,
        }),
        MediaKind::Audio(_) => StreamDesc::audio(match codec {
            CodecId::Aac if sure => Some(AudioCodec::Aac),
            CodecId::Mp3 => Some(AudioCodec::Mp3),
            CodecId::Opus => Some(AudioCodec::Opus),
            CodecId::Vorbis => Some(AudioCodec::Vorbis),
            CodecId::Flac => Some(AudioCodec::Flac),
            _ => None,
        }),
        MediaKind::Data => return None,
    };
    Some(desc.in_container(Container::Mp4))
}

/// A codec's name as people write it, for the ones a site may serve.
fn name(codec: CodecId) -> Option<&'static str> {
    Some(match codec {
        CodecId::H264 => "H.264",
        CodecId::Hevc => "HEVC",
        CodecId::Av1 => "AV1",
        CodecId::Vp8 => "VP8",
        CodecId::Vp9 => "VP9",
        CodecId::Mpeg4 => "MPEG-4 video",
        CodecId::Mpeg2 => "MPEG-2 video",
        CodecId::Aac => "AAC",
        CodecId::Opus => "Opus",
        CodecId::Mp3 => "MP3",
        CodecId::Flac => "FLAC",
        CodecId::Vorbis => "Vorbis",
        CodecId::Alac => "Apple Lossless",
        CodecId::Ac3 => "AC-3",
        CodecId::Eac3 => "E-AC-3",
        CodecId::Pcm => "uncompressed sound",
        _ => return None,
    })
}

/// A track as the output is told about it: everything the input said,
/// with a new number and, where the operation names one, a language.
fn outgoing(stream: &Stream, track: &Track) -> StreamParams {
    let mut params = stream.params.clone();
    params.track_id = track.to;
    if let Some(code) = track.wrote.language.as_deref().and_then(language::code) {
        params.language = code;
    }
    params
}

#[cfg(test)]
mod tests {
    use cutlass_isobmff::Timescale;

    use super::*;

    fn track() -> Track {
        Track {
            from: 7,
            to: 1,
            timescale: 1000,
            kind: StreamKind::Video,
            edits: vec![],
            wrote: StreamDesc::video(VideoCodec::H264),
            first_decode: None,
            clock: 0,
            held: None,
            first_shown: 0,
            last_shown_end: 0,
            samples: 0,
        }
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
                let correction = clock.sample(0, packet.dts, packet.duration);
                let correction = correction.expect("a file does not start again");
                track.take(packet, correction)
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

    #[test]
    fn codecs_are_named_as_people_write_them() {
        assert_eq!(name(CodecId::Mp3), Some("MP3"));
        assert_eq!(name(CodecId::Vp9), Some("VP9"));
        assert_eq!(name(CodecId::Unknown(*b"xxxx")), None);
    }
}
