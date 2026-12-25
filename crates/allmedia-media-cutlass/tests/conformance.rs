//! The backend against the shared conformance harness.
//!
//! Each case runs through the harness's own steps (cancelled before the
//! start, an input missing, the real run with nothing left behind), and
//! then through the check written with it here: the output is read back
//! with Cutlass's reader and compared with the inputs, track by track and
//! sample by sample.

mod support;

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_media::{
    AudioCodec, AudioTarget, Container, Input, MediaBackend, MediaOp, MediaOutput, Output,
    StreamDesc, VideoCodec,
    conformance::{self, Case, Outcome},
};
use allmedia_media_cutlass::CutlassBackend;

use support::{INIT, Movie, SEGMENTS, Track, aac, fixture, h264, place, read, read_pieces};

/// Which track of a fixture an output track should match.
#[derive(Clone, Copy)]
enum From {
    Video(&'static str),
    Audio(&'static str),
    /// The video track of the HLS fixture's pieces, read as one stream.
    PiecesVideo,
    PiecesAudio,
}

/// Reads the fixtures an output was made from and compares.
fn holds(output: &MediaOutput, brand: &[u8; 4], tracks: &[From]) -> Result<(), String> {
    support::plain_layout(&output.path, brand)?;
    let got = read(&output.path)?;

    let pieces: Vec<PathBuf> = std::iter::once(INIT).chain(SEGMENTS).map(fixture).collect();
    let sources: Vec<Movie> = tracks
        .iter()
        .map(|from| match from {
            From::Video(name) | From::Audio(name) => read(&fixture(name)),
            From::PiecesVideo | From::PiecesAudio => read_pieces(&pieces),
        })
        .collect::<Result<_, _>>()?;
    let expected: Vec<&Track> = tracks
        .iter()
        .zip(&sources)
        .map(|(from, movie)| match from {
            From::Video(_) | From::PiecesVideo => movie.video(),
            From::Audio(_) | From::PiecesAudio => movie.audio(),
        })
        .collect();
    support::same_media(&got, &expected)?;

    // The file plays as long as its inputs did, within a frame.
    let length = expected
        .iter()
        .map(|track| track.ends())
        .fold(0.0, f64::max);
    let late_by = expected
        .iter()
        .filter_map(|track| track.shown().into_iter().reduce(f64::min))
        .reduce(f64::min)
        .unwrap_or(0.0)
        .max(0.0);
    if (got.ends() - (length - late_by)).abs() > support::ONE_FRAME {
        return Err(format!(
            "plays for {:.3} s, expected {:.3} s",
            got.ends(),
            length - late_by
        ));
    }

    // What the run says it wrote is what is in the file.
    let said: Vec<(bool, Option<Container>)> = output
        .streams
        .iter()
        .map(|stream| (stream.video_codec().is_some(), stream.container))
        .collect();
    let wrote: Vec<(bool, Option<Container>)> = got
        .tracks
        .iter()
        .map(|track| (track.is_video(), Some(output.container)))
        .collect();
    if said != wrote {
        return Err(format!(
            "the run reports {:?}, the file holds {} tracks",
            output.streams,
            got.tracks.len()
        ));
    }
    Ok(())
}

fn merge(name: &str, video: &'static str, codec: VideoCodec, audio: &'static str) -> Case {
    Case::new(name, move |dir| {
        Ok(MediaOp::Merge {
            video: Input::new(
                place(video, dir)?,
                vec![StreamDesc::video(codec).in_container(Container::Mp4)],
            ),
            audio: vec![Input::new(place(audio, dir)?, vec![aac(Container::M4a)])],
            subtitles: vec![],
            out: Output::new(dir.join("out.mp4"), Container::Mp4),
        })
    })
    .check(move |output| {
        holds(output, b"isom", &[From::Video(video), From::Audio(audio)])?;
        match output.streams.first().and_then(StreamDesc::video_codec) {
            Some(said) if said == codec => Ok(()),
            said => Err(format!("the run reports {said:?} video, expected {codec}")),
        }
    })
}

fn pieces(dir: &Path) -> io::Result<(PathBuf, Vec<PathBuf>)> {
    let init = place(INIT, dir)?;
    let segments = SEGMENTS
        .iter()
        .map(|name| place(name, dir))
        .collect::<io::Result<_>>()?;
    Ok((init, segments))
}

fn cases() -> Vec<Case> {
    let mp4 = Container::Mp4;
    let m4a = Container::M4a;
    vec![
        merge(
            "merge H.264 + AAC into MP4",
            "h264.mp4",
            VideoCodec::H264,
            "aac.m4a",
        ),
        merge(
            "merge fragmented H.264 + fragmented AAC into MP4",
            "h264.frag.mp4",
            VideoCodec::H264,
            "aac.frag.m4a",
        ),
        merge(
            "merge HEVC + AAC into MP4",
            "hevc.mp4",
            VideoCodec::Hevc,
            "aac.m4a",
        ),
        merge(
            "merge AV1 + AAC into MP4",
            "av1.mp4",
            VideoCodec::Av1,
            "aac.m4a",
        ),
        Case::new("join fragmented MP4 segments into MP4", move |dir| {
            let (init, segments) = pieces(dir)?;
            Ok(MediaOp::JoinSegments {
                init: Some(init),
                segments,
                streams: vec![h264(mp4), aac(mp4)],
                out: Output::new(dir.join("out.mp4"), mp4),
            })
        })
        .check(|output| holds(output, b"isom", &[From::PiecesVideo, From::PiecesAudio])),
        Case::new("remux fragmented MP4 into MP4", move |dir| {
            Ok(MediaOp::Remux {
                input: Input::new(place("av.frag.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                out: Output::new(dir.join("out.mp4"), mp4),
            })
        })
        .check(|output| {
            holds(
                output,
                b"isom",
                &[From::Video("av.frag.mp4"), From::Audio("av.frag.mp4")],
            )
        }),
        Case::new("remux MP4 into MP4", move |dir| {
            Ok(MediaOp::Remux {
                input: Input::new(place("av.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                out: Output::new(dir.join("out.mp4"), mp4),
            })
        })
        .check(|output| {
            holds(
                output,
                b"isom",
                &[From::Video("av.mp4"), From::Audio("av.mp4")],
            )
        }),
        Case::new("remux fragmented M4A into M4A", move |dir| {
            Ok(MediaOp::Remux {
                input: Input::new(place("aac.frag.m4a", dir)?, vec![aac(m4a)]),
                out: Output::new(dir.join("out.m4a"), m4a),
            })
        })
        .check(|output| holds(output, b"M4A ", &[From::Audio("aac.frag.m4a")])),
        Case::new("extract AAC audio from MP4 into M4A", move |dir| {
            Ok(MediaOp::ExtractAudio {
                input: Input::new(place("av.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                out: Output::new(dir.join("out.m4a"), m4a),
                convert: None,
            })
        })
        .check(|output| holds(output, b"M4A ", &[From::Audio("av.mp4")])),
        Case::new(
            "extract AAC audio from fragmented MP4 into M4A",
            move |dir| {
                Ok(MediaOp::ExtractAudio {
                    input: Input::new(place("av.frag.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                    out: Output::new(dir.join("out.m4a"), m4a),
                    convert: None,
                })
            },
        )
        .check(|output| holds(output, b"M4A ", &[From::Audio("av.frag.mp4")])),
        // What the backend does not do. The files are never opened: the
        // harness asks `supports` first and shows the reason in its table.
        Case::new("merge VP9 + Opus into WebM", |dir| {
            let webm = Container::WebM;
            fs::write(dir.join("video.webm"), b"not read")?;
            fs::write(dir.join("audio.webm"), b"not read")?;
            Ok(MediaOp::Merge {
                video: Input::new(
                    dir.join("video.webm"),
                    vec![StreamDesc::video(VideoCodec::Vp9).in_container(webm)],
                ),
                audio: vec![Input::new(
                    dir.join("audio.webm"),
                    vec![StreamDesc::audio(AudioCodec::Opus).in_container(webm)],
                )],
                subtitles: vec![],
                out: Output::new(dir.join("out.webm"), webm),
            })
        }),
        Case::new("extract audio and convert it to MP3", move |dir| {
            Ok(MediaOp::ExtractAudio {
                input: Input::new(place("av.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                out: Output::new(dir.join("out.mp3"), Container::Mp3),
                convert: Some(AudioTarget::new(AudioCodec::Mp3).at_kbps(192)),
            })
        }),
        Case::new("join MPEG-TS segments into MP4", move |dir| {
            let ts = Container::Ts;
            fs::write(dir.join("seg0.ts"), b"not read")?;
            fs::write(dir.join("seg1.ts"), b"not read")?;
            Ok(MediaOp::JoinSegments {
                init: None,
                segments: vec![dir.join("seg0.ts"), dir.join("seg1.ts")],
                streams: vec![h264(ts), aac(ts)],
                out: Output::new(dir.join("out.mp4"), mp4),
            })
        }),
    ]
}

#[test]
fn the_backend_passes_the_conformance_harness() {
    let backend: Arc<dyn MediaBackend> = Arc::new(CutlassBackend::new());
    let cases = cases();
    let work = support::scratch("conformance");
    let report = support::block_on(conformance::run(&[backend], &cases, &work));
    println!("{report}");
    assert!(report.all_passed(), "\n{report}");

    let refused = [
        ("merge VP9 + Opus into WebM", "Can't write WebM yet"),
        (
            "extract audio and convert it to MP3",
            "Can't convert audio to MP3 yet",
        ),
        ("join MPEG-TS segments into MP4", "Can't read MPEG-TS yet"),
    ];
    for case in &cases {
        let outcome = report
            .outcome(case.name(), "cutlass")
            .expect("an outcome for every case");
        match refused.iter().find(|(name, _)| *name == case.name()) {
            Some((_, reason)) => assert_eq!(
                outcome,
                &Outcome::Unsupported {
                    reason: (*reason).to_owned()
                },
                "{}",
                case.name()
            ),
            None => assert_eq!(outcome, &Outcome::Passed, "{}", case.name()),
        }
    }
    assert_eq!(
        cases.len() - refused.len(),
        10,
        "ten cases are run for real"
    );
}
