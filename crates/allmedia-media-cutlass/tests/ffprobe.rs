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

use support::{
    INIT, PICTURE, PICTURE_SCALE, SEGMENTS, SOUND_SCALE, aac, fixture, h264, place,
    ts::{self, Pieces},
};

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

/// Runs ffmpeg on test sources to make a file.
fn made(arguments: &str, to: &Path) {
    let output = Command::new(program("ffmpeg"))
        .args(["-v", "error", "-nostdin", "-y"])
        .args(arguments.split_whitespace())
        .arg(to)
        .output()
        .expect("run ffmpeg");
    assert!(
        output.status.success(),
        "{arguments}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Joins files, each the piece of a transport stream.
fn joined(name: &str, segments: Vec<PathBuf>, codec: VideoCodec) -> PathBuf {
    let dir = support::scratch(&format!("ffprobe-{name}"));
    let out = dir.join("joined.mp4");
    let op = MediaOp::JoinSegments {
        init: None,
        segments,
        streams: ts::both(codec),
        out: Output::new(&out, Container::Mp4),
    };
    support::run(op).unwrap_or_else(|error| panic!("{name}: {error}"));
    out
}

#[test]
#[ignore = "needs ffprobe and ffmpeg"]
fn ffprobe_and_ffmpeg_read_a_transport_stream_as_the_mp4_it_was_cut_from() {
    for (name, codec) in [
        ("h264", VideoCodec::H264),
        ("plain", VideoCodec::H264),
        ("hevc", VideoCodec::Hevc),
    ] {
        let dir = support::scratch(&format!("ffprobe-pieces-{name}"));
        let out = joined(name, Pieces::of(name).write(&dir), codec);
        let origin = fixture(&format!("ts/{name}.mp4"));
        let (got, want) = (probe(&out), probe(&origin));
        assert_eq!(got.streams.len(), 2, "{name}");
        for (got, want) in got.streams.iter().zip(&want.streams) {
            assert_eq!((&got.codec, &got.tag), (&want.codec, &want.tag), "{name}");
            assert_eq!(got.frames, want.frames, "{name}: {} packets", got.codec);
        }

        // The same pictures and the same sound, as far apart as they were.
        let mut shifts = Vec::new();
        for kind in ["v", "a"] {
            let (shown, wanted) = (packets(&out, kind), packets(&origin, kind));
            assert_eq!(shown.len(), wanted.len(), "{name}");
            for (number, (got, want)) in shown.iter().zip(&wanted).enumerate() {
                shifts.push(got.0 - want.0);
                // The origin cuts the end of the last sound, which a
                // transport stream can't say.
                let is_last = kind == "a" && number + 1 == wanted.len();
                assert!(
                    is_last || (got.1 - want.1).abs() < 0.001,
                    "{name}: {}",
                    got.1
                );
            }
        }
        for shift in &shifts {
            assert!((shift - shifts[0]).abs() < 0.001, "{name}: {shift}");
        }
        // It is longer by what is heard before the first picture now.
        let longer = got.duration - want.duration - shifts[0];
        assert!(longer.abs() <= support::ONE_FRAME, "{name}: {longer}");
        assert_eq!(decoded(&out, "v"), decoded(&origin, "v"), "{name}");
        // The origin has a note that the encoder's first packet is not to be
        // heard. A transport stream can't say so, and ffmpeg plays it.
        let whole = dir.join("whole.ts");
        fs::write(&whole, Pieces::of(name).whole()).expect("write");
        assert_eq!(decoded(&out, "a"), decoded(&whole, "a"), "{name}");
    }

    // The sound alone.
    let dir = support::scratch("ffprobe-pieces-sound");
    let op = ts::join(Pieces::of("h264").write(&dir), &dir, Container::M4a);
    let out = support::run(op).expect("joined").path;
    let whole = dir.join("whole.ts");
    fs::write(&whole, Pieces::of("h264").whole()).expect("write");
    assert_eq!(probe(&out).streams.len(), 1);
    assert_eq!(&fs::read(&out).expect("read")[4..12], b"ftypM4A ");
    assert_eq!(decoded(&out, "a"), decoded(&whole, "a"));
}

#[test]
#[ignore = "needs ffprobe and ffmpeg"]
fn ffmpeg_decodes_a_stream_whose_parameter_sets_change() {
    // The picture of each piece is encoded in another way. What ffmpeg makes
    // of the joined file has to be what it makes of the pieces, one by one.
    let source = "-f lavfi -i testsrc=size=64x48:rate=25 \
        -f lavfi -i sine=frequency=440:sample_rate=44100 -t 1 -pix_fmt yuv420p -c:a aac";
    let x264 = "-c:v libx264 -x264-params";
    let x265 = "-c:v libx265 -x265-params log-level=error";
    let cases = [
        (
            "same-number-h264",
            VideoCodec::H264,
            "avc1",
            [
                format!("{x264} bframes=2:ref=1"),
                format!("{x264} bframes=2:ref=3:cabac=0"),
            ],
        ),
        (
            "new-number-h264",
            VideoCodec::H264,
            "avc1",
            [
                format!("{x264} bframes=2:ref=1"),
                format!("{x264} bframes=2:ref=3:sps-id=1"),
            ],
        ),
        (
            "same-number-hevc",
            VideoCodec::Hevc,
            "hvc1",
            [
                format!("{x265}:bframes=2:ref=1:qp=30"),
                format!("{x265}:bframes=2:ref=3:qp=40:amp=1:rect=1"),
            ],
        ),
    ];
    for (name, codec, tag, ways) in cases {
        let dir = support::scratch(&format!("ffprobe-made-{name}"));
        let mut pieces = Vec::new();
        for number in 0..4 {
            let piece = dir.join(format!("{number}.ts"));
            let way = &ways[number % 2];
            made(
                &format!("{source} {way} -output_ts_offset {number}"),
                &piece,
            );
            pieces.push(piece);
        }
        let out = joined(name, pieces.clone(), codec);
        let probed = probe(&out);
        assert_eq!(probed.streams[0].tag, tag, "{name}");
        assert_eq!(probed.streams[0].frames, 100, "{name}");

        let mut wanted = Vec::new();
        for piece in &pieces {
            wanted.extend(pictures(piece));
        }
        assert_eq!(pictures(&out), wanted, "{name}");
        decoded(&out, "a");
    }
}

/// The MD5 of every picture ffmpeg decodes from a file.
fn pictures(path: &Path) -> Vec<String> {
    let output = Command::new(program("ffmpeg"))
        .args(["-v", "warning", "-nostdin", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v",
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ])
        .output()
        .expect("run ffmpeg");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "ffmpeg decoding {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("ffmpeg writes text")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.rsplit(", ").next().expect("a sum").to_owned())
        .collect()
}

#[test]
#[ignore = "needs ffprobe and ffmpeg"]
fn colour_formats_and_depths_are_described_as_ffmpeg_does() {
    let x264 = "libx264 -x264-params log-level=error";
    let x265 = "libx265 -x265-params log-level=error -tag:v hvc1";
    for (codec, encoder, format) in [
        (VideoCodec::H264, x264, "yuv420p10le"),
        (VideoCodec::H264, x264, "yuv422p10le"),
        (VideoCodec::H264, x264, "yuv444p"),
        (VideoCodec::H264, x264, "gray"),
        (VideoCodec::Hevc, x265, "yuv420p10le"),
        (VideoCodec::Hevc, x265, "yuv420p12le"),
        (VideoCodec::Hevc, x265, "yuv422p"),
        (VideoCodec::Hevc, x265, "yuv444p10le"),
    ] {
        let name = format!("{format}-{codec}").replace('.', "");
        let dir = support::scratch(&format!("ffprobe-format-{name}"));
        let (origin, stream) = (dir.join("origin.mp4"), dir.join("stream.ts"));
        // A size that is no multiple of the blocks a codec works in, so that
        // something is cut off the edges.
        let source = "-f lavfi -i testsrc=size=66x50:rate=25 \
            -f lavfi -i sine=frequency=440:sample_rate=48000 -t 0.4 -c:a aac -ac 2";
        made(
            &format!("{source} -pix_fmt {format} -c:v {encoder}"),
            &origin,
        );
        let from = origin.display();
        made(&format!("-i {from} -c copy"), &stream);
        let out = joined(&format!("of-{name}"), vec![stream], codec);

        let (got, want) = (support::read(&out), support::read(&origin));
        let (got, want) = (got.expect("read"), want.expect("read"));
        let (mut ours, theirs) = (got.video().extradata.clone(), &want.video().extradata);
        if codec == VideoCodec::Hevc {
            // ffmpeg has the encoder's note there as well.
            ours[22] = theirs[22];
        }
        assert_eq!(ours, theirs[..ours.len()], "{name}");
        assert_eq!(got.video().kind, want.video().kind, "{name}");
        assert_eq!(pictures(&out), pictures(&origin), "{name}");
    }
}

#[test]
#[ignore = "needs ffprobe and ffmpeg"]
fn pictures_that_stand_for_long_are_shown_when_the_stream_says() {
    // The frames of a test source at these moments, and pieces of so many
    // seconds, with pictures that are stored in another order and without.
    let cases = [
        ("one", "25", "lt(t,4)+eq(n,400)+gte(t,28.05)", 32, 4),
        (
            "two",
            "25",
            "lt(t,4)+eq(n,400)+eq(n,700)+gte(t,40.05)",
            44,
            4,
        ),
        ("every-12", "1/12", "1", 96, 12),
        ("every-10.4", "5/52", "1", 104, 10),
    ];
    for (name, rate, which, seconds, piece) in cases {
        for between in [0, 2] {
            let name = format!("{name}-{between}");
            let dir = support::scratch(&format!("ffprobe-still-{name}"));
            let list = dir.join("list.m3u8");
            made(
                &format!(
                    "-f lavfi -i testsrc=size=64x48:rate={rate},select='{which}' \
                     -f lavfi -i sine=frequency=440:sample_rate=44100 -t {seconds} \
                     -fps_mode passthrough -c:v libx264 -bf {between} -pix_fmt yuv420p \
                     -force_key_frames expr:gte(t,n_forced*{piece}) -c:a aac \
                     -f hls -hls_time {piece} -hls_playlist_type vod"
                ),
                &list,
            );
            let pieces: Vec<PathBuf> = (0..)
                .map(|number| dir.join(format!("list{number}.ts")))
                .take_while(|piece| piece.exists())
                .collect();
            assert!(pieces.len() > 2, "{name}");
            let out = joined(&name, pieces, VideoCodec::H264);

            // As far from the start of the sound as they were.
            let [got, want] = [&out, &list].map(|file| {
                let start = packets(file, "a")[0].0;
                let shown = packets(file, "v");
                shown.iter().map(|(at, _)| at - start).collect::<Vec<_>>()
            });
            assert_eq!(got.len(), want.len(), "{name}");
            for (got, want) in got.iter().zip(&want) {
                assert!((got - want).abs() < 0.001, "{name}: {got}, not {want}");
            }
            decoded(&out, "v");
            decoded(&out, "a");
        }
    }
}
