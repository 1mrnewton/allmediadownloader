//! The outputs as another reader sees them.
//!
//! Every other test reads the backend's output with Cutlass's own reader.
//! This one asks ffprobe what each file holds, and has ffmpeg decode it:
//! the picture and the sound that come out of an output have to be the
//! picture and the sound that come out of its inputs.
//!
//! It needs ffprobe and ffmpeg, so it is ignored by default:
//!
//! ```text
//! cargo test -p allmedia-media-cutlass --test ffprobe -- --ignored
//! ```
//!
//! The programs are looked for in `FFPROBE` and `FFMPEG`, then in
//! `/opt/homebrew/bin`, then on the `PATH`.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use allmedia_media::{Container, Input, MediaOp, Output, StreamDesc, VideoCodec};

use support::{INIT, PICTURE, PICTURE_SCALE, SEGMENTS, SOUND_SCALE, aac, fixture, h264, place};

fn program(name: &str) -> PathBuf {
    if let Some(set) = std::env::var_os(name.to_uppercase()) {
        return PathBuf::from(set);
    }
    let brewed = Path::new("/opt/homebrew/bin").join(name);
    if brewed.exists() {
        brewed
    } else {
        PathBuf::from(name)
    }
}

/// One stream as ffprobe reports it.
#[derive(Debug, Clone, PartialEq)]
struct Stream {
    codec: String,
    tag: String,
    start: f64,
    duration: f64,
    frames: u32,
}

/// A file as ffprobe reports it.
#[derive(Debug, Clone, PartialEq)]
struct Probed {
    streams: Vec<Stream>,
    start: f64,
    duration: f64,
}

fn probe(path: &Path) -> Probed {
    let output = Command::new(program("ffprobe"))
        // The packets are counted by reading them: a fragmented file
        // does not say how many it has.
        .args(["-v", "error", "-count_packets", "-show_entries"])
        .arg("stream=codec_name,codec_tag_string,start_time,duration,nb_read_packets:format=start_time,duration")
        .args(["-of", "compact"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "ffprobe on {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("ffprobe writes text");
    let mut probed = Probed {
        streams: Vec::new(),
        start: 0.0,
        duration: 0.0,
    };
    for line in text.lines() {
        let mut fields = line.split('|');
        let section = fields.next().expect("a section");
        let value = |key: &str| {
            line.split('|')
                .find_map(|field| field.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or_else(|| panic!("no {key} in {line}"))
        };
        let number = |key: &str| -> f64 {
            value(key)
                .parse()
                .unwrap_or_else(|_| panic!("{key} in {line}"))
        };
        match section {
            "stream" => probed.streams.push(Stream {
                codec: value("codec_name").to_owned(),
                tag: value("codec_tag_string").to_owned(),
                start: number("start_time"),
                duration: number("duration"),
                frames: value("nb_read_packets").parse().expect("a packet count"),
            }),
            "format" => {
                probed.start = number("start_time");
                probed.duration = number("duration");
            }
            other => panic!("ffprobe section {other}"),
        }
    }
    probed
}

/// When each packet of one stream is shown and for how long, in seconds,
/// as ffprobe reads them. `stream` is a stream number or a kind (`v`, `a`).
fn packets(path: &Path, stream: &str) -> Vec<(f64, f64)> {
    let output = Command::new(program("ffprobe"))
        .args(["-v", "error", "-select_streams", stream])
        .args(["-show_entries", "packet=pts_time,duration_time"])
        .args(["-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "ffprobe on {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("ffprobe writes text")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut fields = line.split(',');
            let mut number = || -> f64 {
                fields
                    .next()
                    .and_then(|field| field.trim().parse().ok())
                    .unwrap_or_else(|| panic!("a packet time in {line:?}"))
            };
            (number(), number())
        })
        .collect()
}

/// The MD5 of everything ffmpeg decodes from the streams of one kind
/// (`v` or `a`) of a file. A warning from the decoder fails the test.
fn decoded(path: &Path, kind: &str) -> String {
    let output = Command::new(program("ffmpeg"))
        .args(["-v", "warning", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", &format!("0:{kind}"), "-f", "md5", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "ffmpeg decoding {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("ffmpeg writes text");
    assert!(text.starts_with("MD5="), "{text}");
    text.trim().to_owned()
}

/// Where an output's track comes from: a file, and its stream of one kind.
struct Origin {
    file: PathBuf,
    kind: &'static str,
}

fn check(name: &str, output: &Path, format: &str, origins: &[Origin]) {
    let got = probe(output);
    assert_eq!(got.streams.len(), origins.len(), "{name}: {got:?}");
    assert!(got.start.abs() < 0.001, "{name}: starts at {}", got.start);
    // The file's own name for what it is, read from its first bytes.
    let head = fs::read(output).expect("read the output");
    assert_eq!(&head[4..12], format.as_bytes(), "{name}");

    let wanted: Vec<Stream> = origins
        .iter()
        .map(|origin| {
            let codec = if origin.kind == "v" { "video" } else { "audio" };
            let all = probe(&origin.file);
            let output = Command::new(program("ffprobe"))
                .args(["-v", "error", "-select_streams", origin.kind])
                .args(["-show_entries", "stream=index", "-of", "csv=p=0"])
                .arg(&origin.file)
                .output()
                .expect("run ffprobe");
            let index: usize = String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .unwrap_or_else(|| panic!("{name}: no {codec} in {}", origin.file.display()))
                .trim()
                .parse()
                .expect("a stream index");
            all.streams[index].clone()
        })
        .collect();
    // The inputs' own start, when even the earliest of them is late.
    let late_by = wanted
        .iter()
        .map(|stream| stream.start)
        .fold(f64::INFINITY, f64::min)
        .max(0.0);
    let mut ends: f64 = 0.0;
    for (index, ((got, want), origin)) in got.streams.iter().zip(&wanted).zip(origins).enumerate() {
        assert_eq!(got.codec, want.codec, "{name}");
        assert_eq!(got.tag, want.tag, "{name}");
        assert_eq!(got.frames, want.frames, "{name}: {} packets", got.codec);
        assert!(
            (got.start - (want.start - late_by)).abs() < 0.001,
            "{name}: {} starts at {}, expected {}",
            got.codec,
            got.start,
            want.start - late_by
        );
        // Every packet is shown when the input showed it, and as long.
        let shown = packets(output, &index.to_string());
        let wanted = packets(&origin.file, origin.kind);
        assert_eq!(shown.len(), wanted.len(), "{name}: {} packets", got.codec);
        for (number, (got_packet, want_packet)) in shown.iter().zip(&wanted).enumerate() {
            let (at, lasts) = *got_packet;
            let (want_at, want_lasts) = (want_packet.0 - late_by, want_packet.1);
            assert!(
                (at - want_at).abs() < 0.001 && (lasts - want_lasts).abs() < 0.001,
                "{name}: {} packet {number} is shown at {at} for {lasts}, expected {want_at} for {want_lasts}",
                got.codec
            );
            ends = ends.max(want_at + want_lasts);
        }
        // What a player shows and plays is the same, sample for sample.
        assert_eq!(
            decoded(output, origin.kind),
            decoded(&origin.file, origin.kind),
            "{name}: the decoded {} differs",
            got.codec
        );
    }
    // The file says it is as long as its last packet runs, within a frame.
    assert!(
        (got.duration - ends).abs() <= support::ONE_FRAME,
        "{name}: lasts {}, expected {ends}",
        got.duration
    );
}

#[test]
#[ignore = "needs ffprobe and ffmpeg"]
fn ffprobe_and_ffmpeg_read_every_output_as_they_read_its_inputs() {
    let (mp4, m4a) = (Container::Mp4, Container::M4a);
    let dir = support::scratch("ffprobe");
    let video = |name: &str| Origin {
        file: fixture(name),
        kind: "v",
    };
    let audio = |name: &str| Origin {
        file: fixture(name),
        kind: "a",
    };

    let merges = [
        ("h264.mp4", VideoCodec::H264, "aac.m4a"),
        ("h264.frag.mp4", VideoCodec::H264, "aac.frag.m4a"),
        ("hevc.mp4", VideoCodec::Hevc, "aac.m4a"),
        ("av1.mp4", VideoCodec::Av1, "aac.m4a"),
    ];
    for (picture, codec, sound) in merges {
        let name = format!("merge {picture} + {sound}");
        let out = dir.join(format!("merged-{picture}"));
        let op = MediaOp::Merge {
            video: Input::new(
                fixture(picture),
                vec![StreamDesc::video(codec).in_container(mp4)],
            ),
            audio: vec![Input::new(fixture(sound), vec![aac(m4a)])],
            subtitles: vec![],
            out: Output::new(&out, mp4),
        };
        support::run(op).unwrap_or_else(|error| panic!("{name}: {error}"));
        check(&name, &out, "ftypisom", &[video(picture), audio(sound)]);
    }

    // The pieces of a stream, against the stream they were cut from.
    let whole = dir.join("stream.mp4");
    let mut bytes = fs::read(fixture(INIT)).expect("read");
    for segment in SEGMENTS {
        bytes.extend(fs::read(fixture(segment)).expect("read"));
    }
    fs::write(&whole, bytes).expect("write");
    let out = dir.join("joined.mp4");
    let op = MediaOp::JoinSegments {
        init: Some(place(INIT, &dir).expect("place")),
        segments: SEGMENTS
            .iter()
            .map(|name| place(name, &dir).expect("place"))
            .collect(),
        streams: vec![h264(mp4), aac(mp4)],
        out: Output::new(&out, mp4),
    };
    support::run(op).expect("joined");
    let of = |kind| Origin {
        file: whole.clone(),
        kind,
    };
    check("join segments", &out, "ftypisom", &[of("v"), of("a")]);

    for name in ["av.frag.mp4", "av.mp4"] {
        let out = dir.join(format!("remuxed-{name}"));
        let op = MediaOp::Remux {
            input: Input::new(fixture(name), vec![h264(mp4), aac(mp4)]),
            out: Output::new(&out, mp4),
        };
        support::run(op).expect("remuxed");
        let case = format!("remux {name}");
        check(&case, &out, "ftypisom", &[video(name), audio(name)]);

        let out = dir.join(format!("audio-of-{name}.m4a"));
        let op = MediaOp::ExtractAudio {
            input: Input::new(fixture(name), vec![h264(mp4), aac(mp4)]),
            out: Output::new(&out, m4a),
            convert: None,
        };
        support::run(op).expect("extracted");
        let case = format!("extract audio from {name}");
        check(&case, &out, "ftypM4A ", &[audio(name)]);
    }

    let out = dir.join("remuxed.m4a");
    let op = MediaOp::Remux {
        input: Input::new(fixture("aac.frag.m4a"), vec![aac(m4a)]),
        out: Output::new(&out, m4a),
    };
    support::run(op).expect("remuxed");
    check(
        "remux aac.frag.m4a",
        &out,
        "ftypM4A ",
        &[audio("aac.frag.m4a")],
    );
}

#[test]
#[ignore = "needs ffprobe and ffmpeg"]
fn ffprobe_and_ffmpeg_read_a_stream_whose_times_were_mended() {
    // Pieces that start 5 ms early, and a clock that starts again half way.
    let mut stream = support::stream(40, |_| true);
    stream.retime(|piece, track, time| {
        let scale = if track == PICTURE {
            PICTURE_SCALE
        } else {
            SOUND_SCALE
        };
        let restart = if piece >= 20 { 20 * 480 } else { 0 };
        time - (restart + 5 * (piece as i64 % 20)) * scale / 1000
    });
    let dir = support::scratch("ffprobe-mended");
    let paths = stream.write(&dir);
    let out = dir.join("joined.mp4");
    let op = MediaOp::JoinSegments {
        init: Some(paths[0].clone()),
        segments: paths[1..].to_vec(),
        streams: vec![h264(Container::Mp4), aac(Container::Mp4)],
        out: Output::new(&out, Container::Mp4),
    };
    support::run(op).expect("joined");

    // ffprobe finds the same moments the other tests read with Cutlass.
    let movie = support::read(&out).expect("read back");
    for (kind, track) in [("v", movie.video()), ("a", movie.audio())] {
        let seen = packets(&out, kind);
        assert_eq!(seen.len(), track.samples.len(), "{kind}");
        for (number, ((at, _), shown)) in seen.iter().zip(track.shown()).enumerate() {
            assert!(
                (at - shown).abs() < 0.001,
                "{kind} packet {number}: {at}, not {shown}"
            );
        }
        // It decodes from end to end without a warning.
        decoded(&out, kind);
    }
    let probed = probe(&out);
    assert!(
        (probed.duration - movie.ends()).abs() < 0.001,
        "{} s, not {}",
        probed.duration,
        movie.ends()
    );
}
