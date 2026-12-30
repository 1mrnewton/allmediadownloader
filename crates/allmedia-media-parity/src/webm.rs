//! The jobs with WebM and Matroska files.

use allmedia_media::{
    AudioCodec::{Aac, Opus, Vorbis},
    Container::{M4a, Mkv, Mp4, WebM},
    StreamDesc,
    VideoCodec::{Av1, H264, Hevc, Vp9},
};

use crate::{
    compare::About,
    jobs::{Job, extract, join, merge, remux, stream},
    sources::{Made, PIECES},
};

/// ffmpeg and AAC in Matroska.
const HEARD: &str = "it has no word in the file for the silence that an encoder of AAC begins with, \
                     so that is heard, and the picture waits for it";

/// They come after those of `jobs::all`.
pub(crate) fn all() -> Vec<Job> {
    let vp9 = || stream(Vp9, WebM);
    let opus = || stream(Opus, WebM);
    // An operation has no name for VP8.
    let vp8 = StreamDesc::video(None).in_container(WebM);
    let h264 = || stream(H264, Mp4);
    let aac = || stream(Aac, Mp4);
    let pieces = |track: usize, numbers: &[usize]| -> Vec<String> {
        let numbers = numbers.iter();
        numbers.map(|n| format!("webm{track}-{n}.webm")).collect()
    };
    let every: Vec<usize> = (1..=PIECES).collect();

    vec![
        merge(
            "merge VP8 + Vorbis into WebM",
            ("vp8.webm", vp8),
            ("vorbis.webm", stream(Vorbis, WebM)),
            WebM,
        ),
        merge(
            "merge AV1 from WebM + Opus into WebM",
            ("av1.webm", stream(Av1, WebM)),
            ("opus.webm", opus()),
            WebM,
        )
        .needs(&[Made::Opus]),
        merge(
            "merge VP9 in HDR that is turned + Opus into WebM",
            ("rotated.webm", vp9()),
            ("opus.webm", opus()),
            WebM,
        )
        .needs(&[Made::Opus]),
        merge(
            "merge H.264 + Opus into MKV",
            ("h264.mp4", h264()),
            ("opus.webm", opus()),
            Mkv,
        )
        .needs(&[Made::Opus]),
        merge(
            "merge HEVC + Opus, in French, into MKV",
            ("hevc.mp4", stream(Hevc, Mp4)),
            ("opus.webm", opus().with_language("fr")),
            Mkv,
        )
        .needs(&[Made::Opus])
        .language("fra")
        .known_of_ffmpeg(
            &[About::Settings],
            "it takes the mark off the parameter sets of HEVC that says that there are no others \
             in the samples; a decoder reads the same sets",
        ),
        merge(
            "merge VP9 + AAC into MKV",
            ("vp9.webm", vp9()),
            ("aac.m4a", stream(Aac, M4a)),
            Mkv,
        )
        .needs(&[Made::Vp9])
        .known_of_ffmpeg(&[About::Hidden], HEARD),
        remux("remux WebM into MKV", "av.webm", vec![vp9(), opus()], Mkv)
            .picture("av.webm")
            .sound("av.webm"),
        remux(
            "remux VP9 in HDR10 into MKV",
            "hdr10.webm",
            vec![vp9()],
            Mkv,
        )
        .picture("hdr10.webm"),
        remux(
            "remux VP9 that is see-through into MKV",
            "alpha.webm",
            vec![vp9()],
            Mkv,
        )
        .picture("alpha.webm"),
        remux(
            "remux MKV into WebM",
            "vp9.mkv",
            vec![stream(Vp9, Mkv), stream(Opus, Mkv)],
            WebM,
        )
        .needs(&[Made::Mkv])
        .picture("vp9.mkv")
        .sound("vp9.mkv"),
        remux(
            "remux MKV with H.264 + AAC into MKV",
            "av.mkv",
            vec![stream(H264, Mkv), stream(Aac, Mkv)],
            Mkv,
        )
        .picture("av.mkv")
        .sound("av.mkv"),
        remux("remux MP4 into MKV", "av.mp4", vec![h264(), aac()], Mkv)
            .picture("av.mp4")
            .sound("av.mp4")
            .known_of_ffmpeg(&[About::Hidden], HEARD),
        remux(
            "remux MP4 whose picture is turned into MKV",
            "rotated.mp4",
            vec![h264(), aac()],
            Mkv,
        )
        .picture("rotated.mp4")
        .sound("rotated.mp4")
        .known_of_ffmpeg(&[About::Hidden], HEARD),
        remux(
            "remux MP4 whose picture is mirrored and turned into MKV",
            "transposed.mp4",
            vec![h264(), aac()],
            Mkv,
        )
        .needs(&[Made::Transposed])
        .picture("transposed.mp4")
        .sound("transposed.mp4")
        .known_of_ffmpeg(&[About::Hidden], HEARD),
        remux(
            "remux MP4 whose pixels are not square into MKV",
            "wide.mp4",
            vec![h264(), aac()],
            Mkv,
        )
        .needs(&[Made::Wide])
        .picture("wide.mp4")
        .sound("wide.mp4")
        .known_of_ffmpeg(&[About::Hidden], HEARD),
        extract(
            "extract Opus from WebM into WebM",
            "av.webm",
            vec![vp9(), opus()],
            WebM,
            None,
        ),
        extract(
            "extract AAC from MKV into MKV",
            "av.mkv",
            vec![stream(H264, Mkv), stream(Aac, Mkv)],
            Mkv,
            None,
        ),
        join(
            "join WebM pieces (picture) into WebM",
            "webm0-init.webm",
            pieces(0, &every),
            vec![vp9()],
            WebM,
        )
        .needs(&[Made::WebmDash])
        .picture("webm0.webm"),
        join(
            "join WebM pieces (picture) with one missing into WebM",
            "webm0-init.webm",
            pieces(0, &[1, 3]),
            vec![vp9()],
            WebM,
        )
        .needs(&[Made::WebmDash])
        .picture("webm0-hole.webm"),
        join(
            "join WebM pieces (sound) into WebM",
            "webm1-init.webm",
            pieces(1, &every),
            vec![opus()],
            WebM,
        )
        .needs(&[Made::WebmDash])
        .sound("webm1.webm"),
        Job {
            twice: true,
            ..join(
                "join WebM pieces whose clock starts again into WebM",
                "webm0-init.webm",
                pieces(0, &[every.clone(), every].concat()),
                vec![vp9()],
                WebM,
            )
            .needs(&[Made::WebmDash])
            .picture("webm0.webm")
            .known_of_ffmpeg(
                &[About::Times, About::Length],
                "it does not mend a clock that starts again in WebM, and squeezes all that \
                 follows into an instant",
            )
        },
    ]
}
