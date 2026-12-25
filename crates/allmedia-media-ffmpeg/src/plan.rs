//! From an operation to ffmpeg's arguments.
//!
//! Two runs come out of here: a look at the inputs with no output, and,
//! from what that found, the work itself. Both are plain functions of their
//! input, so the argument lists are tested without ffmpeg.
//!
//! No text of the caller's ever becomes an option. Paths go behind `file:`,
//! which makes ffmpeg take the rest as a name whatever is in it. Tags go in
//! through standard input. What is left of an operation (codecs,
//! containers, numbers) is turned into words written here.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use allmedia_media::{
    AudioCodec, AudioTarget, Codec, Container, MediaError, OpKind, StreamDesc, StreamKind,
    SubtitleFormat, Tags, VideoCodec,
};

use crate::{
    check::Picture,
    comment,
    encoders::{Encoders, encoder},
    kind::{Kind, OTHERS, muxer},
    language,
    look::{Seen, SeenKind, SeenStream},
    support::{holds, is_audio_only},
};

/// Starts further apart than this are not one recording's: the clocks have
/// nothing to do with each other, and each file starts at zero.
const FURTHEST_START: f64 = 10.0;

/// An input as ffmpeg gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Source {
    /// The file an error names. For the pieces of a stream, the first.
    pub(crate) path: PathBuf,
    pub(crate) kind: Reader,
    /// Whether it comes through standard input, not from `path`.
    pub(crate) piped: bool,
    /// The streams the operation says are in it.
    pub(crate) said: Vec<StreamDesc>,
    /// Whether ffmpeg has to read further than it does by itself to know
    /// what is in it.
    pub(crate) hidden: bool,
}

/// What reads an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reader {
    Media(Kind),
    /// A subtitle file, with ffmpeg's name for its demuxer.
    Subtitles(&'static str),
}

/// What a run is asked to say.
#[derive(Debug, Clone, Copy)]
enum Say {
    /// What is in the inputs, and with that whatever their tags say.
    Everything,
    /// Only what went wrong, in ffmpeg's own words.
    Trouble,
}

/// The switches of every run: no banner, no keyboard, no status line, and
/// messages that say how bad they are.
fn common(say: Say) -> Vec<OsString> {
    let level = match say {
        Say::Everything => "level+info",
        Say::Trouble => "level+warning",
    };
    ["-hide_banner", "-nostdin", "-nostats", "-loglevel", level]
        .map(OsString::from)
        .into()
}

/// `file:` and the path. Without it ffmpeg would take `-i` for an option
/// and `evil:name.mp4` for a protocol.
fn local(path: &Path) -> OsString {
    let mut url = OsString::from("file:");
    url.push(path);
    url
}

fn push<T: AsRef<OsStr>>(args: &mut Vec<OsString>, more: impl IntoIterator<Item = T>) {
    args.extend(more.into_iter().map(|arg| arg.as_ref().to_owned()));
}

/// An input that may come from this place only. The whitelist holds for
/// whatever the input itself names, too.
fn input(args: &mut Vec<OsString>, source: &Source, offset: Option<f64>) {
    let protocol = if source.piped { "pipe" } else { "file" };
    push(args, ["-protocol_whitelist", protocol]);
    let demuxer = match source.kind {
        Reader::Media(kind) => kind.demuxer(),
        Reader::Subtitles(demuxer) => Some(demuxer),
    };
    match demuxer {
        Some(demuxer) => push(args, ["-f", demuxer]),
        None => push(args, ["-format_whitelist", OTHERS]),
    }
    if source.hidden {
        // A minute, or 200 MB. ffmpeg keeps what it reads for this, so it is
        // not for every file.
        push(args, ["-analyzeduration", "60M", "-probesize", "200M"]);
    }
    if let Some(offset) = offset {
        push(args, ["-itsoffset", &format!("{offset:.6}")]);
    }
    push(args, ["-i"]);
    args.push(if source.piped {
        "pipe:0".into()
    } else {
        local(&source.path)
    });
}

/// The arguments for a look at the inputs. ffmpeg opens them, describes
/// them and stops for want of an output.
pub(crate) fn look(sources: &[Source]) -> Vec<OsString> {
    let mut args = common(Say::Everything);
    for source in sources {
        input(&mut args, source, None);
    }
    args
}

/// Marks the inputs that are worth another look, and says whether there are
/// any.
///
/// MPEG-TS announces its tracks and has no description of them: that comes
/// with the first of their packets. ffmpeg waits a few seconds of media for
/// it, and in a stream whose sound starts later it finds a track with
/// nothing in it. A stream can also announce its sound only when that
/// starts, behind an opening that has none. So nothing is said to be missing
/// from MPEG-TS before ffmpeg has looked further.
pub(crate) fn look_further(wish: &Wish<'_>, sources: &mut [Source], seen: &[Seen]) -> bool {
    let mut any = false;
    for (source, seen) in sources.iter_mut().zip(seen) {
        source.hidden = source.kind == Reader::Media(Kind::Ts)
            && (seen.streams.iter().any(|stream| stream.empty)
                || named_are_there(wish, source, seen).is_err());
        any |= source.hidden;
    }
    any
}

/// What is asked of the streams, beside which files they come from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Wish<'a> {
    pub(crate) kind: OpKind,
    pub(crate) out: Container,
    pub(crate) convert: Option<AudioTarget>,
    pub(crate) tags: Option<&'a Tags>,
    pub(crate) cover: Option<Cover<'a>>,
}

/// A picture to put into the file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cover<'a> {
    pub(crate) path: &'a Path,
    pub(crate) picture: Picture,
    /// What is in the file, for Ogg, which takes a cover as text. Empty for
    /// the others.
    pub(crate) bytes: &'a [u8],
}

/// One stream of the output: where it comes from and what is done to it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Track {
    input: usize,
    index: usize,
    /// ffmpeg's name for the codec it has in the input.
    codec: String,
    /// What it is in the output, for whoever asked. `None` for a cover or a
    /// font, which are not streams to the pipeline.
    desc: Option<StreamDesc>,
    /// The language the operation gave it, which wins over the file's.
    said_language: Option<String>,
    work: Work,
}

impl Track {
    /// The number of the input it comes from.
    pub(crate) fn input(&self) -> usize {
        self.input
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Work {
    Copy,
    /// Subtitles rewritten in the output's own form.
    Subtitles(&'static str),
    Convert(AudioTarget),
}

/// Picks the streams of the output.
///
/// What the operation names has to be there and be what it says; the error
/// names the file that is not. Whatever else a file holds comes along when
/// the output can hold it, since nobody asked to lose it.
pub(crate) fn tracks(
    wish: &Wish<'_>,
    sources: &[Source],
    seen: &[Seen],
) -> Result<Vec<Track>, MediaError> {
    let one_audio =
        wish.kind == OpKind::ExtractAudio || (wish.kind != OpKind::Tag && is_audio_only(wish.out));
    let mut tracks: Vec<Track> = Vec::new();
    for (input, (source, seen)) in sources.iter().zip(seen).enumerate() {
        named_are_there(wish, source, seen)?;
        let mut ordinals = [0; 3];
        for stream in &seen.streams {
            let Some((kind, codec)) = stream.codec().map(|codec| (codec.kind(), codec)) else {
                if comes_along(wish, input, stream, source) {
                    tracks.push(Track {
                        input,
                        index: stream.index,
                        codec: stream.codec.clone(),
                        desc: None,
                        said_language: None,
                        work: Work::Copy,
                    });
                }
                continue;
            };
            let ordinal = &mut ordinals[match kind {
                StreamKind::Video => 0,
                StreamKind::Audio => 1,
                StreamKind::Subtitle => 2,
            }];
            let said = source
                .said
                .iter()
                .filter(|said| said.kind() == kind)
                .nth(*ordinal);
            *ordinal += 1;
            let has = |kind: StreamKind| {
                tracks
                    .iter()
                    .any(|track| track.desc.as_ref().is_some_and(|d| d.kind() == kind))
            };
            let wanted = match kind {
                _ if stream.empty => false,
                StreamKind::Audio if one_audio => !has(StreamKind::Audio),
                _ if one_audio => false,
                _ if wish.kind == OpKind::Tag || said.is_some() => true,
                // A second picture is never what was meant.
                StreamKind::Video => !has(StreamKind::Video) && can_hold(wish.out, stream),
                StreamKind::Audio => can_hold(wish.out, stream),
                StreamKind::Subtitle => rewritten(wish.out, stream).is_some(),
            };
            if !wanted {
                continue;
            }
            let (work, codec) = match (kind, wish.convert) {
                (StreamKind::Audio, Some(target)) => (Work::Convert(target), target.codec.into()),
                (StreamKind::Subtitle, _) if wish.kind != OpKind::Tag => {
                    let work = rewritten(wish.out, stream).unwrap_or(Work::Copy);
                    let format = match work {
                        Work::Subtitles("webvtt") => Some(SubtitleFormat::WebVtt),
                        Work::Subtitles("srt") => Some(SubtitleFormat::Srt),
                        // MP4's own form, which the pipeline has no name for.
                        Work::Subtitles(_) => None,
                        _ => match codec {
                            Codec::Subtitle(format) => format,
                            _ => None,
                        },
                    };
                    (work, Codec::Subtitle(format))
                }
                _ => (Work::Copy, codec),
            };
            let said_language = said.and_then(|said| said.language.clone());
            let mut desc = match codec {
                Codec::Video(codec) => StreamDesc::video(codec),
                Codec::Audio(codec) => StreamDesc::audio(codec),
                Codec::Subtitle(format) => StreamDesc::subtitle(format),
            }
            .in_container(wish.out);
            desc.language = said_language.clone().or_else(|| stream.language.clone());
            tracks.push(Track {
                input,
                index: stream.index,
                codec: stream.codec.clone(),
                desc: Some(desc),
                said_language,
                work,
            });
        }
    }
    Ok(tracks)
}

/// Whether the streams the operation says a file holds are in it.
fn named_are_there(wish: &Wish<'_>, source: &Source, seen: &Seen) -> Result<(), MediaError> {
    let unfit = |reason: String| {
        let there = seen.streams.iter().filter(|stream| !stream.empty);
        let holds = there
            .filter_map(SeenStream::codec)
            .filter(|codec| codec.kind() != StreamKind::Subtitle)
            .map(StreamDesc::new)
            .collect();
        Err(MediaError::unfit(&source.path, reason, holds))
    };
    let mut ordinals = [0; 3];
    for said in &source.said {
        let kind = said.kind();
        let (slot, word) = match kind {
            StreamKind::Video => (0, "video"),
            StreamKind::Audio => (1, "audio"),
            StreamKind::Subtitle => (2, "subtitle"),
        };
        let ordinal = ordinals[slot];
        ordinals[slot] += 1;
        // Only the first audio track is taken, so nothing else matters.
        if wish.kind == OpKind::ExtractAudio && (slot != 1 || ordinal > 0) {
            continue;
        }
        let mut there = seen.streams.iter().filter(|stream| stream.kind.is(kind));
        let Some(stream) = there.nth(ordinal) else {
            return unfit(match ordinal {
                0 => format!("it has no {word} track"),
                n => format!("it has {n} {word} track{}, not more", plural(n)),
            });
        };
        if stream.empty {
            return unfit(format!("its {word} track is empty"));
        }
        if kind == StreamKind::Subtitle {
            if wish.kind != OpKind::Tag && rewritten(wish.out, stream).is_none() {
                return unfit(format!("its subtitles are {}, not text", stream.codec));
            }
            continue;
        }
        if wish.convert.is_some() || !said.codec.is_known() {
            continue;
        }
        if stream.codec() != Some(said.codec) {
            let is = match stream.codec() {
                Some(codec) if codec.is_known() => codec.to_string(),
                _ => stream.codec.clone(),
            };
            return unfit(format!("its {word} is {is}, not {}", said.codec));
        }
    }
    Ok(())
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Whether a stream the operation did not name can be copied into the
/// output.
fn can_hold(out: Container, stream: &SeenStream) -> bool {
    match stream.codec() {
        Some(codec) if codec.is_known() => holds(out, codec),
        // Codecs the pipeline has no name for, in the containers known to
        // take them.
        _ => match out {
            Container::Mp4 => ["ac3", "eac3", "alac", "mpeg4"].contains(&stream.codec.as_str()),
            Container::Mkv => ["ac3", "eac3", "alac", "mpeg4", "vp8", "dts", "mp2"]
                .contains(&stream.codec.as_str()),
            Container::WebM => stream.codec == "vp8",
            Container::Ts => ["ac3", "eac3", "mp2"].contains(&stream.codec.as_str()),
            _ => false,
        },
    }
}

/// How subtitles get into the output: each container has its own form.
/// `None` when they cannot, as pictures of words cannot become text.
fn rewritten(out: Container, stream: &SeenStream) -> Option<Work> {
    let text = ["webvtt", "subrip", "srt", "ass", "ssa", "mov_text"];
    let pictures = ["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle"];
    let codec = stream.codec.as_str();
    match out {
        Container::Mkv if codec == "mov_text" => Some(Work::Subtitles("srt")),
        Container::Mkv if pictures.contains(&codec) => Some(Work::Copy),
        _ if !text.contains(&codec) => None,
        Container::Mkv => Some(Work::Copy),
        Container::Mp4 if codec == "mov_text" => Some(Work::Copy),
        Container::Mp4 => Some(Work::Subtitles("mov_text")),
        Container::WebM if codec == "webvtt" => Some(Work::Copy),
        Container::WebM => Some(Work::Subtitles("webvtt")),
        _ => None,
    }
}

/// Whether a cover or a font that is in a file already stays.
fn comes_along(wish: &Wish<'_>, input: usize, stream: &SeenStream, source: &Source) -> bool {
    if input > 0 || !matches!(wish.kind, OpKind::Remux | OpKind::Tag | OpKind::Merge) {
        return false;
    }
    match stream.kind {
        // A new cover takes the old one's place.
        SeenKind::Picture => {
            wish.cover.is_none()
                && !source.piped
                && matches!(wish.out, Container::Mp4 | Container::M4a | Container::Mp3)
        }
        SeenKind::Attachment => {
            wish.out == Container::Mkv && source.kind == Reader::Media(Kind::Matroska)
        }
        _ => false,
    }
}

/// Whose clock an input's times are read from. Files that count from the
/// beginning of the recording can be compared with each other, and so can
/// pieces of one broadcast, whose clock starts anywhere. Raw audio has no
/// clock.
fn clock(source: &Source) -> Option<bool> {
    match source.kind {
        Reader::Media(Kind::Mp4 | Kind::Matroska) => Some(false),
        Reader::Media(Kind::Ts) => Some(true),
        _ => None,
    }
}

/// How much each input is moved so that all of them stay in step.
///
/// ffmpeg starts every input at zero. Files that were cut from one
/// recording may start apart, and the picture and the sound would drift by
/// that much; giving each its own start back keeps the distance.
fn offsets(sources: &[Source], seen: &[Seen]) -> Vec<Option<f64>> {
    let starts: Vec<Option<(bool, f64)>> = sources
        .iter()
        .zip(seen)
        .map(|(source, seen)| Some((clock(source)?, seen.start?)))
        .collect();
    let mut known = starts.iter().flatten();
    let none = vec![None; sources.len()];
    let Some(&(clock, mut first)) = known.next() else {
        return none;
    };
    let mut last = first;
    for (other, start) in known {
        if *other != clock {
            return none;
        }
        first = first.min(*start);
        last = last.max(*start);
    }
    if last - first > FURTHEST_START {
        return none;
    }
    let zero = first.max(0.0);
    starts
        .into_iter()
        .map(|start| Some(start?.1 - zero).filter(|offset| offset.abs() > 0.000_5))
        .collect()
}

/// The arguments for the work, and the text for ffmpeg's standard input
/// when there is any.
pub(crate) fn work(
    wish: &Wish<'_>,
    sources: &[Source],
    seen: &[Seen],
    tracks: &[Track],
    to: &Path,
) -> (Vec<OsString>, Option<Vec<u8>>) {
    let mut args = common(Say::Trouble);
    push(
        &mut args,
        ["-progress", "pipe:1", "-stats_period", "0.25", "-y"],
    );
    for (source, offset) in sources.iter().zip(offsets(sources, seen)) {
        input(&mut args, source, offset);
    }

    let mut inputs = sources.len();
    let text = metadata(wish).map(|text| (inputs, text));
    if text.is_some() {
        inputs += 1;
        push(
            &mut args,
            [
                "-protocol_whitelist",
                "pipe",
                "-f",
                "ffmetadata",
                "-i",
                "pipe:0",
            ],
        );
    }
    // Most containers hold a cover as a stream of one picture.
    let cover = wish
        .cover
        .filter(|_| !matches!(wish.out, Container::Mkv | Container::Ogg));
    if let Some(cover) = cover {
        let demuxer = match cover.picture {
            Picture::Jpeg => "jpeg_pipe",
            Picture::Png => "png_pipe",
        };
        push(&mut args, ["-protocol_whitelist", "file", "-f", demuxer]);
        push(&mut args, ["-i"]);
        args.push(local(cover.path));
    }

    for track in tracks {
        push(
            &mut args,
            ["-map", &format!("{}:{}", track.input, track.index)],
        );
    }
    let mut audios = 0;
    for (n, track) in tracks.iter().enumerate() {
        track_args(&mut args, wish, n, track, &mut audios);
    }
    if cover.is_some() {
        let n = tracks.len();
        push(&mut args, ["-map", &format!("{inputs}:0")]);
        push(&mut args, [&format!("-c:{n}"), "copy"]);
        push(&mut args, [&format!("-disposition:{n}"), "attached_pic"]);
        if wish.out == Container::Mp3 {
            // The words ID3 players look for to know the front cover.
            let key = format!("-metadata:s:{n}");
            push(&mut args, [&key, "title=Album cover"]);
            push(&mut args, [&key, "comment=Cover (front)"]);
        }
    }
    if let Some((input, _)) = text {
        let first = tracks.first().map_or(0, |track| track.index);
        tags_from(&mut args, wish.out, input, first);
    } else if let ([source], [track, ..]) = (sources, tracks)
        && source.kind == Reader::Media(Kind::Ogg)
        && wish.out != Container::Ogg
    {
        // What Ogg says of the stream, others say of the file.
        push(
            &mut args,
            ["-map_metadata", &format!("0:s:{}", track.index)],
        );
    }
    if !matches!(wish.out, Container::Mp4 | Container::M4a) {
        // What an MP4 file says about its own format means nothing in
        // another.
        for key in ["major_brand=", "minor_version=", "compatible_brands="] {
            push(&mut args, ["-metadata", key]);
        }
    }
    if let (Some(cover), Container::Mkv) = (wish.cover, wish.out) {
        // Matroska keeps a cover as an attached file.
        let n = tracks.len();
        let (mime, name) = match cover.picture {
            Picture::Jpeg => ("mimetype=image/jpeg", "filename=cover.jpg"),
            Picture::Png => ("mimetype=image/png", "filename=cover.png"),
        };
        push(&mut args, ["-attach"]);
        args.push(local(cover.path));
        let key = format!("-metadata:s:{n}");
        push(&mut args, [&key, mime]);
        push(&mut args, [&key, name]);
    }
    match wish.out {
        // The form of the tag that every player reads.
        Container::Mp3 => push(&mut args, ["-id3v2_version", "3"]),
        // Versions before 5 would show subtitles nobody turned on.
        Container::Mkv | Container::WebM => push(&mut args, ["-default_mode", "infer_no_subs"]),
        _ => {}
    }
    output_format(&mut args, wish.out, tracks);
    args.push(local(to));
    (args, text.map(|(_, text)| text))
}

/// The muxer, and what it has to be told.
fn output_format(args: &mut Vec<OsString>, out: Container, tracks: &[Track]) {
    let is_mp4 = matches!(out, Container::Mp4 | Container::M4a);
    let has = |codec: &str| {
        let mut copied = tracks.iter().filter(|track| track.work == Work::Copy);
        copied.any(|track| track.codec == codec)
    };
    let to_mp3 =
        |track: &Track| matches!(track.work, Work::Convert(to) if to.codec == AudioCodec::Mp3);
    if is_mp4 && has("flac") {
        // Versions before 5 want to hear that this is meant.
        push(args, ["-strict", "experimental"]);
    } else if is_mp4 && (has("mp3") || tracks.iter().any(to_mp3)) {
        // Below 16 kHz the standard has no MP3 in MP4. Players play it, and
        // ffmpeg writes it when it is told to.
        push(args, ["-strict", "unofficial"]);
    }
    if out == Container::M4a && ["opus", "flac", "mp3"].iter().any(|codec| has(codec)) {
        // The muxer for M4A turns these away, though there are such files,
        // and tagging one has to work. The one for MP4 writes the same.
        push(args, ["-f", "mp4", "-brand", "M4A "]);
    } else if let Some(muxer) = muxer(out) {
        push(args, ["-f", muxer]);
    }
}

/// What is said about one stream of the output.
fn track_args(
    args: &mut Vec<OsString>,
    wish: &Wish<'_>,
    n: usize,
    track: &Track,
    audios: &mut usize,
) {
    let codec = format!("-c:{n}");
    match track.work {
        Work::Copy => push(args, [&codec, "copy"]),
        Work::Subtitles(encoder) => push(args, [&codec, encoder]),
        Work::Convert(target) => {
            push(args, [&codec, encoder(target.codec).unwrap_or("copy")]);
            convert_args(args, n, target);
        }
    }
    let Some(desc) = &track.desc else { return };
    if desc.codec == Codec::from(VideoCodec::Hevc) && wish.out == Container::Mp4 {
        // ffmpeg's own choice, hev1, does not play on Apple's systems.
        push(args, [&format!("-tag:{n}"), "hvc1"]);
    }
    if wish.kind == OpKind::Merge {
        // Each file's own track was its default one. Now there is one file,
        // and the first audio track is where it starts.
        let disposition = match desc.kind() {
            StreamKind::Video => None,
            StreamKind::Audio => {
                *audios += 1;
                Some(if *audios == 1 { "default" } else { "0" })
            }
            StreamKind::Subtitle => Some("0"),
        };
        if let Some(disposition) = disposition {
            push(args, [&format!("-disposition:{n}"), disposition]);
        }
    }
    let named = matches!(
        wish.out,
        Container::Mp4 | Container::M4a | Container::Mkv | Container::WebM | Container::Ts
    );
    if let Some(code) = track.said_language.as_deref().and_then(language::code)
        && named
    {
        push(
            args,
            [&format!("-metadata:s:{n}"), &format!("language={code}")],
        );
    }
}

fn convert_args(args: &mut Vec<OsString>, n: usize, target: AudioTarget) {
    if let Some(kbps) = target.bitrate_kbps {
        push(args, [&format!("-b:{n}"), &format!("{kbps}k")]);
    } else {
        match target.codec {
            // Variable, around 190 kbit/s for stereo.
            AudioCodec::Mp3 => push(args, [&format!("-q:{n}"), "2"]),
            AudioCodec::Opus => push(args, [&format!("-b:{n}"), "128k"]),
            _ => push(args, [&format!("-b:{n}"), "192k"]),
        }
    }
    if target.codec == AudioCodec::Opus {
        // The encoder knows these speaker layouts and refuses others, the
        // usual one of a film's sound among them. The nearest is taken.
        push(
            args,
            [
                &format!("-filter:{n}"),
                "aformat=channel_layouts=mono|stereo|3.0|quad|5.0|5.1|7.1",
            ],
        );
    }
}

/// New tags first, and the file's own for whatever they leave out: ffmpeg
/// keeps the first value it gets.
fn tags_from(args: &mut Vec<OsString>, out: Container, input: usize, stream: usize) {
    if out == Container::Ogg {
        // Ogg has no tags of its own: they belong to the stream. A file of
        // another kind has some, and they come last.
        push(args, ["-map_metadata:s:0", &format!("{input}:g")]);
        push(args, ["-map_metadata:s:0", &format!("0:s:{stream}")]);
        push(args, ["-map_metadata", "0"]);
    } else {
        push(args, ["-map_metadata", &input.to_string()]);
        push(args, ["-map_metadata", "0"]);
    }
}

/// Tags as ffmpeg's own metadata file. Through standard input they can be
/// as long as they like, and other users of the machine do not see them in
/// the list of processes. `None` when there is nothing to say.
fn metadata(wish: &Wish<'_>) -> Option<Vec<u8>> {
    const HEAD: &str = ";FFMETADATA1\n";
    let mut out = String::from(HEAD);
    if let Some(tags) = wish.tags {
        for (key, value) in [
            ("title", &tags.title),
            ("artist", &tags.artist),
            ("album", &tags.album),
            ("date", &tags.date),
            ("comment", &tags.comment),
        ] {
            if let Some(value) = value {
                let value = value.replace("\r\n", "\n").replace('\r', "\n");
                entry(&mut out, key, &value);
            }
        }
    }
    if let (Some(cover), Container::Ogg) = (wish.cover, wish.out) {
        let picture = comment::picture(cover.bytes, cover.picture);
        entry(&mut out, comment::PICTURE, &picture);
    }
    (out.len() > HEAD.len()).then(|| out.into_bytes())
}

/// One tag, with a backslash before whatever means something in the file.
fn entry(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push('=');
    for c in value.chars() {
        match c {
            '\0' => continue,
            '\\' | '=' | ';' | '#' | '\n' => out.push('\\'),
            _ => {}
        }
        out.push(c);
    }
    out.push('\n');
}

/// The cover in a file, with its number, when it is a picture that can be
/// put back.
pub(crate) fn picture(seen: &Seen) -> Option<(usize, Picture)> {
    seen.streams
        .iter()
        .filter(|stream| stream.kind == SeenKind::Picture)
        .find_map(|stream| {
            let picture = match stream.codec.as_str() {
                "mjpeg" => Picture::Jpeg,
                "png" => Picture::Png,
                _ => return None,
            };
            Some((stream.index, picture))
        })
}

/// The arguments that take a cover out of a file, as the picture file it
/// was.
pub(crate) fn picture_out(source: &Source, stream: usize, to: &Path) -> Vec<OsString> {
    let mut args = common(Say::Trouble);
    push(&mut args, ["-y"]);
    input(&mut args, source, None);
    push(&mut args, ["-map", &format!("0:{stream}")]);
    push(&mut args, ["-c", "copy", "-f", "image2pipe"]);
    args.push(local(to));
    args
}

/// The streams of the output, for whoever asked for it.
pub(crate) fn described(tracks: &[Track]) -> Vec<StreamDesc> {
    tracks
        .iter()
        .filter_map(|track| track.desc.clone())
        .collect()
}

/// How long the output will be, in seconds, when every input says.
pub(crate) fn duration(sources: &[Source], seen: &[Seen]) -> Option<f64> {
    sources
        .iter()
        .zip(seen)
        .filter(|(source, _)| matches!(source.kind, Reader::Media(_)))
        .map(|(_, seen)| seen.duration.filter(|duration| *duration > 0.0))
        .collect::<Option<Vec<f64>>>()?
        .into_iter()
        .reduce(f64::max)
}

/// Whether the encoders this plan needs are there. `supports` has asked
/// already; this is for what the files hold beyond what was said.
pub(crate) fn drop_unwritable(tracks: &mut Vec<Track>, encoders: &Encoders) {
    tracks.retain(|track| match track.work {
        Work::Subtitles("mov_text") => encoders.mov_text,
        Work::Subtitles("webvtt") => encoders.webvtt,
        _ => true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: usize, kind: SeenKind, codec: &str) -> SeenStream {
        SeenStream {
            index,
            kind,
            codec: codec.into(),
            language: None,
            empty: false,
        }
    }

    fn seen(streams: &[(SeenKind, &str)]) -> Seen {
        Seen {
            start: Some(0.0),
            duration: Some(3.0),
            streams: streams
                .iter()
                .enumerate()
                .map(|(index, (kind, codec))| stream(index, *kind, codec))
                .collect(),
        }
    }

    fn source(path: &str, kind: Kind, said: Vec<StreamDesc>) -> Source {
        Source {
            path: path.into(),
            kind: Reader::Media(kind),
            piped: false,
            said,
            hidden: false,
        }
    }

    fn wish(kind: OpKind, out: Container) -> Wish<'static> {
        Wish {
            kind,
            out,
            convert: None,
            tags: None,
            cover: None,
        }
    }

    fn h264() -> StreamDesc {
        StreamDesc::video(VideoCodec::H264)
    }

    fn aac() -> StreamDesc {
        StreamDesc::audio(AudioCodec::Aac)
    }

    const VIDEO: (SeenKind, &str) = (SeenKind::Video, "h264");
    const AUDIO: (SeenKind, &str) = (SeenKind::Audio, "aac");

    /// The arguments after the ones every run has, as one line.
    fn line(args: &[OsString], skip: usize) -> String {
        args[skip..]
            .iter()
            .map(|arg| arg.to_str().expect("text"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[track_caller]
    fn planned(wish: &Wish<'_>, sources: &[Source], seen: &[Seen]) -> String {
        let tracks = tracks(wish, sources, seen).expect("the files are what was said");
        let (args, _) = work(wish, sources, seen, &tracks, Path::new("/dl/out"));
        line(&args, 10)
    }

    #[track_caller]
    fn refused(wish: &Wish<'_>, sources: &[Source], seen: &[Seen]) -> (PathBuf, String) {
        match tracks(wish, sources, seen) {
            Err(MediaError::InputUnfit { path, reason, .. }) => (path, reason),
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn what_every_run_is_told() {
        let sources = [source("/dl/v.mp4", Kind::Mp4, vec![h264()])];
        let look = look(&sources);
        assert_eq!(
            line(&look, 0),
            "-hide_banner -nostdin -nostats -loglevel level+info \
             -protocol_whitelist file -f mp4 -i file:/dl/v.mp4"
        );
        let wish = wish(OpKind::Remux, Container::Mkv);
        let seen = [seen(&[VIDEO])];
        let tracks = tracks(&wish, &sources, &seen).expect("sound");
        let (args, text) = work(&wish, &sources, &seen, &tracks, Path::new("/dl/out"));
        assert_eq!(
            line(&args[..10], 0),
            "-hide_banner -nostdin -nostats -loglevel level+warning \
             -progress pipe:1 -stats_period 0.25 -y"
        );
        assert_eq!(text, None);
    }

    #[test]
    fn a_merge_of_two_files() {
        let sources = [
            source("/dl/v.mp4", Kind::Mp4, vec![h264()]),
            source("/dl/a.m4a", Kind::Mp4, vec![aac().with_language("en-US")]),
        ];
        assert_eq!(
            planned(
                &wish(OpKind::Merge, Container::Mp4),
                &sources,
                &[seen(&[VIDEO]), seen(&[AUDIO])]
            ),
            "-protocol_whitelist file -f mp4 -i file:/dl/v.mp4 \
             -protocol_whitelist file -f mp4 -i file:/dl/a.m4a \
             -map 0:0 -map 1:0 -c:0 copy -c:1 copy -disposition:1 default \
             -metadata:s:1 language=eng -f mp4 file:/dl/out"
        );
    }

    #[test]
    fn names_are_never_options() {
        let sources = [
            source("-i evil:name.mp4", Kind::Mp4, vec![h264()]),
            source("a\n-y \"b\" %d 'c'.m4a", Kind::Mp4, vec![aac()]),
        ];
        let wish = wish(OpKind::Merge, Container::Mp4);
        let seen = [seen(&[VIDEO]), seen(&[AUDIO])];
        let tracks = tracks(&wish, &sources, &seen).expect("sound");
        for args in [
            look(&sources),
            work(&wish, &sources, &seen, &tracks, Path::new("-out")).0,
        ] {
            assert!(args.contains(&"file:-i evil:name.mp4".into()));
            assert!(args.contains(&"file:a\n-y \"b\" %d 'c'.m4a".into()));
        }
        let (args, _) = work(&wish, &sources, &seen, &tracks, Path::new("-out"));
        assert_eq!(args.last(), Some(&"file:-out".into()));
    }

    #[cfg(unix)]
    #[test]
    fn a_name_need_not_be_text() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let name = OsString::from_vec(b"/dl/\xff\xfe.mp4".to_vec());
        let mut source = source("", Kind::Mp4, vec![h264()]);
        source.path = name.into();
        let args = look(&[source]);
        let last = args.last().expect("a name");
        assert_eq!(last.as_bytes(), b"file:/dl/\xff\xfe.mp4");
    }

    #[test]
    fn files_that_start_apart_stay_apart() {
        let sources = [
            source("/dl/v.mkv", Kind::Matroska, vec![h264()]),
            source("/dl/a.m4a", Kind::Mp4, vec![aac()]),
            Source {
                kind: Reader::Subtitles("srt"),
                ..source("/dl/s.srt", Kind::Other, vec![])
            },
        ];
        let at = |start: Option<f64>| Seen {
            start,
            ..Seen::default()
        };
        let offsets = |a, b, c| offsets(&sources, &[at(a), at(b), at(c)]);
        assert_eq!(offsets(Some(1.0), Some(0.0), None), [Some(1.0), None, None]);
        assert_eq!(
            offsets(Some(0.0), Some(-0.02), None),
            [None, Some(-0.02), None]
        );
        assert_eq!(offsets(Some(5.0), Some(5.0), None), [None; 3]);
        // Two clocks that have nothing to do with each other.
        assert_eq!(offsets(Some(9000.0), Some(0.0), None), [None; 3]);
        assert_eq!(offsets(None, Some(5.0), None), [None; 3]);

        let mut late = [
            seen(&[VIDEO]),
            seen(&[AUDIO]),
            seen(&[(SeenKind::Subtitle, "subrip")]),
        ];
        late[0].start = Some(1.0);
        late[2].start = None;
        let args = planned(&wish(OpKind::Merge, Container::Mkv), &sources, &late);
        assert!(
            args.contains("-f matroska -itsoffset 1.000000 -i file:/dl/v.mkv"),
            "{args}"
        );
        assert!(args.contains("-f mp4 -i file:/dl/a.m4a"), "{args}");
        assert!(args.contains("-f srt -i file:/dl/s.srt"), "{args}");
    }

    #[test]
    fn only_times_of_one_clock_are_compared() {
        let offsets = |kinds: [Kind; 2], starts: [f64; 2]| {
            let sources = kinds.map(|kind| source("/dl/x", kind, vec![]));
            let seen = starts.map(|start| Seen {
                start: Some(start),
                ..Seen::default()
            });
            super::offsets(&sources, &seen)
        };
        // A broadcast's clock starts anywhere; only the distance counts.
        let apart = offsets([Kind::Ts, Kind::Ts], [9.48, 9.0]);
        assert!((apart[0].expect("later") - 0.48).abs() < 1e-9);
        assert_eq!(apart[1], None);
        assert_eq!(offsets([Kind::Mp4, Kind::Ts], [0.0, 1.4]), [None; 2]);
        assert_eq!(offsets([Kind::Ts, Kind::Mp4], [1.4, 0.0]), [None; 2]);
        assert_eq!(offsets([Kind::Mp4, Kind::Mp3], [0.0, 0.025]), [None; 2]);
        assert_eq!(
            offsets([Kind::Matroska, Kind::Mp4], [1.0, 0.0]),
            [Some(1.0), None]
        );
    }

    #[test]
    fn m4a_with_something_else_in_it() {
        let sources = [source("/dl/a", Kind::Mp4, vec![StreamDesc::audio(None)])];
        let args = |codec| {
            planned(
                &wish(OpKind::Tag, Container::M4a),
                &sources,
                &[seen(&[(SeenKind::Audio, codec)])],
            )
        };
        assert!(args("aac").ends_with("-c:0 copy -f ipod file:/dl/out"));
        assert!(args("alac").ends_with("-c:0 copy -f ipod file:/dl/out"));
        assert!(args("opus").ends_with("-c:0 copy -f mp4 -brand M4A  file:/dl/out"));
        assert!(args("flac").ends_with("-strict experimental -f mp4 -brand M4A  file:/dl/out"));
        assert!(args("mp3").ends_with("-strict unofficial -f mp4 -brand M4A  file:/dl/out"));
    }

    #[test]
    fn subtitles_take_the_form_of_the_output() {
        let subtitle = StreamDesc::subtitle(SubtitleFormat::Srt).with_language("pt-BR");
        let sources = [
            source("/dl/v.mp4", Kind::Mp4, vec![h264()]),
            Source {
                kind: Reader::Subtitles("srt"),
                ..source("/dl/s.srt", Kind::Other, vec![subtitle])
            },
        ];
        let seen = [seen(&[VIDEO]), seen(&[(SeenKind::Subtitle, "subrip")])];
        for (out, codec, format) in [
            (Container::Mp4, "mov_text", None),
            (Container::Mkv, "copy", Some(SubtitleFormat::Srt)),
            (Container::WebM, "webvtt", Some(SubtitleFormat::WebVtt)),
        ] {
            let wish = wish(OpKind::Merge, out);
            let args = planned(&wish, &sources, &seen);
            assert!(
                args.contains(&format!(
                    "-c:1 {codec} -disposition:1 0 -metadata:s:1 language=por"
                )),
                "{args}"
            );
            let tracks = tracks(&wish, &sources, &seen).expect("sound");
            assert_eq!(
                described(&tracks)[1],
                StreamDesc::subtitle(format)
                    .in_container(out)
                    .with_language("pt-BR")
            );
        }
    }

    #[test]
    fn pieces_come_through_standard_input() {
        let mut piped = source("/dl/1.ts", Kind::Ts, vec![h264(), aac()]);
        piped.piped = true;
        assert_eq!(
            planned(
                &wish(OpKind::JoinSegments, Container::Mp4),
                &[piped],
                &[seen(&[VIDEO, AUDIO])]
            ),
            "-protocol_whitelist pipe -f mpegts -i pipe:0 -map 0:0 -map 0:1 \
             -c:0 copy -c:1 copy -f mp4 file:/dl/out"
        );
    }

    #[test]
    fn hevc_in_mp4_is_marked_for_apples_players() {
        let hevc = StreamDesc::video(VideoCodec::Hevc);
        let sources = [source("/dl/v.ts", Kind::Ts, vec![hevc])];
        let seen = [seen(&[(SeenKind::Video, "hevc")])];
        let args = planned(&wish(OpKind::Remux, Container::Mp4), &sources, &seen);
        assert!(args.contains("-c:0 copy -tag:0 hvc1"), "{args}");
        let args = planned(&wish(OpKind::Remux, Container::Mkv), &sources, &seen);
        assert!(!args.contains("hvc1"), "{args}");
    }

    #[test]
    fn audio_alone() {
        let sources = [source("/dl/v.mp4", Kind::Mp4, vec![h264(), aac(), aac()])];
        let seen = [seen(&[VIDEO, AUDIO, AUDIO, (SeenKind::Picture, "mjpeg")])];
        assert_eq!(
            planned(&wish(OpKind::ExtractAudio, Container::M4a), &sources, &seen),
            "-protocol_whitelist file -f mp4 -i file:/dl/v.mp4 -map 0:1 -c:0 copy \
             -f ipod file:/dl/out"
        );
        let convert = |codec: AudioCodec, kbps, out| {
            let target = AudioTarget {
                codec,
                bitrate_kbps: kbps,
            };
            let wish = Wish {
                convert: Some(target),
                ..wish(OpKind::ExtractAudio, out)
            };
            planned(&wish, &sources, &seen)
        };
        let args = convert(AudioCodec::Mp3, None, Container::Mp3);
        assert!(args.contains("-map 0:1 -c:0 libmp3lame -q:0 2 "), "{args}");
        assert!(
            args.ends_with("-id3v2_version 3 -f mp3 file:/dl/out"),
            "{args}"
        );
        let args = convert(AudioCodec::Mp3, Some(320), Container::Mp3);
        assert!(args.contains("-c:0 libmp3lame -b:0 320k "), "{args}");
        let args = convert(AudioCodec::Aac, None, Container::M4a);
        assert!(args.contains("-c:0 aac -b:0 192k "), "{args}");
        let args = convert(AudioCodec::Opus, Some(96), Container::Ogg);
        assert!(
            args.contains("-c:0 libopus -b:0 96k -filter:0 aformat="),
            "{args}"
        );
    }

    #[test]
    fn a_file_that_is_not_what_was_said() {
        let remux = wish(OpKind::Remux, Container::Mp4);
        let check = |said, holds: &[(SeenKind, &str)]| {
            refused(&remux, &[source("/dl/v", Kind::Mp4, said)], &[seen(holds)]).1
        };
        assert_eq!(check(vec![h264()], &[AUDIO]), "it has no video track");
        assert_eq!(
            check(vec![h264(), aac()], &[VIDEO]),
            "it has no audio track"
        );
        assert_eq!(
            check(vec![aac(), aac()], &[AUDIO]),
            "it has 1 audio track, not more"
        );
        assert_eq!(
            check(vec![h264()], &[(SeenKind::Video, "vp9")]),
            "its video is VP9, not H.264"
        );
        assert_eq!(
            check(vec![aac()], &[(SeenKind::Audio, "ac3")]),
            "its audio is ac3, not AAC"
        );
        let mut silent = seen(&[VIDEO, AUDIO]);
        silent.streams[1].empty = true;
        let sources = [source("/dl/v", Kind::Mp4, vec![h264(), aac()])];
        assert_eq!(
            refused(&remux, &sources, &[silent]).1,
            "its audio track is empty"
        );

        // The error names the file that is wrong.
        let sources = [
            source("/dl/v", Kind::Mp4, vec![h264()]),
            source("/dl/a", Kind::Mp4, vec![aac()]),
        ];
        let (path, _) = refused(
            &wish(OpKind::Merge, Container::Mp4),
            &sources,
            &[seen(&[VIDEO]), seen(&[VIDEO])],
        );
        assert_eq!(path, Path::new("/dl/a"));
    }

    #[test]
    fn what_a_file_holds_instead_is_told() {
        let remux = wish(OpKind::Remux, Container::Mp4);
        let mut there = seen(&[
            (SeenKind::Video, "vp9"),
            (SeenKind::Audio, "ac3"),
            AUDIO,
            (SeenKind::Subtitle, "mov_text"),
        ]);
        there.streams[2].empty = true;
        let sources = [source("/dl/v", Kind::Mp4, vec![h264(), aac()])];
        match tracks(&remux, &sources, &[there]) {
            Err(MediaError::InputUnfit { holds, .. }) => assert_eq!(
                holds,
                [StreamDesc::video(VideoCodec::Vp9), StreamDesc::audio(None),]
            ),
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn only_the_audio_of_an_extraction_has_to_be_right() {
        let extract = wish(OpKind::ExtractAudio, Container::M4a);
        let sources = [source("/dl/v", Kind::Mp4, vec![h264(), aac()])];
        let args = planned(
            &extract,
            &sources,
            &[seen(&[(SeenKind::Video, "vp9"), AUDIO])],
        );
        assert!(args.contains("-map 0:1 "), "{args}");
        let opus = [seen(&[VIDEO, (SeenKind::Audio, "opus")])];
        assert_eq!(
            refused(&extract, &sources, &opus).1,
            "its audio is Opus, not AAC"
        );
        // Whatever it is, it can be converted.
        let convert = Wish {
            convert: Some(AudioTarget::new(AudioCodec::Aac)),
            ..extract
        };
        assert!(tracks(&convert, &sources, &opus).is_ok());
    }

    #[test]
    fn what_was_not_said_comes_along_when_it_can() {
        let sources = [source("/dl/v", Kind::Matroska, vec![h264()])];
        let all = seen(&[
            VIDEO,
            AUDIO,
            (SeenKind::Audio, "vorbis"),
            (SeenKind::Subtitle, "subrip"),
            (SeenKind::Subtitle, "hdmv_pgs_subtitle"),
            (SeenKind::Picture, "mjpeg"),
            (SeenKind::Attachment, "ttf"),
            (SeenKind::Data, "bin_data"),
            VIDEO,
        ]);
        let maps = |out| {
            let args = planned(
                &wish(OpKind::Remux, out),
                &sources,
                std::slice::from_ref(&all),
            );
            let words: Vec<&str> = args.split(' ').collect();
            let maps: Vec<String> = words
                .windows(2)
                .filter(|pair| pair[0] == "-map")
                .map(|pair| pair[1].to_owned())
                .collect();
            maps.join(" ")
        };
        assert_eq!(maps(Container::Mp4), "0:0 0:1 0:3 0:5");
        assert_eq!(maps(Container::Mkv), "0:0 0:1 0:2 0:3 0:4 0:6");
        assert_eq!(maps(Container::Ts), "0:0 0:1");
    }

    #[test]
    fn text_tags() {
        let tags = {
            let mut tags = Tags::default();
            tags.title = Some("a=b; #c\\d\r\ne\0".into());
            tags.date = Some("2024-05-17".into());
            tags
        };
        let tag = |out, seen: &[(SeenKind, &str)]| {
            let wish = Wish {
                tags: Some(&tags),
                ..wish(OpKind::Tag, out)
            };
            let sources = [source("/dl/a", Kind::Mp4, vec![])];
            let seen = [self::seen(seen)];
            let tracks = tracks(&wish, &sources, &seen).expect("sound");
            let (args, text) = work(&wish, &sources, &seen, &tracks, Path::new("/dl/out"));
            let text = String::from_utf8(text.expect("tags to write")).expect("UTF-8");
            assert_eq!(
                text,
                ";FFMETADATA1\ntitle=a\\=b\\; \\#c\\\\d\\\ne\ndate=2024-05-17\n"
            );
            line(&args, 10)
        };
        assert_eq!(
            tag(Container::M4a, &[AUDIO]),
            "-protocol_whitelist file -f mp4 -i file:/dl/a \
             -protocol_whitelist pipe -f ffmetadata -i pipe:0 \
             -map 0:0 -c:0 copy -map_metadata 1 -map_metadata 0 -f ipod file:/dl/out"
        );
        let args = tag(Container::Ogg, &[(SeenKind::Audio, "opus")]);
        assert!(
            args.contains("-map_metadata:s:0 1:g -map_metadata:s:0 0:s:0"),
            "{args}"
        );
    }

    #[test]
    fn covers_go_where_each_container_keeps_them() {
        let cover = |out, picture, holds: &[(SeenKind, &str)]| {
            let wish = Wish {
                cover: Some(Cover {
                    path: Path::new("/dl/c"),
                    picture,
                    bytes: b"abc",
                }),
                ..wish(OpKind::Tag, out)
            };
            planned(&wish, &[source("/dl/a", Kind::Mp4, vec![])], &[seen(holds)])
        };
        // The old cover makes way.
        let old = [AUDIO, (SeenKind::Picture, "png")];
        assert_eq!(
            cover(Container::M4a, Picture::Jpeg, &old),
            "-protocol_whitelist file -f mp4 -i file:/dl/a \
             -protocol_whitelist file -f jpeg_pipe -i file:/dl/c \
             -map 0:0 -c:0 copy -map 1:0 -c:1 copy -disposition:1 attached_pic \
             -f ipod file:/dl/out"
        );
        let args = cover(Container::Mp3, Picture::Png, &[(SeenKind::Audio, "mp3")]);
        assert!(args.contains("-f png_pipe -i file:/dl/c"), "{args}");
        assert!(
            args.contains("-metadata:s:1 comment=Cover (front)"),
            "{args}"
        );
        let args = cover(Container::Mkv, Picture::Png, &[VIDEO, AUDIO]);
        assert!(
            args.contains(
                "-attach file:/dl/c -metadata:s:2 mimetype=image/png \
                 -metadata:s:2 filename=cover.png"
            ),
            "{args}"
        );
        assert!(!args.contains("png_pipe"), "{args}");

        // In Ogg it is one more tag.
        let args = cover(Container::Ogg, Picture::Png, &[(SeenKind::Audio, "opus")]);
        assert_eq!(
            args,
            "-protocol_whitelist file -f mp4 -i file:/dl/a \
             -protocol_whitelist pipe -f ffmetadata -i pipe:0 -map 0:0 -c:0 copy \
             -map_metadata:s:0 1:g -map_metadata:s:0 0:s:0 -map_metadata 0 \
             -metadata major_brand= -metadata minor_version= -metadata compatible_brands= \
             -f ogg file:/dl/out"
        );
        let wish = Wish {
            cover: Some(Cover {
                path: Path::new("/dl/c"),
                picture: Picture::Png,
                bytes: b"abc",
            }),
            ..wish(OpKind::Tag, Container::Ogg)
        };
        let text = metadata(&wish).expect("a tag");
        let text = String::from_utf8(text).expect("text");
        assert!(text.starts_with(";FFMETADATA1\nMETADATA_BLOCK_PICTURE=AAAAAwAA"));
        assert_eq!(
            metadata(&super::tests::wish(OpKind::Tag, Container::Ogg)),
            None
        );
    }

    #[test]
    fn tags_of_an_ogg_file_become_those_of_the_new_file() {
        let sources = [source("/dl/a", Kind::Ogg, vec![StreamDesc::audio(None)])];
        let args = |out| {
            planned(
                &wish(OpKind::Remux, out),
                &sources,
                &[seen(&[(SeenKind::Audio, "opus")])],
            )
        };
        let to_mkv = args(Container::Mkv);
        assert!(to_mkv.contains("-map_metadata 0:s:0"), "{to_mkv}");
        assert!(!args(Container::Ogg).contains("-map_metadata"));
    }

    #[test]
    fn a_cover_that_is_there_stays() {
        let wish = wish(OpKind::Tag, Container::M4a);
        let holds = [seen(&[(SeenKind::Picture, "mjpeg"), AUDIO])];
        let sources = [source("/dl/a", Kind::Mp4, vec![aac()])];
        let args = planned(&wish, &sources, &holds);
        assert!(
            args.contains("-map 0:0 -map 0:1 -c:0 copy -c:1 copy"),
            "{args}"
        );
        // A cover is no stream to whoever asked.
        let tracks = tracks(&wish, &sources, &holds).expect("sound");
        assert_eq!(described(&tracks), [aac().in_container(Container::M4a)]);
    }

    #[test]
    fn a_track_that_starts_late_is_worth_another_look() {
        let mut sources = [
            source("/dl/a.ts", Kind::Ts, vec![h264(), aac()]),
            source("/dl/b.ts", Kind::Ts, vec![]),
            source("/dl/c.mp4", Kind::Mp4, vec![]),
        ];
        let merge = wish(OpKind::Merge, Container::Mp4);
        let mut found = vec![seen(&[VIDEO, AUDIO]); 3];
        assert!(!look_further(&merge, &mut sources, &found));
        found[0].streams[1].empty = true;
        found[2].streams[1].empty = true;
        assert!(look_further(&merge, &mut sources, &found));
        assert_eq!(
            line(&look(&sources), 5),
            "-protocol_whitelist file -f mpegts -analyzeduration 60M -probesize 200M \
             -i file:/dl/a.ts -protocol_whitelist file -f mpegts -i file:/dl/b.ts \
             -protocol_whitelist file -f mp4 -i file:/dl/c.mp4"
        );
    }

    #[test]
    fn a_track_that_is_announced_late_is_worth_another_look() {
        let named = vec![h264(), aac()];
        let hidden = |kind, container, found: &[(SeenKind, &str)]| {
            let mut sources = [source("/dl/a", container, named.clone())];
            look_further(&wish(kind, Container::Mp4), &mut sources, &[seen(found)])
        };
        assert!(hidden(OpKind::Remux, Kind::Ts, &[VIDEO]));
        assert!(!hidden(OpKind::Remux, Kind::Ts, &[AUDIO, VIDEO]));
        assert!(!hidden(OpKind::Remux, Kind::Mp4, &[VIDEO]));
        // Only the sound matters when only the sound is wanted.
        assert!(hidden(OpKind::ExtractAudio, Kind::Ts, &[VIDEO]));
        assert!(!hidden(OpKind::ExtractAudio, Kind::Ts, &[AUDIO]));
    }

    #[test]
    fn a_file_of_no_known_kind_is_guessed_among_safe_ones() {
        let args = line(&look(&[source("/dl/x", Kind::Other, vec![])]), 5);
        assert!(args.starts_with("-protocol_whitelist file -format_whitelist mp3,"));
        let reads_other_files = ["hls", "concat", "dash", "applehttp", "image2", "lavfi"];
        let may_be_protected = ["mov", "mp4", "matroska", "webm", "mpegts"];
        for name in reads_other_files.into_iter().chain(may_be_protected) {
            assert!(!OTHERS.split(',').any(|other| other == name), "{name}");
        }
    }

    #[test]
    fn the_length_is_that_of_the_longest_input() {
        let sources = [
            source("a", Kind::Mp4, vec![]),
            source("b", Kind::Mp4, vec![]),
        ];
        let of = |a, b| {
            let seen = [a, b].map(|duration| Seen {
                duration,
                ..Seen::default()
            });
            duration(&sources, &seen)
        };
        assert_eq!(of(Some(2.0), Some(3.0)), Some(3.0));
        assert_eq!(of(Some(2.0), None), None);
        assert_eq!(of(Some(0.0), Some(1.0)), None);
    }
}
