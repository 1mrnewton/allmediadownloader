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
    StreamDesc, Tags, VideoCodec,
    conformance::{self, Case, Outcome},
};
use allmedia_media_cutlass::CutlassBackend;

use support::{
    INIT, Movie, SEGMENTS, Track, aac, fixture, h264,
    ogg::heard,
    place, read, read_pieces,
    sound::{Mp3, unframed},
    tags::text,
    ts::{self, Pieces},
    webm::{self, Segment},
};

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

/// Checks that an output is the MP4 a transport stream was cut from.
fn whole_stream(output: &MediaOutput, name: &str) -> Result<(), String> {
    support::plain_layout(&output.path, b"isom")?;
    ts::is_whole(&read(&output.path)?, name);
    Ok(())
}

fn transport_stream(name: &str, pieces: &'static str, codec: VideoCodec) -> Case {
    Case::new(name, move |dir| {
        Ok(MediaOp::JoinSegments {
            init: None,
            segments: Pieces::of(pieces).write(dir),
            streams: ts::both(codec),
            out: Output::new(dir.join("out.mp4"), Container::Mp4),
        })
    })
    .check(move |output| whole_stream(output, pieces))
}

fn webm_streams() -> Vec<StreamDesc> {
    let webm = Container::WebM;
    vec![
        StreamDesc::video(VideoCodec::Vp9).in_container(webm),
        StreamDesc::audio(AudioCodec::Opus).in_container(webm),
    ]
}

fn vp9_and_opus(dir: &Path, out: Container) -> io::Result<MediaOp> {
    let [video, audio] = ["webm/vp9.webm", "webm/opus.webm"].map(|name| place(name, dir));
    let mut streams = webm_streams();
    let sound = streams.split_off(1);
    Ok(MediaOp::Merge {
        video: Input::new(video?, streams),
        audio: vec![Input::new(audio?, sound)],
        subtitles: vec![],
        out: Output::new(dir.join("out"), out),
    })
}

/// The output has the tracks of these fixtures, one after the other, with
/// every block at its time.
fn in_webm(output: &MediaOutput, names: &[&str]) -> Result<(), String> {
    let got = webm::read(&output.path);
    let want = names.iter().flat_map(|name| {
        let path = fixture(&format!("webm/{name}"));
        webm::read(&path)
    });
    let want: Vec<_> = want.collect();
    if got.len() != want.len() || got.len() != output.streams.len() {
        return Err(format!("{} tracks and not {}", got.len(), want.len()));
    }
    for (got, want) in got.iter().zip(&want) {
        let same =
            got.blocks.len() == want.blocks.len()
                && got.blocks.iter().zip(&want.blocks).all(|(got, want)| {
                    got.bytes == want.bytes && (got.at - want.at).abs() <= 500_000
                });
        if got.codec() != want.codec() || !same {
            return Err(format!("the {} is not what went in", want.codec()));
        }
    }
    Ok(())
}

/// The output has the packets and the samples of this fixture.
fn is_heard(output: &MediaOutput, name: &str) -> Result<(), String> {
    let same = heard(&output.path) == heard(&fixture(name));
    same.then_some(())
        .ok_or_else(|| "the sound is another".into())
}

/// A file with nothing but Opus into another kind of file.
fn opus(name: &str, input: &'static str, out: Container) -> Case {
    Case::new(name, move |dir| {
        let stream = StreamDesc::audio(AudioCodec::Opus);
        let (path, out) = (place(input, dir)?, Output::new(dir.join("out"), out));
        Ok(if input.ends_with("ogg") {
            MediaOp::Remux {
                input: Input::new(path, vec![stream.in_container(Container::Ogg)]),
                out,
            }
        } else {
            MediaOp::ExtractAudio {
                input: Input::new(path, vec![stream.in_container(Container::WebM)]),
                out,
                convert: None,
            }
        })
    })
    .check(move |output| is_heard(output, input))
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
        transport_stream("join MPEG-TS segments into MP4", "h264", VideoCodec::H264),
        transport_stream(
            "join MPEG-TS segments without B-frames into MP4",
            "plain",
            VideoCodec::H264,
        ),
        transport_stream(
            "join MPEG-TS segments with HEVC into MP4",
            "hevc",
            VideoCodec::Hevc,
        ),
        Case::new("join the sound of MPEG-TS segments into M4A", |dir| {
            Ok(ts::join(Pieces::of("h264").write(dir), dir, Container::M4a))
        })
        .check(|output| {
            support::plain_layout(&output.path, b"M4A ")?;
            let (got, want) = (read(&output.path)?, ts::origin("h264"));
            let all = 0..want.audio().samples.len();
            ts::same_samples(got.audio(), want.audio(), all, "sound");
            Ok(())
        }),
        Case::new("remux an MPEG-TS file into MP4", |dir| {
            let whole = dir.join("whole.ts");
            fs::write(&whole, Pieces::of("h264").whole())?;
            Ok(MediaOp::Remux {
                input: Input::new(whole, ts::both(VideoCodec::H264)),
                out: Output::new(dir.join("out.mp4"), Container::Mp4),
            })
        })
        .check(|output| whole_stream(output, "h264")),
        Case::new("merge VP9 + Opus into WebM", |dir| {
            vp9_and_opus(dir, Container::WebM)
        })
        .check(|output| in_webm(output, &["vp9.webm", "opus.webm"])),
        Case::new("remux WebM into MKV", |dir| {
            Ok(MediaOp::Remux {
                input: Input::new(place("webm/av.webm", dir)?, webm_streams()),
                out: Output::new(dir.join("out.mkv"), Container::Mkv),
            })
        })
        .check(|output| in_webm(output, &["av.webm"])),
        Case::new("extract Opus audio from WebM into WebM", |dir| {
            Ok(MediaOp::ExtractAudio {
                input: Input::new(place("webm/opus.webm", dir)?, webm_streams()[1..].to_vec()),
                out: Output::new(dir.join("out.webm"), Container::WebM),
                convert: None,
            })
        })
        .check(|output| in_webm(output, &["opus.webm"])),
        Case::new("join WebM pieces into WebM", |dir| {
            let segment = Segment::fixture("webm/av.webm");
            let init = dir.join("init");
            fs::write(&init, segment.init())?;
            let mut segments = Vec::new();
            for (number, cluster) in segment.clusters().into_iter().enumerate() {
                segments.push(dir.join(number.to_string()));
                fs::write(&segments[number], webm::piece(cluster, 0))?;
            }
            Ok(MediaOp::JoinSegments {
                init: Some(init),
                segments,
                streams: webm_streams(),
                out: Output::new(dir.join("out.webm"), Container::WebM),
            })
        })
        .check(|output| in_webm(output, &["av.webm"])),
        opus(
            "extract Opus audio from WebM into Ogg",
            "webm/opus.webm",
            Container::Ogg,
        ),
        opus(
            "remux Opus in Ogg into WebM",
            "ogg/opus.ogg",
            Container::WebM,
        ),
        opus("remux Opus in Ogg into MP4", "ogg/opus.ogg", mp4),
        Case::new("merge H.264 + Opus into MP4", move |dir| {
            let sound = place("webm/opus.webm", dir)?;
            Ok(MediaOp::Merge {
                video: Input::new(place("h264.mp4", dir)?, vec![h264(mp4)]),
                audio: vec![Input::new(sound, webm_streams()[1..].to_vec())],
                subtitles: vec![],
                out: Output::new(dir.join("out.mp4"), mp4),
            })
        })
        .check(|output| is_heard(output, "webm/opus.webm")),
        Case::new("write a title and a cover into MP4", move |dir| {
            let mut tags = Tags::default();
            tags.title = Some("東京".into());
            Ok(MediaOp::Tag {
                input: Input::new(place("av.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                out: Output::new(dir.join("out.mp4"), mp4),
                tags,
                cover: Some(place("cover.png", dir)?),
            })
        })
        .check(|output| {
            if text(&output.path, "©nam").as_deref() != Some("東京") {
                return Err("the title is another".into());
            }
            holds(
                output,
                b"isom",
                &[From::Video("av.mp4"), From::Audio("av.mp4")],
            )
        }),
        // What the backend does not do. The files are never opened: the
        // harness asks `supports` first and shows the reason in its table.
        Case::new("merge VP9 + Opus into MP4", |dir| {
            vp9_and_opus(dir, Container::Mp4)
        }),
        Case::new("extract audio and convert it to MP3", move |dir| {
            Ok(MediaOp::ExtractAudio {
                input: Input::new(place("av.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                out: Output::new(dir.join("out.mp3"), Container::Mp3),
                convert: Some(AudioTarget::new(AudioCodec::Mp3).at_kbps(192)),
            })
        })
        .check(|output| match Mp3::read(&output.path) {
            mp3 if (mp3.rate, mp3.channels, mp3.samples()) == (44_100, 1, 44_100) => Ok(()),
            _ => Err("it is not one second as the input is".into()),
        }),
        Case::new("extract AAC audio from MP4 into raw AAC", move |dir| {
            Ok(MediaOp::ExtractAudio {
                input: Input::new(place("av.mp4", dir)?, vec![h264(mp4), aac(mp4)]),
                out: Output::new(dir.join("out.aac"), Container::Aac),
                convert: None,
            })
        })
        .check(|output| {
            let bytes = fs::read(&output.path).map_err(|error| error.to_string())?;
            let frames = unframed(&bytes).into_iter().map(|(_, frame)| frame);
            let origin = read(&fixture("av.mp4"))?;
            let wanted = origin.audio().samples.iter().map(|s| s.payload.clone());
            let same = frames.eq(wanted);
            same.then_some(())
                .ok_or_else(|| "the frames are others".into())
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

    let refused = [(
        "merge VP9 + Opus into MP4",
        "Can't put WebM into an MP4 yet",
    )];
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
        26,
        "twenty-six cases are run for real"
    );
}
