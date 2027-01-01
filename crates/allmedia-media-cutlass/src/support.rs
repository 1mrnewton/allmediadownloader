//! What this backend takes, decided from an operation's shape alone.
//!
//! Nothing here opens a file. The answer is `Yes` for the shapes that are
//! implemented and tested, and a reason in plain words for everything else.
//! The reasons end in "yet" where Cutlass or this crate is simply not there
//! yet, so the user reads them as "not now", not as "never".

use allmedia_media::{
    AudioCodec, Container, OpKind, OpSpec, StreamDesc, StreamKind, Support, VideoCodec,
};

use crate::{audio, matroska, opus};

/// The answer to [`MediaBackend::supports`](allmedia_media::MediaBackend::supports).
pub(crate) fn supports(spec: &OpSpec) -> Support {
    match refusal(spec) {
        None => Support::Yes,
        Some(reason) => Support::No { reason },
    }
}

/// Why the operation is not taken, or `None` when it is.
///
/// The checks run from the most telling reason to the least: what is asked
/// for (tags, a conversion, a container that cannot be written) before what
/// goes in (subtitles, a container that cannot be read, a codec).
fn refusal(spec: &OpSpec) -> Option<String> {
    if spec.kind == OpKind::Tag {
        return untaggable(spec);
    }
    if audio::is_one(spec) {
        return audio::refusal(spec);
    }
    match spec.out {
        Container::Mp4 | Container::M4a => {}
        Container::WebM | Container::Mkv => return matroska::refusal(spec),
        Container::Ogg => return opus::refusal(spec),
        other => return Some(format!("Can't write {other} yet")),
    }
    if spec
        .inputs
        .iter()
        .any(|stream| stream.kind() == StreamKind::Subtitle)
    {
        return Some("Can't put subtitles into a file yet".into());
    }
    if spec.inputs.is_empty() {
        return Some("The streams of the input are not known".into());
    }
    if let Some(reason) = spec
        .inputs
        .iter()
        .find_map(|stream| unreadable(spec.kind, stream))
    {
        return Some(reason);
    }

    let videos = || spec.inputs.iter().filter(|s| s.kind() == StreamKind::Video);
    let audios = || spec.inputs.iter().filter(|s| s.kind() == StreamKind::Audio);

    if spec.kind == OpKind::ExtractAudio {
        // Only the first audio stream is taken, so it alone has to be one
        // that can be copied. The video is read past, whatever it is.
        let Some(audio) = audios().next() else {
            return Some("The input has no audio".into());
        };
        if let Some(reason) = uncopyable(audio, spec.out) {
            return Some(reason);
        }
        return match spec.out {
            Container::M4a => None,
            _ => Some("Audio alone is written as M4A".into()),
        };
    }

    if let Some(reason) = spec.inputs.iter().find_map(|s| uncopyable(s, spec.out)) {
        return Some(reason);
    }
    if videos().count() > 1 {
        return Some("Can't put more than one video track in a file yet".into());
    }
    if audios().count() > 1 {
        return Some("Can't put more than one audio track in a file yet".into());
    }
    if spec.kind == OpKind::Merge && (videos().count() != 1 || audios().count() != 1) {
        return Some("A merge takes one video and one audio stream".into());
    }
    if spec.out == Container::M4a && videos().count() > 0 {
        return Some("M4A holds audio only".into());
    }
    None
}

/// Why a file cannot be given tags or a cover, if it cannot. What its streams
/// are is no matter: they are not looked at.
fn untaggable(spec: &OpSpec) -> Option<String> {
    let is_mp4 = |container| matches!(container, Container::Mp4 | Container::M4a);
    let is_mp3 = spec.out == Container::Mp3;
    if !is_mp4(spec.out) && !is_mp3 {
        return Some(format!("Can't write tags into {} yet", spec.out));
    }
    if spec.inputs.is_empty() {
        return Some("The streams of the input are not known".into());
    }
    let is_such = |from| is_mp4(from) && !is_mp3 || from == spec.out;
    let mut containers = spec.inputs.iter().map(|stream| stream.container);
    if containers.any(|container| container.is_some_and(|from| !is_such(from))) {
        return Some("Can't change the container and the tags at once".into());
    }
    let is_video = |stream: &StreamDesc| stream.kind() == StreamKind::Video;
    if spec.out == Container::M4a && spec.inputs.iter().any(is_video) {
        return Some("M4A holds audio only".into());
    }
    None
}

/// Why a stream cannot be read where it sits now, if it cannot.
fn unreadable(kind: OpKind, stream: &StreamDesc) -> Option<String> {
    match stream.container {
        Some(Container::Mp4 | Container::M4a) => None,
        // The pieces of a stream, or one file of it. A merge gets its
        // streams joined first, and they are MP4 then.
        Some(Container::Ts) => match kind {
            OpKind::JoinSegments | OpKind::Remux => match stream.video_codec() {
                Some(VideoCodec::Av1) => Some("Can't copy AV1 video out of MPEG-TS yet".into()),
                _ => None,
            },
            OpKind::ExtractAudio => Some("Can't take the audio out of MPEG-TS yet".into()),
            _ => Some("Can't merge MPEG-TS files yet".into()),
        },
        // A raw AAC file holds one track of sound and is a whole file.
        Some(Container::Aac) if matches!(kind, OpKind::ExtractAudio | OpKind::Remux) => None,
        Some(Container::Ogg) if kind == OpKind::JoinSegments => {
            Some("Can't join pieces of Ogg yet".into())
        }
        // Opus is taken out of them and nothing else.
        Some(from @ (Container::WebM | Container::Mkv | Container::Ogg)) => {
            let is_opus = stream.audio_codec() == Some(AudioCodec::Opus);
            (!is_opus).then(|| format!("Can't put {from} into an MP4 yet"))
        }
        Some(other) => Some(format!("Can't read {other} yet")),
        None => Some("The container of the input is not known".into()),
    }
}

/// Why a stream cannot be copied into an MP4 or M4A file, if it cannot.
fn uncopyable(stream: &StreamDesc, out: Container) -> Option<String> {
    let is_mp4 = matches!(stream.container, Some(Container::Mp4 | Container::M4a));
    match stream.kind() {
        StreamKind::Video => match stream.video_codec() {
            Some(VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Av1) => None,
            Some(other) => Some(format!("Can't copy {other} video yet")),
            None => Some("The video codec is not known".into()),
        },
        StreamKind::Audio => match stream.audio_codec() {
            Some(AudioCodec::Aac) => None,
            // Few of the players that open an M4A know it there.
            Some(AudioCodec::Opus) if !is_mp4 => {
                (out == Container::M4a).then(|| "M4A can't hold Opus".into())
            }
            Some(other) => Some(format!("Can't copy {other} audio yet")),
            None => Some("The audio codec is not known".into()),
        },
        StreamKind::Subtitle => Some("Can't put subtitles into a file yet".into()),
    }
}

#[cfg(test)]
mod tests {
    use allmedia_media::{AudioTarget, SubtitleFormat};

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

    fn spec(kind: OpKind, inputs: Vec<StreamDesc>, out: Container) -> OpSpec {
        OpSpec::new(kind, inputs, out)
    }

    fn reason(spec: &OpSpec) -> String {
        match supports(spec) {
            Support::Yes => panic!("{spec} is supported"),
            Support::No { reason } => reason,
        }
    }

    #[test]
    fn the_mp4_merges_are_taken() {
        for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
            let merge = spec(
                OpKind::Merge,
                vec![video(codec, Container::Mp4), aac()],
                Container::Mp4,
            );
            assert_eq!(supports(&merge), Support::Yes, "{merge}");
        }
        // The audio may sit in a file named .mp4 as well.
        let merge = spec(
            OpKind::Merge,
            vec![h264(), audio(AudioCodec::Aac, Container::Mp4)],
            Container::Mp4,
        );
        assert_eq!(supports(&merge), Support::Yes);
    }

    #[test]
    fn joins_and_remuxes_into_mp4_are_taken() {
        for kind in [OpKind::JoinSegments, OpKind::Remux] {
            let both = spec(kind, vec![h264(), aac()], Container::Mp4);
            assert_eq!(supports(&both), Support::Yes, "{both}");
            let video_only = spec(kind, vec![h264()], Container::Mp4);
            assert_eq!(supports(&video_only), Support::Yes, "{video_only}");
            let audio_only = spec(kind, vec![aac()], Container::M4a);
            assert_eq!(supports(&audio_only), Support::Yes, "{audio_only}");
            let audio_as_mp4 = spec(kind, vec![aac()], Container::Mp4);
            assert_eq!(supports(&audio_as_mp4), Support::Yes, "{audio_as_mp4}");
        }
    }

    #[test]
    fn copying_the_audio_out_is_taken() {
        let from_both = spec(OpKind::ExtractAudio, vec![h264(), aac()], Container::M4a);
        assert_eq!(supports(&from_both), Support::Yes);
        let from_audio = spec(OpKind::ExtractAudio, vec![aac()], Container::M4a);
        assert_eq!(supports(&from_audio), Support::Yes);
        // The video is read past, so its codec does not matter.
        let past_vp9 = spec(
            OpKind::ExtractAudio,
            vec![video(VideoCodec::Vp9, Container::Mp4), aac()],
            Container::M4a,
        );
        assert_eq!(supports(&past_vp9), Support::Yes);
        let unknown_video = spec(
            OpKind::ExtractAudio,
            vec![StreamDesc::video(None).in_container(Container::Mp4), aac()],
            Container::M4a,
        );
        assert_eq!(supports(&unknown_video), Support::Yes);
    }

    #[test]
    fn webm_goes_into_its_own_family_and_not_into_an_mp4() {
        let merge = spec(
            OpKind::Merge,
            vec![
                video(VideoCodec::Vp9, Container::WebM),
                audio(AudioCodec::Opus, Container::WebM),
            ],
            Container::WebM,
        );
        assert_eq!(supports(&merge), Support::Yes);
        // Into MP4 the same streams fail on where they are read from.
        let mut into_mp4 = merge;
        into_mp4.out = Container::Mp4;
        assert_eq!(reason(&into_mp4), "Can't put WebM into an MP4 yet");
        let mkv = spec(OpKind::Remux, vec![h264(), aac()], Container::Mkv);
        assert_eq!(supports(&mkv), Support::Yes);
        let webm = spec(OpKind::Remux, vec![h264(), aac()], Container::WebM);
        assert_eq!(reason(&webm), "WebM can't hold H.264");
        let ogg = spec(OpKind::Remux, vec![aac()], Container::Ogg);
        assert_eq!(reason(&ogg), "Can't put M4A into Ogg yet");
    }

    #[test]
    fn opus_goes_into_an_mp4_and_not_into_an_m4a() {
        for from in [Container::WebM, Container::Mkv, Container::Ogg] {
            let opus = || audio(AudioCodec::Opus, from);
            let merge = spec(OpKind::Merge, vec![h264(), opus()], Container::Mp4);
            assert_eq!(supports(&merge), Support::Yes);
            let alone = spec(OpKind::Remux, vec![opus()], Container::Mp4);
            assert_eq!(supports(&alone), Support::Yes);
            let m4a = spec(OpKind::ExtractAudio, vec![opus()], Container::M4a);
            assert_eq!(reason(&m4a), "M4A can't hold Opus");
        }
        let in_ogg = vec![audio(AudioCodec::Opus, Container::Ogg)];
        let pieces = spec(OpKind::JoinSegments, in_ogg, Container::Mp4);
        assert_eq!(reason(&pieces), "Can't join pieces of Ogg yet");
        let in_mp4 = vec![audio(AudioCodec::Opus, Container::Mp4)];
        let remux = spec(OpKind::Remux, in_mp4, Container::Mp4);
        assert_eq!(reason(&remux), "Can't copy Opus audio yet");
        let vorbis = vec![h264(), audio(AudioCodec::Vorbis, Container::WebM)];
        let merge = spec(OpKind::Merge, vorbis, Container::Mp4);
        assert_eq!(reason(&merge), "Can't put WebM into an MP4 yet");
    }

    #[test]
    fn aac_becomes_mp3_and_raw_aac() {
        let to_mp3 = |streams| {
            spec(OpKind::ExtractAudio, streams, Container::Mp3)
                .converting_to(AudioTarget::new(AudioCodec::Mp3))
        };
        for container in [
            Container::Mp4,
            Container::M4a,
            Container::Ts,
            Container::Aac,
        ] {
            let streams = vec![h264(), audio(AudioCodec::Aac, container)];
            assert_eq!(supports(&to_mp3(streams.clone())), Support::Yes);
            let raw = spec(OpKind::ExtractAudio, streams, Container::Aac);
            assert_eq!(supports(&raw), Support::Yes, "{container}");
        }
        // A file that is MP3 already.
        let mp3 = vec![audio(AudioCodec::Mp3, Container::Mp3)];
        assert_eq!(supports(&to_mp3(mp3.clone())), Support::Yes);
        let copy = spec(OpKind::ExtractAudio, mp3, Container::Mp3);
        assert_eq!(supports(&copy), Support::Yes);
        // And a raw file goes into an M4A.
        for kind in [OpKind::ExtractAudio, OpKind::Remux] {
            let raw = vec![audio(AudioCodec::Aac, Container::Aac)];
            assert_eq!(supports(&spec(kind, raw, Container::M4a)), Support::Yes);
        }
    }

    #[test]
    fn a_conversion_is_refused_in_words() {
        let convert = |codec, container, out, target| {
            let streams = vec![audio(codec, container)];
            reason(&spec(OpKind::ExtractAudio, streams, out).converting_to(target))
        };
        let mp3 = AudioTarget::new(AudioCodec::Mp3);
        let (mp4, to_mp3) = (Container::Mp4, Container::Mp3);
        assert_eq!(
            convert(
                AudioCodec::Opus,
                mp4,
                Container::M4a,
                AudioTarget::new(AudioCodec::Aac)
            ),
            "Can't convert audio to AAC yet"
        );
        assert_eq!(
            convert(AudioCodec::Aac, mp4, mp4, mp3),
            "Can't put MP3 audio into MP4 files yet"
        );
        assert_eq!(
            convert(AudioCodec::Aac, mp4, to_mp3, mp3.at_kbps(24)),
            "MP3 is made at 32 to 320 kbit/s, not 24"
        );
        assert_eq!(
            convert(AudioCodec::Opus, mp4, to_mp3, mp3),
            "Can't convert Opus audio yet"
        );
        assert_eq!(
            convert(AudioCodec::Aac, Container::Mkv, to_mp3, mp3),
            "Can't read AAC audio from MKV yet"
        );
        // MP3 as it is comes out of an MP3 file only.
        let copy = |codec, container, out| {
            reason(&spec(
                OpKind::ExtractAudio,
                vec![audio(codec, container)],
                out,
            ))
        };
        assert_eq!(
            copy(AudioCodec::Mp3, mp4, to_mp3),
            "Can't read MP3 audio from MP4 yet"
        );
        assert_eq!(
            copy(AudioCodec::Aac, mp4, to_mp3),
            "MP3 files can't hold AAC audio"
        );
        assert_eq!(
            copy(AudioCodec::Mp3, to_mp3, Container::Aac),
            "AAC files can't hold MP3 audio"
        );
        // What is not known is not promised.
        let silent = spec(OpKind::ExtractAudio, vec![h264()], Container::Aac);
        assert_eq!(reason(&silent), "The input has no audio");
        let bare = spec(
            OpKind::ExtractAudio,
            vec![StreamDesc::audio(AudioCodec::Aac)],
            Container::Aac,
        );
        assert_eq!(reason(&bare), "The container of the input is not known");
    }

    #[test]
    fn a_transport_stream_is_joined_and_remuxed_and_no_more() {
        let ts = |codec: StreamDesc| codec.in_container(Container::Ts);
        let hevc = || video(VideoCodec::Hevc, Container::Ts);
        for kind in [OpKind::JoinSegments, OpKind::Remux] {
            for (streams, out) in [
                (vec![ts(h264()), ts(aac())], Container::Mp4),
                (vec![hevc(), ts(aac())], Container::Mp4),
                (vec![hevc()], Container::Mp4),
                (vec![ts(aac())], Container::Mp4),
                (vec![ts(aac())], Container::M4a),
            ] {
                let spec = spec(kind, streams, out);
                assert_eq!(supports(&spec), Support::Yes, "{spec}");
            }
        }
        let no = |kind, streams, out| reason(&spec(kind, streams, out));
        let (join, mp4, m4a) = (OpKind::JoinSegments, Container::Mp4, Container::M4a);
        assert_eq!(
            no(join, vec![video(VideoCodec::Av1, Container::Ts)], mp4),
            "Can't copy AV1 video out of MPEG-TS yet"
        );
        assert_eq!(
            no(join, vec![audio(AudioCodec::Mp3, Container::Ts)], m4a),
            "Can't copy MP3 audio yet"
        );
        assert_eq!(
            no(OpKind::Merge, vec![ts(h264()), aac()], mp4),
            "Can't merge MPEG-TS files yet"
        );
        assert_eq!(
            no(OpKind::ExtractAudio, vec![ts(h264()), ts(aac())], m4a),
            "Can't take the audio out of MPEG-TS yet"
        );
    }

    #[test]
    fn codecs_that_are_not_copied_are_named() {
        let vp9 = spec(
            OpKind::Merge,
            vec![video(VideoCodec::Vp9, Container::Mp4), aac()],
            Container::Mp4,
        );
        assert_eq!(reason(&vp9), "Can't copy VP9 video yet");
        let opus = spec(
            OpKind::Merge,
            vec![h264(), audio(AudioCodec::Opus, Container::Mp4)],
            Container::Mp4,
        );
        assert_eq!(reason(&opus), "Can't copy Opus audio yet");
        let mp3 = spec(
            OpKind::Remux,
            vec![audio(AudioCodec::Mp3, Container::Mp4)],
            Container::Mp4,
        );
        assert_eq!(reason(&mp3), "Can't copy MP3 audio yet");
        let opus_out = spec(
            OpKind::ExtractAudio,
            vec![h264(), audio(AudioCodec::Opus, Container::Mp4)],
            Container::M4a,
        );
        assert_eq!(reason(&opus_out), "Can't copy Opus audio yet");
    }

    #[test]
    fn what_is_not_known_is_not_promised() {
        let no_codec = spec(
            OpKind::Remux,
            vec![StreamDesc::video(None).in_container(Container::Mp4)],
            Container::Mp4,
        );
        assert_eq!(reason(&no_codec), "The video codec is not known");
        let no_audio_codec = spec(
            OpKind::Merge,
            vec![h264(), StreamDesc::audio(None).in_container(Container::M4a)],
            Container::Mp4,
        );
        assert_eq!(reason(&no_audio_codec), "The audio codec is not known");
        // An HLS or DASH format says nothing about its pieces until the
        // playlist has been read.
        let no_container = spec(
            OpKind::JoinSegments,
            vec![StreamDesc::video(VideoCodec::H264)],
            Container::Mp4,
        );
        assert_eq!(
            reason(&no_container),
            "The container of the input is not known"
        );
        let nothing = spec(OpKind::JoinSegments, vec![], Container::Mp4);
        assert_eq!(reason(&nothing), "The streams of the input are not known");
    }

    #[test]
    fn tags_and_covers_go_into_mp4_and_mp3_files() {
        let strange = video(VideoCodec::Vp9, Container::Mp4);
        for tag in [
            spec(OpKind::Tag, vec![aac()], Container::M4a),
            spec(OpKind::Tag, vec![h264(), aac()], Container::Mp4),
            spec(OpKind::Tag, vec![strange], Container::Mp4),
        ] {
            assert_eq!(supports(&tag), Support::Yes, "{tag}");
            assert_eq!(supports(&tag.with_cover()), Support::Yes);
        }
        let mp3 = audio(AudioCodec::Mp3, Container::Mp3);
        let tag = spec(OpKind::Tag, vec![mp3.clone()], Container::Mp3);
        assert_eq!(supports(&tag.with_cover()), Support::Yes);
        let refused = |streams, out| reason(&spec(OpKind::Tag, streams, out));
        for (stream, out) in [(mp3, Container::M4a), (aac(), Container::Mp3)] {
            assert_eq!(
                refused(vec![stream], out),
                "Can't change the container and the tags at once"
            );
        }
        let webm = vec![video(VideoCodec::Vp9, Container::WebM)];
        assert_eq!(
            refused(webm.clone(), Container::WebM),
            "Can't write tags into WebM yet"
        );
        assert_eq!(
            refused(webm, Container::Mp4),
            "Can't change the container and the tags at once"
        );
        assert_eq!(
            refused(vec![h264(), aac()], Container::M4a),
            "M4A holds audio only"
        );
        assert_eq!(
            refused(vec![], Container::Mp4),
            "The streams of the input are not known"
        );
    }

    #[test]
    fn subtitles_are_refused_in_words() {
        let subtitled = spec(
            OpKind::Merge,
            vec![h264(), aac(), StreamDesc::subtitle(SubtitleFormat::WebVtt)],
            Container::Mp4,
        );
        assert_eq!(reason(&subtitled), "Can't put subtitles into a file yet");
    }

    #[test]
    fn shapes_outside_the_tested_ones_are_refused() {
        let two_audio = spec(OpKind::Merge, vec![h264(), aac(), aac()], Container::Mp4);
        assert_eq!(
            reason(&two_audio),
            "Can't put more than one audio track in a file yet"
        );
        let two_video = spec(OpKind::Remux, vec![h264(), h264()], Container::Mp4);
        assert_eq!(
            reason(&two_video),
            "Can't put more than one video track in a file yet"
        );
        let video_alone = spec(OpKind::Merge, vec![h264()], Container::Mp4);
        assert_eq!(
            reason(&video_alone),
            "A merge takes one video and one audio stream"
        );
        let video_as_m4a = spec(OpKind::Remux, vec![h264(), aac()], Container::M4a);
        assert_eq!(reason(&video_as_m4a), "M4A holds audio only");
        let audio_as_mp4 = spec(OpKind::ExtractAudio, vec![h264(), aac()], Container::Mp4);
        assert_eq!(reason(&audio_as_mp4), "Audio alone is written as M4A");
        let raw = spec(OpKind::Remux, vec![aac()], Container::Aac);
        assert_eq!(reason(&raw), "Can't write AAC yet");
        let silent = spec(OpKind::ExtractAudio, vec![h264()], Container::M4a);
        assert_eq!(reason(&silent), "The input has no audio");
    }

    #[test]
    fn reasons_are_short_and_have_no_full_stop() {
        let refused = [
            spec(OpKind::Tag, vec![aac()], Container::Mkv),
            spec(OpKind::Remux, vec![h264()], Container::WebM),
            spec(
                OpKind::ExtractAudio,
                vec![aac().in_container(Container::Ts)],
                Container::M4a,
            ),
            spec(
                OpKind::Remux,
                vec![video(VideoCodec::Av1, Container::Ts)],
                Container::Mp4,
            ),
            spec(OpKind::Merge, vec![h264()], Container::Mp4),
            spec(OpKind::JoinSegments, vec![], Container::Mp4),
        ];
        for spec in refused {
            let reason = reason(&spec);
            assert!(!reason.ends_with('.'), "{reason}");
            assert!(reason.len() <= 60, "{reason}");
            assert!(reason.starts_with(char::is_uppercase), "{reason}");
        }
    }
}
