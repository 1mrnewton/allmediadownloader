//! Reading MP4: a file, or the pieces of a fragmented one read as the one
//! file they were cut from.

use std::path::Path;

use allmedia_media::{AudioCodec, Container, MediaError, StreamDesc, StreamKind, VideoCodec};
use cutlass_isobmff::{CodecId, Demux as _, Error, IsoBmff, MediaKind, Packet, Stream};

use crate::{
    entry::Look,
    fault,
    files::Pieces,
    heads::{self, Head},
    hevc::{Changed, Settings},
    input::{self, Found, Input, Known, Opened, Samples, Step, Stop, Take},
    job::Control,
    language,
    tags::list,
    timing::Cut,
    ts::Codec,
};

/// An MP4 input while it is read.
struct Mp4<'a> {
    pieces: Pieces<'a>,
    demux: IsoBmff,
    /// The ids of the tracks that are copied, in the order they are named
    /// in the output.
    ids: Vec<u32>,
    /// The parameter sets of those that are HEVC.
    settings: Vec<Option<Settings>>,
    /// The number of the file the samples come from at present.
    file: usize,
    /// How many files have been looked at for the times they start with.
    looked_at: usize,
    /// The first sample of a file, while the file itself is announced.
    waiting: Option<(usize, Packet)>,
}

impl Samples for Mp4<'_> {
    fn next(&mut self, control: &Control) -> Result<Option<Step>, Stop> {
        if let Some((track, packet)) = self.waiting.take() {
            return Ok(Some(Step::Sample { track, packet }));
        }
        loop {
            if control.stopped() {
                return Err(MediaError::Cancelled.into());
            }
            let mut packet = match self.demux.read_packet(&mut self.pieces) {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    // It may have stopped before the end.
                    self.look(self.pieces.files(), control)?;
                    return Ok(None);
                }
                Err(error) => {
                    return Err(misread(&mut self.pieces, control, self.looked_at, &error).into());
                }
            };
            // The files in between hold no fragments, but have to end where
            // they should.
            let heads = match self.pieces.passed_fragment() {
                Some(file) if file != self.file => {
                    self.file = file;
                    Some(self.look(file + 1, control)?)
                }
                _ => None,
            };
            let track = self.ids.iter().position(|id| *id == packet.track_id);
            if let Some(settings) = track.and_then(|track| self.settings[track].as_mut()) {
                settings
                    .tidy(&mut packet.payload)
                    .map_err(|Changed| Stop::SetsChange)?;
            }
            match (heads, track) {
                (Some(heads), _) => {
                    self.waiting = track.map(|track| (track, packet));
                    return Ok(Some(Step::File(heads)));
                }
                (None, Some(track)) => return Ok(Some(Step::Sample { track, packet })),
                (None, None) => {}
            }
        }
    }

    fn len(&self) -> u64 {
        self.pieces.len()
    }

    fn path(&self) -> &Path {
        self.pieces.path(self.file).unwrap_or(Path::new(""))
    }

    fn settings(&self) -> Vec<Option<Vec<u8>>> {
        let settings = self.settings.iter();
        settings
            .map(|settings| Some(settings.as_ref().filter(|s| s.has_grown())?.record()))
            .collect()
    }
}

impl Mp4<'_> {
    /// Looks at the files before number `end` that have not been looked at.
    /// Returns when each track starts in the last of them.
    fn look(&mut self, end: usize, control: &Control) -> Result<Vec<Option<Head>>, MediaError> {
        let mut heads = Vec::new();
        while self.looked_at < end {
            heads = heads::read(&mut self.pieces, control, self.looked_at, &self.ids)?;
            self.looked_at += 1;
        }
        Ok(heads)
    }
}

/// Opens an input that is an MP4 file, or the pieces of one.
pub(crate) fn open<'a>(
    mut pieces: Pieces<'a>,
    input: &Input,
    known: Known,
    control: &Control,
) -> Result<Opened<'a>, MediaError> {
    heads::pass_over_scrap(&mut pieces);
    let demux = match IsoBmff::open(&mut pieces) {
        Ok(demux) => demux,
        Err(error) => {
            let bare = input.bare_pieces
                && !control.stopped()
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
            return Err(misread(&mut pieces, control, 0, &error));
        }
    };
    let path = pieces
        .first_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let holds: Vec<StreamDesc> = demux.streams().iter().filter_map(described).collect();
    let unfit = |reason: String| MediaError::unfit(&path, reason, holds.clone());

    if let Some(stream) = demux.streams().iter().find(|stream| protected(stream)) {
        let mark = String::from_utf8_lossy(&stream.params.sample_entry);
        return Err(MediaError::protected(&path, mark));
    }

    let movie = heads::movie(&mut pieces, control)?;
    let mut said = list::read(&movie);
    if input.take == Take::FirstAudio {
        // The picture is often that of the video.
        said.cover = None;
    }
    let mut ids = Vec::new();
    let mut tracks = Vec::new();
    let mut all_settings = Vec::new();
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
        let look = match stream.params.kind {
            MediaKind::Video(video) => {
                let stored = (video.width, video.height);
                Look::read(&movie, stream.params.track_id, stored)
                    .map_err(|reason| unfit(reason.into()))?
            }
            _ => None,
        };
        // The operation's own word on the track's language comes first,
        // then the file's.
        let language = input::said_language(input, kind, ordinal)
            .or_else(|| language::tag(stream.params.language));
        let mut wrote = StreamDesc::new(codec);
        wrote.language = language;
        let mut params = stream.params.clone();
        let settings = match params.codec {
            CodecId::Hevc => {
                let settings = Settings::read(&params.extradata, known.place).ok_or_else(|| {
                    unfit("the settings a player needs to decode its video are damaged".into())
                })?;
                params.sample_entry = Codec::Hevc.entry(known.place);
                params.extradata = settings.record();
                Some(settings)
            }
            _ => None,
        };
        ids.push(stream.params.track_id);
        all_settings.push(settings);
        tracks.push(Found {
            params,
            edits: stream
                .edits
                .iter()
                .map(|edit| Cut {
                    duration: edit.segment_duration,
                    media_time: edit.media_time,
                    rate: edit.media_rate,
                })
                .collect(),
            gapless: stream.gapless,
            look,
            wrote,
        });
    }

    let movie_timescale = demux.movie_timescale().get();
    // Opening the input went as far as its first fragment, and reading
    // samples starts there again.
    pieces.passed_fragment();
    Ok(Opened {
        samples: Box::new(Mp4 {
            pieces,
            demux,
            ids,
            settings: all_settings,
            file: 0,
            looked_at: 0,
            waiting: None,
        }),
        movie_timescale,
        tracks,
        holds,
        said,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_are_named_as_people_write_them() {
        assert_eq!(name(CodecId::Mp3), Some("MP3"));
        assert_eq!(name(CodecId::Vp9), Some("VP9"));
        assert_eq!(name(CodecId::Unknown(*b"xxxx")), None);
    }
}
