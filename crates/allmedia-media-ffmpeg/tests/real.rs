//! Operations with the real program. They need ffmpeg and ffprobe, so they
//! run only when asked for: `cargo test -- --ignored`.

mod support;

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

use allmedia_media::{
    AudioCodec, AudioTarget, CancelToken, Codec, Container, Input, MediaBackend, MediaError,
    MediaOp, MediaOutput, NoProgress, Output, Progress, ProgressSink, StreamDesc, SubtitleFormat,
    SubtitleInput, Tags, VideoCodec,
    conformance::{self, Case},
};
use std::sync::Arc;
use support::{
    block_on,
    media::{SECONDS, backend, ffmpeg, is_running, masters, mux, plays, probe},
    names, poll_for, scratch, wait_until,
};

fn run(op: MediaOp) -> Result<MediaOutput, MediaError> {
    run_with(op, &NoProgress)
}

fn run_with(op: MediaOp, progress: &dyn ProgressSink) -> Result<MediaOutput, MediaError> {
    let supported = backend().supports(&op.spec());
    assert!(supported.is_yes(), "{}: {supported:?}", op.spec());
    block_on(backend().run(op, progress, CancelToken::new()))
}

fn stream(codec: impl Into<Codec>, container: Container) -> StreamDesc {
    match codec.into() {
        Codec::Video(codec) => StreamDesc::video(codec),
        Codec::Audio(codec) => StreamDesc::audio(codec),
        Codec::Subtitle(format) => StreamDesc::subtitle(format),
    }
    .in_container(container)
}

fn h264() -> StreamDesc {
    stream(VideoCodec::H264, Container::Mp4)
}

fn aac() -> StreamDesc {
    stream(AudioCodec::Aac, Container::M4a)
}

/// Checks a file's codecs and its length.
#[track_caller]
fn holds(file: &Path, codecs: &[&str], seconds: f64) {
    let probe = probe(file);
    assert_eq!(probe.codecs(), codecs, "{}", file.display());
    let duration = probe.duration();
    assert!(
        (duration - seconds).abs() < 0.15,
        "{}: {duration} s, not {seconds}",
        file.display()
    );
    plays(file);
}

/// The reason an input was refused, and that nothing was left behind.
#[track_caller]
fn refused(op: MediaOp) -> (PathBuf, String) {
    let folder = op.out().path.parent().expect("a folder").to_owned();
    let before = names(&folder);
    let result = run(op);
    assert_eq!(names(&folder), before);
    match result {
        Err(
            MediaError::InputUnreadable { path, reason }
            | MediaError::InputUnfit { path, reason, .. },
        ) => (path, reason),
        other => panic!("not refused: {other:?}"),
    }
}

fn two_files(folder: &Path) -> (PathBuf, PathBuf) {
    (
        mux(folder, "h264", "v.mp4", ""),
        mux(folder, "aac", "a.m4a", ""),
    )
}

#[test]
#[ignore = "needs ffmpeg"]
fn h264_and_aac_into_mp4() {
    let folder = scratch("merge-mp4");
    let (video, audio) = two_files(&folder);
    let out = folder.join("clip.mp4");
    let seen = Mutex::new(Vec::new());
    let sink = |progress| seen.lock().expect("lock").push(progress);
    let done = run_with(
        MediaOp::Merge {
            video: Input::new(video, vec![h264()]),
            audio: vec![Input::new(audio, vec![aac().with_language("en-GB")])],
            subtitles: vec![],
            out: Output::new(&out, Container::Mp4),
        },
        &sink,
    )
    .expect("merged");
    holds(&out, &["h264", "aac"], SECONDS);
    assert_eq!(probe(&out).stream(1, "tags/language"), Some("eng"));
    assert_eq!(
        done.streams,
        [
            h264(),
            aac().in_container(Container::Mp4).with_language("en-GB")
        ]
    );
    for progress in seen.into_inner().expect("lock") {
        assert!(matches!(progress, Progress::Fraction(_)), "{progress:?}");
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn vp9_and_opus_into_webm() {
    let folder = scratch("merge-webm");
    let out = folder.join("clip.webm");
    run(MediaOp::Merge {
        video: Input::new(
            mux(&folder, "vp9", "v.webm", ""),
            vec![stream(VideoCodec::Vp9, Container::WebM)],
        ),
        audio: vec![Input::new(
            mux(&folder, "opus", "a.webm", ""),
            vec![stream(AudioCodec::Opus, Container::WebM)],
        )],
        subtitles: vec![],
        out: Output::new(&out, Container::WebM),
    })
    .expect("merged");
    holds(&out, &["vp9", "opus"], SECONDS);
}

#[test]
#[ignore = "needs ffmpeg"]
fn several_audio_and_subtitle_files_keep_their_order() {
    let folder = scratch("merge-many");
    let video = mux(&folder, "h264", "v.mp4", "");
    let audio: Vec<Input> = [
        ("aac", AudioCodec::Aac, Container::M4a, "a.m4a", "pt-BR"),
        ("opus", AudioCodec::Opus, Container::WebM, "b.webm", "en"),
        ("mp3", AudioCodec::Mp3, Container::Mp3, "c.mp3", "tw"),
        ("aac", AudioCodec::Aac, Container::Mp4, "d.mp4", "fr"),
    ]
    .map(|(name, codec, container, file, language)| {
        Input::new(
            mux(&folder, name, file, ""),
            vec![stream(codec, container).with_language(language)],
        )
    })
    .into();
    let subtitles: Vec<SubtitleInput> = [("de", "eins"), ("en", "one")]
        .map(|(language, word)| {
            let path = folder.join(format!("{language}.srt"));
            let text = format!("1\n00:00:00,500 --> 00:00:01,500\n{word}\n");
            fs::write(&path, text).expect("write");
            SubtitleInput::new(path, SubtitleFormat::Srt).with_language(language)
        })
        .into();
    let languages = ["por", "eng", "twi", "fra", "deu", "eng"];
    for (container, form) in [(Container::Mp4, "mov_text"), (Container::Mkv, "subrip")] {
        let out = folder.join(format!("out-{container}"));
        let done = run(MediaOp::Merge {
            video: Input::new(&video, vec![h264()]),
            audio: audio.clone(),
            subtitles: subtitles.clone(),
            out: Output::new(&out, container),
        })
        .expect("merged");
        holds(
            &out,
            &["h264", "aac", "opus", "mp3", "aac", form, form],
            SECONDS,
        );
        let probe = probe(&out);
        for (n, language) in languages.iter().enumerate() {
            let found = probe.stream(n + 1, "tags/language");
            // Matroska's older code for German and French is another one.
            let same = found == Some(*language)
                || matches!(
                    (found, *language),
                    (Some("ger"), "deu") | (Some("fre"), "fra")
                );
            assert!(same, "{container}, stream {}: {found:?}", n + 1);
        }
        let said: Vec<&str> = done
            .streams
            .iter()
            .filter_map(|stream| stream.language.as_deref())
            .collect();
        assert_eq!(said, ["pt-BR", "en", "tw", "fr", "de", "en"], "{container}");
        for (n, word) in [(5, "eins"), (6, "one")] {
            ffmpeg(
                &folder,
                &format!("-i {} -map 0:{n} -f srt words.srt", out.display()),
            );
            let words = fs::read_to_string(folder.join("words.srt")).expect("read");
            assert!(words.contains(word), "{container}, {n}: {words}");
        }
    }
}

/// The files of an HLS stream, by the numbers in their names.
fn segments(folder: &Path, start: &str) -> Vec<PathBuf> {
    let mut found: Vec<(usize, PathBuf)> = names(folder)
        .iter()
        .filter_map(|name| {
            let number = name.strip_prefix(start)?.split('.').next()?;
            Some((number.parse().ok()?, folder.join(name)))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, path)| path).collect()
}

#[test]
#[ignore = "needs ffmpeg"]
fn ts_pieces_into_mp4() {
    let folder = scratch("join-ts");
    mux(
        &folder,
        "h264+aac",
        "ts.m3u8",
        "-f hls -hls_time 0.4 -hls_list_size 0 -hls_segment_filename ts%d.ts",
    );
    let segments = segments(&folder, "ts");
    assert!(segments.len() >= 4, "{segments:?}");
    let out = folder.join("clip.mp4");
    let join = |out: &Path| MediaOp::JoinSegments {
        init: None,
        segments: segments.clone(),
        streams: vec![
            stream(VideoCodec::H264, Container::Ts),
            stream(AudioCodec::Aac, Container::Ts),
        ],
        out: Output::new(out, Container::Mp4),
    };
    run(join(&out)).expect("joined");
    holds(&out, &["h264", "aac"], SECONDS);
    for segment in &segments {
        half_is_refused(segment, join(&folder.join("half.mp4")));
    }
}

/// Checks that an operation refuses this input when it is cut short.
#[track_caller]
fn half_is_refused(input: &Path, op: MediaOp) {
    let whole = fs::read(input).expect("read");
    fs::write(input, &whole[..whole.len() / 2 + 3]).expect("write");
    assert_eq!(refused(op), (input.to_owned(), "it is cut short".into()));
    fs::write(input, whole).expect("write");
}

#[test]
#[ignore = "needs ffmpeg"]
fn sound_that_starts_late_in_ts() {
    let folder = scratch("late-sound");
    for late in [8, 20] {
        let name = format!("{late}.ts");
        ffmpeg(
            &folder,
            &format!(
                "-f lavfi -i testsrc2=s=128x96:r=25:d={} \
                 -itsoffset {late} -f lavfi -i sine=440:r=48000:d=3 -map 0 -map 1 \
                 -c:v libx264 -preset ultrafast -g 12 -pix_fmt yuv420p -c:a aac {name}",
                late + 3
            ),
        );
        let input = folder.join(&name);
        let streams = vec![
            stream(VideoCodec::H264, Container::Ts),
            stream(AudioCodec::Aac, Container::Ts),
        ];
        let bytes = fs::read(&input).expect("read");
        let segments: Vec<PathBuf> = bytes
            .chunks(188 * 500)
            .enumerate()
            .map(|(n, piece)| {
                let path = folder.join(format!("{late}-{n}.ts"));
                fs::write(&path, piece).expect("write");
                path
            })
            .collect();
        assert!(segments.len() > 3, "{}", segments.len());
        let out = Output::new(folder.join(format!("{late}.mp4")), Container::Mp4);
        for op in [
            MediaOp::Remux {
                input: Input::new(&input, streams.clone()),
                out: out.clone(),
            },
            MediaOp::JoinSegments {
                init: None,
                segments,
                streams,
                out: out.clone(),
            },
        ] {
            let what = op.spec().to_string();
            run(op).unwrap_or_else(|error| panic!("{late} s, {what}: {error}"));
            holds(&out.path, &["h264", "aac"], f64::from(late + 3));
            let start = probe(&out.path)
                .stream(1, "start_time")
                .and_then(|start| start.parse::<f64>().ok())
                .expect("a start");
            assert!((start - f64::from(late)).abs() < 0.15, "{what}: {start}");
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn sound_that_is_announced_late_in_ts() {
    let folder = scratch("late-announcement");
    let x264 = "-c:v libx264 -preset ultrafast -g 12 -pix_fmt yuv420p";
    let streams = vec![
        stream(VideoCodec::H264, Container::Ts),
        stream(AudioCodec::Aac, Container::Ts),
    ];
    for opening in [3, 12, 30] {
        // The table of the opening knows of no sound.
        let pictures = format!("-f lavfi -i testsrc2=s=128x96:r=25:d={opening}");
        ffmpeg(&folder, &format!("{pictures} {x264} opening.ts"));
        ffmpeg(
            &folder,
            &format!(
                "-f lavfi -i testsrc2=s=128x96:r=25:d=4 -f lavfi -i sine=440:r=48000:d=4 \
                 {x264} -c:a aac -output_ts_offset {opening} rest.ts"
            ),
        );
        let segments = ["opening.ts", "rest.ts"].map(|name| folder.join(name));
        let whole = folder.join("whole.ts");
        let bytes = segments
            .each_ref()
            .map(|path| fs::read(path).expect("read"));
        fs::write(&whole, bytes.concat()).expect("write");
        let out = Output::new(folder.join("out.mp4"), Container::Mp4);
        for op in [
            MediaOp::JoinSegments {
                init: None,
                segments: segments.to_vec(),
                streams: streams.clone(),
                out: out.clone(),
            },
            MediaOp::Remux {
                input: Input::new(&whole, streams.clone()),
                out: out.clone(),
            },
            MediaOp::ExtractAudio {
                input: Input::new(&whole, streams.clone()),
                out: Output::new(folder.join("out.m4a"), Container::M4a),
                convert: None,
            },
        ] {
            let what = format!("{opening} s, {}", op.spec());
            let done = run(op).unwrap_or_else(|error| panic!("{what}: {error}"));
            let probe = probe(&done.path);
            let sound = done.streams.len() - 1;
            let seconds: f64 = probe
                .stream(sound, "duration")
                .and_then(|text| text.parse().ok())
                .expect("a length");
            assert_eq!(probe.codecs()[sound], "aac", "{what}");
            assert!((seconds - 4.0).abs() < 0.15, "{what}: {seconds} s of sound");
            if sound == 1 {
                holds(&done.path, &["h264", "aac"], f64::from(opening + 4));
            }
            fs::remove_file(&done.path).expect("removed");
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn fragmented_mp4_pieces_into_mp4() {
    let folder = scratch("join-fmp4");
    mux(
        &folder,
        "h264+aac",
        "f.m3u8",
        "-f hls -hls_time 0.4 -hls_list_size 0 -hls_segment_type fmp4 \
         -hls_fmp4_init_filename init.mp4 -hls_segment_filename f%d.m4s",
    );
    let segments = segments(&folder, "f");
    assert!(segments.len() >= 4, "{segments:?}");
    let join = |init: Option<PathBuf>, out: &Path| MediaOp::JoinSegments {
        init,
        segments: segments.clone(),
        streams: vec![h264(), aac().in_container(Container::Mp4)],
        out: Output::new(out, Container::Mp4),
    };
    let out = folder.join("clip.mp4");
    run(join(Some(folder.join("init.mp4")), &out)).expect("joined");
    holds(&out, &["h264", "aac"], SECONDS);

    let (path, reason) = refused(join(None, &folder.join("none.mp4")));
    assert_eq!(path, segments[0]);
    assert!(reason.starts_with("it is a piece of a stream"), "{reason}");
}

#[test]
#[ignore = "needs ffmpeg"]
fn five_hundred_pieces() {
    let folder = scratch("join-500");
    let source = "-f lavfi -i testsrc2=s=64x48:r=5:d=100 -f lavfi -i sine=440:r=16000:d=100 \
                  -c:v libx264 -preset ultrafast -g 1 -c:a aac -b:a 16k \
                  -f hls -hls_time 0.2 -hls_list_size 0";
    ffmpeg(
        &folder,
        &format!("{source} -hls_segment_filename t%d.ts t.m3u8"),
    );
    let segments = segments(&folder, "t");
    assert_eq!(segments.len(), 500);
    let out = folder.join("clip.mp4");
    run(MediaOp::JoinSegments {
        init: None,
        segments,
        streams: vec![
            stream(VideoCodec::H264, Container::Ts),
            stream(AudioCodec::Aac, Container::Ts),
        ],
        out: Output::new(&out, Container::Mp4),
    })
    .expect("joined");
    holds(&out, &["h264", "aac"], 100.0);
    assert_eq!(probe(&out).stream(0, "nb_frames"), Some("500"));
}

/// Cuts a file into pieces of the same length.
fn cut(folder: &Path, file: &Path, count: usize) -> Vec<PathBuf> {
    let bytes = fs::read(file).expect("read");
    let name = file.file_name().expect("a name").to_string_lossy();
    bytes
        .chunks(bytes.len().div_ceil(count))
        .enumerate()
        .map(|(n, piece)| {
            let path = folder.join(format!("{n}-{name}"));
            fs::write(&path, piece).expect("write");
            path
        })
        .collect()
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_piece_that_is_something_else() {
    let folder = scratch("join-something-else");
    for (kind, options) in [
        ("ts", ""),
        (
            "m4s",
            "-hls_segment_type fmp4 -hls_fmp4_init_filename init.mp4",
        ),
    ] {
        let hls = format!(
            "-f hls -hls_time 0.4 -hls_list_size 0 {options} -hls_segment_filename p%d.{kind}"
        );
        mux(&folder, "h264+aac", &format!("{kind}.m3u8"), &hls);
    }
    let init = folder.join("init.mp4");
    let sound = |codec, container, file: &str| {
        let file = mux(
            &folder,
            &AudioCodec::to_string(&codec).to_lowercase(),
            file,
            "",
        );
        (cut(&folder, &file, 5), vec![stream(codec, container)])
    };
    let numbered = |kind: &str| -> Vec<PathBuf> {
        (0..5)
            .map(|n| folder.join(format!("p{n}.{kind}")))
            .collect()
    };
    let films = |container| {
        vec![
            stream(VideoCodec::H264, container),
            stream(AudioCodec::Aac, container),
        ]
    };
    let webm = mux(&folder, "vp9+opus", "whole.webm", "-cluster_time_limit 200");
    let vp9 = vec![
        stream(VideoCodec::Vp9, Container::WebM),
        stream(AudioCodec::Opus, Container::WebM),
    ];
    let noise: Vec<u8> = (0..20_000_u32)
        .map(|n| n.wrapping_mul(2_654_435_761).to_be_bytes()[1])
        .collect();

    for (init, (segments, streams), container) in [
        (None, (numbered("ts"), films(Container::Ts)), Container::Mp4),
        (
            Some(init),
            (numbered("m4s"), films(Container::Mp4)),
            Container::Mp4,
        ),
        (
            None,
            sound(AudioCodec::Aac, Container::Aac, "s.aac"),
            Container::M4a,
        ),
        (
            None,
            sound(AudioCodec::Mp3, Container::Mp3, "s.mp3"),
            Container::Mp3,
        ),
        (
            None,
            sound(AudioCodec::Opus, Container::Ogg, "s.ogg"),
            Container::Ogg,
        ),
        (None, (cut(&folder, &webm, 5), vp9), Container::WebM),
    ] {
        let from = streams[0].container.expect("said");
        let out = folder.join(format!("{from}.out"));
        let join = || MediaOp::JoinSegments {
            init: init.clone(),
            segments: segments.clone(),
            streams: streams.clone(),
            out: Output::new(&out, container),
        };
        run(join()).unwrap_or_else(|error| panic!("{from}: {error}"));
        let duration = probe(&out).duration();
        assert!((duration - SECONDS).abs() < 0.15, "{from}: {duration} s");
        plays(&out);
        fs::remove_file(&out).expect("removed");

        for n in [0, 2, 4] {
            let good = fs::read(&segments[n]).expect("read");
            for bad in [
                &noise[..],
                &noise[..good.len().min(noise.len())],
                &vec![0; good.len()],
                b"Not Found",
                b"{\"error\":\"token expired\"}",
                b"<Error><Code>AccessDenied</Code></Error>",
            ] {
                fs::write(&segments[n], bad).expect("write");
                let (path, reason) = refused(join());
                let what = String::from_utf8_lossy(&bad[..bad.len().min(9)]);
                assert_eq!(path, segments[n], "{from}, {what:?}: {reason}");
            }
            fs::write(&segments[n], good).expect("write");
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn wrong_bytes_inside_an_ogg_page() {
    let folder = scratch("ogg-pages");
    let file = mux(&folder, "opus", "whole.ogg", "");
    let good = fs::read(&file).expect("read");
    let noise: Vec<u8> = (0..20_000_u32)
        .map(|n| n.wrapping_mul(2_654_435_761).to_be_bytes()[1])
        .collect();
    let streams = vec![stream(AudioCodec::Opus, Container::Ogg)];
    let out = Output::new(folder.join("out.mkv"), Container::Mkv);
    for size in [1000, 2048] {
        let paths = cut(&folder, &file, good.len().div_ceil(size));
        let join = || MediaOp::JoinSegments {
            init: None,
            segments: paths.clone(),
            streams: streams.clone(),
            out: out.clone(),
        };
        run(join()).expect("nothing wrong with it");
        fs::remove_file(&out.path).expect("removed");
        for path in &paths {
            let piece = fs::read(path).expect("read");
            for bad in [vec![0; piece.len()], noise[..piece.len()].to_vec()] {
                fs::write(path, bad).expect("write");
                let (blamed, reason) = refused(join());
                assert!(paths.contains(&blamed), "{reason}");
            }
            fs::write(path, piece).expect("write");
        }
    }
    for at in [300, 5000, good.len() - 200] {
        let mut bad = good.clone();
        bad[at..at + 100].copy_from_slice(&noise[..100]);
        fs::write(&file, bad).expect("write");
        let (path, reason) = refused(MediaOp::Remux {
            input: Input::new(&file, streams.clone()),
            out: out.clone(),
        });
        assert_eq!(path, file);
        assert!(reason.starts_with("it is damaged from byte "), "{reason}");
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn raw_aac_pieces_with_tags_between() {
    // HLS puts an ID3 tag with the time before each piece of raw audio.
    let folder = scratch("join-aac");
    let whole = mux(&folder, "aac", "a.aac", "");
    let bytes = fs::read(&whole).expect("read");
    let mut frames = Vec::new();
    let mut at = 0;
    while at + 7 <= bytes.len() {
        let len = usize::from(bytes[at + 3] & 3) << 11
            | usize::from(bytes[at + 4]) << 3
            | usize::from(bytes[at + 5]) >> 5;
        frames.push(&bytes[at..at + len]);
        at += len;
    }
    let tag = b"ID3\x04\0\0\0\0\0\x17PRIV\0\0\0\x0d\0\0a.time\0\0\0\0\0\0\0";
    let segments: Vec<PathBuf> = frames
        .chunks(20)
        .enumerate()
        .map(|(n, frames)| {
            let path = folder.join(format!("{n}.aac"));
            let mut piece = tag.to_vec();
            frames.iter().for_each(|frame| piece.extend(*frame));
            fs::write(&path, piece).expect("write");
            path
        })
        .collect();
    let out = folder.join("clip.m4a");
    let join = |out: &Path| MediaOp::JoinSegments {
        init: None,
        segments: segments.clone(),
        streams: vec![stream(AudioCodec::Aac, Container::Aac)],
        out: Output::new(out, Container::M4a),
    };
    run(join(&out)).expect("joined");
    holds(&out, &["aac"], SECONDS);
    for segment in &segments[..segments.len() - 1] {
        half_is_refused(segment, join(&folder.join("half.m4a")));
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn raw_audio_pieces_cut_inside_a_header() {
    let folder = scratch("join-cut-header");
    // At 128 kbit/s and 48 kHz each frame of MP3 has 384 bytes.
    ffmpeg(
        &folder,
        "-f lavfi -i sine=440:r=48000:d=2 -c:a libmp3lame -b:a 128k -ar 48000 \
         -write_xing 0 -id3v2_version 0 -f mp3 sound.mp3",
    );
    let mp3 = fs::read(folder.join("sound.mp3")).expect("read");
    let aac = fs::read(mux(&folder, "aac", "sound.aac", "")).expect("read");
    let adts = |at: usize| {
        usize::from(aac[at + 3] & 3) << 11
            | usize::from(aac[at + 4]) << 3
            | usize::from(aac[at + 5]) >> 5
    };
    for (codec, container, bytes, header) in [
        (AudioCodec::Aac, Container::Aac, &aac, 7),
        (AudioCodec::Mp3, Container::Mp3, &mp3, 4),
    ] {
        let mut starts = vec![0];
        while let Some(at) = starts.last().copied().filter(|at| at + 7 <= bytes.len()) {
            starts.push(
                at + if codec == AudioCodec::Aac {
                    adts(at)
                } else {
                    384
                },
            );
        }
        let paths = ["0", "1", "2"].map(|name| folder.join(name));
        let half = starts[starts.len() / 2];
        let join = || MediaOp::JoinSegments {
            init: None,
            segments: paths.to_vec(),
            streams: vec![stream(codec, container)],
            out: Output::new(folder.join("clip.mkv"), Container::Mkv),
        };
        for cut in 0..=header {
            // The frame at the end of the second piece is not all there.
            let end = starts[starts.len() / 3 * 2];
            fs::write(&paths[0], &bytes[..half]).expect("write");
            fs::write(&paths[1], &bytes[half..end + cut]).expect("write");
            fs::write(&paths[2], &bytes[end..]).expect("write");
            if cut == 0 {
                fs::remove_file(run(join()).expect("joined").path).expect("removed");
            } else {
                let expected = (paths[1].clone(), "it is cut short".to_owned());
                assert_eq!(refused(join()), expected, "{container}, {cut}");
            }
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn aac_into_mp3() {
    let folder = scratch("to-mp3");
    let input = mux(&folder, "h264+aac", "clip.mp4", "-metadata title=Kept");
    for (kbps, name) in [(None, "vbr.mp3"), (Some(128), "cbr.mp3")] {
        let out = folder.join(name);
        let done = run(MediaOp::ExtractAudio {
            input: Input::new(&input, vec![h264(), aac().in_container(Container::Mp4)]),
            out: Output::new(&out, Container::Mp3),
            convert: Some(AudioTarget {
                codec: AudioCodec::Mp3,
                bitrate_kbps: kbps,
            }),
        })
        .expect("converted");
        holds(&out, &["mp3"], SECONDS);
        assert_eq!(done.streams, [stream(AudioCodec::Mp3, Container::Mp3)]);
        let probe = probe(&out);
        assert_eq!(probe.tag("title"), Some("Kept"));
        assert_eq!(probe.tag("major_brand"), None);
        if kbps.is_some() {
            assert_eq!(probe.stream(0, "bit_rate"), Some("128000"));
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn audio_copied_into_m4a() {
    let folder = scratch("copy-m4a");
    let input = mux(&folder, "h264+aac", "clip.mp4", "");
    let out = folder.join("clip.m4a");
    run(MediaOp::ExtractAudio {
        input: Input::new(input, vec![h264(), aac().in_container(Container::Mp4)]),
        out: Output::new(&out, Container::M4a),
        convert: None,
    })
    .expect("copied");
    holds(&out, &["aac"], SECONDS);
    assert_eq!(probe(&out).tag("major_brand"), Some("M4A "));
}

#[test]
#[ignore = "needs ffmpeg"]
fn mp3_of_a_low_rate_in_mp4() {
    let folder = scratch("low-rate");
    for rate in [8000, 11025, 44100] {
        let sound = format!("-f lavfi -i sine=440:r={rate}:d=2");
        ffmpeg(&folder, &format!("{sound} -c:a libmp3lame {rate}.mp3"));
        ffmpeg(&folder, &format!("{sound} -c:a aac {rate}.m4a"));
        let mp3 = || {
            Input::new(
                folder.join(format!("{rate}.mp3")),
                vec![stream(AudioCodec::Mp3, Container::Mp3)],
            )
        };
        let out = Output::new(folder.join("out.mp4"), Container::Mp4);
        for op in [
            MediaOp::Remux {
                input: mp3(),
                out: out.clone(),
            },
            MediaOp::ExtractAudio {
                input: mp3(),
                out: out.clone(),
                convert: None,
            },
            MediaOp::ExtractAudio {
                input: Input::new(folder.join(format!("{rate}.m4a")), vec![aac()]),
                out: out.clone(),
                convert: Some(AudioTarget::new(AudioCodec::Mp3)),
            },
        ] {
            let what = op.spec().to_string();
            run(op).unwrap_or_else(|error| panic!("{rate} Hz, {what}: {error}"));
            holds(&out.path, &["mp3"], SECONDS);
            let rate = rate.to_string();
            let found = probe(&out.path);
            assert_eq!(
                found.stream(0, "sample_rate"),
                Some(rate.as_str()),
                "{what}"
            );
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn film_sound_can_be_made_opus() {
    // The usual layout of six channels is one the encoder does not take,
    // and 256 kbit/s is the most it takes for one.
    let folder = scratch("to-opus");
    ffmpeg(
        &folder,
        "-f lavfi -i sine=440:r=48000:d=2 \
         -af pan=5.1(side)|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0 -c:a ac3 six.mkv",
    );
    ffmpeg(
        &folder,
        "-f lavfi -i sine=440:r=8000:d=2 -c:a libmp3lame one.mkv",
    );
    for (name, kbps, channels) in [("six.mkv", None, "6"), ("one.mkv", Some(256), "1")] {
        let out = folder.join(name).with_extension("opus");
        run(MediaOp::ExtractAudio {
            input: Input::new(
                folder.join(name),
                vec![StreamDesc::audio(None).in_container(Container::Mkv)],
            ),
            out: Output::new(&out, Container::Ogg),
            convert: Some(AudioTarget {
                codec: AudioCodec::Opus,
                bitrate_kbps: kbps,
            }),
        })
        .expect("converted");
        holds(&out, &["opus"], SECONDS);
        assert_eq!(probe(&out).stream(0, "channels"), Some(channels));
    }
}

fn some_tags() -> Tags {
    let mut tags = Tags::default();
    tags.title = Some("A = b; #c \\ 'd' \"e\" ö \u{1f600}".into());
    tags.artist = Some("-i /etc/passwd".into());
    tags.album = Some("[CHAPTER]\nSTART=0".into());
    tags.date = Some("2024-05-17".into());
    tags.comment = Some("one\r\ntwo\n\nfour ".repeat(3000));
    tags
}

fn tag(input: &Path, streams: Vec<StreamDesc>, out: &Path, cover: Option<PathBuf>) -> MediaOp {
    let container = streams[0].container.expect("known");
    MediaOp::Tag {
        input: Input::new(input, streams),
        out: Output::new(out, container),
        tags: some_tags(),
        cover,
    }
}

#[track_caller]
fn has_some_tags(file: &Path) {
    let probe = probe(file);
    let tags = some_tags();
    // ffprobe writes line breaks and backslashes as C does.
    let shown = |text: &Option<String>| {
        let text = text.as_deref().expect("set").replace("\r\n", "\n");
        text.replace('\\', "\\\\").replace('\n', "\\n")
    };
    assert_eq!(probe.tag("title"), Some(shown(&tags.title).as_str()));
    assert_eq!(probe.tag("artist"), Some(shown(&tags.artist).as_str()));
    assert_eq!(probe.tag("album"), Some(shown(&tags.album).as_str()));
    assert_eq!(probe.tag("date"), Some("2024-05-17"));
    assert_eq!(probe.tag("comment"), Some(shown(&tags.comment).as_str()));
}

/// The picture in a file, byte for byte.
fn cover_of(file: &Path, stream: usize) -> Vec<u8> {
    let folder = file.parent().expect("a folder");
    let name = file.file_name().expect("a name").to_string_lossy();
    ffmpeg(
        folder,
        &format!("-i {name} -map 0:{stream} -c copy -f image2pipe {name}.cover"),
    );
    fs::read(folder.join(format!("{name}.cover"))).expect("read")
}

#[test]
#[ignore = "needs ffmpeg"]
fn tags_and_a_cover() {
    let folder = scratch("tags");
    for (codecs, name, streams) in [
        ("h264+aac", "clip.mp4", vec![h264()]),
        ("aac", "song.m4a", vec![aac()]),
        (
            "mp3",
            "song.mp3",
            vec![stream(AudioCodec::Mp3, Container::Mp3)],
        ),
        (
            "h264+aac",
            "clip.mkv",
            vec![stream(VideoCodec::H264, Container::Mkv)],
        ),
        (
            "opus",
            "song.opus",
            vec![stream(AudioCodec::Opus, Container::Ogg)],
        ),
        (
            "vorbis",
            "song.ogg",
            vec![stream(AudioCodec::Vorbis, Container::Ogg)],
        ),
        (
            "flac",
            "song.oga",
            vec![stream(AudioCodec::Flac, Container::Ogg)],
        ),
    ] {
        let input = mux(&folder, codecs, name, "-metadata composer=Someone");
        let n = codecs.split('+').count();
        for (picture, codec) in [("cover.jpg", "mjpeg"), ("cover.png", "png")] {
            let picture = masters().join(picture);
            let out = folder.join(format!("{codec}-{name}"));
            run(tag(&input, streams.clone(), &out, Some(picture.clone()))).expect("tagged");
            let cover = format!("cover:{codec}");
            let mut expected: Vec<&str> = codecs.split('+').collect();
            expected.push(&cover);
            holds(&out, &expected, SECONDS);
            has_some_tags(&out);
            assert_eq!(probe(&out).tag("composer"), Some("Someone"), "{name}");
            assert!(
                cover_of(&out, n) == fs::read(&picture).expect("read"),
                "{name}"
            );

            // In place, without a cover: the one that is there stays.
            let before = fs::read(&out).expect("read");
            run(tag(&out, streams.clone(), &out, None)).expect("tagged again");
            holds(&out, &expected, SECONDS);
            assert!(
                cover_of(&out, n) == fs::read(&picture).expect("read"),
                "{name}"
            );
            assert!(!before.is_empty());

            // Another cover takes its place.
            let other = masters().join("cover.jpg");
            let last = folder.join(format!("again-{codec}-{name}"));
            run(tag(&out, streams.clone(), &last, Some(other))).expect("a new cover");
            assert_eq!(probe(&last).codecs()[n..], ["cover:mjpeg"], "{name}");
        }
    }
    let left: Vec<String> = names(&folder)
        .into_iter()
        .filter(|name| name.starts_with('.'))
        .collect();
    assert_eq!(left, [""; 0]);
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_cover_moves_to_another_container() {
    let folder = scratch("cover-remux");
    let picture = fs::read(masters().join("cover.png")).expect("read");
    let bare = mux(&folder, "opus", "bare.mp4", "-metadata title=Kept");
    let file = folder.join("covered.mp4");
    let MediaOp::Tag { input, out, .. } = tag(
        &bare,
        vec![stream(AudioCodec::Opus, Container::Mp4)],
        &file,
        None,
    ) else {
        unreachable!()
    };
    run(MediaOp::Tag {
        input,
        out,
        tags: Tags::default(),
        cover: Some(masters().join("cover.png")),
    })
    .expect("a cover alone");
    let mut from = (file, Container::Mp4);
    // Each file is made from the one before.
    for (name, to) in [
        ("a.mkv", Container::Mkv),
        ("a.ogg", Container::Ogg),
        ("b.mkv", Container::Mkv),
        ("b.mp4", Container::Mp4),
        ("b.ogg", Container::Ogg),
    ] {
        let out = folder.join(name);
        run(MediaOp::Remux {
            input: Input::new(&from.0, vec![stream(AudioCodec::Opus, from.1)]),
            out: Output::new(&out, to),
        })
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        holds(&out, &["opus", "cover:png"], SECONDS);
        assert!(cover_of(&out, 1) == picture, "{name}");
        assert_eq!(probe(&out).tag("title"), Some("Kept"), "{name}");
        from = (out, to);
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_photograph_as_a_cover_in_ogg() {
    let folder = scratch("cover-large");
    let song = mux(&folder, "opus", "song.opus", "");
    let mut picture = fs::read(masters().join("cover.jpg")).expect("read");
    let small = picture.len();
    picture.resize(6 << 20, 0x5a);
    let cover = folder.join("large.jpg");
    fs::write(&cover, &picture).expect("write");
    let streams = vec![stream(AudioCodec::Opus, Container::Ogg)];
    let out = folder.join("out.opus");
    run(tag(&song, streams.clone(), &out, Some(cover.clone()))).expect("tagged");
    assert_eq!(probe(&out).codecs(), ["opus", "cover:mjpeg"]);
    assert!(cover_of(&out, 1).starts_with(&picture[..small]));
    assert!(fs::metadata(&out).expect("there").len() > 6 << 20);

    picture.resize(1 << 24, 0x5a);
    fs::write(&cover, &picture).expect("write");
    let (path, reason) = refused(tag(&song, streams, &out, Some(cover.clone())));
    assert_eq!(path, cover);
    assert_eq!(reason, "it is too large for a cover in an Ogg file");
}

#[test]
#[ignore = "needs ffmpeg"]
fn text_tags_alone() {
    let folder = scratch("text-tags");
    for (codecs, name, stream) in [
        (
            "vp9+opus",
            "clip.webm",
            stream(VideoCodec::Vp9, Container::WebM),
        ),
        (
            "opus",
            "song.opus",
            stream(AudioCodec::Opus, Container::Ogg),
        ),
        (
            "vorbis",
            "song.ogg",
            stream(AudioCodec::Vorbis, Container::Ogg),
        ),
        ("flac", "song.oga", stream(AudioCodec::Flac, Container::Ogg)),
    ] {
        let options = "-metadata title=Old -metadata composer=Someone";
        let input = mux(&folder, codecs, name, options);
        let out = folder.join(format!("new-{name}"));
        run(tag(&input, vec![stream], &out, None)).expect("tagged");
        holds(&out, &codecs.split('+').collect::<Vec<_>>(), SECONDS);
        has_some_tags(&out);
        assert_eq!(probe(&out).tag("composer"), Some("Someone"), "{name}");
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn tags_that_read_like_messages() {
    let folder = scratch("message-tags");
    let mut input = mux(&folder, "h264+aac", "in.mp4", "");
    let text = "one\n\
                Output file is empty, nothing was encoded\n\
                a: partial file\n\
                [error] No space left on device\n\
                [info]   Stream #0:0: Audio: mp3, 1 Hz\n\
                last";
    let mut tags = some_tags();
    tags.comment = Some(text.into());
    // The second time the text is in the input as well.
    for name in ["once.mp4", "twice.mp4"] {
        let out = folder.join(name);
        run(MediaOp::Tag {
            input: Input::new(&input, vec![h264(), aac().in_container(Container::Mp4)]),
            out: Output::new(&out, Container::Mp4),
            tags: tags.clone(),
            cover: None,
        })
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        holds(&out, &["h264", "aac"], SECONDS);
        let probe = probe(&out);
        let all = probe
            .values()
            .filter(|value| value.contains("partial file"));
        assert!(all.count() > 0, "{probe:?}");
        input = out;
    }
    let out = folder.join("out.mkv");
    run(MediaOp::Remux {
        input: Input::new(&input, vec![h264(), aac().in_container(Container::Mp4)]),
        out: Output::new(&out, Container::Mkv),
    })
    .expect("remuxed");
    holds(&out, &["h264", "aac"], SECONDS);
}

#[test]
#[ignore = "needs ffmpeg"]
fn names_of_tags_that_read_like_messages() {
    let folder = scratch("message-tag-names");
    mux(&folder, "h264+aac", "in.mp4", "");
    for name in [
        "[info] Output \\#0",
        "[info] Input \\#1, mov, from 'file:z':",
        "[info]   Duration: 00:00:09.00, start: 9.0\\\n[info]   Stream \\#0:0: Audio: mp3, 1 Hz",
    ] {
        let text = format!(";FFMETADATA1\nKEY\\\n{name}=value\n");
        fs::write(folder.join("tags"), text).expect("write");
        ffmpeg(
            &folder,
            "-i in.mp4 -f ffmetadata -i tags -map 0 -map_metadata 1 -c copy \
             -movflags use_metadata_tags odd.mp4",
        );
        let input = folder.join("odd.mp4");
        // The name is in the file as it was meant.
        let bytes = fs::read(&input).expect("read");
        let start = name.split('\\').next().expect("a start");
        let printed = format!("KEY\n{start}");
        assert!(
            bytes
                .windows(printed.len())
                .any(|part| part == printed.as_bytes())
        );

        let out = folder.join("out.mkv");
        run(MediaOp::Remux {
            input: Input::new(&input, vec![h264(), aac().in_container(Container::Mp4)]),
            out: Output::new(&out, Container::Mkv),
        })
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        holds(&out, &["h264", "aac"], SECONDS);
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_streams_tags_that_read_like_messages() {
    let folder = scratch("message-stream-tags");
    let lines = "[info]   Duration: 00:00:01.00, start: 1.000000, bitrate: 1 kb/s\n\
                 [info]   Stream #0:5: Video: h264, 1x1\n\
                 [info] Input #1, mov, from 'file:z':";
    // ffmpeg writes no such name into Matroska, so it is put there later.
    let place = "X".repeat(lines.len() + 2);
    let title = lines.replace('#', "\\#").replace('\n', "\\\n");
    let text = format!(";FFMETADATA1\ntitle=one\\\n{title}\n{place}=value\n");
    fs::write(folder.join("tags"), text).expect("write");
    mux(&folder, "h264+aac", "in.mkv", "");
    ffmpeg(
        &folder,
        "-i in.mkv -f ffmetadata -i tags -map 0 -map_metadata:s:v:0 1:g -c copy \
         -write_crc32 0 odd.mkv",
    );
    let input = folder.join("odd.mkv");
    let mut bytes = fs::read(&input).expect("read");
    let at = bytes
        .windows(place.len())
        .position(|part| part == place.as_bytes())
        .expect("the tag");
    bytes[at..at + place.len()].copy_from_slice(format!("K\n{lines}").as_bytes());
    fs::write(&input, bytes).expect("write");
    let streams = || {
        vec![
            stream(VideoCodec::H264, Container::Mkv),
            stream(AudioCodec::Aac, Container::Mkv),
        ]
    };

    let out = folder.join("out.mp4");
    run(MediaOp::Remux {
        input: Input::new(&input, streams()),
        out: Output::new(&out, Container::Mp4),
    })
    .expect("remuxed");
    holds(&out, &["h264", "aac"], SECONDS);
    // As the first of two and as the second. The sound beside the pictures
    // comes along.
    let (video, audio) = (
        mux(&folder, "h264", "v.mkv", ""),
        mux(&folder, "aac", "a.mkv", ""),
    );
    for (video, audio, codecs) in [
        (&input, &audio, &["h264", "aac", "aac"][..]),
        (&video, &input, &["h264", "aac"]),
    ] {
        run(MediaOp::Merge {
            video: Input::new(video, streams()[..1].to_vec()),
            audio: vec![Input::new(audio, streams()[1..].to_vec())],
            subtitles: vec![],
            out: Output::new(&out, Container::Mp4),
        })
        .expect("merged");
        holds(&out, codecs, SECONDS);
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn chapters_and_languages_survive_tagging() {
    let folder = scratch("chapters");
    fs::write(
        folder.join("chapters.txt"),
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1\nSTART=0\nEND=1\ntitle=One\n\
         [CHAPTER]\nTIMEBASE=1/1\nSTART=1\nEND=2\ntitle=Two\n",
    )
    .expect("write");
    let plain = mux(
        &folder,
        "h264+aac+aac",
        "plain.mp4",
        "-metadata:s:1 language=fre -metadata:s:2 language=jpn",
    );
    ffmpeg(
        &folder,
        "-i plain.mp4 -i chapters.txt -map 0 -map_metadata 1 -c copy in.mp4",
    );
    drop(plain);
    let out = folder.join("out.mp4");
    let done = run(tag(&folder.join("in.mp4"), vec![h264()], &out, None)).expect("tagged");
    let probe = probe(&out);
    assert_eq!(probe.chapters(), 2);
    let languages: Vec<Option<&str>> = done
        .streams
        .iter()
        .map(|stream| stream.language.as_deref())
        .collect();
    assert_eq!(languages, [None, Some("fr"), Some("ja")]);
    assert_eq!(probe.stream(2, "tags/language"), Some("jpn"));
}

#[test]
#[ignore = "needs ffmpeg"]
fn names_that_look_like_something_else() {
    let folder = scratch("evil");
    let (video, audio) = two_files(&folder);
    let mut evil = vec!["-i evil:name.mp4", "100%d 'a' \"b\" $(c) `d` ;e\\f.mp4"];
    if cfg!(unix) {
        evil.extend(["two\nlines.mp4", "http:\\\\x|y*?.mp4", "-y"]);
        // What ffmpeg says of its files, in the name of one.
        evil.extend([
            "x\n[info]   Stream #0:0: Audio: aac, 48000 Hz, mono, fltp.mp4",
            "x\n[info] Output #0.mp4",
            "x\r\n[info] Input #1.mp4",
            "x\n[info]   Duration: 00:00:09.00, start: 5.000000\n.mp4",
            "x\n[error] a: partial file\n\u{1b}é.mp4",
        ]);
    }
    for (n, name) in evil.iter().enumerate() {
        let strange = folder.join(name);
        fs::copy(&video, &strange).expect("copy");
        // The name of the output is as strange.
        let inside = folder.join(format!("out{n}"));
        fs::create_dir(&inside).expect("a folder");
        let out = inside.join(name);
        run(MediaOp::Merge {
            video: Input::new(&strange, vec![h264()]),
            audio: vec![Input::new(&audio, vec![aac()])],
            subtitles: vec![],
            out: Output::new(&out, Container::Mp4),
        })
        .unwrap_or_else(|error| panic!("{name:?}: {error}"));
        holds(&out, &["h264", "aac"], SECONDS);
        assert_eq!(names(&inside), [*name]);
    }
}

/// Listens on this machine and counts who comes.
struct Server {
    listener: TcpListener,
    url: String,
}

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        listener.set_nonblocking(true).expect("no waiting");
        Self {
            listener,
            url: format!("http://127.0.0.1:{port}/a.ts"),
        }
    }

    fn was_asked(&self) -> bool {
        thread::sleep(Duration::from_millis(100));
        self.listener.accept().is_ok()
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_playlist_does_not_open_the_network() {
    let folder = scratch("playlist");
    let server = Server::new();
    let url = &server.url;
    let hls = format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n{url}\n#EXT-X-ENDLIST\n");
    let dash = format!(
        "<!-- --><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" \
         mediaPresentationDuration=\"PT2S\" profiles=\"urn:mpeg:dash:profile:isoff-main:2011\">\
         <Period><AdaptationSet mimeType=\"video/mp4\"><Representation id=\"1\" bandwidth=\"1\">\
         <BaseURL>{url}</BaseURL></Representation></AdaptationSet></Period></MPD>"
    );
    let concat = format!("ffconcat version 1.0\nfile '{url}'\n");
    let texts = [
        ("hls", hls.clone()),
        ("dash", dash),
        ("concat", concat),
        // With something before it, so that only ffmpeg could know it.
        ("late", format!("\0{hls}")),
    ];
    // The server does notice someone who comes.
    std::net::TcpStream::connect(&url[7..url.len() - 5]).expect("connected");
    assert!(server.was_asked());

    for (name, text) in &texts {
        let path = folder.join(format!("{name}.m3u8"));
        fs::write(&path, text).expect("write");
        for container in [
            None,
            Some(Container::Mp4),
            Some(Container::Ts),
            Some(Container::Mkv),
        ] {
            let mut stream = StreamDesc::video(VideoCodec::H264);
            stream.container = container;
            let out = Output::new(folder.join("out.mp4"), Container::Mp4);
            let error = run(MediaOp::Remux {
                input: Input::new(&path, vec![stream.clone()]),
                out: out.clone(),
            })
            .expect_err("a playlist is no video");
            assert_eq!(error.path(), Some(path.as_path()), "{error}");
            let error = run(MediaOp::JoinSegments {
                init: None,
                segments: vec![path.clone()],
                streams: vec![stream],
                out,
            })
            .expect_err("a playlist is no piece");
            assert_eq!(error.path(), Some(path.as_path()), "{error}");
        }
    }
    assert!(!server.was_asked(), "something asked for {url}");
}

/// Two hours of silence, which take a while to convert and no time to make.
fn long_sound(folder: &Path) -> PathBuf {
    let data: u32 = 2 * 3600 * 48000 * 4;
    let mut header = b"RIFF".to_vec();
    header.extend((data + 36).to_le_bytes());
    header.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    header.extend(48000u32.to_le_bytes());
    header.extend(192_000u32.to_le_bytes());
    header.extend(b"\x04\0\x10\0data");
    header.extend(data.to_le_bytes());
    let path = folder.join("long.wav");
    fs::write(&path, header).expect("write");
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open");
    file.set_len(u64::from(data) + 44).expect("a sparse file");
    path
}

fn convert_long_sound(input: PathBuf, out: &Path) -> MediaOp {
    MediaOp::ExtractAudio {
        input: Input::new(input, vec![StreamDesc::audio(None)]),
        out: Output::new(out, Container::Mp3),
        convert: Some(AudioTarget::new(AudioCodec::Mp3)),
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_cancel_in_the_middle_of_a_long_run() {
    let folder = scratch("cancel-real");
    let input = long_sound(&folder);
    let out = folder.join("cancelled-in-the-middle.mp3");
    let cancel = CancelToken::new();
    let canceller = cancel.clone();
    let when = Arc::new(Mutex::new(None));
    let noted = Arc::clone(&when);
    // The third report is well into the work.
    let reports = Mutex::new(0);
    let sink = move |progress| {
        assert!(matches!(progress, Progress::Fraction(done) if done < 0.9));
        let mut reports = reports.lock().expect("lock");
        *reports += 1;
        if *reports == 3 {
            *noted.lock().expect("lock") = Some(Instant::now());
            canceller.cancel();
        }
    };
    let error = block_on(backend().run(convert_long_sound(input, &out), &sink, cancel))
        .expect_err("cancelled");
    let took = when.lock().expect("lock").expect("cancelled").elapsed();
    assert!(error.is_cancelled(), "{error}");
    assert!(took < Duration::from_secs(1), "it took {took:?}");
    assert_eq!(names(&folder), ["long.wav"]);
    assert!(!is_running("cancelled-in-the-middle".as_ref()));
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_future_dropped_in_the_middle_of_a_long_run() {
    let folder = scratch("drop-real");
    let input = long_sound(&folder);
    let out = folder.join("dropped-in-the-middle.mp3");
    let mut run = backend().run(
        convert_long_sound(input, &out),
        &NoProgress,
        CancelToken::new(),
    );
    while !is_running("dropped-in-the-middle".as_ref()) {
        poll_for(&mut run, Duration::from_millis(50)).expect_err("it is long");
    }
    drop(run);
    let dropped = Instant::now();
    wait_until("the temporary file is gone", || {
        names(&folder) == ["long.wav"]
    });
    assert!(!is_running("dropped-in-the-middle".as_ref()));
    assert!(dropped.elapsed() < Duration::from_secs(1));
}

#[test]
#[ignore = "needs ffmpeg"]
fn picture_and_sound_stay_in_step() {
    let folder = scratch("step");
    // The picture starts a second later than the sound.
    let video = mux(&folder, "h264", "v.mkv", "-output_ts_offset 1");
    let audio = mux(&folder, "aac", "a.m4a", "");
    for (name, container) in [("clip.mkv", Container::Mkv), ("clip.mp4", Container::Mp4)] {
        let out = folder.join(name);
        run(MediaOp::Merge {
            video: Input::new(&video, vec![h264().in_container(Container::Mkv)]),
            audio: vec![Input::new(&audio, vec![aac()])],
            subtitles: vec![],
            out: Output::new(&out, container),
        })
        .expect("merged");
        let probe = probe(&out);
        let start = |n| -> f64 {
            let text = probe.stream(n, "start_time").expect("a start");
            text.parse().expect("a number")
        };
        let apart = start(0) - start(1);
        assert!((apart - 1.0).abs() < 0.05, "{name}: {apart}");
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn subtitles_in_three_forms() {
    let folder = scratch("subtitles");
    let write = |name: &str, text: &str| {
        let path = folder.join(name);
        fs::write(&path, text).expect("write");
        path
    };
    let files = [
        SubtitleInput::new(
            write("s.vtt", "WEBVTT\n\n00:00.500 --> 00:01.500\nHello\n"),
            SubtitleFormat::WebVtt,
        )
        .with_language("en"),
        SubtitleInput::new(
            write("s.srt", "1\n00:00:00,500 --> 00:00:01,500\nBonjour\n"),
            SubtitleFormat::Srt,
        )
        .with_language("fr-CA"),
        SubtitleInput::new(
            write(
                "s.ass",
                "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname\n\
                 Style: Default,Arial\n\n[Events]\nFormat: Layer, Start, End, Style, Text\n\
                 Dialogue: 0,0:00:00.50,0:00:01.50,Default,Akwaaba\n",
            ),
            SubtitleFormat::Ass,
        )
        .with_language("tw"),
    ];
    for (container, video, expected) in [
        (Container::Mp4, "h264", ["mov_text"; 3]),
        (Container::Mkv, "h264", ["webvtt", "subrip", "ass"]),
        (Container::WebM, "vp9", ["webvtt"; 3]),
    ] {
        let input = mux(&folder, video, &format!("{video}.mkv"), "");
        let codec = if video == "vp9" {
            VideoCodec::Vp9
        } else {
            VideoCodec::H264
        };
        let out = folder.join(format!("out-{container}"));
        run(MediaOp::Merge {
            video: Input::new(input, vec![stream(codec, Container::Mkv)]),
            audio: vec![],
            subtitles: files.to_vec(),
            out: Output::new(&out, container),
        })
        .expect("merged");
        let probe = probe(&out);
        assert_eq!(probe.codecs()[1..], expected, "{container}");
        for (n, language) in [(1, "eng"), (2, "fra"), (3, "twi")] {
            let found = probe.stream(n, "tags/language").expect("a language");
            assert_eq!(found, language, "{container}");
            // Nobody turned them on.
            if container != Container::Mp4 {
                assert_eq!(probe.stream(n, "disposition/default"), Some("0"));
            }
        }
        // The words are there, at their time.
        ffmpeg(
            &folder,
            &format!("-i {} -map 0:1 -f srt words.srt", out.display()),
        );
        let words = fs::read_to_string(folder.join("words.srt")).expect("read");
        assert!(
            words.contains("00:00:00,500 --> 00:00:01,500\nHello"),
            "{container}: {words}"
        );
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn protected_media_is_refused() {
    let folder = scratch("protected");
    let clear = mux(&folder, "h264+aac", "clear.mp4", "");
    let encryption = "-encryption_scheme cenc-aes-ctr \
                      -encryption_key 00112233445566778899aabbccddeeff \
                      -encryption_kid 112233445566778899aabbccddeeff00";
    ffmpeg(
        &folder,
        &format!("-i clear.mp4 -c copy {encryption} cenc.mp4"),
    );
    drop(clear);
    let input = Input::new(
        folder.join("cenc.mp4"),
        vec![h264(), aac().in_container(Container::Mp4)],
    );
    let out = |name: &str, container| Output::new(folder.join(name), container);
    for op in [
        MediaOp::Merge {
            video: input.clone(),
            audio: vec![],
            subtitles: vec![],
            out: out("a.mp4", Container::Mp4),
        },
        MediaOp::Remux {
            input: input.clone(),
            out: out("a.mkv", Container::Mkv),
        },
        MediaOp::JoinSegments {
            init: None,
            segments: vec![input.path.clone()],
            streams: input.streams.clone(),
            out: out("a.mp4", Container::Mp4),
        },
        MediaOp::ExtractAudio {
            input: input.clone(),
            out: out("a.mp3", Container::Mp3),
            convert: Some(AudioTarget::new(AudioCodec::Mp3)),
        },
        MediaOp::Tag {
            input: input.clone(),
            out: out("a.mp4", Container::Mp4),
            tags: some_tags(),
            cover: None,
        },
    ] {
        let (path, reason) = refused(op);
        assert_eq!(path, input.path);
        assert!(reason.starts_with("it is protected (DRM, "), "{reason}");
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn protection_that_is_easily_missed() {
    let folder = scratch("protected-late");
    let clear = mux(&folder, "h264+aac", "clear.mp4", "");
    let encryption = "-encryption_scheme cenc-aes-ctr \
                      -encryption_key 00112233445566778899aabbccddeeff \
                      -encryption_kid 112233445566778899aabbccddeeff00";
    ffmpeg(
        &folder,
        &format!("-i clear.mp4 -c copy {encryption} cenc.mp4"),
    );
    let out = Output::new(folder.join("out.mkv"), Container::Mkv);
    let remux = |path: &Path, container| MediaOp::Remux {
        input: Input::new(
            path,
            [VideoCodec::H264.into(), AudioCodec::Aac.into()]
                .map(|codec: Codec| match container {
                    Some(container) => stream(codec, container),
                    None => StreamDesc::new(codec),
                })
                .to_vec(),
        ),
        out: out.clone(),
    };

    // A box that says nothing before the one that says MP4. ffmpeg reads
    // such a file, so a clear one is fine.
    for name in [b"thum", b"junk", b"PICT"] {
        let odd = |file: &str| {
            let bytes = fs::read(folder.join(file)).expect("read");
            let path = folder.join(format!("odd-{file}"));
            let first = [&[0, 0, 0, 8], &name[..]].concat();
            fs::write(&path, [first, bytes].concat()).expect("write");
            path
        };
        for container in [None, Some(Container::Mp4)] {
            let (_, reason) = refused(remux(&odd("cenc.mp4"), container));
            assert!(reason.starts_with("it is protected (DRM, "), "{reason}");
            if container.is_none() {
                run(remux(&odd("clear.mp4"), container)).expect("nothing wrong with it");
                fs::remove_file(&out.path).expect("removed");
            }
        }
    }
    drop(clear);

    let ts = mux(&folder, "h264+aac", "clear.ts", "-muxrate 2000k");
    let bytes = fs::read(&ts).expect("read");
    assert!(bytes.len() > 250_000, "{}", bytes.len());
    let scrambled = folder.join("scrambled.ts");
    for from in [0, 70_000, 200_000] {
        let mut bytes = bytes.clone();
        for packet in bytes.chunks_mut(188).skip(from / 188 + 1) {
            let filling = packet[1] & 0x1f == 0x1f && packet[2] == 0xff;
            if !filling {
                packet[3] |= 0x80;
            }
        }
        fs::write(&scrambled, bytes).expect("write");
        for container in [None, Some(Container::Ts)] {
            let (_, reason) = refused(remux(&scrambled, container));
            assert_eq!(
                reason,
                "it is protected (DRM, \"scrambled\"), and protected media can't be copied"
            );
        }
    }
    run(remux(&ts, None)).expect("nothing wrong with it");
    fs::remove_file(&out.path).expect("removed");

    // MP4 that is not recognised before ffmpeg gets it stays unread.
    let mut bytes = fs::read(folder.join("cenc.mp4")).expect("read");
    for n in 0..20u8 {
        bytes.splice(0..0, [0, 0, 0, 8, b'x', b'x', b'x', b'a' + n]);
    }
    let hidden = folder.join("hidden");
    fs::write(&hidden, bytes).expect("write");
    let (path, reason) = refused(remux(&hidden, None));
    assert_eq!(path, hidden);
    assert_eq!(reason, "it is of a kind that is not known here");
}

/// Rewrites MPEG-TS of ffmpeg's: `about` bytes said of the programme before
/// its streams are listed, and other types for them.
fn with_long_tables(ts: &[u8], about: usize, types: [u8; 2]) -> Vec<u8> {
    let checksum = |bytes: &[u8]| {
        bytes.iter().fold(u32::MAX, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte) << 24, |crc, _| {
                (crc << 1) ^ if crc >> 31 == 1 { 0x04c1_1db7 } else { 0 }
            })
        })
    };
    let mut count = 0;
    let mut out = Vec::new();
    for packet in ts.chunks(188) {
        if packet[1..3] != [0x50, 0x00] {
            out.extend(packet);
            continue;
        }
        let old = &packet[5..];
        let end = 3 + usize::from(old[1] & 0x0f) * 256 + usize::from(old[2]) - 4;
        let streams = 12 + usize::from(old[11]);
        let mut section = old[..10].to_vec();
        section.extend((0xf000 | u16::try_from(about).expect("small")).to_be_bytes());
        // Private descriptors, of which nobody but their maker knows more.
        for part in vec![0xaa; about].chunks(200) {
            section.extend([0xf0, u8::try_from(part.len() - 2).expect("small")]);
            section.extend(&part[2..]);
        }
        let mut rest = &old[streams..end];
        for kind in types {
            let (one, more) = rest.split_at(5 + usize::from(rest[4]));
            section.push(kind);
            section.extend(&one[1..]);
            rest = more;
        }
        let len = u16::try_from(section.len() + 4 - 3).expect("small");
        section[1..3].copy_from_slice(&(0xb000 | len).to_be_bytes());
        section.extend(checksum(&section).to_be_bytes());
        for (n, part) in [&[0], &section[..]].concat().chunks(184).enumerate() {
            let mut packet = vec![0x47, if n == 0 { 0x50 } else { 0x10 }, 0, 0x10 | count];
            packet.extend(part);
            packet.resize(188, 0xff);
            out.extend(packet);
            count = (count + 1) % 16;
        }
    }
    out
}

#[test]
#[ignore = "needs ffmpeg"]
fn protection_in_a_table_longer_than_a_packet() {
    let folder = scratch("protected-long-table");
    let file = mux(&folder, "h264+aac", "in.ts", "");
    let ts = fs::read(&file).expect("read");
    let out = Output::new(folder.join("out.mkv"), Container::Mkv);
    let streams = vec![
        stream(VideoCodec::H264, Container::Ts),
        stream(AudioCodec::Aac, Container::Ts),
    ];
    let ops = || {
        [
            MediaOp::Remux {
                input: Input::new(&file, streams.clone()),
                out: out.clone(),
            },
            MediaOp::JoinSegments {
                init: None,
                segments: vec![file.clone()],
                streams: streams.clone(),
                out: out.clone(),
            },
        ]
    };
    for about in [100, 150, 160, 165, 170, 180, 300, 600] {
        fs::write(&file, with_long_tables(&ts, about, [0x1b, 0x0f])).expect("write");
        for op in ops() {
            run(op).unwrap_or_else(|error| panic!("{about}: {error}"));
            holds(&out.path, &["h264", "aac"], SECONDS);
            fs::remove_file(&out.path).expect("removed");
        }
        for types in [[0xdb, 0xcf], [0x1b, 0xcf]] {
            fs::write(&file, with_long_tables(&ts, about, types)).expect("write");
            for op in ops() {
                let (path, reason) = refused(op);
                assert_eq!(path, file);
                assert!(reason.contains("\"SAMPLE-AES\""), "{about}: {reason}");
            }
        }
    }
}

/// The description of a file in fragments, and each fragment.
fn fragments(file: &Path) -> (Vec<u8>, Vec<Vec<u8>>) {
    let bytes = fs::read(file).expect("read");
    let (mut init, mut fragments) = (Vec::new(), Vec::<Vec<u8>>::new());
    let mut rest = &bytes[..];
    while let Some((size, _)) = rest.split_first_chunk::<4>() {
        let (one, more) = rest.split_at(u32::from_be_bytes(*size) as usize);
        match &one[4..8] {
            b"moof" => fragments.push(one.to_vec()),
            b"mdat" => fragments.last_mut().expect("a moof").extend(one),
            b"mfra" => {}
            _ => init.extend(one),
        }
        rest = more;
    }
    (init, fragments)
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_protected_programme_after_a_clear_opening() {
    let folder = scratch("protected-fragments");
    let movflags = "-movflags +frag_keyframe+empty_moov+default_base_moof";
    let encryption = "-encryption_scheme cenc-aes-ctr \
                      -encryption_key 00112233445566778899aabbccddeeff \
                      -encryption_kid 112233445566778899aabbccddeeff00";
    let clear = mux(&folder, "h264+aac", "clear.mp4", movflags);
    ffmpeg(
        &folder,
        &format!("-i clear.mp4 -c copy {movflags} {encryption} cenc.mp4"),
    );
    let (init, clear) = fragments(&clear);
    let (_, encrypted) = fragments(&folder.join("cenc.mp4"));
    assert!(clear.len() >= 4 && clear.len() == encrypted.len());

    let out = Output::new(folder.join("out.mp4"), Container::Mp4);
    let codecs: [Codec; 2] = [VideoCodec::H264.into(), AudioCodec::Aac.into()];
    let in_mp4 = codecs.map(|codec| stream(codec, Container::Mp4)).to_vec();
    let write = |name: String, bytes: &[u8]| {
        let path = folder.join(name);
        fs::write(&path, bytes).expect("write");
        path
    };
    let join = |segments: &[PathBuf]| MediaOp::JoinSegments {
        init: Some(folder.join("init")),
        segments: segments.to_vec(),
        streams: in_mp4.clone(),
        out: out.clone(),
    };
    write("init".into(), &init);
    // Which of the fragments are the encrypted ones.
    for protected in [&[][..], &[2, 3], &[1], &[0], &[3]] {
        let pieces: Vec<&[u8]> = (0..4)
            .map(|n| {
                if protected.contains(&n) {
                    &encrypted[n][..]
                } else {
                    &clear[n]
                }
            })
            .collect();
        let segments: Vec<PathBuf> = pieces
            .iter()
            .enumerate()
            .map(|(n, piece)| write(format!("{n}.m4s"), piece))
            .collect();
        let whole = write("whole.mp4".into(), &[&init, &pieces.concat()[..]].concat());
        let remuxes = [in_mp4.clone(), codecs.map(StreamDesc::new).to_vec()].map(|streams| {
            let input = Input::new(&whole, streams);
            MediaOp::Remux {
                input,
                out: out.clone(),
            }
        });
        let Some(first) = protected.first() else {
            for op in remuxes.into_iter().chain([join(&segments)]) {
                run(op).expect("nothing wrong with it");
                plays(&out.path);
                fs::remove_file(&out.path).expect("removed");
            }
            continue;
        };
        let (path, reason) = refused(join(&segments));
        assert_eq!(path, segments[*first]);
        assert!(reason.starts_with("it is protected (DRM, "), "{reason}");
        for op in remuxes {
            let (path, reason) = refused(op);
            assert_eq!(path, whole);
            assert!(reason.starts_with("it is protected (DRM, "), "{reason}");
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn holes_and_scraps() {
    let folder = scratch("holes");
    let out = Output::new(folder.join("out.mkv"), Container::Mkv);
    let remux = |path: &Path, container| MediaOp::Remux {
        input: Input::new(
            path,
            vec![
                stream(VideoCodec::H264, container),
                stream(AudioCodec::Aac, container),
            ],
        ),
        out: out.clone(),
    };
    let fragments = "-movflags +frag_keyframe+empty_moov";
    for (name, container, options) in [
        ("a.mkv", Container::Mkv, "-cluster_time_limit 200"),
        ("a.ts", Container::Ts, ""),
        ("a.mp4", Container::Mp4, fragments),
    ] {
        let file = mux(&folder, "h264+aac", name, options);
        let mut bytes = fs::read(&file).expect("read");
        let third = bytes.len() / 3;
        bytes[third..2 * third].fill(0);
        fs::write(&file, bytes).expect("write");
        let (path, reason) = refused(remux(&file, container));
        assert_eq!(path, file);
        assert!(
            reason.starts_with("it is damaged from byte "),
            "{name}: {reason}"
        );
    }

    // Behind the last box there may be a tag, or whatever someone put there.
    let file = mux(&folder, "h264+aac", "tagged.mp4", "");
    let bytes = fs::read(&file).expect("read");
    let mut tag = b"TAGSome song".to_vec();
    tag.resize(128, 0);
    for rest in [&tag[..], b"\nadded by hand\n"] {
        fs::write(&file, [&bytes[..], rest].concat()).expect("write");
        run(remux(&file, Container::Mp4)).expect("nothing is missing");
        holds(&out.path, &["h264", "aac"], SECONDS);
        fs::remove_file(&out.path).expect("removed");
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn files_that_are_not_what_was_said() {
    let folder = scratch("wrong");
    let whole = mux(&folder, "h264+aac", "whole.mp4", "-movflags +faststart");
    let bytes = fs::read(&whole).expect("read");
    let short = folder.join("short.mp4");
    fs::write(&short, &bytes[..bytes.len() / 2]).expect("write");
    let vp9 = mux(&folder, "vp9", "vp9.mp4", "");
    let noise = folder.join("noise.mp4");
    fs::write(&noise, vec![0xa5; 5000]).expect("write");
    let remux = |path: &Path, streams| MediaOp::Remux {
        input: Input::new(path, streams),
        out: Output::new(folder.join("out.mkv"), Container::Mkv),
    };
    let both = || vec![h264(), aac().in_container(Container::Mp4)];
    assert_eq!(refused(remux(&short, both())).1, "it is cut short");
    assert_eq!(
        refused(remux(&vp9, vec![h264()])).1,
        "its video is VP9, not H.264"
    );
    assert_eq!(refused(remux(&vp9, vec![aac()])).1, "it has no audio track");
    for container in [
        Container::Mp4,
        Container::WebM,
        Container::Mkv,
        Container::Mp3,
        Container::Ogg,
        Container::Ts,
        Container::Aac,
    ] {
        let codec: Codec = match container {
            Container::Mp4 | Container::Ts => VideoCodec::H264.into(),
            Container::WebM | Container::Mkv => VideoCodec::Vp9.into(),
            Container::Mp3 => AudioCodec::Mp3.into(),
            Container::Ogg => AudioCodec::Opus.into(),
            _ => AudioCodec::Aac.into(),
        };
        let (path, reason) = refused(remux(&noise, vec![stream(codec, container)]));
        assert_eq!(path, noise, "{container}");
        println!("noise as {container}: {reason}");
        assert!(!reason.is_empty() && !reason.contains("cut short"));
    }
}

/// Breaks the header of a frame of AAC in the second half of a file: after
/// the sync word nothing in it makes sense.
fn break_a_header(file: &Path) {
    let mut bytes = fs::read(file).expect("read");
    let half = bytes.len() / 2;
    let at = (half..bytes.len() - 7)
        .find(|at| bytes[*at..].starts_with(&[0xff, 0xf1, 0x4c]))
        .expect("a frame at 48 kHz");
    bytes[at + 2] = 0xff;
    fs::write(file, bytes).expect("write");
}

#[test]
#[ignore = "needs ffmpeg"]
fn damage_that_stops_ffmpeg_is_the_inputs() {
    let folder = scratch("damaged");
    let video = mux(&folder, "h264", "v.mp4", "");
    let raw = mux(&folder, "aac", "a.aac", "");
    let ts = mux(&folder, "h264+aac", "clip.ts", "");
    let damaged = "it is damaged".to_owned();
    for (file, streams) in [
        (&raw, vec![stream(AudioCodec::Aac, Container::Aac)]),
        (
            &ts,
            vec![
                stream(VideoCodec::H264, Container::Ts),
                stream(AudioCodec::Aac, Container::Ts),
            ],
        ),
    ] {
        let remux = || MediaOp::Remux {
            input: Input::new(file, streams.clone()),
            out: Output::new(folder.join("out.mkv"), Container::Mkv),
        };
        fs::remove_file(run(remux()).expect("it is sound").path).expect("removed");
        break_a_header(file);
        assert_eq!(refused(remux()), (file.clone(), damaged.clone()));
    }
    // One of two.
    let merge = MediaOp::Merge {
        video: Input::new(&video, vec![h264()]),
        audio: vec![Input::new(
            &raw,
            vec![stream(AudioCodec::Aac, Container::Aac)],
        )],
        subtitles: vec![],
        out: Output::new(folder.join("out.mp4"), Container::Mp4),
    };
    assert_eq!(refused(merge), (raw.clone(), damaged));
    // One of the pieces of a stream, and nobody can say which.
    let whole = fs::read(mux(&folder, "aac", "b.aac", "")).expect("read");
    let first = folder.join("first.aac");
    fs::write(&first, whole).expect("write");
    let error = run(MediaOp::JoinSegments {
        init: None,
        segments: vec![first, raw],
        streams: vec![stream(AudioCodec::Aac, Container::Aac)],
        out: Output::new(folder.join("out.m4a"), Container::M4a),
    })
    .expect_err("it is damaged");
    let text = error.to_string();
    assert!(
        text.starts_with("ffmpeg failed: Error parsing ADTS frame header!"),
        "{text}"
    );
}

#[test]
#[ignore = "needs ffmpeg"]
fn raw_audio_of_every_rate_and_what_is_none() {
    let folder = scratch("raw-audio");
    let extract = |path: &Path, codec, container, convert: Option<AudioCodec>| {
        let to = convert.map_or(Container::Mkv, |_| Container::Mp3);
        MediaOp::ExtractAudio {
            input: Input::new(path, vec![stream(codec, container)]),
            out: Output::new(folder.join("out"), to),
            convert: convert.map(AudioTarget::new),
        }
    };
    for (codec, container, encoder, rates) in [
        (
            AudioCodec::Mp3,
            Container::Mp3,
            "libmp3lame -f mp3",
            &[8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000][..],
        ),
        (
            AudioCodec::Aac,
            Container::Aac,
            "aac -f adts",
            &[8000, 16000, 24000, 44100, 48000, 96000],
        ),
    ] {
        for rate in rates {
            for options in ["-b:a 8k -ac 1", "-b:a 64k -ac 2", "-b:a 320k -ac 2"] {
                ffmpeg(
                    &folder,
                    &format!(
                        "-f lavfi -i sine=440:r={rate}:d=1 {options} \
                         -metadata title=Song -c:a {encoder} sound"
                    ),
                );
                let sound = folder.join("sound");
                let done = run(extract(&sound, codec, container, None))
                    .unwrap_or_else(|error| panic!("{container}, {rate}, {options}: {error}"));
                fs::remove_file(&done.path).expect("removed");
            }
        }
        // Still encrypted, as pieces are when nobody took the key for them.
        // The tag before it may be in the clear.
        let sound = folder.join("sound");
        let mut state = 1u32;
        let hidden: Vec<u8> = fs::read(&sound)
            .expect("read")
            .into_iter()
            .map(|byte| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                byte ^ state.to_be_bytes()[0]
            })
            .collect();
        let tag = b"ID3\x04\0\0\0\0\0\x0aPRIV\0\0\0\0\0\0";
        for bytes in [hidden.clone(), [&tag[..], &hidden].concat()] {
            fs::write(&sound, bytes).expect("write");
            for convert in [None, Some(AudioCodec::Mp3)] {
                let (path, reason) = refused(extract(&sound, codec, container, convert));
                assert_eq!(path, sound);
                assert!(reason.starts_with("it is not "), "{reason}");
            }
        }
    }
}

#[test]
#[ignore = "needs ffmpeg"]
fn the_shared_suite() {
    let folder = scratch("conformance");
    let input =
        |folder: &Path, codecs, name, streams| Input::new(mux(folder, codecs, name, ""), streams);
    let cases = vec![
        Case::new("merge", move |folder: &Path| {
            Ok(MediaOp::Merge {
                video: input(folder, "h264", "v.mp4", vec![h264()]),
                audio: vec![input(folder, "aac", "a.m4a", vec![aac()])],
                subtitles: vec![],
                out: Output::new(folder.join("out.mp4"), Container::Mp4),
            })
        }),
        Case::new("remux", move |folder: &Path| {
            Ok(MediaOp::Remux {
                input: input(
                    folder,
                    "h264+aac",
                    "in.ts",
                    vec![
                        stream(VideoCodec::H264, Container::Ts),
                        stream(AudioCodec::Aac, Container::Ts),
                    ],
                ),
                out: Output::new(folder.join("out.mkv"), Container::Mkv),
            })
        }),
        Case::new("join", move |folder: &Path| {
            let whole = mux(folder, "aac", "in.ts", "");
            Ok(MediaOp::JoinSegments {
                init: None,
                segments: vec![whole],
                streams: vec![stream(AudioCodec::Aac, Container::Ts)],
                out: Output::new(folder.join("out.m4a"), Container::M4a),
            })
        }),
        Case::new("extract", move |folder: &Path| {
            Ok(MediaOp::ExtractAudio {
                input: input(folder, "aac", "in.m4a", vec![aac()]),
                out: Output::new(folder.join("out.mp3"), Container::Mp3),
                convert: Some(AudioTarget::new(AudioCodec::Mp3)),
            })
        }),
        Case::new("tag with a cover", move |folder: &Path| {
            let cover = folder.join("cover.png");
            fs::copy(masters().join("cover.png"), &cover).expect("copy");
            let file = mux(folder, "h264+aac", "in.mkv", "");
            Ok(MediaOp::Tag {
                out: Output::new(&file, Container::Mkv),
                input: Input::new(file, vec![stream(VideoCodec::H264, Container::Mkv)]),
                tags: some_tags(),
                cover: Some(cover),
            })
        }),
    ];
    let backends: Vec<Arc<dyn MediaBackend>> = vec![Arc::new(backend().clone())];
    let report = block_on(conformance::run(&backends, &cases, &folder));
    println!("{report}");
    assert!(report.all_passed(), "{report}");
}
