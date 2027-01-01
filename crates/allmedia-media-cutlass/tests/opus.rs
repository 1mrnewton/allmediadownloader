//! Opus from one kind of file into another: every packet as it was, and the
//! same samples to be heard.
//!
//! The files are read back with Cutlass's readers. The tests in `mod ffmpeg` ask
//! ffmpeg and ffprobe, and are ignored by default:
//!
//! ```text
//! cargo test -p allmedia-media-cutlass --test opus -- --ignored
//! ```

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use allmedia_media::{
    AudioCodec, Container, Input, MediaBackend as _, MediaError, MediaOp, MediaOutput, Output,
    StreamDesc, Support, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use cutlass_matroska::{ebml::Children, ids};
use cutlass_ogg::page::{FLAG_BOS, FLAG_EOS};

use support::{
    fixture, h264,
    ogg::{Page, comments, heard, joined, pages},
    tags::{items, text},
    webm::{self, Segment},
};

fn opus(container: Container) -> StreamDesc {
    StreamDesc::audio(AudioCodec::Opus).in_container(container)
}

/// Runs an operation that is said to be supported.
fn run(op: MediaOp) -> Result<MediaOutput, MediaError> {
    let spec = op.spec();
    assert_eq!(
        CutlassBackend::new().supports(&spec),
        Support::Yes,
        "{spec}"
    );
    support::run(op)
}

/// The sound of a file, alone in a file of another kind.
fn copy(from: &Path, kind: Container, to: &Path, out: Container) -> Result<PathBuf, MediaError> {
    let output = run(MediaOp::Remux {
        input: Input::new(from, vec![opus(kind)]),
        out: Output::new(to, out),
    })?;
    let streams = output.streams.iter().map(|stream| stream.codec);
    assert!(streams.eq([opus(out).codec]));
    Ok(output.path)
}

fn merge(video: &Path, sound: &Path, kind: Container, to: &Path) -> Result<PathBuf, MediaError> {
    let output = run(MediaOp::Merge {
        video: Input::new(video, vec![h264(Container::Mp4)]),
        audio: vec![Input::new(sound, vec![opus(kind)])],
        subtitles: vec![],
        out: Output::new(to, Container::Mp4),
    })?;
    Ok(output.path)
}

/// The reason a file is refused for, and whether it is said to be broken.
fn refused(result: Result<PathBuf, MediaError>) -> (String, bool) {
    match result.expect_err("refused") {
        MediaError::InputUnfit { reason, .. } => (reason, false),
        MediaError::InputUnreadable { reason, .. } => (reason, true),
        other => panic!("{other}"),
    }
}

const ALL: [Container; 4] = [
    Container::Ogg,
    Container::Mp4,
    Container::WebM,
    Container::Mkv,
];

#[test]
fn every_packet_and_every_sample_goes_along_wherever_it_goes() {
    let dir = support::scratch("opus-every");
    let inputs = [
        ("webm/opus.webm", Container::WebM, 1, 48_000),
        ("webm/surround.webm", Container::WebM, 6, 14_400),
        ("ogg/opus.ogg", Container::Ogg, 1, 48_000),
    ];
    for (name, kind, channels, samples) in inputs {
        let want = heard(&fixture(name));
        assert_eq!((want.head.channels, want.samples), (channels, samples));
        assert_eq!(want.head.pre_skip, 312);
        for first in ALL {
            let once = dir.join("once");
            copy(&fixture(name), kind, &once, first).expect("copied");
            assert_eq!(heard(&once), want, "{name} into {first}");
            if first == Container::Mp4 {
                // It is not taken out of one yet.
                continue;
            }
            // And from there on.
            for second in ALL {
                let twice = dir.join("twice");
                copy(&once, first, &twice, second).expect("copied");
                assert_eq!(heard(&twice), want, "{name} into {first} into {second}");
            }
        }
    }
    assert_eq!(support::listing(&dir), ["once", "twice"]);
}

#[test]
fn opus_is_taken_out_from_beside_a_picture() {
    let dir = support::scratch("opus-beside");
    let webm = Container::WebM;
    let output = run(MediaOp::ExtractAudio {
        input: Input::new(
            fixture("webm/av.webm"),
            vec![
                StreamDesc::video(VideoCodec::Vp9).in_container(webm),
                opus(webm),
            ],
        ),
        out: Output::new(dir.join("out.ogg"), Container::Ogg),
        convert: None,
    });
    let output = output.expect("taken out").path;
    assert_eq!(heard(&output), heard(&fixture("webm/av.webm")));
    // The picture nobody spoke of is in the way where it can't go along.
    for out in [Container::Ogg, Container::Mp4] {
        let (reason, _) = refused(copy(&fixture("webm/av.webm"), webm, &dir.join("no"), out));
        assert_eq!(
            reason,
            format!("its video is VP9, which can't be put into {out} yet")
        );
    }
}

#[test]
fn the_pieces_of_a_stream_are_joined() {
    let dir = support::scratch("opus-pieces");
    let segment = Segment::fixture("webm/av.webm");
    let mut segments = Vec::new();
    for (number, cluster) in segment.clusters().into_iter().enumerate() {
        let path = dir.join(format!("{number}.webm"));
        fs::write(&path, webm::piece(cluster, 0)).expect("write");
        segments.push(path);
    }
    let init = dir.join("init.webm");
    // The picture is left out of them.
    let mut alone = segment.clone();
    let sound = alone.tracks().into_iter().find(|entry| {
        let mut parts = Children::new(entry).flatten();
        parts.any(|part| part.id == ids::CODEC_ID && part.data == b"A_OPUS")
    });
    let mut entry = Vec::new();
    cutlass_matroska::ebml::put_master(&mut entry, ids::TRACK_ENTRY, &sound.expect("sound"));
    for (id, contents) in &mut alone.parts {
        if *id == ids::TRACKS {
            contents.clone_from(&entry);
        }
    }
    fs::write(&init, alone.init()).expect("write");
    for out in [Container::Ogg, Container::Mp4] {
        let output = run(MediaOp::JoinSegments {
            init: Some(init.clone()),
            segments: segments.clone(),
            streams: vec![opus(Container::WebM)],
            out: Output::new(dir.join("out"), out),
        });
        let output = output.expect("joined").path;
        assert_eq!(heard(&output), heard(&fixture("webm/av.webm")), "{out}");
    }
}

/// The boxes in the table of the only track of sound that say how far before a
/// place it has to be decoded.
fn rolls(path: &Path) -> Option<i16> {
    let bytes = fs::read(path).expect("read");
    let name = b"sgpd\x01\0\0\0roll\0\0\0\x02\0\0\0\x01";
    let at = bytes.windows(name.len()).position(|part| part == name)? + name.len();
    Some(i16::from_be_bytes([bytes[at], bytes[at + 1]]))
}

#[test]
fn opus_goes_beside_the_picture_of_an_mp4() {
    let dir = support::scratch("opus-merge");
    let video = fixture("h264.mp4");
    for (name, kind) in [
        ("webm/opus.webm", Container::WebM),
        ("webm/surround.webm", Container::WebM),
        ("ogg/opus.ogg", Container::Ogg),
    ] {
        let output = merge(&video, &fixture(name), kind, &dir.join("out.mp4")).expect("merged");
        assert_eq!(heard(&output), heard(&fixture(name)), "{name}");
        // 80 ms, by what is said of Opus in MP4.
        assert_eq!(rolls(&output), Some(-4));
        let (got, want) = (support::read(&output), support::read(&video));
        let (got, want) = (got.expect("read"), want.expect("read"));
        assert_eq!(got.audio().entry, *b"Opus");
        assert_eq!(got.audio().timescale, 48_000);
        let samples = |movie: &support::Movie| movie.video().samples.clone();
        let payloads = |movie| samples(movie).into_iter().map(|s| s.payload);
        assert!(payloads(&got).eq(payloads(&want)));
        assert_eq!(got.video().shown(), want.video().shown());
        // The first sample that is heard is heard at the start.
        let first = got.audio().shown()[0];
        assert!((first + 0.0065).abs() < 1e-6, "{first}");
    }
}

#[test]
fn every_picture_that_an_mp4_takes_may_stand_beside_it() {
    let dir = support::scratch("opus-pictures");
    for (name, codec) in [
        ("h264.frag.mp4", VideoCodec::H264),
        ("hevc.mp4", VideoCodec::Hevc),
        ("av1.mp4", VideoCodec::Av1),
    ] {
        let sound = fixture("webm/opus.webm");
        let output = run(MediaOp::Merge {
            video: Input::new(
                fixture(name),
                vec![StreamDesc::video(codec).in_container(Container::Mp4)],
            ),
            audio: vec![Input::new(&sound, vec![opus(Container::WebM)])],
            subtitles: vec![],
            out: Output::new(dir.join("out.mp4"), Container::Mp4),
        });
        let output = output.expect("merged").path;
        assert_eq!(heard(&output), heard(&sound), "{name}");
        let count = |path: &Path| support::read(path).expect("read").video().samples.len();
        assert_eq!(count(&output), count(&fixture(name)), "{name}");
    }
}

#[test]
fn two_channels_stay_two() {
    let dir = support::scratch("opus-stereo");
    let mut pages = a_page_each();
    let mut head = pages[0].body.clone();
    head[9] = 2;
    pages[0] = Page::of(FLAG_BOS, 0, 0, &head);
    let path = dir.join("two.ogg");
    fs::write(&path, joined(&pages)).expect("write");
    let want = heard(&path);
    assert_eq!(want.head.channels, 2);
    for out in ALL {
        let output = copy(&path, Container::Ogg, &dir.join("out"), out).expect("copied");
        assert_eq!(heard(&output), want, "{out}");
    }
}

/// The sound of a fixture as pages, and the same with the packets in pages of
/// their own. So any of them can be left out or moved.
fn a_page_each() -> Vec<Page> {
    let whole = heard(&fixture("ogg/opus.ogg"));
    let mut all = pages(&fs::read(fixture("ogg/opus.ogg")).expect("read"));
    all.truncate(2);
    for page in &mut all {
        page.serial = 7;
    }
    let last = whole.packets.len() - 1;
    let mut end = 0;
    for (number, packet) in whole.packets.iter().enumerate() {
        end += 960;
        let (flags, granule) = match number == last {
            true => (FLAG_EOS, 312 + whole.samples),
            false => (0, end),
        };
        let sequence = u32::try_from(number).expect("small") + 2;
        all.push(Page::of(flags, granule, sequence, packet));
    }
    all
}

#[test]
fn sound_that_starts_late_does_so_beside_the_picture() {
    let dir = support::scratch("opus-late");
    let mut late = a_page_each();
    for page in &mut late[2..] {
        page.granule += 24_000;
    }
    let sound = dir.join("late.ogg");
    fs::write(&sound, joined(&late)).expect("write");
    let ogg = Container::Ogg;
    let output = merge(&fixture("h264.mp4"), &sound, ogg, &dir.join("out.mp4"));
    let output = output.expect("merged");
    // What no one is to hear is left out there as well.
    assert_eq!(heard(&output).samples, 48_000);
    let movie = support::read(&output).expect("read");
    let first = movie.audio().shown()[0] + 0.0065;
    assert!((first - 0.5).abs() < 1e-4, "{first}");

    // Alone it has nothing to wait for.
    for out in ALL {
        let alone = copy(&sound, ogg, &dir.join("alone"), out).expect("copied");
        assert_eq!(heard(&alone), heard(&fixture("ogg/opus.ogg")), "{out}");
    }
}

#[test]
fn a_hole_is_kept_in_an_mp4_and_not_hidden_in_an_ogg() {
    let dir = support::scratch("opus-hole");
    // A block of the WebM is not there.
    let mut segment = Segment::fixture("webm/opus.webm");
    let cluster = segment.parts.iter_mut().find(|(id, _)| *id == ids::CLUSTER);
    let (_, contents) = cluster.expect("a cluster");
    let mut blocks = 0;
    let mut left = Vec::new();
    for part in Children::new(contents).flatten() {
        blocks += u32::from(part.id == ids::SIMPLE_BLOCK);
        if part.id != ids::SIMPLE_BLOCK || blocks != 10 {
            cutlass_matroska::ebml::put_bytes(&mut left, part.id, part.data);
        }
    }
    assert!(blocks > 10);
    *contents = left;
    let holed = dir.join("holed.webm");
    fs::write(&holed, segment.whole()).expect("write");

    let webm = Container::WebM;
    let (reason, is_broken) = refused(copy(&holed, webm, &dir.join("no.ogg"), Container::Ogg));
    assert_eq!(
        reason,
        "its sound has a hole in it, which Ogg has no word for"
    );
    assert!(!is_broken, "another backend may know what to do");

    let output = copy(&holed, webm, &dir.join("out.mp4"), Container::Mp4).expect("copied");
    let movie = support::read(&output).expect("read");
    let lengths = movie.audio().samples.iter().map(|sample| sample.duration);
    let lengths: Vec<u32> = lengths.collect();
    assert_eq!(lengths.len(), 50);
    assert_eq!(lengths[8], 1920);
    assert_eq!(lengths.iter().sum::<u32>(), 48_312);
    assert_eq!(support::listing(&dir), ["holed.webm", "out.mp4"]);
}

#[test]
fn a_stream_that_was_cut_off_is_said_to_be() {
    let dir = support::scratch("opus-cut");
    let whole = fs::read(fixture("ogg/opus.ogg")).expect("read");
    let path = dir.join("cut.ogg");
    let (out, ogg) = (dir.join("out"), Container::Ogg);
    for end in (0..whole.len()).rev() {
        // Near the ends of pages every byte, and some between them.
        let is_near = whole[end.saturating_sub(4)..].starts_with(b"OggS")
            || whole[end..].starts_with(b"OggS");
        if !is_near && end % 41 != 0 {
            continue;
        }
        fs::write(&path, &whole[..end]).expect("write");
        for into in [Container::Ogg, Container::WebM] {
            let (reason, is_broken) = refused(copy(&path, ogg, &out, into));
            let is_whole_page = whole[end..].starts_with(b"OggS") && end > 0;
            if !is_whole_page {
                assert!(is_broken, "{end}: {reason}");
            }
            assert!(!reason.is_empty());
        }
    }
    // In the middle of a packet, in its words.
    fs::write(&path, &whole[..whole.len() - 10]).expect("write");
    let (reason, _) = refused(copy(&path, ogg, &out, Container::Mp4));
    let len = whole.len() - 10;
    assert_eq!(
        reason,
        format!("it is cut short: it ends after {len} bytes, inside a part of it")
    );
    // The same for a WebM.
    let whole = fs::read(fixture("webm/opus.webm")).expect("read");
    let path = dir.join("cut.webm");
    fs::write(&path, &whole[..whole.len() / 2]).expect("write");
    for into in [Container::Ogg, Container::Mp4] {
        let (reason, is_broken) = refused(copy(&path, Container::WebM, &out, into));
        assert!(is_broken && reason.contains("cut short"), "{reason}");
    }
    assert_eq!(support::listing(&dir), ["cut.ogg", "cut.webm"]);
}

#[test]
fn a_file_that_ends_on_a_whole_page_is_left_to_another_backend() {
    let dir = support::scratch("opus-open");
    let mut all = a_page_each();
    all.pop();
    let path = dir.join("open.ogg");
    fs::write(&path, joined(&all)).expect("write");
    let result = copy(&path, Container::Ogg, &dir.join("out"), Container::WebM);
    assert_eq!(
        refused(result),
        ("it does not say that it is over".into(), false)
    );
}

#[test]
fn a_spoiled_byte_is_noticed_wherever_it_is() {
    let dir = support::scratch("opus-spoiled");
    let whole = fs::read(fixture("ogg/opus.ogg")).expect("read");
    let path = dir.join("spoiled.ogg");
    for at in (0..whole.len()).step_by(7) {
        let mut spoiled = whole.clone();
        spoiled[at] ^= 0x55;
        fs::write(&path, &spoiled).expect("write");
        let result = copy(&path, Container::Ogg, &dir.join("out"), Container::WebM);
        assert!(result.is_err(), "byte {at}");
        assert!(!refused(result).0.is_empty());
    }
    assert_eq!(support::listing(&dir), ["spoiled.ogg"]);
}

#[test]
fn a_lost_page_is_noticed() {
    let dir = support::scratch("opus-lost");
    let path = dir.join("lost.ogg");
    // The first page of sound, and one in the middle.
    for lost in [2, 12] {
        let mut all = a_page_each();
        all.remove(lost);
        fs::write(&path, joined(&all)).expect("write");
        for out in ALL {
            let (reason, is_broken) = refused(copy(&path, Container::Ogg, &dir.join("out"), out));
            assert_eq!(
                reason,
                "it is damaged: a part of its sound is spoiled or missing"
            );
            assert!(is_broken);
        }
    }
}

#[test]
fn what_is_not_one_stream_of_known_opus_is_left_to_another_backend() {
    let dir = support::scratch("opus-others");
    let path = dir.join("in.ogg");
    let refuse = |bytes: Vec<u8>| {
        fs::write(&path, bytes).expect("write");
        let result = copy(&path, Container::Ogg, &dir.join("out"), Container::Mp4);
        let (reason, is_broken) = refused(result);
        assert!(!is_broken, "{reason}");
        reason
    };
    let one = a_page_each();
    let mut other = one.clone();
    for page in &mut other {
        page.serial = 8;
    }
    assert_eq!(
        refuse([joined(&one), joined(&other)].concat()),
        "it has several streams one after the other"
    );
    let pairs = one
        .iter()
        .zip(&other)
        .flat_map(|(a, b)| [a.bytes(), b.bytes()]);
    assert_eq!(
        refuse(pairs.flatten().collect()),
        "it has several streams beside each other"
    );
    // Channels that no table is known for.
    let mut odd = one.clone();
    let mut head = odd[0].body.clone();
    head[18] = 255;
    head.extend([1, 0, 0]);
    odd[0] = Page::of(FLAG_BOS, 0, 0, &head);
    assert_eq!(
        refuse(joined(&odd)),
        "the channels of its sound are laid out in a way that can't be copied yet"
    );
    // Shorter than what is left out of it.
    let mut short = one.clone();
    short[0].body[10..12].copy_from_slice(&1000u16.to_le_bytes());
    short.truncate(3);
    short[2].flags = FLAG_EOS;
    short[2].granule = 960;
    fs::write(&path, joined(&short)).expect("write");
    for out in ALL {
        let result = copy(&path, Container::Ogg, &dir.join("out"), out);
        assert!(!refused(result).0.is_empty());
    }
    // Something else altogether.
    let other = b"\x01vorbis and so on".to_vec();
    let page = Page::of(FLAG_BOS | FLAG_EOS, 0, 0, &other);
    fs::write(&path, page.bytes()).expect("write");
    let result = copy(&path, Container::Ogg, &dir.join("out"), Container::Mp4);
    assert!(!refused(result).0.is_empty());
    assert_eq!(support::listing(&dir), ["in.ogg"]);
}

#[test]
fn settings_that_do_not_fit_the_track_are_damage() {
    let dir = support::scratch("opus-channels");
    let path = dir.join("in.webm");
    let mut segment = Segment::fixture("webm/opus.webm");
    segment.change_tracks(|entry| {
        let head = entry.windows(8).position(|eight| eight == b"OpusHead");
        // Its version comes before the number of channels.
        entry[head.expect("settings") + 9] = 2;
    });
    fs::write(&path, segment.whole()).expect("write");
    for out in [Container::Ogg, Container::Mp4] {
        let result = copy(&path, Container::WebM, &dir.join("out"), out);
        match result.expect_err("refused") {
            MediaError::InputUnreadable {
                path: named,
                reason,
            } => {
                assert_eq!(named, path);
                assert!(reason.contains("numbers of channels"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(support::listing(&dir), ["in.webm"]);
}

#[test]
fn a_title_goes_along_into_every_kind() {
    let dir = support::scratch("opus-titles");
    let titled = fixture("ogg/opus.ogg");
    let want = ["TITLE=Zoë 東京", "ARTIST=someone"];
    let ogg = Container::Ogg;
    let output = copy(&titled, ogg, &dir.join("out.ogg"), ogg).expect("copied");
    assert_eq!(comments(&output), want);

    let output = copy(&titled, ogg, &dir.join("out.mp4"), Container::Mp4).expect("copied");
    assert_eq!(text(&output, "©nam").as_deref(), Some("Zoë 東京"));
    let output = merge(&fixture("h264.mp4"), &titled, ogg, &dir.join("both.mp4"));
    let output = output.expect("merged");
    assert_eq!(items(&output).len(), 2);
    assert_eq!(text(&output, "©ART").as_deref(), Some("someone"));

    // Into a WebM and out of it again.
    let output = copy(&titled, ogg, &dir.join("out.webm"), Container::WebM).expect("copied");
    let back = copy(&output, Container::WebM, &dir.join("back.ogg"), ogg).expect("copied");
    assert_eq!(comments(&back), want);

    // One without any gets none.
    let bare = fixture("webm/opus.webm");
    let output = copy(&bare, Container::WebM, &dir.join("bare.ogg"), ogg).expect("copied");
    assert_eq!(comments(&output), <[String; 0]>::default());
}

#[test]
fn the_input_may_be_the_output_as_well() {
    let dir = support::scratch("opus-same");
    let path = support::place("ogg/opus.ogg", &dir).expect("place");
    let want = heard(&path);
    for (from, to) in [
        (Container::Ogg, Container::WebM),
        (Container::WebM, Container::Ogg),
        (Container::Ogg, Container::Mp4),
    ] {
        copy(&path, from, &path, to).expect("copied");
        assert_eq!(heard(&path), want);
    }
}

mod ffmpeg {
    use std::process::Command;

    use super::*;
    use support::ffmpeg::program;

    /// What ffprobe says of the sound: its codec, its channels and what it says
    /// is in front of it.
    fn probed(path: &Path) -> String {
        let output = Command::new(program("ffprobe"))
            .args(["-v", "error", "-select_streams", "a", "-show_entries"])
            .arg("stream=codec_name,channels,initial_padding")
            .args(["-of", "compact=p=0"])
            .arg(path)
            .output()
            .expect("run ffprobe");
        let words = String::from_utf8_lossy(&output.stderr);
        assert!(words.is_empty(), "{}: {words}", path.display());
        String::from_utf8(output.stdout)
            .expect("text")
            .trim()
            .into()
    }

    /// All samples ffmpeg hears in a file, without a word of complaint.
    fn decoded(path: &Path) -> Vec<u8> {
        let output = Command::new(program("ffmpeg"))
            .args(["-v", "warning", "-i"])
            .arg(path)
            .args(["-map", "0:a", "-f", "s16le", "-"])
            .output()
            .expect("run ffmpeg");
        let words = String::from_utf8_lossy(&output.stderr);
        assert!(words.is_empty(), "{}: {words}", path.display());
        output.stdout
    }

    /// How many samples of its sound an MP4 plays, as ffprobe has it.
    fn played(path: &Path) -> usize {
        let output = Command::new(program("ffprobe"))
            .args(["-v", "error", "-select_streams", "a", "-show_entries"])
            .args(["stream=duration_ts", "-of", "csv=p=0"])
            .arg(path)
            .output()
            .expect("run ffprobe");
        let text = String::from_utf8(output.stdout).expect("text");
        text.trim().parse().expect("a number")
    }

    /// ffmpeg plays the last packet of an MP4 to its end, those of its own files
    /// as well, though it says right how long the sound is.
    fn is_the_same(mp4: &Path, want: &[u8], channels: usize) {
        assert_eq!(played(mp4) * 2 * channels, want.len());
        let got = decoded(mp4);
        // The last few are rounded otherwise where more follows.
        let most = &want[..want.len() - 64 * 2 * channels];
        assert!(got.starts_with(most), "{}", mp4.display());
        assert!(got.len() < want.len() + 960 * 2 * channels);
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn ffmpeg_hears_the_same_samples_in_every_kind() {
        let dir = support::scratch("opus-ffmpeg");
        for (name, kind, channels, samples) in [
            ("webm/opus.webm", Container::WebM, 1, 48_000),
            ("webm/surround.webm", Container::WebM, 6, 14_400),
            ("ogg/opus.ogg", Container::Ogg, 1, 48_000),
        ] {
            let want = decoded(&fixture(name));
            assert_eq!(want.len(), samples * 2 * channels);
            for out in ALL {
                let path = dir.join(format!("{channels}.{out}"));
                let output = copy(&fixture(name), kind, &path, out).expect("copied");
                assert_eq!(probed(&output), probed(&fixture(name)), "{name} into {out}");
                if out == Container::Mp4 {
                    is_the_same(&output, &want, channels);
                } else {
                    assert!(decoded(&output) == want, "{name} into {out}");
                }
            }
            let both = merge(
                &fixture("h264.mp4"),
                &fixture(name),
                kind,
                &dir.join("both.mp4"),
            );
            is_the_same(&both.expect("merged"), &want, channels);
        }
    }
}
