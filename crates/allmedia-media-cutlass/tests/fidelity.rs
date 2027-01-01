//! What an output says beside the samples: which way up its picture is, the
//! shape of its pixels, the name and the settings of HEVC, and what of its sound
//! is played.
//!
//! The inputs are the fixtures with other numbers written into them, or put
//! together again with Cutlass's writer, so no program is needed. The tests at
//! the end make theirs with ffmpeg, and are ignored by default. One of them
//! also asks Apple's own reader, which only a Mac has:
//!
//! ```text
//! cargo test -p allmedia-media-cutlass --test fidelity -- --ignored
//! ```

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use allmedia_media::{Container, Input, MediaOp, Output, StreamDesc, VideoCodec};
use cutlass_isobmff::{
    Demux, Edit, Gapless, IsoBmff, IsoBmffMux, Mux, MuxOptions, Packet, SliceSource, StreamParams,
    Timescale,
};

use support::{
    INIT, SEGMENTS, Track, aac,
    ffmpeg::{made, program},
    fixture, h264, place, read, ts,
};

const MP4: Container = Container::Mp4;
const ONE: i32 = 1 << 16;
const LAST: i32 = 1 << 30;

fn hevc() -> StreamDesc {
    StreamDesc::video(VideoCodec::Hevc).in_container(MP4)
}

fn remuxed(input: &Path, streams: Vec<StreamDesc>) -> PathBuf {
    let out = input.with_extension("remuxed.mp4");
    let op = MediaOp::Remux {
        input: Input::new(input, streams),
        out: Output::new(&out, MP4),
    };
    support::run(op).unwrap_or_else(|error| panic!("{}: {error}", input.display()));
    out
}

fn merged(picture: &Path, desc: StreamDesc) -> PathBuf {
    let out = picture.with_extension("merged.mp4");
    let sound = Input::new(fixture("aac.m4a"), vec![aac(Container::M4a)]);
    let op = MediaOp::Merge {
        video: Input::new(picture, vec![desc]),
        audio: vec![sound],
        subtitles: vec![],
        out: Output::new(&out, MP4),
    };
    support::run(op).unwrap_or_else(|error| panic!("{}: {error}", picture.display()));
    out
}

/// Where the contents of the first box of this name start, wherever it is.
/// The first track of every file here is its picture.
fn inside(bytes: &[u8], name: &[u8; 4]) -> Option<usize> {
    let at = bytes.windows(4).position(|window| window == name)?;
    Some(at + 4)
}

fn numbers<const N: usize>(bytes: &[u8], at: usize) -> [i32; N] {
    std::array::from_fn(|n| {
        let at = at + 4 * n;
        i32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
    })
}

fn put(bytes: &mut [u8], at: usize, numbers: &[i32]) {
    for (n, number) in numbers.iter().enumerate() {
        bytes[at + 4 * n..][..4].copy_from_slice(&number.to_be_bytes());
    }
}

/// How the picture of a file is shown: its matrix, the size it is shown at,
/// and the shape of its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    matrix: [i32; 9],
    size: [i32; 2],
    pixel: Option<[i32; 2]>,
}

/// The matrix and the size in a header with times of four bytes, which all
/// files here have.
const MATRIX: usize = 40;
const SIZE: usize = 76;

fn shown(bytes: &[u8]) -> Shown {
    let header = inside(bytes, b"tkhd").expect("a header");
    assert_eq!(bytes[header], 0, "times of four bytes");
    Shown {
        matrix: numbers(bytes, header + MATRIX),
        size: numbers(bytes, header + SIZE),
        pixel: inside(bytes, b"pasp").map(|at| numbers(bytes, at)),
    }
}

/// The matrices of a picture of 64x48 that is turned or mirrored, and moved
/// back to where it can be seen.
fn turns() -> [(&'static str, [i32; 9]); 6] {
    let (wide, high) = (64 * ONE, 48 * ONE);
    [
        ("90", [0, ONE, 0, -ONE, 0, 0, high, 0, LAST]),
        ("180", [-ONE, 0, 0, 0, -ONE, 0, wide, high, LAST]),
        ("270", [0, -ONE, 0, ONE, 0, 0, 0, wide, LAST]),
        ("mirrored", [-ONE, 0, 0, 0, ONE, 0, wide, 0, LAST]),
        ("upside-down", [ONE, 0, 0, 0, -ONE, 0, 0, high, LAST]),
        ("mirrored-90", [0, ONE, 0, ONE, 0, 0, 0, 0, LAST]),
    ]
}

#[test]
fn a_turned_or_mirrored_picture_stays_so() {
    let dir = support::scratch("fidelity-turned");
    for (name, matrix) in turns() {
        let changed = |from: &str| {
            let mut bytes = fs::read(fixture(from)).expect("read");
            let header = inside(&bytes, b"tkhd").expect("a header");
            put(&mut bytes, header + MATRIX, &matrix);
            let to = dir.join(format!("{name}-{}", from.replace('/', "-")));
            fs::write(&to, &bytes).expect("write");
            (to, shown(&bytes))
        };
        let same = |out: &Path, want: Shown| {
            let got = shown(&fs::read(out).expect("read"));
            assert_eq!(got.matrix, matrix, "{}", out.display());
            assert_eq!(got, want, "{}", out.display());
        };

        for from in ["av.mp4", "av.frag.mp4"] {
            let (input, want) = changed(from);
            let out = remuxed(&input, vec![h264(MP4), aac(MP4)]);
            same(&out, want);
            // Everything else is what it would have been.
            let plain = read(&fixture(from)).expect("read");
            let got = read(&out).expect("read back");
            support::same_media(&got, &[plain.video(), plain.audio()]).expect("the same media");
        }
        for (from, desc) in [
            ("h264.mp4", h264(MP4)),
            ("h264.frag.mp4", h264(MP4)),
            ("hevc.mp4", hevc()),
        ] {
            let (input, want) = changed(from);
            same(&merged(&input, desc), want);
        }

        let (init, want) = changed(INIT);
        let out = dir.join(format!("{name}-joined.mp4"));
        let op = MediaOp::JoinSegments {
            init: Some(init),
            segments: SEGMENTS.map(fixture).to_vec(),
            streams: vec![h264(MP4), aac(MP4)],
            out: Output::new(&out, MP4),
        };
        support::run(op).expect("joined");
        same(&out, want);
    }
}

#[test]
fn the_shape_of_the_pixels_stays() {
    let dir = support::scratch("fidelity-pixels");
    for pixel in [[4, 3], [40, 33], [1, 2]] {
        for (from, desc) in [
            ("h264.mp4", h264(MP4)),
            ("h264.frag.mp4", h264(MP4)),
            ("hevc.mp4", hevc()),
        ] {
            let mut bytes = fs::read(fixture(from)).expect("read");
            let at = inside(&bytes, b"pasp").expect("ffmpeg writes one");
            put(&mut bytes, at, &pixel);
            let header = inside(&bytes, b"tkhd").expect("a header");
            put(&mut bytes, header + SIZE, &[64 * ONE / pixel[1] * pixel[0]]);
            let input = dir.join(format!("{}-{}-{from}", pixel[0], pixel[1]));
            fs::write(&input, &bytes).expect("write");
            for out in [
                remuxed(&input, vec![desc.clone()]),
                merged(&input, desc.clone()),
            ] {
                let got = shown(&fs::read(&out).expect("read"));
                assert_eq!(got.pixel, Some(pixel), "{}", out.display());
                assert_eq!(got, shown(&bytes), "{}", out.display());
                read(&out).expect("it can still be read");
            }
        }
    }
}

/// Writes a picture track to a file under another name, with other settings
/// and samples.
fn written(to: &Path, from: &Track, fragmented: bool, samples: &[Vec<u8>], settings: Vec<u8>) {
    let (width, height) = (64, 48);
    let mut params = StreamParams::video(from.codec, Timescale(from.timescale), width, height);
    params.sample_entry = *b"hev1";
    params.extradata = settings;
    let options = MuxOptions {
        fragmented,
        ..MuxOptions::default()
    };
    let mut mux = IsoBmffMux::new(std::io::Cursor::new(Vec::new()), options);
    let track_id = mux.add_stream(&params).expect("a track");
    for (sample, payload) in from.samples.iter().zip(samples) {
        let packet = Packet {
            track_id,
            payload: payload.clone(),
            dts: sample.dts,
            pts: sample.pts,
            duration: sample.duration,
            timescale: Timescale(from.timescale),
            keyframe: sample.keyframe,
        };
        mux.write_packet(&packet).expect("a sample");
    }
    let bytes = mux.finish_into().expect("finished").into_inner();
    fs::write(to, bytes).expect("write");
}

/// The lists of an `hvcC`: the first byte of each, and the units in it.
fn lists(record: &[u8]) -> Vec<(u8, Vec<Vec<u8>>)> {
    let mut rest = &record[23..];
    let two = |rest: &mut &[u8]| {
        let (number, after) = rest.split_at(2);
        *rest = after;
        usize::from(u16::from_be_bytes([number[0], number[1]]))
    };
    let mut out = Vec::new();
    for _ in 0..record[22] {
        let kind = rest[0];
        rest = &rest[1..];
        let units = (0..two(&mut rest)).map(|_| {
            let len = two(&mut rest);
            let (unit, after) = rest.split_at(len);
            rest = after;
            unit.to_vec()
        });
        out.push((kind, units.collect()));
    }
    out
}

fn is_set(kind: u8) -> bool {
    (32..=34).contains(&(kind & 0x3F))
}

/// The settings with the lists of sets marked as open to more.
fn opened(record: &[u8]) -> Vec<u8> {
    let mut record = record.to_vec();
    let mut at = 23;
    for (kind, units) in lists(&record.clone()) {
        if is_set(kind) {
            record[at] &= 0x7F;
        }
        at += 3 + units.iter().map(|unit| 2 + unit.len()).sum::<usize>();
    }
    record
}

/// The settings with a zero behind every set, as some writers leave one.
fn filled(record: &[u8]) -> Vec<u8> {
    let mut out = record[..23].to_vec();
    for (kind, units) in lists(record) {
        out.push(kind);
        out.extend(u16::try_from(units.len()).expect("few").to_be_bytes());
        for mut unit in units {
            unit.extend(is_set(kind).then_some(0));
            out.extend(u16::try_from(unit.len()).expect("small").to_be_bytes());
            out.extend(unit);
        }
    }
    out
}

fn measured(unit: &[u8]) -> Vec<u8> {
    let len = u32::try_from(unit.len()).expect("small");
    [&len.to_be_bytes(), unit].concat()
}

/// The parameter sets in the settings of a track, as they stand in a sample.
fn sets(record: &[u8]) -> Vec<u8> {
    let sets = lists(record).into_iter().filter(|(kind, _)| is_set(*kind));
    sets.flat_map(|(_, units)| units)
        .flat_map(|unit| measured(&unit))
        .collect()
}

#[test]
fn hevc_comes_out_under_the_name_that_plays_everywhere() {
    let dir = support::scratch("fidelity-hevc");
    let origin = read(&fixture("hevc.mp4")).expect("read");
    let origin = origin.video();
    let plain: Vec<Vec<u8>> = origin.samples.iter().map(|s| s.payload.clone()).collect();
    let sets = sets(&origin.extradata);
    let repeated: Vec<Vec<u8>> = origin
        .samples
        .iter()
        .map(|sample| match sample.keyframe {
            true => [&sets[..], &sample.payload].concat(),
            false => sample.payload.clone(),
        })
        .collect();
    let open = opened(&origin.extradata);
    // Some streams have their sets among the pictures and nowhere else.
    let mut bare = open[..23].to_vec();
    bare[22] = 0;
    // A zero more in one place than in the other changes nothing.
    let filled = filled(&open);

    for fragmented in [false, true] {
        for (name, samples, settings) in [
            ("bare", &plain, &open),
            ("repeated", &repeated, &open),
            ("inside", &repeated, &bare),
            ("filled", &repeated, &filled),
        ] {
            let input = dir.join(format!("{name}-{fragmented}.mp4"));
            written(&input, origin, fragmented, samples, settings.clone());
            let outs = [remuxed(&input, vec![hevc()]), merged(&input, hevc())];
            for out in outs {
                let case = out.display();
                let got = read(&out).expect("read back");
                let got = got.video();
                assert_eq!(got.entry, *b"hvc1", "{case}");
                let samples = got.samples.iter().map(|sample| &sample.payload);
                assert!(samples.eq(&plain), "{case}: the samples");
                let is_whole = |(kind, _): &(u8, _)| !is_set(*kind) || kind & 0x80 != 0;
                let lists = lists(&got.extradata);
                assert!(lists.iter().all(is_whole), "{case}: {lists:?}");
                let wanted = self::lists(&origin.extradata);
                let of_sets = |lists: Vec<(u8, Vec<Vec<u8>>)>| -> Vec<_> {
                    lists
                        .into_iter()
                        .filter(|(kind, _)| is_set(*kind))
                        .collect()
                };
                assert_eq!(of_sets(lists), of_sets(wanted), "{case}");
            }
        }
    }
    // One that has the name already is copied as it is.
    let input = place("hevc.mp4", &dir).expect("place");
    let got = read(&remuxed(&input, vec![hevc()])).expect("read back");
    assert_eq!(got.video().entry, *b"hvc1");
    assert_eq!(got.video().extradata, origin.extradata);
}

/// Matroska keeps the sets in front of the media, where there is only so much
/// room for those that turn up later.
#[test]
fn sets_that_turn_up_late_go_into_matroska_however_many_there_are() {
    let dir = support::scratch("fidelity-late");
    let origin = read(&fixture("hevc.mp4")).expect("read");
    let origin = origin.video();
    // One for pictures, under a number that is not taken: 1, with one bit in
    // front of it.
    let late = |size: usize| [&[34 << 1, 1, 0b0100_1000][..], &vec![0x55; size]].concat();
    let open = opened(&origin.extradata);
    for (size, in_front) in [(20, true), (5_000, false)] {
        let late = measured(&late(size));
        let samples: Vec<Vec<u8>> = origin
            .samples
            .iter()
            .map(|sample| match sample.keyframe {
                true => [&late[..], &sample.payload].concat(),
                false => sample.payload.clone(),
            })
            .collect();
        let input = dir.join(format!("{size}.mp4"));
        written(&input, origin, false, &samples, open.clone());
        let out = input.with_extension("mkv");
        support::run(MediaOp::Remux {
            input: Input::new(&input, vec![hevc()]),
            out: Output::new(&out, Container::Mkv),
        })
        .unwrap_or_else(|error| panic!("{size}: {error}"));
        let got = &support::webm::read(&out)[0];
        let wanted = match in_front {
            true => origin.samples.iter().map(|s| s.payload.clone()).collect(),
            false => samples,
        };
        let blocks = got.blocks.iter().map(|block| &block.bytes);
        assert!(blocks.eq(&wanted), "{size}: the samples");
        let is_there = got.entry.codec_private.len() > origin.extradata.len();
        assert_eq!(is_there, in_front, "{size}");
    }
}

/// `hvc1` says that no sets are among the pictures. Where they have to be
/// there, the name is the one that allows it.
#[test]
fn hevc_whose_sets_change_says_so() {
    let dir = support::scratch("fidelity-changing");
    let origin = read(&fixture("hevc.mp4")).expect("read");
    let origin = origin.video();
    let of_pictures = lists(&origin.extradata);
    let of_pictures = of_pictures.iter().find(|(kind, _)| kind & 0x3F == 34);
    let mut other = of_pictures.expect("a list").1[0].clone();
    *other.last_mut().expect("contents") ^= 0x40;
    let last_key = origin.samples.iter().rposition(|sample| sample.keyframe);
    let last_key = last_key.filter(|key| *key > 0).expect("a later one");
    let samples: Vec<Vec<u8>> = (0..)
        .zip(&origin.samples)
        .map(|(number, sample)| match number == last_key {
            true => [&measured(&other), &sample.payload[..]].concat(),
            false => sample.payload.clone(),
        })
        .collect();
    let open = opened(&origin.extradata);
    for fragmented in [false, true] {
        let input = dir.join(format!("{fragmented}.mp4"));
        written(&input, origin, fragmented, &samples, open.clone());
        for out in [remuxed(&input, vec![hevc()]), merged(&input, hevc())] {
            let got = read(&out).expect("read back");
            let got = got.video();
            assert_eq!(got.entry, *b"hev1", "{}", out.display());
            assert_eq!(got.extradata, open, "{}", out.display());
            let payloads = got.samples.iter().map(|sample| &sample.payload);
            assert!(payloads.eq(&samples), "{}: the samples", out.display());
        }
    }
}

/// The note of the only sound of a file.
fn note(path: &Path) -> Option<Gapless> {
    let bytes = fs::read(path).expect("read");
    let demux = IsoBmff::open(&mut SliceSource::new(&bytes)).expect("opened");
    demux.streams().iter().find_map(|stream| stream.gapless)
}

/// Apple's encoder says in a note what of its sound is played, and writes no
/// edit.
#[test]
fn sound_with_a_note_is_played_as_it_was() {
    let dir = support::scratch("fidelity-note");
    let input = place("noted.m4a", &dir).expect("place");
    let origin = read(&input).expect("read");
    let origin = origin.audio();
    let wanted = Gapless {
        priming: 2112,
        remainder: 704,
        valid: 32_000,
    };
    assert_eq!((note(&input), origin.edits.len()), (Some(wanted), 0));

    // On its own in an M4A it has the same note again, and a copy of the copy too.
    let mut from = input.clone();
    let copy = |from: &Path, name: &str, container| {
        let out = dir.join(name);
        support::run(MediaOp::Remux {
            input: Input::new(from, vec![aac(Container::M4a)]),
            out: Output::new(&out, container),
        })
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        out
    };
    for name in ["first.m4a", "second.m4a"] {
        let out = copy(&from, name, Container::M4a);
        assert_eq!(note(&out), Some(wanted), "{name}");
        let got = read(&out).expect("read back");
        assert_eq!(got.audio().edits, [], "{name}");
        assert_eq!(got.audio().samples, origin.samples, "{name}");
        from = out;
    }

    // In an MP4 it is an edit, and the track says that its samples need those
    // before them. A copy of that has both as well, whatever it is.
    let is_an_edit = |out: &Path| {
        assert_eq!(note(out), None, "{}", out.display());
        let got = read(out).expect("read back");
        let sound = got.audio();
        assert_eq!(sound.samples, origin.samples, "{}", out.display());
        let ticks = u64::from(got.movie_timescale / sound.timescale);
        let edit = Edit {
            segment_duration: 32_000 * ticks,
            media_time: Some(2112),
            media_rate: 1 << 16,
        };
        assert_eq!(sound.edits, [edit], "{}", out.display());
        let bytes = fs::read(out).expect("read");
        let groups = inside(&bytes, b"sbgp").expect("groups");
        let count = u32::try_from(origin.samples.len()).expect("few");
        let run = [&b"\0\0\0\0roll\0\0\0\x01"[..], &count.to_be_bytes()];
        assert!(
            bytes[groups..].starts_with(&run.concat()),
            "{}",
            out.display()
        );
    };
    let alone = copy(&input, "alone.mp4", MP4);
    is_an_edit(&alone);
    is_an_edit(&copy(&alone, "again.mp4", MP4));
    is_an_edit(&copy(&alone, "again.m4a", Container::M4a));

    let out = dir.join("both.mp4");
    support::run(MediaOp::Merge {
        video: Input::new(fixture("h264.mp4"), vec![h264(MP4)]),
        audio: vec![Input::new(&input, vec![aac(Container::M4a)])],
        subtitles: vec![],
        out: Output::new(&out, MP4),
    })
    .expect("merged");
    is_an_edit(&out);

    // Matroska has its own words for it.
    let out = dir.join("out.mkv");
    support::run(MediaOp::Remux {
        input: Input::new(&input, vec![aac(Container::M4a)]),
        out: Output::new(&out, Container::Mkv),
    })
    .expect("copied");
    let got = &support::webm::read(&out)[0];
    assert_eq!(got.entry.codec_delay, 2112 * 1_000_000_000 / 32_000);
}

/// Runs a program and returns what it says, both ways.
fn told(name: &Path, arguments: &[&str]) -> (bool, String) {
    let output = Command::new(name).args(arguments).output().expect("run");
    let said = [output.stdout, output.stderr].concat();
    (
        output.status.success(),
        String::from_utf8_lossy(&said).trim().to_owned(),
    )
}

/// The MD5 of the pictures ffmpeg decodes. A warning fails the test.
fn decoded(path: &Path) -> String {
    let path = path.to_str().expect("a plain path");
    let how = "-map 0:v -fps_mode passthrough -f md5 -";
    let mut arguments = vec!["-v", "warning", "-nostdin", "-i", path];
    arguments.extend(how.split(' '));
    let (went, said) = told(&program("ffmpeg"), &arguments);
    assert!(
        went && said.starts_with("MD5=") && !said.contains('\n'),
        "{path}: {said}"
    );
    said
}

/// Has Apple's frameworks read a file, decode its picture and encode it again.
/// `None` where there are none.
fn apple_takes(path: &Path) -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let to = path.with_extension("apple.mov");
    let (from, into) = (path.to_str()?, to.to_str()?);
    let arguments = ["-s", from, "-o", into, "-p", "PresetHighestQuality"];
    let (went, said) = told(Path::new("/usr/bin/avconvert"), &arguments);
    println!("avconvert {}\n  went well: {went}", arguments.join(" "));
    assert!(went || !said.is_empty());
    Some(went)
}

#[test]
#[ignore = "needs ffmpeg with x265, and a Mac for its last part"]
fn hevc_plays_in_ffmpeg_and_in_apples_players() {
    let dir = support::scratch("fidelity-players");
    let picture = "-f lavfi -i testsrc=size=320x240:rate=25 -t 2 -pix_fmt yuv420p \
        -c:v libx265 -x265-params log-level=error:keyint=25";
    let first = dir.join("first.mp4");
    made(&format!("{picture} -tag:v hvc1"), &first);
    let copy = format!("-i {} -c copy", first.display());
    let wanted = decoded(&first);

    let mut inputs = Vec::new();
    for tag in ["hvc1", "hev1"] {
        for (kind, flags) in [
            ("plain", ""),
            ("fragmented", "-movflags +frag_keyframe+empty_moov"),
        ] {
            let input = dir.join(format!("{tag}-{kind}.mp4"));
            made(&format!("{copy} -tag:v {tag} {flags}"), &input);
            inputs.push(input);
        }
    }
    // The other name is why this is done at all.
    assert_ne!(apple_takes(&dir.join("hev1-plain.mp4")), Some(true));

    let mut outs = Vec::new();
    for input in &inputs {
        outs.extend([remuxed(input, vec![hevc()]), merged(input, hevc())]);
    }
    let ts = dir.join("stream.ts");
    made(&copy, &ts);
    let desc = || StreamDesc::video(VideoCodec::Hevc).in_container(Container::Ts);
    outs.push(remuxed(&ts, vec![desc()]));
    let both = dir.join("both.ts");
    let sound = "-f lavfi -i sine=frequency=440:sample_rate=44100";
    let from = first.display();
    made(&format!("-i {from} {sound} -t 2 -c:v copy -c:a aac"), &both);
    outs.push(remuxed(&both, ts::both(VideoCodec::Hevc)));

    for out in &outs {
        assert_eq!(read(out).expect("read back").video().entry, *b"hvc1");
        assert_eq!(decoded(out), wanted, "{}", out.display());
        assert_ne!(apple_takes(out), Some(false), "{}", out.display());
    }
}

#[test]
#[ignore = "needs ffmpeg with x264 and x265"]
fn a_transport_stream_keeps_the_shape_its_pictures_say() {
    let dir = support::scratch("fidelity-ts-pixels");
    for (codec, encoder) in [
        (VideoCodec::H264, "libx264"),
        (VideoCodec::Hevc, "libx265 -x265-params log-level=error"),
    ] {
        for (shape, sar) in [("4:3", "4/3"), ("40:33", "40/33")] {
            let input = dir.join(format!("{codec:?}-{}.ts", shape.replace(':', "-")));
            let source = format!("-f lavfi -i testsrc=size=64x48:rate=25,setsar={sar}");
            made(
                &format!("{source} -t 1 -pix_fmt yuv420p -c:v {encoder}"),
                &input,
            );
            let desc = StreamDesc::video(codec).in_container(Container::Ts);
            let out = remuxed(&input, vec![desc]);
            let entries = "stream=sample_aspect_ratio";
            let path = out.to_str().expect("a plain path");
            let arguments = ["-v", "error", "-show_entries", entries, "-of", "csv=p=0"];
            let (_, said) = told(&program("ffprobe"), &[&arguments[..], &[path]].concat());
            assert_eq!(said, shape, "{path}");
        }
    }
}

/// The sample of its sound that a file plays first, if an edit says so, and
/// whether its samples are marked as needing the one before them.
fn starts(out: &Path) -> (Option<i64>, bool) {
    let got = read(out).expect("read back");
    let sound = got.audio();
    let edit = sound.edits.last().and_then(|edit| edit.media_time);
    let bytes = fs::read(out).expect("read");
    let count = u32::try_from(sound.samples.len()).expect("few");
    let group = inside(&bytes, b"sgpd").map(|at| &bytes[at..]);
    let run = inside(&bytes, b"sbgp").map(|at| &bytes[at..]);
    let wanted = [&b"\0\0\0\0roll\0\0\0\x01"[..], &count.to_be_bytes()].concat();
    assert_eq!(group.is_some(), run.is_some());
    if let (Some(group), Some(run)) = (group, run) {
        assert!(group.starts_with(b"\x01\0\0\0roll\0\0\0\x02\0\0\0\x01\xFF\xFF"));
        assert!(run.starts_with(&wanted));
    }
    (edit, group.is_some())
}

/// Apple's players go by an edit only when the samples are marked, and without
/// either they leave out more than there is to leave out.
#[test]
fn aac_says_where_it_starts_so_that_apples_players_heed_it() {
    let dir = support::scratch("fidelity-start");
    let edited = fixture("click/edited.m4a");
    // The same sound as another kind of AAC, which was not measured: Main.
    let main = dir.join("main.m4a");
    let mut bytes = fs::read(&edited).expect("read");
    let settings = b"\x05\x80\x80\x80\x05\x12\x08";
    let at = bytes.windows(7).position(|window| window == settings);
    bytes[at.expect("the settings") + 5] = 0x0A;
    fs::write(&main, bytes).expect("write");

    let sound = |from: &Path| Input::new(from, vec![aac(MP4)]);
    let fragments = fixture("click/fragments.mp4");
    for (name, from, alone, beside) in [
        ("edited", &edited, (Some(1024), true), (Some(1024), true)),
        ("fragments", &fragments, (None, false), (Some(0), true)),
        ("main", &main, (Some(1024), false), (Some(1024), false)),
    ] {
        let out = dir.join(format!("{name}.m4a"));
        support::run(MediaOp::Remux {
            input: sound(from),
            out: Output::new(&out, Container::M4a),
        })
        .expect("copied");
        assert_eq!(starts(&out), alone, "{name}");

        let both = dir.join(format!("{name}.mp4"));
        support::run(MediaOp::Merge {
            video: Input::new(fixture("click/flash.mp4"), vec![h264(MP4)]),
            audio: vec![sound(from)],
            subtitles: vec![],
            out: Output::new(&both, MP4),
        })
        .expect("merged");
        assert_eq!(starts(&both), beside, "{name}");

        // Taken out again, it still says what it was told to.
        let again = dir.join(format!("{name}-again.m4a"));
        support::run(MediaOp::ExtractAudio {
            input: Input::new(&both, vec![h264(MP4), aac(MP4)]),
            out: Output::new(&again, Container::M4a),
            convert: None,
        })
        .expect("taken out");
        assert_eq!(starts(&again), beside, "{name}");
    }
}
