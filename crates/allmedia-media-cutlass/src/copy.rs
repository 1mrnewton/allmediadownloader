//! The copy itself: tracks out of one or more MP4 inputs into one plain MP4
//! or M4A file, sample for sample, with nothing decoded.
//!
//! Every operation this backend takes is this one job with different
//! inputs. A merge reads two files, a join reads the pieces of a stream as
//! one file, a remux reads one file, and taking the audio out reads one
//! file and keeps one track.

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
    NAME, fault,
    files::{Pieces, Scratch, Sink, Watch, WriteFault},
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

/// A jump forward in decode time up to this many seconds is taken as a hole
/// in the stream, a piece that is missing: the sample before it is held on
/// screen across the hole, so everything after it plays at its own time.
/// A longer jump, or one backwards, is a break in the stream's clock, and
/// the samples after it follow on directly.
const LONGEST_HOLE_SECONDS: i64 = 10;

/// Inputs are read in turns of this many seconds of media, so that the
/// sound for a stretch of picture lies next to it in the file.
const TURN_SECONDS: f64 = 0.5;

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
    /// The decode time the input gave the first sample.
    first_decode: Option<i64>,
    /// The input decode time the next sample has when nothing is missing.
    expected: i64,
    /// The output decode time of the next sample written.
    clock: i64,
    /// The last sample read, kept back until the next one says whether a
    /// hole follows it.
    held: Option<Packet>,
    first_shown: i64,
    last_shown_end: i64,
    samples: u64,
}

impl Track {
    /// Takes the next sample of the track and returns the one before it,
    /// ready to write.
    fn take(&mut self, packet: Packet) -> Option<Packet> {
        if self.first_decode.is_none() {
            self.first_decode = Some(packet.dts);
            self.expected = packet.dts;
        }
        let jump = packet.dts.saturating_sub(self.expected);
        let longest = LONGEST_HOLE_SECONDS.saturating_mul(i64::from(self.timescale));
        if jump > 0
            && jump <= longest
            && let Some(held) = self.held.as_mut()
            && let Some(longer) = u32::try_from(jump)
                .ok()
                .and_then(|jump| held.duration.checked_add(jump))
        {
            held.duration = longer;
        }
        self.expected = packet.dts.saturating_add(i64::from(packet.duration));
        let ready = self.held.replace(packet);
        ready.map(|packet| self.stamp(packet))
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

/// One input while it is read.
struct Reading<'a> {
    pieces: Pieces<'a>,
    demux: IsoBmff,
    movie_timescale: u32,
    tracks: Vec<Track>,
    /// The next sample of a track that is copied, read ahead to tell whose
    /// turn it is.
    next: Option<Packet>,
    done: bool,
}

impl Reading<'_> {
    /// Reads ahead to the next sample of a track that is copied.
    fn advance(&mut self, control: &Control) -> Result<(), MediaError> {
        while self.next.is_none() && !self.done {
            if control.stopped() {
                return Err(MediaError::Cancelled);
            }
            match self.demux.read_packet(&mut self.pieces) {
                Ok(Some(packet)) => {
                    if self
                        .tracks
                        .iter()
                        .any(|track| track.from == packet.track_id)
                    {
                        self.next = Some(packet);
                    }
                }
                Ok(None) => self.done = true,
                Err(error) => return Err(fault::read_failed(&mut self.pieces, control, &error)),
            }
        }
        Ok(())
    }

    /// The turn the next sample belongs to: how far into its track it is,
    /// in steps of [`TURN_SECONDS`].
    fn turn(&self) -> Option<u64> {
        let packet = self.next.as_ref()?;
        let track = self.tracks.iter().find(|t| t.from == packet.track_id)?;
        let since = packet
            .dts
            .saturating_sub(track.first_decode.unwrap_or(packet.dts));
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
        let Some(packet) = reading.next.take() else {
            break;
        };
        if let Some(track) = reading
            .tracks
            .iter_mut()
            .find(|track| track.from == packet.track_id)
            && let Some(ready) = track.take(packet)
        {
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
        return Err(MediaError::unreadable(
            path.cloned().unwrap_or_default(),
            "it holds no media",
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
        MediaError::unreadable(
            path.cloned().unwrap_or_default(),
            "it plays its media in several cuts or at a changed speed, which can't be carried over yet",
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
                return Err(MediaError::unreadable(
                    path,
                    "it is a piece of a stream, and the piece that describes the stream is missing",
                ));
            }
            return Err(fault::read_failed(&mut pieces, watch.control, &error));
        }
    };
    let path = pieces
        .first_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let unreadable = |reason: String| MediaError::unreadable(&path, reason);

    if let Some(stream) = demux.streams().iter().find(|stream| protected(stream)) {
        return Err(unreadable(format!(
            "it is protected (DRM, \"{}\"), and protected media can't be copied",
            String::from_utf8_lossy(&stream.params.sample_entry)
        )));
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
        let codec = copyable(stream).map_err(&unreadable)?;
        if stream.display != Default::default() {
            return Err(MediaError::backend(
                NAME,
                format!(
                    "the video in {} is stored turned on its side, and the turn can't be carried over yet",
                    path.display()
                ),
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
            expected: 0,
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
            return Err(unreadable(match kind {
                StreamKind::Video => "it has no video track".into(),
                _ => "it has no audio track".into(),
            }));
        }
    }
    if tracks.is_empty() {
        return Err(unreadable("it has no video or audio track".into()));
    }

    let movie_timescale = demux.movie_timescale().get();
    Ok(Reading {
        pieces,
        demux,
        movie_timescale,
        tracks,
        next: None,
        done: false,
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
            expected: 0,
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
        let mut out: Vec<Packet> = packets
            .into_iter()
            .filter_map(|packet| track.take(packet))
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
