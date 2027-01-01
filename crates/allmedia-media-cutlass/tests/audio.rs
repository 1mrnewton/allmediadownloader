//! Sound on its own: AAC into raw AAC files, into MP3, and out of raw files.
//!
//! The sound is made here and encoded with Cutlass's encoder, and what comes
//! out is read with Cutlass's readers. What ffmpeg makes of the same is in the
//! parity suite, `allmedia-media-parity`.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};

use allmedia_media::{
    AudioCodec, AudioTarget, CancelToken, Container, Input, MediaBackend as _, MediaError, MediaOp,
    MediaOutput, Output, Progress, StreamDesc,
};

use allmedia_media_cutlass::CutlassBackend;

use support::{
    aac, block_on, fixture, h264, listing, mentions, place, read, run, scratch,
    sound::{Aac, Dice, FRAME, Mp3, below, mp3, tones, unframed},
};

/// The kind of AAC that nearly all of it is.
const LC: u8 = 2;

/// So far below the sound is what the way through MP3 adds to it.
const QUIET: f64 = 20.0;

/// The sound of a file into another one beside it.
fn extract(file: PathBuf, streams: Vec<StreamDesc>, to: Container) -> MediaOp {
    let out = file.with_file_name(format!("out.{}", to.extension()));
    MediaOp::ExtractAudio {
        input: Input::new(file, streams),
        out: Output::new(out, to),
        convert: (to == Container::Mp3).then(|| AudioTarget::new(AudioCodec::Mp3)),
    }
}

fn at_kbps(op: MediaOp, kbps: u32) -> MediaOp {
    match op {
        MediaOp::ExtractAudio { input, out, .. } => MediaOp::ExtractAudio {
            input,
            out,
            convert: Some(AudioTarget::new(AudioCodec::Mp3).at_kbps(kbps)),
        },
        other => other,
    }
}

/// What a run says it wrote.
fn is_written(output: &MediaOutput, codec: AudioCodec, container: Container) {
    let wrote = StreamDesc::audio(codec).in_container(container);
    assert_eq!(output.streams, [wrote]);
    assert_eq!(output.container, container);
    let size = fs::metadata(&output.path).expect("the output").len();
    assert!(size > 0);
}

/// A run that has to say no before it writes anything. Returns why.
fn refused(op: MediaOp, dir: &Path) -> String {
    let before = listing(dir);
    let error = run(op).expect_err("refused");
    assert_eq!(listing(dir), before);
    match error {
        MediaError::InputUnfit { reason, .. } => reason,
        other => panic!("expected an input that is unfit, got {other:?}"),
    }
}

#[test]
fn the_frames_of_an_mp4_go_into_a_raw_file_as_they_are() {
    let dir = scratch("audio-raw");
    for name in ["aac.m4a", "aac.frag.m4a", "av.mp4", "av.frag.mp4"] {
        let file = place(name, &dir).expect("place");
        let streams = vec![h264(Container::Mp4), aac(Container::Mp4)];
        let output = run(extract(file, streams, Container::Aac)).expect(name);
        is_written(&output, AudioCodec::Aac, Container::Aac);
        let frames = unframed(&fs::read(&output.path).expect("read"));
        let origin = read(&fixture(name)).expect("read the fixture");
        let wanted: Vec<_> = origin
            .audio()
            .samples
            .iter()
            .map(|sample| ((LC, 44_100, 1), sample.payload.clone()))
            .collect();
        assert_eq!(frames, wanted, "{name}");
    }
}

#[test]
fn the_frames_of_a_transport_stream_go_into_a_raw_file_as_they_are() {
    let dir = scratch("audio-raw-ts");
    let sound = Aac::tones(48_000, 2, 1.0);
    let file = dir.join("in.ts");
    fs::write(&file, sound.ts()).expect("write");
    let output = run(extract(file, vec![aac(Container::Ts)], Container::Aac)).expect("extracted");
    is_written(&output, AudioCodec::Aac, Container::Aac);
    assert_eq!(fs::read(&output.path).expect("read"), sound.raw());

    // With pictures around it.
    let whole = support::ts::Pieces::of("h264").whole();
    let file = dir.join("both.ts");
    fs::write(&file, whole).expect("write");
    let streams = vec![h264(Container::Ts), aac(Container::Ts)];
    let output = run(extract(file, streams, Container::Aac)).expect("extracted");
    let frames = unframed(&fs::read(&output.path).expect("read"));
    let origin = support::ts::origin("h264");
    let wanted = origin.audio().samples.iter().map(|s| s.payload.clone());
    assert!(frames.iter().map(|(_, frame)| frame.clone()).eq(wanted));
}

#[test]
fn every_rate_and_layout_of_the_header_is_written() {
    let dir = scratch("audio-raw-kinds");
    let rates = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    let kinds = rates.map(|rate| (rate, 2)).into_iter();
    for (rate, channels) in kinds.chain([1, 3, 4, 5, 6, 8].map(|channels| (48_000, channels))) {
        let sound = Aac::tones(rate, channels, 0.2);
        let file = dir.join("in.m4a");
        sound.m4a(sound.settings(LC), true, &file);
        let output = run(extract(file, vec![aac(Container::M4a)], Container::Aac)).expect("done");
        let written = fs::read(&output.path).expect("read");
        assert_eq!(written, sound.raw(), "{rate} Hz, {channels} channels");
    }
}

#[test]
fn a_raw_file_goes_into_an_m4a() {
    let dir = scratch("audio-from-raw");
    let sound = Aac::tones(44_100, 2, 1.0);
    let file = dir.join("in.aac");
    // Cut out of a stream: the end of one frame, a tag, and the start of
    // another one at the end.
    let tag = [&b"ID3\x04\0\0\0\0\x01\x02"[..], &[7; 130]].concat();
    let raw = sound.raw();
    let bytes = [&raw[100..150], &tag, &raw, &tag, &raw, &raw[..99]].concat();
    fs::write(&file, bytes).expect("write");
    let out = dir.join("out.m4a");
    for remux in [false, true] {
        let input = Input::new(&file, vec![aac(Container::Aac)]);
        let out = Output::new(&out, Container::M4a);
        let op = match remux {
            true => MediaOp::Remux { input, out },
            false => MediaOp::ExtractAudio {
                input,
                out,
                convert: None,
            },
        };
        let output = run(op).expect("copied");
        is_written(&output, AudioCodec::Aac, Container::M4a);
        let movie = read(&output.path).expect("read back");
        let track = movie.audio();
        assert_eq!(track.extradata, sound.settings(LC));
        assert_eq!(track.timescale, 44_100);
        let frames = track.samples.iter().map(|sample| &sample.payload);
        assert!(frames.eq(sound.frames.iter().chain(&sound.frames)));
        let times = track.samples.iter().map(|sample| sample.dts);
        assert!(times.eq((0..).step_by(FRAME).take(track.samples.len())));
        fs::remove_file(&output.path).expect("remove");
    }
    // And into another raw file, or MP3.
    let output = run(MediaOp::ExtractAudio {
        input: Input::new(&file, vec![aac(Container::Aac)]),
        out: Output::new(dir.join("other.aac"), Container::Aac),
        convert: None,
    });
    let written = fs::read(output.expect("copied").path).expect("read");
    assert_eq!(written, [sound.raw(), sound.raw()].concat());
    let output = run(extract(file, vec![aac(Container::Aac)], Container::Mp3)).expect("converted");
    let heard = Mp3::read(&output.path);
    assert_eq!(heard.samples(), 2 * sound.frames.len() * FRAME);
}

#[test]
fn an_mp4_becomes_mp3_of_the_same_length_and_sound() {
    let dir = scratch("audio-mp3");
    for (rate, channels) in [
        (44_100, 1),
        (44_100, 2),
        (48_000, 1),
        (48_000, 2),
        (32_000, 2),
        (24_000, 2),
        (22_050, 1),
        (16_000, 1),
        (12_000, 1),
        (11_025, 2),
        (8_000, 1),
    ] {
        let samples = rate as usize * 3 / 2 + 77;
        let played = tones(rate, channels, samples);
        let sound = Aac::of(rate, channels, &played);
        let decoded = sound.decoded();
        let file = dir.join("in.m4a");
        sound.m4a(sound.settings(LC), true, &file);
        let output = run(extract(file, vec![aac(Container::M4a)], Container::Mp3)).expect("done");
        is_written(&output, AudioCodec::Mp3, Container::Mp3);
        // ffmpeg reads what to leave out at the ends under this name alone.
        assert!(mentions(&output.path, b"LAME"), "{rate} Hz");
        let heard = Mp3::read(&output.path);
        assert_eq!((heard.rate, heard.channels), (rate, channels));
        assert_eq!(heard.samples(), samples, "{rate} Hz, {channels} channels");
        let first = below(&played, &decoded);
        let below = below(&decoded, &heard.sound);
        println!("{rate} Hz, {channels} channels: AAC {first:.1}, MP3 {below:.1} dB below");
        assert!(below > QUIET, "{rate} Hz, {channels} channels: {below:.1}");
    }
}

#[test]
fn what_a_note_of_apples_says_is_not_played_is_left_out() {
    let dir = scratch("audio-note");
    let file = dir.join("in.m4a");
    for (rate, channels) in [(44_100, 2), (48_000, 1)] {
        let samples = rate as usize * 2 + 333;
        let sound = Aac::of(rate, channels, &tones(rate, channels, samples));
        sound.m4a_with_note(&file);
        let op = extract(file.clone(), vec![aac(Container::M4a)], Container::Mp3);
        let heard = Mp3::read(&run(op).expect("converted").path);
        assert_eq!(heard.samples(), samples, "{rate} Hz, {channels} channels");
        // It would not be if it came a few samples early or late.
        let below = below(&sound.decoded(), &heard.sound);
        assert!(below > QUIET, "{rate} Hz, {channels} channels: {below:.1}");
    }
}

#[test]
fn a_bitrate_is_the_nearest_that_mp3_has() {
    let dir = scratch("audio-kbps");
    for (rate, asked, wanted) in [
        (44_100, 192, 192),
        (44_100, 320, 320),
        (44_100, 32, 32),
        (44_100, 100, 96),
        (44_100, 144, 160),
        (22_050, 320, 160),
        (22_050, 64, 64),
    ] {
        let sound = Aac::tones(rate, 2, 0.5);
        let file = dir.join("in.m4a");
        sound.m4a(sound.settings(LC), true, &file);
        let op = extract(file, vec![aac(Container::M4a)], Container::Mp3);
        let output = run(at_kbps(op, asked)).expect("converted");
        let heard = Mp3::read(&output.path);
        assert!(heard.kbps.iter().all(|kbps| *kbps == wanted), "{heard:?}");
    }
}

#[test]
fn an_mp3_stays_as_it_is() {
    let dir = scratch("audio-mp3-copy");
    let sound = Aac::tones(44_100, 2, 1.0);
    let file = dir.join("in.m4a");
    sound.m4a(sound.settings(LC), true, &file);
    let made = run(extract(file, vec![aac(Container::M4a)], Container::Mp3)).expect("converted");
    let tag = [&b"TAG"[..], &[b'x'; 125]].concat();
    let bytes = [fs::read(&made.path).expect("read"), tag].concat();
    let file = dir.join("given.mp3");
    fs::write(&file, &bytes).expect("write");
    let copy = extract(file.clone(), vec![mp3()], Container::Mp3);
    let plain = MediaOp::ExtractAudio {
        input: Input::new(&file, vec![mp3()]),
        out: Output::new(dir.join("plain.mp3"), Container::Mp3),
        convert: None,
    };
    for op in [at_kbps(copy, 64), plain] {
        let output = run(op).expect("copied");
        is_written(&output, AudioCodec::Mp3, Container::Mp3);
        assert_eq!(fs::read(&output.path).expect("read"), bytes);
        fs::remove_file(&output.path).expect("remove");
    }

    // Half of it is no MP3 that is done.
    fs::write(&file, &bytes[..bytes.len() / 2]).expect("write");
    let error = run(extract(file.clone(), vec![mp3()], Container::Mp3)).expect_err("cut short");
    let short = matches!(&error, MediaError::InputUnreadable { reason, .. }
        if reason.starts_with("it is cut short"));
    assert!(short, "{error:?}");
    fs::write(&file, b"<html>Not found</html>").expect("write");
    let error = run(extract(file, vec![mp3()], Container::Mp3)).expect_err("no MP3");
    assert!(
        matches!(error, MediaError::InputUnreadable { .. }),
        "{error:?}"
    );
    assert_eq!(listing(&dir), ["given.mp3", "in.m4a"]);
}

/// Sound that takes a while, in a raw file.
fn long(dir: &Path, rounds: usize) -> PathBuf {
    let file = dir.join("in.aac");
    fs::write(&file, Aac::tones(8000, 1, 4.0).raw().repeat(rounds)).expect("write");
    file
}

#[test]
fn a_cancel_in_the_middle_leaves_no_file() {
    for (name, to) in [("raw", Container::Aac), ("mp3", Container::Mp3)] {
        let dir = scratch(&format!("audio-cancel-{name}"));
        // Were it through before it says how far it is, there was too little.
        for rounds in [500, 5000, 20_000] {
            let file = long(&dir, rounds);
            let cancel = CancelToken::new();
            let stopped_at = Mutex::new(None);
            let sink = |progress: Progress| {
                if let Progress::Fraction(done) = progress
                    && (0.05..1.0).contains(&done)
                {
                    stopped_at.lock().expect("lock").get_or_insert(done);
                    cancel.cancel();
                }
            };
            let op = MediaOp::ExtractAudio {
                input: Input::new(file, vec![aac(Container::Aac)]),
                out: Output::new(dir.join("out"), to),
                convert: (to == Container::Mp3).then(|| AudioTarget::new(AudioCodec::Mp3)),
            };
            let result = block_on(CutlassBackend::new().run(op, &sink, cancel.clone()));
            if stopped_at.lock().expect("lock").is_none() {
                assert!(result.is_ok(), "{result:?}");
                fs::remove_file(dir.join("out")).expect("remove");
                continue;
            }
            assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
            assert_eq!(listing(&dir), ["in.aac"]);
            break;
        }
        assert_eq!(listing(&dir), ["in.aac"], "nothing was stopped");
        fs::remove_file(dir.join("in.aac")).expect("remove");
    }
}

#[test]
fn progress_goes_up_to_the_whole() {
    let dir = scratch("audio-progress");
    let file = long(&dir, 100);
    for to in [Container::Aac, Container::Mp3] {
        let seen = Mutex::new(Vec::new());
        let sink = |progress: Progress| {
            let Progress::Fraction(done) = progress else {
                panic!("the size of the work is known");
            };
            seen.lock().expect("lock").push(done);
        };
        let op = MediaOp::ExtractAudio {
            input: Input::new(&file, vec![aac(Container::Aac)]),
            out: Output::new(dir.join("out"), to),
            convert: (to == Container::Mp3).then(|| AudioTarget::new(AudioCodec::Mp3)),
        };
        block_on(CutlassBackend::new().run(op, &sink, CancelToken::new())).expect("done");
        let seen = seen.into_inner().expect("lock");
        assert!(seen.is_sorted(), "{seen:?}");
        assert_eq!(seen.last(), Some(&1.0));
    }
}

/// On a disk image of a megabyte or so.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "makes and attaches a disk image"]
fn a_full_disk_is_said_and_leaves_no_file() {
    let dir = scratch("audio-full");
    let hdiutil = |args: &[&str], path: &Path| {
        let done = Command::new("hdiutil").args(args).arg(path).output();
        let done = done.expect("run hdiutil");
        let words = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{args:?}: {words}");
    };
    let (image, disk) = (dir.join("small.dmg"), dir.join("disk"));
    hdiutil(&["create", "-size", "1m", "-fs", "HFS+", "-quiet"], &image);
    let mount = disk.to_str().expect("a plain path");
    let attach = ["attach", "-nobrowse", "-quiet", "-mountpoint", mount];
    hdiutil(&attach, &image);
    let file = long(&dir, 200);
    let results = [Container::Aac, Container::Mp3].map(|to| {
        let result = run(MediaOp::ExtractAudio {
            input: Input::new(&file, vec![aac(Container::Aac)]),
            out: Output::new(disk.join("out"), to),
            convert: (to == Container::Mp3).then(|| AudioTarget::new(AudioCodec::Mp3)),
        });
        let left = listing(&disk);
        (result, left)
    });
    hdiutil(&["detach", "-quiet"], &disk);
    for (result, left) in results {
        let is_said = matches!(&result, Err(MediaError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::StorageFull);
        assert!(is_said, "{result:?}");
        assert!(
            left.iter()
                .all(|name| name.starts_with(".fsev") || name.starts_with(".Trash")),
            "{left:?}"
        );
    }
}

/// A fill element as an encoder of HE-AAC puts it into a frame, in front of
/// the end of the frame: a decoder that doesn't know it plays the lower half.
fn with_sbr(frame: &[u8]) -> Vec<u8> {
    // The frame is a list of elements of three bits and what is in them. A
    // fill element (6) of one byte may as well come first, with SBR (13) in it.
    let bits = frame.iter().map(|byte| format!("{byte:08b}"));
    in_bytes(&format!("110 0001 1101 0000 {}", bits.collect::<String>()))
}

fn in_bytes(bits: &str) -> Vec<u8> {
    let bits: Vec<char> = bits.chars().filter(|bit| *bit != ' ').collect();
    let byte = |bits: &[char]| {
        let ones = bits.iter().enumerate().filter(|(_, bit)| **bit == '1');
        ones.map(|(at, _)| 0x80 >> at).sum()
    };
    bits.chunks(8).map(byte).collect()
}

#[test]
fn what_is_not_converted_is_refused_before_anything_is_written() {
    let dir = scratch("audio-refused");
    let file = dir.join("in.m4a");
    let to = |container| extract(file.clone(), vec![aac(Container::M4a)], container);

    // HE-AAC that says so: SBR, with PS, or with the settings added behind
    // those of AAC-LC.
    let sound = Aac::tones(24_000, 1, 0.5);
    let lc = sound.settings(LC);
    let explicit = |kind: u32| {
        let bits = kind << 27 | 6 << 23 | 1 << 19 | 3 << 15 | 2 << 10;
        bits.to_be_bytes().to_vec()
    };
    let behind = [&lc[..], &[0x56, 0xE5, 0x98]].concat();
    for settings in [explicit(5), explicit(29), behind] {
        sound.m4a(settings, false, &file);
        for container in [Container::Mp3, Container::Aac] {
            let reason = refused(to(container), &dir);
            assert!(reason.contains("HE-AAC"), "{reason}");
        }
    }

    // HE-AAC that is only there in the frames, and passes for AAC-LC.
    let mut hidden = sound.clone();
    for frame in &mut hidden.frames {
        *frame = with_sbr(frame);
    }
    hidden.m4a(hidden.settings(LC), false, &file);
    let reason = refused(to(Container::Mp3), &dir);
    assert!(reason.contains("HE-AAC"), "{reason}");
    for (container, bytes) in [(Container::Ts, hidden.ts()), (Container::Aac, hidden.raw())] {
        let other = dir.join("other");
        fs::write(&other, bytes).expect("write");
        let op = extract(other.clone(), vec![aac(container)], Container::Mp3);
        let reason = refused(op, &dir);
        assert!(reason.contains("HE-AAC"), "{container}: {reason}");
        fs::remove_file(other).expect("remove");
    }
    // As raw AAC it is what it was.
    let output = run(to(Container::Aac)).expect("copied");
    assert_eq!(fs::read(&output.path).expect("read"), hidden.raw());
    fs::remove_file(&output.path).expect("remove");

    // More channels than MP3 has, and rates it does not have.
    for (rate, channels, words) in [
        (48_000, 6, "6 channels"),
        (48_000, 3, "3 channels"),
        (96_000, 2, "96000 samples"),
        (7_350, 1, "7350 samples"),
    ] {
        let sound = Aac::tones(rate, channels, 0.2);
        sound.m4a(sound.settings(LC), true, &file);
        let reason = refused(to(Container::Mp3), &dir);
        assert!(reason.contains(words), "{reason}");
    }

    // Kinds of AAC that are none of these, a rate of its own, frames of 960,
    // and channels that are laid out by the file itself.
    let rate_of_its_own = (2u64 << 43 | 15 << 39 | 44_056 << 15 | 1 << 11) << 16;
    let settings = [
        sound.settings(1),
        sound.settings(3),
        sound.settings(4),
        sound.settings(23),
        // xHE-AAC.
        in_bytes("11111 001010 0100 0001 00000000"),
        rate_of_its_own.to_be_bytes()[..5].to_vec(),
        vec![lc[0], lc[1] | 4],
        // One channel in front.
        in_bytes(
            "00010 0110 0000 000 0000 01 0110 0001 0000 0000 00 000 0000 000 0 0000 0 00000000",
        ),
    ];
    let converted = settings.len() - 2;
    for (number, settings) in settings.into_iter().enumerate() {
        sound.m4a(settings.clone(), false, &file);
        let reason = refused(to(Container::Aac), &dir);
        println!("{settings:02x?}: {reason}");
        // The last two have no word in a raw file, and can be decoded.
        if number < converted {
            refused(to(Container::Mp3), &dir);
        }
    }
}

#[test]
fn he_aac_that_starts_part_way_is_refused_and_leaves_no_file() {
    let dir = scratch("audio-late-sbr");
    let file = dir.join("in.m4a");
    let mut sound = Aac::tones(24_000, 1, 4.0);
    for frame in &mut sound.frames[60..] {
        *frame = with_sbr(frame);
    }
    sound.m4a(sound.settings(LC), true, &file);
    let op = extract(file, vec![aac(Container::M4a)], Container::Mp3);
    let reason = refused(op, &dir);
    assert!(reason.contains("HE-AAC"), "{reason}");
}

#[test]
fn a_hole_is_filled_with_silence_and_a_long_one_is_closed_up() {
    let dir = scratch("audio-hole");
    let file = dir.join("in.ts");
    let sound = Aac::tones(44_100, 2, 2.0);
    let whole = sound.frames.len() * FRAME;
    for (seconds, filled) in [
        (0.0, 0),
        (0.02, 0),
        (1.5, 66_150),
        (9.0, 396_900),
        (30.0, 0),
    ] {
        fs::write(&file, sound.ts_with_hole(40, seconds)).expect("write");
        let op = extract(file.clone(), vec![aac(Container::Ts)], Container::Mp3);
        let heard = Mp3::read(&run(op).expect("converted").path);
        // The clock of a transport stream has 90 000 ticks a second.
        let off = heard.samples().abs_diff(whole + filled);
        assert!(off <= 2, "{seconds} s: {} samples", heard.samples());
        if filled > 0 {
            let from = (41 * FRAME + 1200) * 2;
            let middle = &heard.sound[from..from + 40_000];
            assert!(middle.iter().all(|sample| sample.abs() < 1e-3));
        }
        // There are no times in raw AAC.
        let op = extract(file.clone(), vec![aac(Container::Ts)], Container::Aac);
        let output = run(op).expect("copied");
        assert_eq!(fs::read(&output.path).expect("read"), sound.raw());
    }
}

#[test]
fn what_raw_aac_has_no_word_for_may_still_become_mp3() {
    let dir = scratch("audio-only-mp3");
    let file = dir.join("in.m4a");
    let to = |container| extract(file.clone(), vec![aac(Container::M4a)], container);
    // The channels laid out by the file itself: one in front.
    let sound = Aac::tones(44_100, 1, 1.0);
    let settings =
        "00010 0100 0000 000 0000 01 0100 0001 0000 0000 00 000 0000 000 0 0000 0 00000000";
    sound.m4a(in_bytes(settings), true, &file);
    let reason = refused(to(Container::Aac), &dir);
    assert!(reason.contains("channels"), "{reason}");
    let heard = Mp3::read(&run(to(Container::Mp3)).expect("converted").path);
    assert!(below(&sound.decoded(), &heard.sound) > QUIET);

    // And two frames.
    let mut short = sound;
    short.frames.truncate(2);
    short.m4a(short.settings(LC), false, &file);
    fs::remove_file(dir.join("out.mp3")).expect("remove");
    let reason = refused(to(Container::Aac), &dir);
    assert!(reason.contains("three frames"), "{reason}");
    let heard = Mp3::read(&run(to(Container::Mp3)).expect("converted").path);
    assert_eq!(heard.samples(), 2 * FRAME);
}

/// Noise reads like anything, HE-AAC and channels to mix in among it.
#[test]
fn one_frame_of_noise_is_silence_and_not_another_kind_of_aac() {
    let dir = scratch("audio-noise");
    let file = dir.join("in.aac");
    let to_mp3 = || extract(file.clone(), vec![aac(Container::Aac)], Container::Mp3);
    let whole = Aac::tones(44_100, 2, 1.0);
    let frames = whole.frames.len();
    fs::write(&file, whole.raw()).expect("write");
    let good = Mp3::read(&run(to_mp3()).expect("converted").path);

    // Among those that are looked at first, and behind them.
    for (from, to) in [(0, 16), (20, frames - 1)] {
        let mut taken_for_another = 0;
        for seed in 1..=150u64 {
            let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut sound = whole.clone();
            let at = from + dice.below(to - from);
            let half = sound.frames[at].len() / 2;
            sound.frames[at][..half].fill_with(|| dice.roll().to_le_bytes()[3]);
            taken_for_another += usize::from(sound.asks_for_more(at));
            fs::write(&file, sound.raw()).expect("write");
            let done = run(to_mp3());
            let done = done.unwrap_or_else(|error| panic!("seed {seed}, frame {at}: {error}"));
            let heard = Mp3::read(&done.path);
            assert_eq!(heard.samples(), good.samples(), "seed {seed}, frame {at}");
            // What is far enough from it is as it was.
            let (before, after) = (at.saturating_sub(4), at + 5);
            for (from, to) in [(0, before), (after, frames)] {
                let part = |mp3: &Mp3| mp3.sound[from * FRAME * 2..to * FRAME * 2].to_vec();
                if to > from + 1 {
                    let below = below(&part(&good), &part(&heard));
                    assert!(below > QUIET, "seed {seed}, frame {at}: {below:.1}");
                }
            }
        }
        println!("{from} to {to}: {taken_for_another} of 150 ask for what is not there");
        assert!(taken_for_another > 30, "{taken_for_another}");
    }
}

/// A stretch of a file that was overwritten with one byte.
#[test]
fn frames_of_one_byte_over_and_over_are_silence_however_many_follow() {
    let dir = scratch("audio-one-byte");
    let file = dir.join("in.aac");
    let whole = Aac::tones(44_100, 2, 6.0);
    for byte in [0x00, 0x40, 0x55, 0xA0, 0xAA, 0xFF] {
        for (from, count) in [(3, 7), (30, 8), (30, 20)] {
            let mut sound = whole.clone();
            for frame in &mut sound.frames[from..from + count] {
                frame.fill(byte);
            }
            fs::write(&file, sound.raw()).expect("write");
            let op = extract(file.clone(), vec![aac(Container::Aac)], Container::Mp3);
            let what = format!("{count} frames of {byte:#04X}");
            let done = run(op).unwrap_or_else(|error| panic!("{what}: {error}"));
            let heard = Mp3::read(&done.path);
            assert_eq!(heard.samples(), whole.frames.len() * FRAME, "{what}");
        }
    }
}

#[test]
fn he_aac_with_damage_in_it_is_still_refused() {
    let dir = scratch("audio-noise-sbr");
    let file = dir.join("in.m4a");
    // From the start, and later on.
    for from in [0, 30] {
        let mut sound = Aac::tones(24_000, 1, 4.0);
        for (at, frame) in sound.frames.iter_mut().enumerate().skip(from) {
            *frame = match at % 6 {
                5 => vec![0xFF; 40],
                _ => with_sbr(frame),
            };
        }
        sound.m4a(sound.settings(LC), true, &file);
        let op = extract(file.clone(), vec![aac(Container::M4a)], Container::Mp3);
        let reason = refused(op, &dir);
        assert!(reason.contains("HE-AAC"), "{reason}");
    }
}

#[test]
fn damaged_frames_become_silence_and_too_many_are_refused() {
    let dir = scratch("audio-damaged");
    let file = dir.join("in.m4a");
    let to = |container| extract(file.clone(), vec![aac(Container::M4a)], container);
    let whole = Aac::tones(44_100, 2, 3.0);
    whole.m4a(whole.settings(LC), true, &file);
    let good = Mp3::read(&run(to(Container::Mp3)).expect("converted").path);

    // Two frames of nonsense in the middle.
    let mut sound = whole.clone();
    for at in [60, 61] {
        sound.frames[at] = vec![0xFF; 40];
    }
    sound.m4a(sound.settings(LC), true, &file);
    let heard = Mp3::read(&run(to(Container::Mp3)).expect("converted").path);
    assert_eq!(heard.samples(), good.samples());
    let part = |mp3: &Mp3, from: usize, to: usize| {
        let place = |frame: usize| (frame * FRAME - whole.delay) * 2;
        mp3.sound[place(from)..place(to)].to_vec()
    };
    for (from, to) in [(3, 58), (64, 120)] {
        let below = below(&part(&good, from, to), &part(&heard, from, to));
        assert!(below > QUIET, "{from} to {to}: {below:.1}");
    }
    let loudest = |sound: &[f32]| sound.iter().fold(0.0f32, |most, s| most.max(s.abs()));
    let quiet = loudest(&part(&heard, 61, 62));
    assert!(quiet < 0.02, "{quiet}");
    assert!(loudest(&part(&good, 61, 62)) > 0.2);

    // More than half of it.
    for frame in &mut sound.frames[20..110] {
        *frame = vec![0xFF; 40];
    }
    sound.m4a(sound.settings(LC), true, &file);
    fs::remove_file(dir.join("out.mp3")).expect("remove");
    for (frames, says) in [(20, "frames can't be decoded"), (0, "none of its first")] {
        for frame in &mut sound.frames[frames..110] {
            *frame = vec![0xFF; 40];
        }
        sound.m4a(sound.settings(LC), true, &file);
        let error = run(to(Container::Mp3)).expect_err("too much");
        let is_said = matches!(&error, MediaError::InputUnreadable { reason, .. }
            if reason.contains(says));
        assert!(is_said, "{error:?}");
        assert_eq!(listing(&dir), ["in.m4a"]);
    }
    let error = run(to(Container::Aac)).expect_err("no sound");
    assert!(
        matches!(error, MediaError::InputUnreadable { .. }),
        "{error:?}"
    );
}
