//! What the backend says it takes, asked the way the pipeline asks: through
//! the public trait and through a router that has only this backend.

mod support;

use std::{fs, sync::Arc};

use allmedia_media::{
    AudioCodec, AudioTarget, Container, Input, MediaBackend, MediaError, MediaOp, MediaRouter,
    NoProgress, OpKind, OpSpec, Output, StreamDesc, SubtitleFormat, Support, Tags, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;

use support::{aac, h264, place};

fn router() -> MediaRouter {
    MediaRouter::new(vec![Arc::new(CutlassBackend::new())])
}

fn video(codec: VideoCodec, container: Container) -> StreamDesc {
    StreamDesc::video(codec).in_container(container)
}

fn audio(codec: AudioCodec, container: Container) -> StreamDesc {
    StreamDesc::audio(codec).in_container(container)
}

fn reason(spec: &OpSpec) -> String {
    match CutlassBackend::new().supports(spec) {
        Support::Yes => panic!("{spec} is supported"),
        Support::No { reason } => reason,
    }
}

#[test]
fn it_is_called_cutlass() {
    assert_eq!(CutlassBackend::new().name(), "cutlass");
    assert_eq!(router().names(), ["cutlass"]);
}

#[test]
fn it_says_yes_to_what_it_does() {
    let (mp4, m4a, ts) = (Container::Mp4, Container::M4a, Container::Ts);
    let (webm, ogg) = (Container::WebM, Container::Ogg);
    let opus = |container| audio(AudioCodec::Opus, container);
    let yes = [
        OpSpec::new(OpKind::Merge, vec![h264(mp4), aac(m4a)], mp4),
        OpSpec::new(
            OpKind::Merge,
            vec![video(VideoCodec::Hevc, mp4), aac(m4a)],
            mp4,
        ),
        OpSpec::new(
            OpKind::Merge,
            vec![video(VideoCodec::Av1, mp4), aac(mp4)],
            mp4,
        ),
        OpSpec::new(OpKind::JoinSegments, vec![h264(mp4), aac(mp4)], mp4),
        OpSpec::new(OpKind::JoinSegments, vec![h264(mp4)], mp4),
        OpSpec::new(OpKind::JoinSegments, vec![aac(mp4)], m4a),
        OpSpec::new(OpKind::JoinSegments, vec![h264(ts), aac(ts)], mp4),
        OpSpec::new(
            OpKind::JoinSegments,
            vec![video(VideoCodec::Hevc, ts), aac(ts)],
            mp4,
        ),
        OpSpec::new(OpKind::JoinSegments, vec![aac(ts)], m4a),
        OpSpec::new(OpKind::Remux, vec![h264(ts), aac(ts)], mp4),
        OpSpec::new(OpKind::Remux, vec![h264(mp4), aac(mp4)], mp4),
        OpSpec::new(OpKind::Remux, vec![aac(m4a)], m4a),
        OpSpec::new(OpKind::ExtractAudio, vec![h264(mp4), aac(mp4)], m4a),
        OpSpec::new(OpKind::ExtractAudio, vec![aac(m4a)], m4a),
        OpSpec::new(OpKind::Tag, vec![aac(m4a)], m4a),
        OpSpec::new(OpKind::Merge, vec![h264(mp4), opus(webm)], mp4),
        OpSpec::new(OpKind::Merge, vec![h264(mp4), opus(ogg)], mp4),
        OpSpec::new(
            OpKind::ExtractAudio,
            vec![video(VideoCodec::Vp9, webm), opus(webm)],
            ogg,
        ),
        OpSpec::new(OpKind::Remux, vec![opus(webm)], mp4),
        OpSpec::new(OpKind::Remux, vec![opus(ogg)], webm),
        OpSpec::new(OpKind::Remux, vec![opus(ogg)], Container::Mkv),
        OpSpec::new(OpKind::JoinSegments, vec![opus(webm)], ogg),
        OpSpec::new(OpKind::Tag, vec![h264(mp4), aac(mp4)], mp4).with_cover(),
        OpSpec::new(
            OpKind::ExtractAudio,
            vec![h264(mp4), aac(mp4)],
            Container::Aac,
        ),
        OpSpec::new(
            OpKind::ExtractAudio,
            vec![h264(mp4), aac(mp4)],
            Container::Mp3,
        )
        .converting_to(AudioTarget::new(AudioCodec::Mp3).at_kbps(192)),
    ];
    for spec in yes {
        assert_eq!(
            CutlassBackend::new().supports(&spec),
            Support::Yes,
            "{spec}"
        );
    }
}

#[test]
fn it_gives_a_readable_reason_for_what_it_does_not_do() {
    let (mp4, m4a, webm, ts) = (
        Container::Mp4,
        Container::M4a,
        Container::WebM,
        Container::Ts,
    );
    let vp9_opus = OpSpec::new(
        OpKind::Merge,
        vec![video(VideoCodec::Vp9, webm), audio(AudioCodec::Opus, webm)],
        mp4,
    );
    assert_eq!(reason(&vp9_opus), "Can't put WebM into an MP4 yet");

    let to_opus = OpSpec::new(
        OpKind::ExtractAudio,
        vec![h264(mp4), aac(mp4)],
        Container::Ogg,
    )
    .converting_to(AudioTarget::new(AudioCodec::Opus).at_kbps(128));
    assert_eq!(reason(&to_opus), "Can't convert audio to Opus yet");

    let ts_merge = OpSpec::new(OpKind::Merge, vec![h264(ts), aac(ts)], mp4);
    assert_eq!(reason(&ts_merge), "Can't merge MPEG-TS files yet");
    let ts_audio = OpSpec::new(OpKind::ExtractAudio, vec![h264(ts), aac(ts)], m4a);
    assert_eq!(reason(&ts_audio), "Can't take the audio out of MPEG-TS yet");

    let opus_in_mp4 = OpSpec::new(
        OpKind::Merge,
        vec![h264(mp4), audio(AudioCodec::Opus, mp4)],
        mp4,
    );
    assert_eq!(reason(&opus_in_mp4), "Can't copy Opus audio yet");

    let opus_in_m4a = OpSpec::new(
        OpKind::ExtractAudio,
        vec![audio(AudioCodec::Opus, webm)],
        m4a,
    );
    assert_eq!(reason(&opus_in_m4a), "M4A can't hold Opus");
    let vorbis = OpSpec::new(
        OpKind::ExtractAudio,
        vec![audio(AudioCodec::Vorbis, webm)],
        Container::Ogg,
    );
    assert_eq!(reason(&vorbis), "Can't copy Vorbis audio into Ogg yet");

    let tag = OpSpec::new(OpKind::Tag, vec![audio(AudioCodec::Opus, webm)], webm);
    assert_eq!(reason(&tag), "Can't write tags into WebM yet");

    let subtitled = OpSpec::new(
        OpKind::Merge,
        vec![
            h264(mp4),
            aac(m4a),
            StreamDesc::subtitle(SubtitleFormat::WebVtt),
        ],
        mp4,
    );
    assert_eq!(reason(&subtitled), "Can't put subtitles into a file yet");
}

#[test]
fn a_router_with_only_this_backend_plans_the_mp4_merge_on_it() {
    let router = router();
    let merge = OpSpec::new(
        OpKind::Merge,
        vec![h264(Container::Mp4), aac(Container::M4a)],
        Container::Mp4,
    );
    let planned = router.plan(&merge).expect("the merge is planned");
    assert_eq!(planned.name(), "cutlass");
    assert_eq!(router.survey(&merge), [("cutlass", Support::Yes)]);

    // And it carries the reason out when nothing can do the work.
    let webm = OpSpec::new(
        OpKind::Merge,
        vec![
            video(VideoCodec::Vp9, Container::WebM),
            audio(AudioCodec::Opus, Container::WebM),
        ],
        Container::Mp4,
    );
    let refused = router.plan(&webm).err().expect("it is refused");
    assert_eq!(refused.refusals.len(), 1);
    assert_eq!(refused.refusals[0].backend, "cutlass");
    assert_eq!(refused.refusals[0].reason, "Can't put WebM into an MP4 yet");
}

#[test]
fn the_router_runs_the_merge_on_it() {
    let dir = support::scratch("router-merge");
    let op = MediaOp::Merge {
        video: Input::new(
            place("h264.mp4", &dir).expect("place"),
            vec![h264(Container::Mp4)],
        ),
        audio: vec![Input::new(
            place("aac.m4a", &dir).expect("place"),
            vec![aac(Container::M4a)],
        )],
        subtitles: vec![],
        out: Output::new(dir.join("merged.mp4"), Container::Mp4),
    };
    let output =
        support::block_on(router().run(op, &NoProgress, allmedia_media::CancelToken::new()))
            .expect("merged");
    assert_eq!(output.path, dir.join("merged.mp4"));
    assert_eq!(output.container, Container::Mp4);
    assert_eq!(
        output.streams,
        [h264(Container::Mp4), aac(Container::Mp4)],
        "what was written, in the container it was written to"
    );
    let movie = support::read(&output.path).expect("read back");
    assert_eq!(movie.tracks.len(), 2);
    assert_eq!(
        support::listing(&dir),
        ["aac.m4a", "h264.mp4", "merged.mp4"]
    );
}

#[test]
fn asked_directly_for_what_it_refuses_it_refuses_again() {
    let dir = support::scratch("direct-refusal");
    fs::write(dir.join("in.webm"), b"not read").expect("write");
    let webm = Container::WebM;
    let remux = MediaOp::Remux {
        input: Input::new(
            dir.join("in.webm"),
            vec![video(VideoCodec::Vp9, webm), audio(AudioCodec::Opus, webm)],
        ),
        out: Output::new(dir.join("out.mp4"), Container::Mp4),
    };
    let error = support::run(remux).expect_err("refused");
    let MediaError::Unsupported(refused) = &error else {
        panic!("expected a refusal, got {error:?}");
    };
    assert_eq!(refused.backends, ["cutlass"]);
    assert_eq!(refused.refusals[0].reason, "Can't put WebM into an MP4 yet");
    assert_eq!(
        error.to_string(),
        "the cutlass backend can't remux VP9 (WebM) + Opus (WebM) into MP4: Can't put WebM into an MP4 yet"
    );

    let tag = MediaOp::Tag {
        input: Input::new(dir.join("in.webm"), vec![audio(AudioCodec::Opus, webm)]),
        out: Output::new(dir.join("in.webm"), webm),
        tags: Tags::default(),
        cover: None,
    };
    let error = support::run(tag).expect_err("refused");
    assert!(
        matches!(&error, MediaError::Unsupported(refused)
            if refused.refusals[0].reason == "Can't write tags into WebM yet"),
        "{error:?}"
    );
    assert_eq!(support::listing(&dir), ["in.webm"]);
}
