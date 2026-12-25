//! A `Yes` is a promise. This asks about every combination of codecs and
//! containers there is, and carries out each operation that gets a yes, with
//! the real program and a file of exactly that shape.
//!
//! It takes a minute or two and needs ffmpeg and ffprobe:
//! `cargo test --test every_yes -- --ignored`.

mod support;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use allmedia_media::{
    AudioCodec, AudioTarget, CancelToken, Codec, Container, Input, MediaBackend, MediaOp,
    NoProgress, OpKind, OpSpec, Output, StreamDesc, SubtitleFormat, SubtitleInput, Tags,
    VideoCodec,
};
use support::{
    block_on,
    media::{SECONDS, backend, masters, mux, probe},
    names, scratch,
};

const CONTAINERS: [Container; 8] = [
    Container::Mp4,
    Container::M4a,
    Container::WebM,
    Container::Mkv,
    Container::Mp3,
    Container::Ogg,
    Container::Ts,
    Container::Aac,
];

const VIDEOS: [VideoCodec; 4] = [
    VideoCodec::H264,
    VideoCodec::Hevc,
    VideoCodec::Vp9,
    VideoCodec::Av1,
];

const AUDIOS: [AudioCodec; 5] = [
    AudioCodec::Aac,
    AudioCodec::Mp3,
    AudioCodec::Opus,
    AudioCodec::Vorbis,
    AudioCodec::Flac,
];

/// ffmpeg's name for a codec.
fn name(codec: Codec) -> &'static str {
    match codec {
        Codec::Video(Some(VideoCodec::H264)) => "h264",
        Codec::Video(Some(VideoCodec::Hevc)) => "hevc",
        Codec::Video(Some(VideoCodec::Vp9)) => "vp9",
        Codec::Video(Some(VideoCodec::Av1)) => "av1",
        Codec::Audio(Some(AudioCodec::Aac)) => "aac",
        Codec::Audio(Some(AudioCodec::Mp3)) => "mp3",
        Codec::Audio(Some(AudioCodec::Opus)) => "opus",
        Codec::Audio(Some(AudioCodec::Vorbis)) => "vorbis",
        Codec::Audio(Some(AudioCodec::Flac)) => "flac",
        Codec::Subtitle(Some(SubtitleFormat::WebVtt)) => "webvtt",
        Codec::Subtitle(Some(SubtitleFormat::Srt)) => "subrip",
        Codec::Subtitle(Some(SubtitleFormat::Ass)) => "ass",
        other => panic!("no file is made of {other}"),
    }
}

fn muxer(codecs: &[Codec], container: Container) -> &'static str {
    let only_aac = || codecs.iter().all(|codec| name(*codec) == "aac");
    match container {
        // M4A is MP4 by another name, and what is in it is read the same.
        Container::M4a if only_aac() => "ipod",
        Container::Mp4 | Container::M4a => "mp4",
        Container::WebM => "webm",
        Container::Mkv => "matroska",
        Container::Mp3 => "mp3",
        Container::Ogg => "ogg",
        Container::Ts => "mpegts",
        Container::Aac => "adts",
        other => panic!("no file is made as {other}"),
    }
}

/// A file with these codecs in this container, made once.
fn file(codecs: &[Codec], container: Container, options: &str) -> PathBuf {
    static MADE: OnceLock<(PathBuf, Mutex<BTreeSet<String>>)> = OnceLock::new();
    let (folder, made) = MADE.get_or_init(|| (scratch("every-inputs"), Mutex::default()));
    let kind = muxer(codecs, container);
    let codecs = named(codecs).join("+");
    let mark = if options.is_empty() {
        "whole"
    } else {
        "pieces"
    };
    let file = format!("{codecs}-{mark}.{kind}");
    // MP4 has subtitles in a form of its own.
    let own = if kind == "mp4" { "-c:s mov_text" } else { "" };
    let mut made = made.lock().expect("lock");
    if made.insert(file.clone()) {
        mux(
            folder,
            &codecs,
            &file,
            &format!("{own} {options} -f {kind}"),
        );
    }
    folder.join(file)
}

/// The file, cut into pieces as a stream would be. The first is the init
/// piece where the container has one.
fn pieces(codecs: &[Codec], container: Container) -> Vec<PathBuf> {
    let options = match container {
        Container::Mp4 | Container::M4a => {
            "-movflags frag_keyframe+empty_moov+default_base_moof -frag_duration 300000"
        }
        Container::WebM | Container::Mkv => "-cluster_time_limit 300 -live 1",
        Container::Mp3 => "-write_xing 0 -id3v2_version 0",
        _ => " ",
    };
    let whole = file(codecs, container, options);
    let bytes = fs::read(&whole).expect("read");
    let find = |mark: &[u8], back: usize| -> Vec<usize> {
        bytes
            .windows(mark.len())
            .enumerate()
            .filter(|(at, window)| *window == mark && *at > back)
            .map(|(at, _)| at - back)
            .collect()
    };
    let cuts = match container {
        Container::Mp4 | Container::M4a => find(b"moof", 4),
        Container::WebM | Container::Mkv => find(b"\x1f\x43\xb6\x75", 0),
        Container::Ogg => find(b"OggS", 0),
        Container::Ts => (1..5).map(|n| n * bytes.len() / 188 / 5 * 188).collect(),
        // Between two frames: each starts with the same two bytes.
        _ => {
            let frames = find(&bytes[..2], 0);
            frames.chunks(20).map(|some| some[0]).skip(1).collect()
        }
    };
    assert!(cuts.len() >= 2, "{}: {cuts:?}", whole.display());
    let ends = cuts.iter().copied().chain([bytes.len()]);
    let starts = [0].into_iter().chain(cuts.iter().copied());
    starts
        .zip(ends)
        .enumerate()
        .map(|(n, (start, end))| {
            let path = whole.with_extension(format!("{}.{n}", muxer(codecs, container)));
            // Two operations can want the same pieces at once; a piece
            // that is there is whole.
            if !path.exists() {
                let made = path.with_extension(format!("made-{:?}", thread::current().id()));
                fs::write(&made, &bytes[start..end]).expect("write");
                fs::rename(&made, &path).expect("rename");
            }
            path
        })
        .collect()
}

fn describe(codecs: &[Codec], container: Container) -> Vec<StreamDesc> {
    codecs
        .iter()
        .map(|codec| match *codec {
            Codec::Video(codec) => StreamDesc::video(codec),
            Codec::Audio(codec) => StreamDesc::audio(codec),
            Codec::Subtitle(format) => StreamDesc::subtitle(format),
        })
        .map(|stream| stream.in_container(container))
        .collect()
}

/// An operation to make once its shape got a yes, and what comes out.
struct Question {
    spec: OpSpec,
    make: Box<dyn Fn(Output) -> MediaOp + Send + Sync>,
    codecs: Vec<String>,
}

/// Every way to say the same streams: as they are, without the container,
/// and without the codecs.
fn ways(codecs: &[Codec], container: Container) -> Vec<Vec<StreamDesc>> {
    let whole = describe(codecs, container);
    let mut no_container = whole.clone();
    let mut no_codec = whole.clone();
    let mut nothing = whole.clone();
    for (n, codec) in codecs.iter().enumerate() {
        no_container[n].container = None;
        nothing[n].container = None;
        no_codec[n].codec = match codec {
            Codec::Video(_) => Codec::Video(None),
            Codec::Audio(_) => Codec::Audio(None),
            Codec::Subtitle(_) => Codec::Subtitle(None),
        };
        nothing[n].codec = no_codec[n].codec;
    }
    vec![whole, no_container, no_codec, nothing]
}

/// Codecs that can be together in one input file.
fn shapes() -> Vec<Vec<Codec>> {
    let mut shapes: Vec<Vec<Codec>> = Vec::new();
    for video in VIDEOS {
        shapes.push(vec![video.into()]);
        for audio in AUDIOS {
            shapes.push(vec![video.into(), audio.into()]);
        }
    }
    shapes.extend(AUDIOS.map(|audio| vec![audio.into()]));
    shapes
}

/// Whether there can be such a file: some muxer writes it. The backend must
/// not say yes to an input this says no to.
fn exists(codecs: &[Codec], container: Container) -> bool {
    codecs.iter().all(|codec| {
        let names: &[&str] = match container {
            Container::Mp4 | Container::M4a => {
                &["h264", "hevc", "vp9", "av1", "aac", "mp3", "opus", "flac"]
            }
            Container::Aac => &["aac"],
            Container::WebM => &["vp9", "av1", "opus", "vorbis"],
            Container::Mkv => return true,
            Container::Mp3 => &["mp3"],
            Container::Ogg => &["opus", "vorbis", "flac"],
            Container::Ts => &["h264", "hevc", "aac", "mp3"],
            _ => &[],
        };
        names.contains(&name(*codec))
    })
}

fn named(codecs: &[Codec]) -> Vec<String> {
    codecs.iter().map(|codec| name(*codec).to_owned()).collect()
}

fn first_audio(codecs: &[Codec]) -> Option<Codec> {
    let mut audio = codecs.iter().filter(|c| matches!(c, Codec::Audio(_)));
    audio.next().copied()
}

fn questions() -> Vec<Question> {
    let mut all = Vec::new();
    for codecs in shapes() {
        for from in CONTAINERS {
            if exists(&codecs, from) {
                about_one_file(&codecs, from, &mut all);
            }
        }
    }
    about_merges(&mut all);
    about_subtitles(&mut all);
    about_subtitles_inside(&mut all);
    all
}

fn about_one_file(codecs: &[Codec], from: Container, all: &mut Vec<Question>) {
    let (inside, made_of) = (codecs.to_vec(), codecs.to_vec());
    for (way, streams) in ways(codecs, from).into_iter().enumerate() {
        for to in CONTAINERS {
            let (inside, said) = (inside.clone(), streams.clone());
            all.push(Question {
                spec: OpSpec::new(OpKind::Remux, streams.clone(), to),
                make: Box::new(move |out| MediaOp::Remux {
                    input: Input::new(file(&inside, from, ""), said.clone()),
                    out,
                }),
                codecs: named(codecs),
            });
            let (inside, said) = (made_of.clone(), streams.clone());
            all.push(Question {
                spec: OpSpec::new(OpKind::JoinSegments, streams.clone(), to),
                make: Box::new(move |out| MediaOp::JoinSegments {
                    init: None,
                    segments: pieces(&inside, from),
                    streams: said.clone(),
                    out,
                }),
                codecs: named(codecs),
            });
            let Some(audio) = first_audio(codecs) else {
                continue;
            };
            let mut targets = vec![None];
            for codec in AUDIOS {
                targets.push(Some(AudioTarget::new(codec)));
                // What else is in the file has no say in the bitrate, and
                // neither has what was said about it.
                if codecs.len() == 1 && way == 0 {
                    targets.push(Some(AudioTarget::new(codec).at_kbps(32)));
                    targets.push(Some(AudioTarget::new(codec).at_kbps(256)));
                }
            }
            for convert in targets {
                let mut spec = OpSpec::new(OpKind::ExtractAudio, streams.clone(), to);
                spec.convert = convert;
                let (inside, said) = (made_of.clone(), streams.clone());
                all.push(Question {
                    spec,
                    make: Box::new(move |out| MediaOp::ExtractAudio {
                        input: Input::new(file(&inside, from, ""), said.clone()),
                        out,
                        convert,
                    }),
                    codecs: named(&[convert.map_or(audio, |target| target.codec.into())]),
                });
            }
        }
        for cover in [None, Some("cover.jpg"), Some("cover.png")] {
            let mut spec = OpSpec::new(OpKind::Tag, streams.clone(), from);
            spec.cover = cover.is_some();
            let (inside, said) = (made_of.clone(), streams.clone());
            let mut expected = named(codecs);
            match cover {
                Some("cover.jpg") => expected.push("cover:mjpeg".into()),
                Some(_) => expected.push("cover:png".into()),
                None => {}
            }
            all.push(Question {
                spec,
                make: Box::new(move |out| {
                    let mut tags = Tags::default();
                    tags.title = Some("A title".into());
                    MediaOp::Tag {
                        input: Input::new(file(&inside, from, ""), said.clone()),
                        out,
                        tags,
                        cover: cover.map(|cover| masters().join(cover)),
                    }
                }),
                codecs: expected,
            });
        }
    }
}

fn about_merges(all: &mut Vec<Question>) {
    for video in VIDEOS {
        for from in CONTAINERS {
            if !exists(&[video.into()], from) {
                continue;
            }
            for audio in AUDIOS {
                for also_from in CONTAINERS {
                    if !exists(&[audio.into()], also_from) {
                        continue;
                    }
                    for to in CONTAINERS {
                        let videos = describe(&[video.into()], from);
                        let audios = describe(&[audio.into()], also_from);
                        let inputs = [videos.clone(), audios.clone()].concat();
                        all.push(Question {
                            spec: OpSpec::new(OpKind::Merge, inputs, to),
                            make: Box::new(move |out| MediaOp::Merge {
                                video: Input::new(file(&[video.into()], from, ""), videos.clone()),
                                audio: vec![Input::new(
                                    file(&[audio.into()], also_from, ""),
                                    audios.clone(),
                                )],
                                subtitles: vec![],
                                out,
                            }),
                            codecs: named(&[video.into(), audio.into()]),
                        });
                    }
                }
            }
        }
    }
}

const WORDS: [(SubtitleFormat, &str); 4] = [
    (
        SubtitleFormat::WebVtt,
        "WEBVTT\n\n00:00.500 --> 00:01.500\nHello\n",
    ),
    (
        SubtitleFormat::Srt,
        "1\n00:00:00,500 --> 00:00:01,500\nHello\n",
    ),
    (
        SubtitleFormat::Ass,
        "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Text\n\
         Dialogue: 0,0:00:00.50,0:00:01.50,Hello\n",
    ),
    (SubtitleFormat::Ttml, "<tt></tt>"),
];

/// ffmpeg's name for what subtitles are once they are in the output.
fn form_in(to: Container, format: SubtitleFormat) -> &'static str {
    match (to, format) {
        (Container::Mp4, _) => "mov_text",
        (Container::WebM, _) | (_, SubtitleFormat::WebVtt) => "webvtt",
        (_, SubtitleFormat::Srt) => "subrip",
        _ => "ass",
    }
}

fn about_subtitles(all: &mut Vec<Question>) {
    let folder = scratch("every-subtitles");
    for (n, (format, text)) in WORDS.iter().enumerate() {
        fs::write(folder.join(n.to_string()), text).expect("write");
        for video in VIDEOS {
            for to in CONTAINERS {
                let subtitle = SubtitleInput::new(folder.join(n.to_string()), *format);
                let videos = describe(&[video.into()], Container::Mkv);
                let inputs = [videos.clone(), vec![subtitle.stream()]].concat();
                let inside = form_in(to, *format);
                all.push(Question {
                    spec: OpSpec::new(OpKind::Merge, inputs, to),
                    make: Box::new(move |out| MediaOp::Merge {
                        video: Input::new(
                            file(&[video.into()], Container::Mkv, ""),
                            videos.clone(),
                        ),
                        audio: vec![],
                        subtitles: vec![subtitle.clone()],
                        out,
                    }),
                    codecs: vec![name(video.into()).into(), inside.into()],
                });
            }
        }
    }
}

/// Subtitles that are a track of the input, beside its video and audio.
fn about_subtitles_inside(all: &mut Vec<Question>) {
    let formats = [
        SubtitleFormat::WebVtt,
        SubtitleFormat::Srt,
        SubtitleFormat::Ass,
    ];
    for video in VIDEOS {
        for from in [Container::Mkv, Container::WebM, Container::Mp4] {
            let audio = match from {
                Container::Mp4 => AudioCodec::Aac,
                _ => AudioCodec::Opus,
            };
            if !exists(&[video.into(), audio.into()], from) {
                continue;
            }
            for format in formats {
                if from == Container::WebM && format != SubtitleFormat::WebVtt {
                    // No such file, and the next test sees to it.
                    continue;
                }
                let codecs = [video.into(), audio.into(), format.into()];
                for streams in ways(&codecs, from) {
                    let expected = |to| {
                        let mut names = named(&codecs[..2]);
                        names.push(form_in(to, format).into());
                        names
                    };
                    for to in CONTAINERS {
                        let said = streams.clone();
                        all.push(Question {
                            spec: OpSpec::new(OpKind::Remux, streams.clone(), to),
                            make: Box::new(move |out| MediaOp::Remux {
                                input: Input::new(file(&codecs, from, ""), said.clone()),
                                out,
                            }),
                            codecs: expected(to),
                        });
                    }
                    let said = streams.clone();
                    all.push(Question {
                        spec: OpSpec::new(OpKind::Tag, streams, from),
                        make: Box::new(move |out| {
                            let mut tags = Tags::default();
                            tags.title = Some("A title".into());
                            MediaOp::Tag {
                                input: Input::new(file(&codecs, from, ""), said.clone()),
                                out,
                                tags,
                                cover: None,
                            }
                        }),
                        codecs: expected(from),
                    });
                }
            }
        }
    }
}

/// Runs one operation and says what is wrong with the result, if anything.
fn answer(question: &Question, folder: &Path) -> Result<(), String> {
    let out = Output::new(folder.join("out"), question.spec.out);
    let op = (question.make)(out);
    if op.spec() != question.spec {
        return Err("the operation has another shape than was asked about".into());
    }
    let done = block_on(backend().run(op, &NoProgress, CancelToken::new()))
        .map_err(|error| error.to_string())?;
    let probe = probe(&done.path);
    if probe.codecs() != question.codecs {
        return Err(format!("it holds {:?}", probe.codecs()));
    }
    // Raw AAC and MP3 state no length, and ffprobe guesses.
    let guessed = matches!(done.container, Container::Aac | Container::Mp3);
    let off = (probe.duration() - SECONDS).abs();
    if off > 0.2 && !guessed {
        return Err(format!("it is {} s long", probe.duration()));
    }
    let format = probe.get("format/format_name").unwrap_or_default();
    let expected = match done.container {
        Container::Mp4 | Container::M4a => "mp4",
        Container::WebM | Container::Mkv => "matroska",
        Container::Aac => "aac",
        other => muxer(&[], other),
    };
    if !format.contains(expected) {
        return Err(format!("it is {format}"));
    }
    let left = names(folder);
    if left != ["out"] {
        return Err(format!("it left {left:?}"));
    }
    // What the backend says it wrote is what is there.
    let said: Vec<&str> = done
        .streams
        .iter()
        .filter(|stream| stream.codec.is_known())
        .filter(|stream| !matches!(stream.codec, Codec::Subtitle(_)))
        .map(|stream| name(stream.codec))
        .collect();
    let holds = probe.codecs();
    if !said.iter().all(|codec| holds.iter().any(|h| h == codec)) {
        return Err(format!("it holds {holds:?}, and was said to hold {said:?}"));
    }
    Ok(())
}

#[test]
#[ignore = "needs ffmpeg, and takes a minute"]
fn every_yes_is_kept() {
    let questions = questions();
    let promised: Vec<&Question> = questions
        .iter()
        .filter(|question| backend().supports(&question.spec).is_yes())
        .collect();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for question in &promised {
        *kinds.entry(question.spec.kind.to_string()).or_default() += 1;
    }
    println!(
        "{} questions, {} promises: {kinds:?}",
        questions.len(),
        promised.len()
    );
    assert_eq!(kinds.len(), 5, "every kind of operation is promised");

    masters();
    let next = AtomicUsize::new(0);
    let broken = Mutex::new(Vec::new());
    let root = scratch("every-outputs");
    let threads = thread::available_parallelism().map_or(4, |n| n.get().min(8));
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(question) = promised.get(n) else {
                        break;
                    };
                    let folder = root.join(n.to_string());
                    fs::create_dir(&folder).expect("a folder");
                    if let Err(problem) = answer(question, &folder) {
                        let line = format!("{}: {problem}", question.spec);
                        broken.lock().expect("lock").push(line);
                    }
                    let _ = fs::remove_dir_all(&folder);
                }
            });
        }
    });
    let broken = broken.into_inner().expect("lock");
    assert!(
        broken.is_empty(),
        "{} promises were not kept:\n{}",
        broken.len(),
        broken.join("\n")
    );
}

/// The list of files above has to be complete, or a yes could slip through
/// untested: whatever the backend agrees to read has to be one of them.
#[test]
#[ignore = "needs ffmpeg"]
fn no_yes_to_a_file_that_is_not_tested() {
    for format in [SubtitleFormat::Srt, SubtitleFormat::Ass] {
        let codecs = [VideoCodec::Vp9.into(), format.into()];
        for to in CONTAINERS {
            for kind in [OpKind::Remux, OpKind::JoinSegments, OpKind::Tag] {
                let spec = OpSpec::new(kind, describe(&codecs, Container::WebM), to);
                assert!(!backend().supports(&spec).is_yes(), "{spec}");
            }
        }
    }
    for codecs in shapes() {
        for from in CONTAINERS {
            if exists(&codecs, from) {
                continue;
            }
            for to in CONTAINERS {
                for kind in [OpKind::Remux, OpKind::JoinSegments, OpKind::Tag] {
                    let spec = OpSpec::new(kind, describe(&codecs, from), to);
                    assert!(!backend().supports(&spec).is_yes(), "{spec}");
                }
            }
        }
    }
}
