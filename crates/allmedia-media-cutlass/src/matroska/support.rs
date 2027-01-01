//! What is taken of the operations that end in a WebM or MKV file.
//!
//! The rules of [`crate::support`] hold here as well: no file is opened, and
//! the reasons are short, in plain words and without a full stop.

use allmedia_media::{AudioCodec, Codec, Container, OpKind, OpSpec, StreamDesc, StreamKind};

use super::names;

/// Why an operation into WebM or MKV is not taken, or `None` when it is. Tags
/// and conversions have been refused before this is asked.
pub(crate) fn refusal(spec: &OpSpec) -> Option<String> {
    let of = |kind| spec.inputs.iter().filter(move |s| s.kind() == kind);
    if of(StreamKind::Subtitle).next().is_some() {
        return Some("Can't put subtitles into a file yet".into());
    }
    if spec.inputs.is_empty() {
        return Some("The streams of the input are not known".into());
    }
    let unreadable = |stream: &StreamDesc| unreadable(spec.kind, stream);
    if let Some(reason) = spec.inputs.iter().find_map(unreadable) {
        return Some(reason);
    }
    let uncopyable = |stream: &StreamDesc| uncopyable(spec.out, stream);
    let videos = of(StreamKind::Video).count();
    let audios = of(StreamKind::Audio).count();
    match spec.kind {
        OpKind::ExtractAudio => match of(StreamKind::Audio).next() {
            // Only the first is taken, and the video is read past.
            Some(audio) => uncopyable(audio),
            None => Some("The input has no audio".into()),
        },
        _ => {
            if let Some(reason) = spec.inputs.iter().find_map(uncopyable) {
                Some(reason)
            } else if videos > 1 {
                Some("Can't put more than one video track in a file yet".into())
            } else if audios > 1 {
                Some("Can't put more than one audio track in a file yet".into())
            } else if spec.kind == OpKind::Merge && (videos, audios) != (1, 1) {
                Some("A merge takes one video and one audio stream".into())
            } else {
                None
            }
        }
    }
}

/// Why a stream cannot be read where it sits now, if it cannot.
fn unreadable(kind: OpKind, stream: &StreamDesc) -> Option<String> {
    match stream.container {
        Some(Container::WebM | Container::Mkv) => None,
        Some(from @ (Container::Mp4 | Container::M4a)) => match (kind, stream.codec) {
            (OpKind::JoinSegments, _) => Some("Can't join MP4 pieces into MKV or WebM yet".into()),
            // Matroska keeps these in another form than MP4 does.
            (_, codec) if is_webm_only(codec) => {
                Some(format!("Can't copy {codec} out of {from} yet"))
            }
            _ => None,
        },
        Some(Container::Ogg) if stream.audio_codec() == Some(AudioCodec::Opus) => {
            (kind == OpKind::JoinSegments).then(|| "Can't join pieces of Ogg yet".into())
        }
        Some(other) => Some(format!("Can't put {other} into MKV or WebM yet")),
        None => Some("The container of the input is not known".into()),
    }
}

/// Whether the reader of MP4 files knows nothing of the codec.
fn is_webm_only(codec: Codec) -> bool {
    use allmedia_media::{AudioCodec::*, VideoCodec::*};
    matches!(
        codec,
        Codec::Video(Some(Vp9)) | Codec::Audio(Some(Opus | Vorbis))
    )
}

/// Why a stream cannot be copied into a file of the kind `out`, if it cannot.
///
/// The pipeline has no name for VP8, so it is a video codec that is not
/// known. In a WebM file a codec that is not known can only be one that WebM
/// has, and all of those are copied.
fn uncopyable(out: Container, stream: &StreamDesc) -> Option<String> {
    let codec = stream.codec;
    if matches!(codec, Codec::Video(None) | Codec::Audio(None)) {
        return (stream.container != Some(Container::WebM))
            .then(|| format!("The {} codec is not known", names::kind(stream.kind())));
    }
    if names::may_hold(out, codec) {
        return None;
    }
    Some(if names::may_hold(Container::Mkv, codec) {
        format!("{out} can't hold {codec}")
    } else {
        format!("Can't copy {codec} yet")
    })
}

#[cfg(test)]
mod tests {
    use allmedia_media::{SubtitleFormat, VideoCodec};

    use super::*;

    fn stream(codec: impl Into<Codec>, container: Container) -> StreamDesc {
        StreamDesc::new(codec.into()).in_container(container)
    }

    fn vp9() -> StreamDesc {
        stream(VideoCodec::Vp9, Container::WebM)
    }

    fn opus() -> StreamDesc {
        stream(AudioCodec::Opus, Container::WebM)
    }

    fn h264() -> StreamDesc {
        stream(VideoCodec::H264, Container::Mp4)
    }

    fn answer(kind: OpKind, inputs: Vec<StreamDesc>, out: Container) -> Option<String> {
        refusal(&OpSpec::new(kind, inputs, out))
    }

    #[test]
    fn what_webm_holds_goes_into_both() {
        let vp8 = || StreamDesc::video(None).in_container(Container::WebM);
        for out in [Container::WebM, Container::Mkv] {
            for video in [vp9(), vp8(), stream(VideoCodec::Av1, Container::Mkv)] {
                for audio in [opus(), stream(AudioCodec::Vorbis, Container::WebM)] {
                    let both = vec![video.clone(), audio];
                    for kind in [OpKind::Merge, OpKind::Remux, OpKind::JoinSegments] {
                        assert_eq!(answer(kind, both.clone(), out), None, "{both:?}");
                    }
                    assert_eq!(answer(OpKind::ExtractAudio, both, out), None);
                }
            }
        }
    }

    #[test]
    fn what_mp4_holds_goes_into_mkv_alone() {
        let aac = || stream(AudioCodec::Aac, Container::M4a);
        for pair in [
            vec![h264(), opus()],
            vec![vp9(), aac()],
            vec![h264(), aac()],
        ] {
            assert_eq!(answer(OpKind::Merge, pair, Container::Mkv), None);
        }
        let no = |inputs| answer(OpKind::Merge, inputs, Container::WebM).expect("refused");
        assert_eq!(no(vec![h264(), opus()]), "WebM can't hold H.264");
        assert_eq!(no(vec![vp9(), aac()]), "WebM can't hold AAC");
        // Its AV1 can.
        let av1 = stream(VideoCodec::Av1, Container::Mp4);
        assert_eq!(
            answer(OpKind::Merge, vec![av1, opus()], Container::WebM),
            None
        );
    }

    #[test]
    fn the_rest_is_refused_in_words() {
        let mkv = |kind, inputs| answer(kind, inputs, Container::Mkv).expect("refused");
        let mp3 = stream(AudioCodec::Mp3, Container::Mkv);
        let unknown = StreamDesc::video(None).in_container(Container::Mkv);
        let reasons = [
            (mkv(OpKind::Remux, vec![vp9(), mp3]), "Can't copy MP3 yet"),
            (
                mkv(OpKind::Remux, vec![unknown]),
                "The video codec is not known",
            ),
            (
                mkv(OpKind::Remux, vec![StreamDesc::video(VideoCodec::Vp9)]),
                "The container of the input is not known",
            ),
            (
                mkv(OpKind::JoinSegments, vec![h264()]),
                "Can't join MP4 pieces into MKV or WebM yet",
            ),
            (
                mkv(
                    OpKind::Merge,
                    vec![stream(VideoCodec::Vp9, Container::Mp4), opus()],
                ),
                "Can't copy VP9 out of MP4 yet",
            ),
            (
                mkv(OpKind::Remux, vec![stream(VideoCodec::H264, Container::Ts)]),
                "Can't put MPEG-TS into MKV or WebM yet",
            ),
            (
                mkv(OpKind::Merge, vec![vp9()]),
                "A merge takes one video and one audio stream",
            ),
            (
                mkv(OpKind::Remux, vec![vp9(), opus(), opus()]),
                "Can't put more than one audio track in a file yet",
            ),
            (
                mkv(OpKind::Remux, vec![vp9(), vp9()]),
                "Can't put more than one video track in a file yet",
            ),
            (
                mkv(
                    OpKind::Remux,
                    vec![vp9(), StreamDesc::subtitle(SubtitleFormat::WebVtt)],
                ),
                "Can't put subtitles into a file yet",
            ),
            (
                mkv(OpKind::ExtractAudio, vec![vp9()]),
                "The input has no audio",
            ),
            (
                mkv(OpKind::JoinSegments, vec![]),
                "The streams of the input are not known",
            ),
        ];
        for (reason, wanted) in reasons {
            assert_eq!(reason, wanted);
            assert!(reason.len() <= 60 && !reason.ends_with('.'), "{reason}");
        }
    }
}
