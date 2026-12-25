//! What this backend takes, decided from an operation's shape alone.
//!
//! Nothing here starts a process or opens a file: it is given the shape and
//! the list of encoders found when ffmpeg was. Every combination that gets a
//! `Yes` is run for real by `tests/every_yes.rs`, which asks the same
//! question and carries out each operation the answer promises.

use allmedia_media::{
    AudioCodec, AudioTarget, Codec, Container, OpKind, OpSpec, StreamDesc, StreamKind,
    SubtitleFormat, Support, VideoCodec,
};

use crate::{
    encoders::{Encoders, encoder},
    kind::Kind,
};

/// The answer to [`MediaBackend::supports`](allmedia_media::MediaBackend::supports)
/// when ffmpeg is there.
pub(crate) fn supports(spec: &OpSpec, encoders: &Encoders) -> Support {
    match refusal(spec, encoders) {
        None => Support::Yes,
        Some(reason) => Support::No { reason },
    }
}

/// Why the operation is not taken, or `None` when it is.
fn refusal(spec: &OpSpec, encoders: &Encoders) -> Option<String> {
    if spec.inputs.is_empty() {
        return Some("The streams of the input are not known".into());
    }
    if spec.convert.is_some() && spec.kind != OpKind::ExtractAudio {
        return Some("Can't convert audio while doing something else".into());
    }
    match spec.kind {
        OpKind::ExtractAudio => extract(spec, encoders),
        OpKind::Tag => tag(spec),
        OpKind::JoinSegments => join(spec).or_else(|| copy(spec, encoders)),
        OpKind::Merge if count(spec, StreamKind::Video) == 0 => {
            Some("A merge needs a video track".into())
        }
        OpKind::Merge | OpKind::Remux => copy(spec, encoders),
    }
}

fn count(spec: &OpSpec, kind: StreamKind) -> usize {
    spec.inputs.iter().filter(|s| s.kind() == kind).count()
}

/// Every stream goes into the output as it is.
fn copy(spec: &OpSpec, encoders: &Encoders) -> Option<String> {
    let out = spec.out;
    let (videos, audios) = (
        count(spec, StreamKind::Video),
        count(spec, StreamKind::Audio),
    );
    if videos + audios == 0 {
        return Some("There is no video or audio to copy".into());
    }
    if videos > 0 && is_audio_only(out) {
        return Some(format!("{out} files hold audio only"));
    }
    if videos > 1 {
        return Some("Can't put more than one video track in a file".into());
    }
    if audios > 1 && is_audio_only(out) {
        return Some(format!("{out} files hold one audio track"));
    }
    spec.inputs.iter().find_map(|stream| match stream.codec {
        Codec::Subtitle(format) => subtitle(spec.kind, stream, format, out, encoders),
        _ => unreadable(stream).or_else(|| uncopyable(stream, out)),
    })
}

/// The pieces of a stream: one container for all of them, and one that can
/// be cut up and laid end to end again.
fn join(spec: &OpSpec) -> Option<String> {
    if count(spec, StreamKind::Subtitle) > 0 {
        return Some("Can't join pieces of subtitles".into());
    }
    let mut known = spec.inputs.iter().filter_map(|stream| stream.container);
    let first = known.next()?;
    if known.any(|other| Kind::of(other) != Kind::of(first)) {
        return Some("The pieces are not all in one container".into());
    }
    None
}

fn extract(spec: &OpSpec, encoders: &Encoders) -> Option<String> {
    // Only the first audio stream is taken. The rest is read past, whatever
    // it is.
    let Some(audio) = spec.inputs.iter().find(|s| s.kind() == StreamKind::Audio) else {
        return Some("The input has no audio".into());
    };
    if let Some(reason) = unreadable(audio) {
        return Some(reason);
    }
    match spec.convert {
        Some(target) => unconvertible(target, spec.out, encoders),
        None => uncopyable(audio, spec.out),
    }
}

fn tag(spec: &OpSpec) -> Option<String> {
    let out = spec.out;
    match out {
        Container::Ts | Container::Aac => {
            return Some(format!("{out} files can't hold tags"));
        }
        Container::WebM if spec.cover => {
            return Some(format!("{out} files can't hold a cover"));
        }
        _ => {}
    }
    if spec.inputs.iter().any(|s| s.kind() == StreamKind::Video) && is_audio_only(out) {
        return Some(format!("{out} files hold audio only"));
    }
    spec.inputs.iter().find_map(|stream| {
        if let Some(container) = stream.container
            && Kind::of(container) != Kind::of(out)
        {
            return Some(format!(
                "A file is tagged in its own container, and this is {container}, not {out}"
            ));
        }
        match stream.codec {
            // A subtitle track that is in the file already stays in it.
            Codec::Subtitle(_) if stream.container.is_some() => unreadable(stream),
            Codec::Subtitle(_) => Some("The container of the subtitles is not known".into()),
            _ => unreadable(stream).or_else(|| uncopyable(stream, out)),
        }
    })
}

/// Containers that hold sound and no picture. This backend writes one track
/// into them, which is what players expect.
pub(crate) fn is_audio_only(container: Container) -> bool {
    matches!(
        container,
        Container::M4a | Container::Mp3 | Container::Ogg | Container::Aac
    )
}

/// Why a stream cannot be where it is said to be, if it cannot. Such an
/// operation describes no real file.
fn unreadable(stream: &StreamDesc) -> Option<String> {
    let container = stream.container?;
    if Kind::of(container).is_none() {
        return Some(format!("Can't read {container} files yet"));
    }
    let there = match stream.codec {
        Codec::Video(Some(codec)) => can_be_in(container, codec.into()),
        Codec::Audio(Some(codec)) => can_be_in(container, codec.into()),
        // WebM has one form of subtitles.
        Codec::Subtitle(Some(format)) if container == Container::WebM => {
            format == SubtitleFormat::WebVtt
        }
        _ => true,
    };
    (!there).then(|| format!("Can't read {} from {container} files", what(stream.codec)))
}

/// What an input of this container may hold: what one can be written with
/// here, and FLAC in MP4, which ffmpeg reads in every version but wrote only
/// as an experiment for years.
fn can_be_in(container: Container, codec: Codec) -> bool {
    match container {
        Container::Mp4 | Container::M4a => {
            holds(Container::Mp4, codec) || codec == AudioCodec::Flac.into()
        }
        _ => holds(container, codec),
    }
}

/// Why a stream cannot be copied into the output's container, if it cannot.
fn uncopyable(stream: &StreamDesc, out: Container) -> Option<String> {
    if !stream.codec.is_known() {
        // Whatever it is, it is in such a file already.
        let stays = match stream.container {
            Some(container) => {
                // M4A is MP4 under another name, and WebM is a kind of MKV.
                let same = [
                    (Container::M4a, Container::Mp4),
                    (Container::WebM, Container::Mkv),
                ];
                container == out || same.contains(&(container, out))
            }
            None => false,
        };
        let kind = match stream.kind() {
            StreamKind::Video => "video",
            _ => "audio",
        };
        return (!stays).then(|| format!("The {kind} codec is not known"));
    }
    (!holds(out, stream.codec)).then(|| cannot_hold(out, stream.codec))
}

fn cannot_hold(out: Container, codec: Codec) -> String {
    format!("{out} files can't hold {}", what(codec))
}

/// `VP9 video`, `Opus audio`.
fn what(codec: Codec) -> String {
    match codec {
        Codec::Video(Some(codec)) => format!("{codec} video"),
        Codec::Audio(Some(codec)) => format!("{codec} audio"),
        other => other.to_string(),
    }
}

/// What this backend writes into each container.
pub(crate) fn holds(container: Container, codec: Codec) -> bool {
    use AudioCodec::{Aac, Flac, Mp3, Opus, Vorbis};
    use Codec::{Audio, Video};
    use VideoCodec::{Av1, H264, Hevc, Vp9};
    match container {
        Container::Mp4 => matches!(
            codec,
            Video(Some(H264 | Hevc | Av1 | Vp9)) | Audio(Some(Aac | Mp3 | Opus))
        ),
        Container::M4a | Container::Aac => codec == Audio(Some(Aac)),
        Container::WebM => matches!(codec, Video(Some(Vp9 | Av1)) | Audio(Some(Opus | Vorbis))),
        Container::Mkv => matches!(
            codec,
            Video(Some(H264 | Hevc | Av1 | Vp9)) | Audio(Some(Aac | Mp3 | Opus | Vorbis | Flac))
        ),
        Container::Mp3 => codec == Audio(Some(Mp3)),
        Container::Ogg => matches!(codec, Audio(Some(Opus | Vorbis | Flac))),
        Container::Ts => matches!(codec, Video(Some(H264 | Hevc)) | Audio(Some(Aac | Mp3))),
        _ => false,
    }
}

/// Why a subtitle stream cannot go into the output, if it cannot. One with
/// no container is a file of its own, given to a merge.
fn subtitle(
    kind: OpKind,
    stream: &StreamDesc,
    format: Option<SubtitleFormat>,
    out: Container,
    encoders: &Encoders,
) -> Option<String> {
    match stream.container {
        None if kind == OpKind::Merge => {}
        None => return Some("The container of the subtitles is not known".into()),
        Some(Container::Mkv | Container::WebM) => {
            if let Some(reason) = unreadable(stream) {
                return Some(reason);
            }
        }
        Some(other) => return Some(format!("Can't read subtitles inside {other} files yet")),
    }
    match format {
        None => return Some("The subtitle format is not known".into()),
        Some(SubtitleFormat::WebVtt | SubtitleFormat::Srt | SubtitleFormat::Ass) => {}
        Some(other) => return Some(format!("Can't read {other} subtitles yet")),
    }
    match out {
        Container::Mkv => None,
        Container::Mp4 if encoders.mov_text => None,
        Container::WebM if encoders.webvtt => None,
        Container::Mp4 | Container::WebM => {
            Some(format!("This ffmpeg can't put subtitles into {out} files"))
        }
        _ => Some(format!("Can't put subtitles into {out} files")),
    }
}

/// Why audio cannot be converted to this here, if it cannot.
fn unconvertible(target: AudioTarget, out: Container, encoders: &Encoders) -> Option<String> {
    let codec = target.codec;
    if encoder(codec).is_none() {
        return Some(format!("Can't convert audio to {codec} yet"));
    }
    if !holds(out, codec.into()) {
        return Some(cannot_hold(out, codec.into()));
    }
    if !encoders.audio(codec) {
        return Some(format!("This ffmpeg can't make {codec} audio"));
    }
    let (least, most) = bitrates(codec);
    match target.bitrate_kbps {
        Some(asked) if asked < least || asked > most => Some(format!(
            "{codec} is made at {least} to {most} kbit/s, not {asked}"
        )),
        _ => None,
    }
}

/// The bitrates in kbit/s that an encoder takes whatever the input is.
///
/// MP3's are the format's own. Opus goes up to 256 for each channel, and
/// whether the input is mono is not known here. AAC has no hard limits; past
/// these the encoder gives something else than was asked.
fn bitrates(codec: AudioCodec) -> (u32, u32) {
    match codec {
        AudioCodec::Mp3 => (32, 320),
        AudioCodec::Opus => (6, 256),
        _ => (16, 512),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(codec: VideoCodec, container: Container) -> StreamDesc {
        StreamDesc::video(codec).in_container(container)
    }

    fn audio(codec: AudioCodec, container: Container) -> StreamDesc {
        StreamDesc::audio(codec).in_container(container)
    }

    fn h264() -> StreamDesc {
        video(VideoCodec::H264, Container::Mp4)
    }

    fn aac() -> StreamDesc {
        audio(AudioCodec::Aac, Container::M4a)
    }

    fn vp9() -> StreamDesc {
        video(VideoCodec::Vp9, Container::WebM)
    }

    fn opus() -> StreamDesc {
        audio(AudioCodec::Opus, Container::WebM)
    }

    #[track_caller]
    fn yes(spec: &OpSpec) {
        assert_eq!(supports(spec, &Encoders::all()), Support::Yes, "{spec}");
    }

    #[track_caller]
    fn no(spec: &OpSpec, reason: &str) {
        assert_eq!(
            supports(spec, &Encoders::all()),
            Support::no(reason),
            "{spec}"
        );
    }

    #[test]
    fn merges() {
        use Container::{Mkv, Mp4, WebM};
        let merge = |inputs, out| OpSpec::new(OpKind::Merge, inputs, out);
        yes(&merge(vec![h264(), aac()], Mp4));
        yes(&merge(vec![h264(), aac()], Mkv));
        yes(&merge(vec![vp9(), opus()], WebM));
        yes(&merge(vec![vp9(), opus()], Mp4));
        yes(&merge(vec![vp9(), aac()], Mkv));
        yes(&merge(vec![h264(), aac(), aac()], Mp4));
        yes(&merge(vec![h264()], Mp4));

        no(
            &merge(vec![h264(), aac()], WebM),
            "WebM files can't hold H.264 video",
        );
        no(
            &merge(vec![vp9(), aac()], WebM),
            "WebM files can't hold AAC audio",
        );
        no(
            &merge(vec![aac(), aac()], Mkv),
            "A merge needs a video track",
        );
        no(
            &merge(vec![h264(), h264()], Mkv),
            "Can't put more than one video track in a file",
        );
        no(
            &merge(vec![h264(), aac()], Container::M4a),
            "M4A files hold audio only",
        );
        no(
            &merge(vec![], Mp4),
            "The streams of the input are not known",
        );
        no(
            &merge(vec![h264(), audio(AudioCodec::Vorbis, WebM)], Mp4),
            "MP4 files can't hold Vorbis audio",
        );
    }

    #[test]
    fn subtitles() {
        let with = |format: SubtitleFormat, out| {
            OpSpec::new(
                OpKind::Merge,
                vec![vp9(), opus(), StreamDesc::subtitle(format)],
                out,
            )
        };
        for format in [
            SubtitleFormat::WebVtt,
            SubtitleFormat::Srt,
            SubtitleFormat::Ass,
        ] {
            for out in [Container::Mp4, Container::Mkv, Container::WebM] {
                yes(&with(format, out));
            }
        }
        no(
            &with(SubtitleFormat::Ttml, Container::Mp4),
            "Can't read TTML subtitles yet",
        );
        no(
            &OpSpec::new(
                OpKind::Merge,
                vec![h264(), StreamDesc::subtitle(None)],
                Container::Mp4,
            ),
            "The subtitle format is not known",
        );
        no(
            &OpSpec::new(
                OpKind::Merge,
                vec![
                    h264().in_container(Container::Ts),
                    StreamDesc::subtitle(SubtitleFormat::Srt),
                ],
                Container::Ts,
            ),
            "Can't put subtitles into MPEG-TS files",
        );

        // Subtitles that are in the file already.
        let inside = |container, out| {
            OpSpec::new(
                OpKind::Remux,
                vec![
                    h264().in_container(container),
                    StreamDesc::subtitle(SubtitleFormat::Srt).in_container(container),
                ],
                out,
            )
        };
        yes(&inside(Container::Mkv, Container::Mp4));
        yes(&inside(Container::Mkv, Container::Mkv));
        no(
            &inside(Container::Mp4, Container::Mkv),
            "Can't read subtitles inside MP4 files yet",
        );
        // WebM holds WebVTT and nothing else.
        let in_webm = |format: SubtitleFormat, kind| {
            let subtitles = StreamDesc::subtitle(format).in_container(Container::WebM);
            OpSpec::new(kind, vec![vp9(), subtitles], Container::WebM)
        };
        for kind in [OpKind::Remux, OpKind::Tag] {
            yes(&in_webm(SubtitleFormat::WebVtt, kind));
            no(
                &in_webm(SubtitleFormat::Srt, kind),
                "Can't read SubRip subtitles from WebM files",
            );
        }

        let bare = Encoders::default();
        assert_eq!(
            supports(&with(SubtitleFormat::Srt, Container::Mp4), &bare),
            Support::no("This ffmpeg can't put subtitles into MP4 files")
        );
        assert_eq!(
            supports(&with(SubtitleFormat::Srt, Container::Mkv), &bare),
            Support::Yes
        );
    }

    #[test]
    fn remuxes() {
        let remux = |inputs, out| OpSpec::new(OpKind::Remux, inputs, out);
        let ts = |stream: StreamDesc| stream.in_container(Container::Ts);
        yes(&remux(vec![ts(h264()), ts(aac())], Container::Mp4));
        yes(&remux(vec![opus()], Container::Ogg));
        yes(&remux(
            vec![audio(AudioCodec::Aac, Container::Aac)],
            Container::M4a,
        ));
        no(
            &remux(vec![aac(), aac()], Container::M4a),
            "M4A files hold one audio track",
        );
        no(
            &remux(
                vec![audio(AudioCodec::Opus, Container::Mp3)],
                Container::Ogg,
            ),
            "Can't read Opus audio from MP3 files",
        );
        no(
            &remux(
                vec![StreamDesc::subtitle(SubtitleFormat::Srt).in_container(Container::Mkv)],
                Container::Mkv,
            ),
            "There is no video or audio to copy",
        );
    }

    #[test]
    fn a_container_that_is_not_known_is_no_obstacle() {
        // A quality picker asks about an HLS format before its playlist has
        // been read.
        yes(&OpSpec::new(
            OpKind::JoinSegments,
            vec![
                StreamDesc::video(VideoCodec::H264),
                StreamDesc::audio(AudioCodec::Aac),
            ],
            Container::Mp4,
        ));
        yes(&OpSpec::new(
            OpKind::Remux,
            vec![StreamDesc::video(VideoCodec::H264)],
            Container::Mp4,
        ));
    }

    #[test]
    fn a_codec_that_is_not_known_may_stay_where_it_is() {
        let unknown = |container| {
            vec![
                StreamDesc::video(None).in_container(container),
                StreamDesc::audio(None).in_container(container),
            ]
        };
        yes(&OpSpec::new(
            OpKind::Tag,
            unknown(Container::Mp4),
            Container::Mp4,
        ));
        yes(&OpSpec::new(
            OpKind::JoinSegments,
            unknown(Container::Mp4),
            Container::Mp4,
        ));
        yes(&OpSpec::new(
            OpKind::Remux,
            unknown(Container::WebM),
            Container::Mkv,
        ));
        yes(&OpSpec::new(
            OpKind::Remux,
            unknown(Container::M4a),
            Container::Mp4,
        ));
        no(
            &OpSpec::new(OpKind::Remux, unknown(Container::Ts), Container::Mp4),
            "The video codec is not known",
        );
        no(
            &OpSpec::new(
                OpKind::ExtractAudio,
                unknown(Container::Mp4),
                Container::M4a,
            ),
            "The audio codec is not known",
        );
    }

    #[test]
    fn joins() {
        let join = |inputs, out| OpSpec::new(OpKind::JoinSegments, inputs, out);
        let ts = |stream: StreamDesc| stream.in_container(Container::Ts);
        yes(&join(vec![h264(), aac()], Container::Mp4));
        yes(&join(vec![ts(h264()), ts(aac())], Container::Mp4));
        yes(&join(vec![ts(aac())], Container::M4a));
        yes(&join(vec![vp9()], Container::WebM));
        yes(&join(
            vec![audio(AudioCodec::Aac, Container::Aac)],
            Container::M4a,
        ));
        yes(&join(
            vec![audio(AudioCodec::Opus, Container::Ogg)],
            Container::Ogg,
        ));
        no(
            &join(vec![ts(h264()), aac()], Container::Mp4),
            "The pieces are not all in one container",
        );
        no(
            &join(
                vec![h264(), StreamDesc::subtitle(SubtitleFormat::WebVtt)],
                Container::Mp4,
            ),
            "Can't join pieces of subtitles",
        );
    }

    #[test]
    fn copying_the_audio_out() {
        let extract = |inputs, out| OpSpec::new(OpKind::ExtractAudio, inputs, out);
        yes(&extract(vec![h264(), aac()], Container::M4a));
        yes(&extract(vec![h264(), aac()], Container::Aac));
        yes(&extract(vec![vp9(), opus()], Container::Ogg));
        // The video is read past, so nothing needs to be known about it.
        yes(&extract(
            vec![StreamDesc::video(None), aac()],
            Container::M4a,
        ));
        // The first track is taken, so the others do not matter.
        yes(&extract(vec![aac(), aac()], Container::M4a));
        no(
            &extract(vec![h264()], Container::M4a),
            "The input has no audio",
        );
        no(
            &extract(vec![h264(), aac()], Container::Mp3),
            "MP3 files can't hold AAC audio",
        );
        no(
            &extract(vec![vp9(), opus()], Container::M4a),
            "M4A files can't hold Opus audio",
        );
    }

    #[test]
    fn converting_audio() {
        let convert = |codec: AudioCodec, out| {
            OpSpec::new(OpKind::ExtractAudio, vec![h264(), aac()], out)
                .converting_to(AudioTarget::new(codec))
        };
        yes(&convert(AudioCodec::Mp3, Container::Mp3));
        yes(&convert(AudioCodec::Aac, Container::M4a));
        yes(&convert(AudioCodec::Opus, Container::Ogg));
        // What it is converted from need not be known.
        yes(&OpSpec::new(
            OpKind::ExtractAudio,
            vec![StreamDesc::audio(None)],
            Container::Mp3,
        )
        .converting_to(AudioTarget::new(AudioCodec::Mp3)));
        no(
            &convert(AudioCodec::Vorbis, Container::Ogg),
            "Can't convert audio to Vorbis yet",
        );
        no(
            &convert(AudioCodec::Mp3, Container::M4a),
            "M4A files can't hold MP3 audio",
        );
        no(
            &OpSpec::new(OpKind::Remux, vec![h264(), aac()], Container::Mp4)
                .converting_to(AudioTarget::new(AudioCodec::Aac)),
            "Can't convert audio while doing something else",
        );
    }

    #[test]
    fn a_conversion_needs_its_encoder() {
        let bare = Encoders::read(" A....D aac  AAC (Advanced Audio Coding)");
        let convert = |codec: AudioCodec, out| {
            let spec = OpSpec::new(OpKind::ExtractAudio, vec![aac()], out)
                .converting_to(AudioTarget::new(codec));
            supports(&spec, &bare)
        };
        assert_eq!(convert(AudioCodec::Aac, Container::M4a), Support::Yes);
        assert_eq!(
            convert(AudioCodec::Mp3, Container::Mp3),
            Support::no("This ffmpeg can't make MP3 audio")
        );
        assert_eq!(
            convert(AudioCodec::Opus, Container::Ogg),
            Support::no("This ffmpeg can't make Opus audio")
        );
        // A copy needs none.
        let copy = OpSpec::new(OpKind::ExtractAudio, vec![opus()], Container::Ogg);
        assert_eq!(supports(&copy, &bare), Support::Yes);
    }

    #[test]
    fn bitrates_an_encoder_does_not_take_are_refused() {
        let at = |codec: AudioCodec, out, kbps| {
            OpSpec::new(OpKind::ExtractAudio, vec![aac()], out)
                .converting_to(AudioTarget::new(codec).at_kbps(kbps))
        };
        for kbps in [32, 100, 192, 320] {
            yes(&at(AudioCodec::Mp3, Container::Mp3, kbps));
        }
        no(
            &at(AudioCodec::Mp3, Container::Mp3, 512),
            "MP3 is made at 32 to 320 kbit/s, not 512",
        );
        no(
            &at(AudioCodec::Mp3, Container::Mp3, 0),
            "MP3 is made at 32 to 320 kbit/s, not 0",
        );
        yes(&at(AudioCodec::Opus, Container::Ogg, 256));
        no(
            &at(AudioCodec::Opus, Container::Ogg, 510),
            "Opus is made at 6 to 256 kbit/s, not 510",
        );
        no(
            &at(AudioCodec::Aac, Container::M4a, 5000),
            "AAC is made at 16 to 512 kbit/s, not 5000",
        );
    }

    #[test]
    fn tags() {
        let tag = |inputs, out| OpSpec::new(OpKind::Tag, inputs, out);
        yes(&tag(vec![h264(), aac()], Container::Mp4));
        yes(&tag(vec![aac()], Container::M4a).with_cover());
        yes(&tag(vec![audio(AudioCodec::Mp3, Container::Mp3)], Container::Mp3).with_cover());
        yes(&tag(vec![h264().in_container(Container::Mkv)], Container::Mkv).with_cover());
        yes(&tag(vec![vp9(), opus()], Container::WebM));
        let opus_file = vec![audio(AudioCodec::Opus, Container::Ogg)];
        yes(&tag(opus_file.clone(), Container::Ogg));
        yes(&tag(opus_file, Container::Ogg).with_cover());

        no(
            &tag(vec![vp9(), opus()], Container::WebM).with_cover(),
            "WebM files can't hold a cover",
        );
        no(
            &tag(vec![h264().in_container(Container::Ts)], Container::Ts),
            "MPEG-TS files can't hold tags",
        );
        no(
            &tag(vec![audio(AudioCodec::Aac, Container::Aac)], Container::Aac),
            "AAC files can't hold tags",
        );
        no(
            &tag(vec![vp9()], Container::Mp4),
            "A file is tagged in its own container, and this is WebM, not MP4",
        );
    }

    #[test]
    fn reasons_are_short_and_have_no_full_stop() {
        use allmedia_media::OpKind::{ExtractAudio, JoinSegments, Merge, Remux, Tag};
        let outs = [
            Container::Mp4,
            Container::M4a,
            Container::WebM,
            Container::Mkv,
            Container::Mp3,
            Container::Ogg,
            Container::Ts,
            Container::Aac,
        ];
        for kind in [Merge, Remux, JoinSegments, ExtractAudio, Tag] {
            for from in outs {
                for out in outs {
                    let streams = vec![
                        video(VideoCodec::H264, from),
                        audio(AudioCodec::Flac, from),
                        StreamDesc::subtitle(SubtitleFormat::Ttml),
                    ];
                    let spec = OpSpec::new(kind, streams, out);
                    if let Some(reason) = refusal(&spec, &Encoders::default()) {
                        assert!(!reason.ends_with('.'), "{reason}");
                        assert!(reason.len() < 90, "{reason}");
                    }
                }
            }
        }
    }
}
