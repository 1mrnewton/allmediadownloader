//! MPEG transport streams into MP4: what comes out is what went in.

mod support;

use std::{collections::HashSet, fs, sync::Mutex};

use allmedia_media::{
    AudioCodec, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp, Output, Progress,
    StreamDesc, StreamKind, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use support::{
    Movie, fixture, listing, read,
    ts::{self, Pieces, both, is_whole, missing, origin, pid, same_samples, shifts},
};

/// The fixtures, and the codec of their picture.
const ALL: [(&str, VideoCodec); 3] = [
    ("h264", VideoCodec::H264),
    ("plain", VideoCodec::H264),
    ("hevc", VideoCodec::Hevc),
];

#[test]
fn the_pieces_of_a_stream_become_the_file_they_were_cut_from() {
    for (name, codec) in ALL {
        let dir = support::scratch(&format!("ts-join-{name}"));
        let out = dir.join("out.mp4");
        let op = MediaOp::JoinSegments {
            init: None,
            segments: Pieces::of(name).write(&dir),
            streams: both(codec),
            out: Output::new(&out, Container::Mp4),
        };
        let result = support::run(op).expect("joined");
        support::plain_layout(&out, b"isom").expect("a plain file");
        assert_eq!(listing(&dir).len(), 4);
        assert_eq!(result.streams.len(), 2);
        assert_eq!(result.streams[0].video_codec(), Some(codec));

        let got = read(&out).expect("read back");
        is_whole(&got, name);
        // The parameter sets are where the origin has them, and the same.
        let (video, want) = (got.video(), origin(name));
        assert_eq!(video.entry, want.video().entry, "{name}");
        let mut described = want.video().extradata.clone();
        if codec == VideoCodec::Hevc {
            // One list more, with the encoder's note. That stays with the
            // pictures here.
            described[22] -= 1;
            described.truncate(video.extradata.len());
        }
        assert_eq!(video.extradata, described, "{name}");
        // The frames of a transport stream say the first two bytes. What the
        // origin has after them is that nothing is hidden in the sound.
        let settings = &got.audio().extradata;
        assert_eq!(settings.len(), 2, "{name}");
        assert!(want.audio().extradata.starts_with(settings), "{name}");
    }
}

/// Joins changed pieces of the first fixture and reads the result.
fn joined(name: &str, pieces: &Pieces) -> Movie {
    let dir = support::scratch(name);
    let output = pieces.join(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(listing(&dir).len(), pieces.0.len() + 1, "{name}");
    support::plain_layout(&output.path, b"isom").expect("a plain file");
    read(&output.path).expect("read back")
}

/// Joins pieces that can't be, and returns the name of the file the error
/// is about, and the reason. One that is not for what the media is, but for
/// damage or protection, says so in front.
fn refused(name: &str, pieces: &Pieces) -> (String, String) {
    let dir = support::scratch(name);
    let error = pieces.join(&dir).expect_err(name);
    // Nothing is left of the output.
    assert_eq!(listing(&dir).len(), pieces.0.len(), "{name}");
    let (path, reason) = match error {
        MediaError::InputUnfit { path, reason, .. } => (path, reason),
        MediaError::InputUnreadable { path, reason } => (path, format!("damaged: {reason}")),
        MediaError::Protected { path, mark } => (path, format!("protected: {mark}")),
        other => panic!("{name}: {other:?}"),
    };
    let file = path.file_name().expect("a name").to_string_lossy();
    (file.into_owned(), reason)
}

#[test]
fn one_file_is_remuxed() {
    let dir = support::scratch("ts-remux");
    let file = dir.join("whole.ts");
    fs::write(&file, Pieces::of("h264").whole()).expect("write");
    let op = MediaOp::Remux {
        input: Input::new(&file, both(VideoCodec::H264)),
        out: Output::new(dir.join("out.mp4"), Container::Mp4),
    };
    let output = support::run(op).expect("remuxed");
    is_whole(&read(&output.path).expect("read back"), "h264");
}

#[test]
fn sound_alone_goes_into_an_m4a() {
    let pieces = Pieces::of("hevc");
    // With a picture beside it, which stays behind, and without.
    let mut alone = pieces.clone();
    alone.keep(|_, packet| pid(packet) != ts::PICTURE);
    for (name, pieces) in [("beside", pieces), ("alone", alone)] {
        let dir = support::scratch(&format!("ts-sound-{name}"));
        let op = ts::join(pieces.write(&dir), &dir, Container::M4a);
        let output = support::run(op).expect("joined");
        assert_eq!(output.streams.len(), 1);
        support::plain_layout(&output.path, b"M4A ").expect("a plain file");
        let got = read(&output.path).expect("read back");
        assert_eq!(got.tracks.len(), 1);
        let want = origin("hevc");
        let all = 0..want.audio().samples.len();
        same_samples(got.audio(), want.audio(), all.clone(), name);
        let shift = shifts(got.audio(), want.audio(), all);
        for one in &shift {
            assert!((one - shift[0]).abs() < 0.0005, "{name}: {one}");
        }
        assert_eq!(got.audio().shown()[0], 0.0, "{name}");
    }
}

#[test]
fn pieces_may_be_cut_anywhere() {
    let mut pieces = Pieces::of("h264");
    pieces.recount(true);
    let packets = pieces.whole().len() / ts::PACKET;
    // Through pictures, PES packets and frames of sound.
    for cuts in [[40, 41], [57, 111], [73, 74], [90, 150]] {
        let name = format!("ts-cut-{}-{}", cuts[0], cuts[1]);
        assert!(cuts[1] < packets);
        is_whole(&joined(&name, &pieces.cut_at(&cuts)), "h264");
    }
    let single: Vec<usize> = (1..packets).collect();
    is_whole(&joined("ts-cut-all", &pieces.cut_at(&single)), "h264");
}

#[test]
fn packets_may_be_counted_on_or_from_zero_in_every_piece() {
    for through in [true, false] {
        let mut pieces = Pieces::of("h264");
        pieces.recount(through);
        is_whole(&joined(&format!("ts-count-{through}"), &pieces), "h264");
    }
}

#[test]
fn what_is_not_a_packet_or_not_of_the_streams_is_passed_over() {
    let mut pieces = Pieces::of("h264");
    // Empty pieces, one with tables only, and packets sent twice.
    pieces.0.insert(1, Vec::new());
    let first = ts::packets_of(&pieces.0[0]).iter();
    let tables = first.filter(|packet| matches!(pid(packet.as_slice()), ts::PAT | ts::PMT));
    pieces.0.insert(0, tables.flatten().copied().collect());
    pieces.0.insert(0, Vec::new());
    for piece in &mut pieces.0 {
        let twice = ts::packets_of(piece).iter().enumerate();
        *piece = twice
            .flat_map(|(number, packet)| packet.repeat(1 + usize::from(number % 3 == 0)))
            .collect();
    }
    is_whole(&joined("ts-passed-over", &pieces), "h264");

    // Bytes that are no packets, in front of the first.
    let mut pieces = Pieces::of("h264");
    pieces.0[1].splice(0..0, [0x11; 100]);
    is_whole(&joined("ts-rubbish", &pieces), "h264");
    // Between two of them something may be missing, so the picture that was
    // on its way is not taken.
    let middle = pieces.0[2].len() / 2 / ts::PACKET * ts::PACKET;
    let mixed = (0..333).map(|number| (number % 7) as u8);
    pieces.0[2].splice(middle..middle, mixed);
    let (got, want) = (joined("ts-rubbish-inside", &pieces), origin("h264"));
    let start = shifts(got.audio(), want.audio(), 0..10)[0];
    assert_eq!(
        missing(got.video(), want.video(), start, "picture").len(),
        1
    );
    assert!(missing(got.audio(), want.audio(), start, "sound").is_empty());
}

#[test]
fn filling_behind_the_packets_costs_nothing() {
    for name in ["h264", "hevc"] {
        for len in [1, 10, 16, 100, 188, 400, 2000] {
            for byte in [0, 0x10, 0xFF] {
                let mut pieces = Pieces::of(name);
                for piece in &mut pieces.0 {
                    piece.extend(vec![byte; len]);
                }
                let label = format!("ts-filling-{name}");
                is_whole(&joined(&label, &pieces), name);
                // The same in one file, as one makes by putting them together.
                // A single byte there looks like all but one missing.
                if len == 1 {
                    continue;
                }
                let whole = Pieces(vec![pieces.whole()]);
                is_whole(&joined(&label, &whole), name);
            }
        }
    }
}

/// The fixture with its own tables taken out and others put in front.
fn with_tables(tables: &[Vec<u8>]) -> Pieces {
    let mut pieces = Pieces::of("h264");
    pieces.keep(|_, packet| matches!(pid(packet), ts::PICTURE | ts::SOUND));
    pieces.begin_with(&tables.concat());
    pieces
}

#[test]
fn the_first_program_with_media_is_taken() {
    let pieces = with_tables(&[
        ts::programs(&[(1, 0x200), (2, 0x201), (3, 0x202)]),
        ts::program(0x200, 1, &[(ts::H264, 0x300), (ts::AAC, 0x301)]),
        ts::program(0x201, 2, &[(ts::H264, ts::PICTURE), (ts::AAC, ts::SOUND)]),
        ts::program(0x202, 3, &[(ts::H264, 0x302)]),
    ]);
    is_whole(&joined("ts-programs", &pieces), "h264");
}

#[test]
fn timed_metadata_is_left_out() {
    let mut pieces = with_tables(&[
        ts::programs(&[(1, 0x200)]),
        ts::program(
            0x200,
            1,
            &[
                (ts::ID3, 0x300),
                (ts::H264, ts::PICTURE),
                (ts::AAC, ts::SOUND),
            ],
        ),
    ]);
    let note = ts::pes(0xBD, 9000, b"ID3\x04\0\0\0\0\0\0");
    pieces.begin_with(&ts::packets(0x300, &note, &mut 0));
    is_whole(&joined("ts-metadata", &pieces), "h264");
}

#[test]
fn a_stream_may_move_to_other_packets() {
    let mut pieces = Pieces::of("h264");
    pieces.each(|number, packet| {
        if number > 0 && pid(packet) == ts::SOUND {
            packet[2] = 0x55;
        }
    });
    for piece in [1, 2] {
        pieces.keep(|number, packet| number != piece || pid(packet) != ts::PMT);
        let table = ts::program(ts::PMT, 1, &[(ts::H264, ts::PICTURE), (ts::AAC, 0x155)]);
        pieces.0[piece].splice(0..0, table);
    }
    is_whole(&joined("ts-moved", &pieces), "h264");
}

/// Leaves a stream out of the first piece of a fixture, its packets and its
/// line in the table.
fn starting_late(name: &str, stream: u16) -> Pieces {
    let mut pieces = Pieces::of(name);
    pieces.keep(|number, packet| number > 0 || ![stream, ts::PMT].contains(&pid(packet)));
    let picture = if name == "hevc" { ts::HEVC } else { ts::H264 };
    let streams = [(picture, ts::PICTURE), (ts::AAC, ts::SOUND)];
    let streams = Vec::from_iter(streams.into_iter().filter(|(_, pid)| *pid != stream));
    // Behind the list of programs.
    pieces.0[0].splice(0..0, ts::program(ts::PMT, 1, &streams));
    pieces.begin_with(&ts::programs(&[(1, ts::PMT)]));
    pieces
}

#[test]
fn a_stream_that_starts_late_is_not_left_out() {
    let ts = Container::Ts;
    for (name, codec) in ALL {
        let picture = StreamDesc::video(codec).in_container(ts);
        let said = [
            vec![picture.clone(), support::aac(ts)],
            vec![picture],
            vec![support::aac(ts)],
        ];
        let want = origin(name);
        for (late, streams) in [ts::SOUND, ts::PICTURE]
            .into_iter()
            .flat_map(|late| said.clone().map(|streams| (late, streams)))
        {
            let label = format!("{name}, {late} late, {} said", streams.len());
            let dir = support::scratch("ts-late");
            let pieces = starting_late(name, late).write(&dir);
            let op = MediaOp::JoinSegments {
                init: None,
                segments: pieces,
                streams,
                out: Output::new(dir.join("out.mp4"), Container::Mp4),
            };
            let output = support::run(op).unwrap_or_else(|error| panic!("{label}: {error}"));
            let kinds = Vec::from_iter(output.streams.iter().map(StreamDesc::kind));
            assert_eq!(kinds, [StreamKind::Video, StreamKind::Audio], "{label}");

            // All that is there, and in step.
            let got = read(&output.path).expect("read back");
            let (last, all) = (got.video().samples.len(), want.video().samples.len());
            let start = shifts(got.video(), want.video(), all - last..all)[0];
            let pictures = missing(got.video(), want.video(), start, &label);
            let sounds = missing(got.audio(), want.audio(), start, &label);
            let (whole, part, few) = match late {
                ts::SOUND => (pictures, sounds, 30..50),
                _ => (sounds, pictures, 20..26),
            };
            assert_eq!(whole, [0; 0], "{label}");
            assert!(few.contains(&part.len()), "{label}: {part:?}");
            assert_eq!(part, Vec::from_iter(0..part.len()), "{label}");
        }
    }
}

#[test]
fn sound_that_starts_late_goes_into_an_m4a() {
    let dir = support::scratch("ts-late-m4a");
    let pieces = starting_late("h264", ts::SOUND).write(&dir);
    let output = support::run(ts::join(pieces, &dir, Container::M4a)).expect("joined");
    let (got, want) = (read(&output.path).expect("read back"), origin("h264"));
    assert_eq!(got.tracks.len(), 1);
    let (last, all) = (got.audio().samples.len(), want.audio().samples.len());
    assert!((40..50).contains(&(all - last)), "{last} of {all}");
    ts::same_samples(got.audio(), want.audio(), all - last..all, "h264");
}

#[test]
fn a_late_stream_that_cannot_be_copied_is_named() {
    // Listed as AC-3 and there, and listed and empty.
    let ac3 = [(ts::H264, ts::PICTURE), (0x81, ts::SOUND)];
    let mut pieces = starting_late("h264", ts::SOUND);
    for piece in [1, 2] {
        pieces.keep(|number, packet| number != piece || pid(packet) != ts::PMT);
        let table = ts::program(ts::PMT, 1, &ac3);
        pieces.0[piece].splice(0..0, table);
    }
    let join = |name: &str, pieces: &Pieces| {
        let dir = support::scratch(name);
        support::run(MediaOp::JoinSegments {
            init: None,
            segments: pieces.write(&dir),
            streams: vec![support::h264(Container::Ts)],
            out: Output::new(dir.join("out.mp4"), Container::Mp4),
        })
    };
    let error = join("ts-late-ac3", &pieces).expect_err("refused");
    let words = error.to_string();
    assert!(words.contains("its audio is AC-3"), "{words}");

    pieces.keep(|_, packet| pid(packet) != ts::SOUND);
    let output = join("ts-late-empty", &pieces).expect("joined");
    assert_eq!(output.streams.len(), 1);
}

#[test]
fn a_piece_that_is_cut_short_loses_only_what_was_cut() {
    let mut pieces = Pieces::of("h264");
    let half = pieces.0[1].len() / 2 + 50;
    pieces.0[1].truncate(half);
    let (got, want) = (joined("ts-cut-short", &pieces), origin("h264"));
    let start = shifts(got.audio(), want.audio(), 0..10)[0];
    let pictures = missing(got.video(), want.video(), start, "picture");
    let sounds = missing(got.audio(), want.audio(), start, "sound");
    // One hole in each, inside the second piece, and no more than half.
    for (missing, second) in [(pictures, 25..50), (sounds, 40..90)] {
        assert!(!missing.is_empty() && missing.len() < 25 + 5, "{missing:?}");
        assert!(missing.iter().all(|at| second.contains(at)), "{missing:?}");
    }
}

#[test]
fn a_lost_packet_loses_the_picture_it_was_of() {
    let whole = Pieces::of("h264");
    let want = origin("h264");
    // A packet of a picture that has several, and not the first of them.
    let lost = ts::packets_of(&whole.0[1])
        .iter()
        .position(|packet| pid(packet) == ts::PICTURE && !ts::starts(packet))
        .expect("a picture of several packets");
    let mut pieces = whole.clone();
    pieces.0[1].drain(lost * ts::PACKET..(lost + 1) * ts::PACKET);
    let got = joined("ts-lost", &pieces);
    let start = shifts(got.audio(), want.audio(), 0..10)[0];
    assert_eq!(
        missing(got.video(), want.video(), start, "picture").len(),
        1
    );
    assert!(missing(got.audio(), want.audio(), start, "sound").is_empty());
}

/// Checks that everything in the output is whole and at its time, and says
/// which pictures of a fixture are missing.
fn lost_pictures(label: &str, name: &str, pieces: &Pieces) -> Vec<usize> {
    let (got, want) = (joined(label, pieces), origin(name));
    let start = shifts(got.audio(), want.audio(), 0..10)[0];
    assert!(
        missing(got.audio(), want.audio(), start, label).is_empty(),
        "{label}"
    );
    missing(got.video(), want.video(), start, label)
}

#[test]
fn pictures_in_several_pes_packets_are_put_together() {
    for name in ["h264", "plain", "hevc"] {
        for (size, stated) in [(150, false), (150, true), (1000, false)] {
            let mut pieces = Pieces::of(name);
            pieces.spread_pictures(size, stated);
            is_whole(&joined("ts-spread", &pieces), name);
        }
    }
}

/// The place in a piece of the second packet with a picture, which is of the
/// key picture as the first is.
fn inside_a_picture(piece: &[u8]) -> usize {
    let packets = ts::packets_of(piece).iter().enumerate();
    let mut pictures = packets.filter(|(_, packet)| pid(packet.as_slice()) == ts::PICTURE);
    pictures.nth(1).expect("a packet of a picture").0
}

#[test]
fn a_packet_lost_from_a_picture_in_several_pes_packets_loses_that_picture() {
    for name in ["h264", "plain", "hevc"] {
        for stated in [false, true] {
            let mut pieces = Pieces::of(name);
            pieces.spread_pictures(150, stated);
            let lost = inside_a_picture(&pieces.0[1]);
            pieces.0[1].drain(lost * ts::PACKET..(lost + 1) * ts::PACKET);
            let missing = lost_pictures("ts-lost-spread", name, &pieces);
            let key = if name == "hevc" { 22 } else { 25 };
            assert_eq!(missing, [key], "{name}, {stated}");
        }
    }
}

#[test]
fn a_piece_that_ends_inside_a_stated_length_loses_that_picture() {
    // Every picture in one PES packet that says how long it is, and the
    // piece cut between two packets.
    for name in ["h264", "plain", "hevc"] {
        let mut pieces = Pieces::of(name);
        pieces.spread_pictures(60_000, true);
        pieces.recount(false);
        let cut = inside_a_picture(&pieces.0[1]);
        pieces.0[1].truncate(cut * ts::PACKET);
        let got = joined("ts-short", &pieces);
        let all = origin(name);
        let start = shifts(got.audio(), all.audio(), 0..10)[0];
        let missing = missing(got.video(), all.video(), start, name);
        let second = if name == "hevc" { 22..47 } else { 25..50 };
        assert_eq!(missing, Vec::from_iter(second), "{name}");
    }
}

#[test]
fn whichever_packet_is_lost_no_picture_comes_out_in_part() {
    // How the pictures are packed: as they are, and in several PES packets.
    for name in ["h264", "plain", "hevc"] {
        for spread in [None, Some((150, false)), Some((150, true))] {
            let mut whole = Pieces::of(name);
            if let Some((size, stated)) = spread {
                whole.spread_pictures(size, stated);
            }
            whole.recount(true);
            let packets = ts::packets_of(&whole.0[1]).iter().enumerate();
            let pictures = packets.filter(|(_, packet)| pid(packet.as_slice()) == ts::PICTURE);
            for (lost, _) in pictures {
                let mut pieces = whole.clone();
                pieces.0[1].drain(lost * ts::PACKET..(lost + 1) * ts::PACKET);
                let missing = lost_pictures("ts-lost-any", name, &pieces);
                // The one it was of, and at the border of two maybe both.
                assert!(
                    (1..=2).contains(&missing.len()),
                    "{name}, {spread:?}, packet {lost}: {missing:?}"
                );
            }
        }
    }
}

#[test]
fn wherever_a_piece_is_cut_no_picture_comes_out_in_part() {
    // The packets are counted on through the pieces, so the third shows
    // what the second lacks.
    for name in ["h264", "plain", "hevc"] {
        for (spread, tables) in [
            (None, false),
            (None, true),
            (Some((150, false)), false),
            (Some((150, true)), false),
        ] {
            let mut whole = Pieces::of(name);
            if let Some((size, stated)) = spread {
                whole.spread_pictures(size, stated);
            }
            // Then their count does not go on after most cuts either.
            if tables {
                whole.repeat_tables(7);
            }
            whole.recount(true);
            let want = origin(name);
            let packets = whole.0[1].len() / ts::PACKET;
            for cut in 3..packets {
                // The count goes to 16, so it can't tell of so many.
                let lost = ts::packets_of(&whole.0[1])[cut..].iter();
                let lost = lost.filter(|packet| pid(packet.as_slice()) == ts::PICTURE);
                if lost.count() % 16 == 0 {
                    continue;
                }
                let mut pieces = whole.clone();
                pieces.0[1].truncate(cut * ts::PACKET);
                let got = joined("ts-cut-any", &pieces);
                let start = shifts(got.audio(), want.audio(), 0..10)[0];
                let missing = missing(got.video(), want.video(), start, name);
                // All of the third piece is there.
                let third = if name == "hevc" { 47 } else { 50 };
                assert!(
                    missing.iter().all(|at| *at < third),
                    "{name}, {spread:?}, cut at {cut}: {missing:?}"
                );
            }
        }
    }
}

/// A clip with a picture at each of these seconds, whose sound comes `ahead`
/// seconds before them, in PES packets of at most `most` frames, and ends with
/// the last of them or `longer` seconds later. The packets are counted on.
fn clip(name: &str, pictures: &[f64], end: f64, ahead: f64, most: usize, longer: f64) -> Pieces {
    const START: f64 = 2.0;
    let mut clip = Pieces::paced(name, pictures, end + longer, ahead, 1.5);
    let over = ((START + end + longer) * ts::SECOND as f64) as i64;
    clip.pack_sound(most, |time| time < over);
    clip.state_sound();
    clip.recount(true);
    clip
}

/// The same clip, with its sound written as it comes in PES packets that are
/// all full but the last.
fn written(name: &str, pictures: &[f64], end: f64, ahead: f64, most: usize, longer: f64) -> Pieces {
    let mut clip = clip(name, pictures, end, ahead, 1, longer);
    clip.write_sound(most, ahead);
    clip.recount(true);
    clip
}

/// So many pictures at this pace.
fn moving(count: u32, pace: f64) -> (Vec<f64>, f64) {
    let pictures = (0..count).map(|at| f64::from(at) / pace).collect();
    (pictures, f64::from(count) / pace)
}

/// Cuts the last piece of a clip at every packet in front of another clip, and
/// returns the places where a picture that is not whole comes out.
fn parts(name: &str, clip: &Pieces) -> Vec<usize> {
    let both = |first: &Pieces| Pieces([first.0.clone(), clip.0.clone()].concat());
    let whole = joined(name, &both(clip));
    let whole: HashSet<_> = whole.video().samples.iter().map(|s| &s.payload).collect();
    let last = clip.0.last().expect("a piece");
    let cuts = 3..last.len() / ts::PACKET;
    let cuts = cuts.filter(|cut| {
        // The new count is zero, which may be the next by chance.
        let kept = ts::packets_of(last)[..*cut].iter().rev();
        let mut kept = kept.filter(|packet| pid(packet.as_slice()) == ts::PICTURE);
        if kept.next().is_some_and(|packet| packet[3] & 0x0F == 15) {
            return false;
        }
        let mut first = clip.clone();
        let end = first.0.last_mut().expect("a piece");
        end.truncate(cut * ts::PACKET);
        let got = joined(name, &both(&first));
        let mut pictures = got.video().samples.iter();
        !pictures.all(|sample| whole.contains(&sample.payload))
    });
    cuts.collect()
}

#[test]
fn no_picture_comes_out_in_part_before_a_clip_with_its_own_count() {
    for fixture in ["plain", "h264", "hevc"] {
        for ahead in [-0.5, 0.0, 0.5] {
            let (pictures, end) = moving(100, 25.0);
            let mut clip = Pieces::paced(fixture, &pictures, end, ahead, 1.5);
            clip.recount(true);
            let name = format!("ts-cut-count-{fixture}-{ahead}");
            assert!(parts(&name, &clip).is_empty(), "{name}");
        }
    }
}

#[test]
fn a_picture_is_cut_where_the_pieces_before_it_end_with_sound() {
    // The sound that was written last reaches over any picture near the end,
    // and none of the pictures waits for another.
    for (count, pace) in [
        (88, 25.0),
        (97, 25.0),
        (100, 25.0),
        (101, 30.0),
        (116, 30.0),
    ] {
        let (pictures, end) = moving(count, pace);
        for longer in [-0.2, 0.0, 0.2] {
            let mut clip = clip("plain", &pictures, end, 0.0, 14, longer);
            clip.hold_sound();
            clip.recount(true);
            let name = format!("ts-cut-held-{count}-{pace}-{longer}");
            assert_eq!(parts(&name, &clip), [0; 0], "{name}");
        }
    }
}

#[test]
fn a_picture_is_cut_wherever_the_sound_happens_to_end_beside_it() {
    // The sound is written when it is due or earlier, in small PES packets, and
    // so some pieces end with a picture. Many pictures in the middle of a clip
    // end when the sound does that was written last.
    for fixture in ["plain", "h264"] {
        for (count, pace) in [(78, 25.0), (83, 25.0), (97, 25.0), (88, 30.0), (116, 30.0)] {
            for most in [1, 3, 6] {
                for ahead in [0.0, 0.1, 0.5] {
                    let (pictures, end) = moving(count, pace);
                    let mut clip = Pieces::paced(fixture, &pictures, end, ahead, 0.7);
                    clip.write_sound(most, ahead);
                    clip.recount(true);
                    // Inside the last picture all of the sound may be there, and
                    // end with that. Then nothing says that the picture is cut.
                    let packets = ts::packets_of(clip.0.last().expect("a piece"));
                    let last = packets
                        .iter()
                        .rposition(|packet| pid(packet) == ts::PICTURE && ts::starts(packet))
                        .expect("a picture");
                    let mut after = packets[last..].iter();
                    let is_over = after.all(|packet| pid(packet) != ts::SOUND);
                    let name = format!("ts-cut-due-{fixture}-{count}-{pace}-{most}-{ahead}");
                    let parts = parts(&name, &clip);
                    assert!(
                        parts.iter().all(|cut| is_over && *cut > last),
                        "{name}: {parts:?}, the last starts at {last}"
                    );
                }
            }
        }
    }
}

#[test]
fn without_sound_a_picture_is_cut_when_its_last_packet_is_full() {
    let mut inside = 0;
    for count in [97, 101, 108, 116] {
        let (pictures, end) = moving(count, 25.0);
        let mut clip = clip("plain", &pictures, end, 0.0, 14, 0.0);
        clip.keep(|_, packet| pid(packet) != ts::SOUND);
        clip.recount(true);
        let before_another = |first: &Pieces| {
            let dir = support::scratch("ts-cut-silent");
            let both = Pieces([first.0.clone(), clip.0.clone()].concat());
            let output = both.join_silent(&dir).expect("joined");
            read(&output.path).expect("read back")
        };
        let whole = before_another(&clip);
        let whole: Vec<_> = whole.video().samples.iter().map(|s| &s.payload).collect();
        assert_eq!(whole.len(), 2 * pictures.len());
        let last = clip.0.last().expect("a piece");
        let packets = ts::packets_of(last);
        for cut in 4..packets.len() {
            // The new count is zero, which may be the next by chance.
            if ts::starts(&packets[cut]) || packets[cut - 1][3] & 0x0F == 15 {
                continue;
            }
            inside += 1;
            let mut first = clip.clone();
            let end = first.0.last_mut().expect("a piece");
            end.truncate(cut * ts::PACKET);
            let got = before_another(&first);
            let mut pictures = got.video().samples.iter();
            assert!(
                pictures.all(|s| whole.contains(&&s.payload)),
                "{count}, {cut}"
            );
        }
    }
    assert!(inside > 0);
}

#[test]
fn the_last_picture_before_a_clip_with_its_own_count_stays() {
    // Nothing says that it is whole when its last packet has no room to spare,
    // or for the flags of its filling alone.
    // The sound of these clips ends with a PES packet that is shorter than the
    // others, which says that it ran out.
    let slides: Vec<f64> = (0..6).map(|at| f64::from(at) * 7.0).collect();
    for fixture in ["plain", "h264", "hevc"] {
        for (what, (pictures, end)) in [
            ("moving", moving(100, 25.0)),
            ("slides", (slides.clone(), 42.0)),
        ] {
            for spare in [0, 1, 2, 3, 10] {
                for ahead in [-0.5, 0.0, 0.5] {
                    let mut clip = written(fixture, &pictures, end, ahead, 14, 0.0);
                    clip.spare_at_the_end(spare);
                    clip.recount(true);
                    // The next one counts from zero. Or it goes on somewhere,
                    // and its clock is another one.
                    for (counts, clock) in [(0, 0), (0, 4), (9, -1), (9, 3000)] {
                        let mut next = clip.clone();
                        next.each(|_, packet| {
                            packet[3] = packet[3] & 0xF0 | (packet[3] + counts) & 0x0F;
                        });
                        next.retime(|_, time| time + clock * ts::SECOND);
                        let both = Pieces([clip.0.clone(), next.0].concat());
                        let name =
                            format!("ts-count-{fixture}-{what}-{spare}-{ahead}-{counts}-{clock}");
                        let got = joined(&name, &both);
                        let there = got.video().samples.len();
                        assert_eq!(there, 2 * pictures.len(), "{name}");
                        assert_eq!(got.audio().samples.len(), 2 * clip.sounds(), "{name}");
                    }
                }
            }
        }
    }
}

/// The price of leaving out pictures that were cut: nothing tells this end of a
/// clip from a cut, as its last PES packet of sound is a full one. A rule that
/// keeps these has to show that it lets no part of a picture through.
#[test]
fn the_last_picture_is_left_out_when_nothing_shows_that_the_sound_ran_out() {
    let (pictures, end) = moving(100, 25.0);
    for fixture in ["plain", "h264", "hevc"] {
        for (spare, lost) in [(0, 1), (1, 0), (2, 1), (3, 0)] {
            let mut clip = clip(fixture, &pictures, end, 0.0, 14, 0.0);
            clip.spare_at_the_end(spare);
            clip.recount(true);
            let both = Pieces([clip.0.clone(), clip.0].concat());
            let got = joined(&format!("ts-count-full-{fixture}-{spare}"), &both);
            let there = got.video().samples.len();
            assert_eq!(there, 2 * pictures.len() - lost, "{fixture}, {spare}");
        }
    }
}

#[test]
fn the_last_picture_of_a_clip_of_any_length_stays() {
    // How the sound is written, and how many of 108 clips may lose the picture,
    // by the number of frames in a PES packet. Those are clips where nothing
    // tells the end from a cut: the sound ends more than half a picture away from
    // it, which is common at 50 pictures a second, or is no less ahead than usual
    // and has no short packet at the end. Or the last piece is short and has none.
    for (what, is_held, ahead, longer, all) in [
        ("held", true, 0.0, 0.0, [(1, 7), (14, 7)]),
        ("held and longer", true, 0.0, 0.2, [(1, 0), (14, 0)]),
        ("held and shorter", true, 0.0, -0.2, [(1, 46), (14, 46)]),
        ("later", false, -0.5, 0.0, [(1, 0), (14, 0)]),
        ("beside", false, 0.0, 0.0, [(1, 2), (14, 54)]),
        ("just ahead", false, 0.1, 0.0, [(1, 53), (3, 50)]),
        ("ahead", false, 0.2, 0.0, [(1, 41), (14, 41)]),
    ] {
        for (frames, most) in all {
            let mut lost = Vec::new();
            for fixture in ["plain", "h264", "hevc"] {
                for (counts, pace) in [(88..100, 25.0), (88..100, 30.0), (148..160, 50.0)] {
                    for count in counts {
                        let (pictures, end) = moving(count, pace);
                        let mut clip = match is_held {
                            true => clip(fixture, &pictures, end, ahead, frames, longer),
                            false => written(fixture, &pictures, end, ahead, frames, longer),
                        };
                        if is_held {
                            clip.hold_sound();
                        }
                        clip.spare_at_the_end(if count % 2 == 0 { 0 } else { 2 });
                        clip.recount(true);
                        let both = Pieces([clip.0.clone(), clip.0].concat());
                        let got = joined("ts-count-any", &both);
                        if got.video().samples.len() != 2 * pictures.len() {
                            lost.push((fixture, count, pace));
                        }
                    }
                }
            }
            assert!(lost.len() <= most, "{what}, {frames}: {lost:?}");
        }
    }
}

#[test]
fn wherever_bytes_are_missing_nothing_comes_out_in_part() {
    // From inside one packet to inside another, of any stream, so that the
    // first is filled up with what is behind the hole.
    let lens = [1, 70, 187, 189, 714, 1011, 1885];
    for (number, name) in ["h264", "plain", "hevc"].into_iter().enumerate() {
        for spread in [None, Some((1000, false))] {
            let mut whole = Pieces::of(name);
            if let Some((size, stated)) = spread {
                whole.spread_pictures(size, stated);
            }
            for through in [true, false] {
                whole.recount(through);
                for len in lens {
                    // Up to the last packet. When the start of that is gone
                    // too, what is left looks like bytes behind the packets.
                    let last = whole.0[1].len() - ts::PACKET - len;
                    for from in (number * 31..=last).step_by(607) {
                        let mut pieces = whole.clone();
                        pieces.0[1].drain(from..from + len);
                        let label = format!("{name}, {spread:?}, {through}: {len} from {from}");
                        let (got, want) = (joined("ts-bytes", &pieces), origin(name));
                        let start = shifts(got.audio(), want.audio(), 0..10)[0];
                        let pictures = missing(got.video(), want.video(), start, &label);
                        let sounds = missing(got.audio(), want.audio(), start, &label);
                        // No more than what the hole touches: the packets it is
                        // in, and what those before and after them hold.
                        let packets = len / ts::PACKET + 3;
                        assert!(pictures.len() <= packets, "{label}: {pictures:?}");
                        assert!(sounds.len() <= 16 + packets, "{label}: {sounds:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_slide_alone_in_its_piece_is_shown_when_it_says() {
    // Four seconds of a moving picture and slides that stand for twelve, each
    // slide in a piece of its own. How much of the sound is written before one
    // of them differs from run to run of one encoder.
    let mut pictures: Vec<f64> = (0..100).map(|at| f64::from(at) / 25.0).collect();
    pictures.extend([16.0, 28.0, 40.0]);
    for fixture in ["plain", "h264"] {
        let mut whole = Pieces::paced(fixture, &pictures, 44.0, 0.0, 11.0);
        whole.pack_sound(14, |_| true);
        let want = [ts::PICTURE, ts::SOUND].map(|stream| whole.shown(stream));
        assert!(whole.0.len() > 2, "{fixture}");
        let all = want[1].len();
        for first in [5, 12, 13, 14, 20, 40, all] {
            for shares in [[first, 0, 0], [first, 0, 8], [first, 1, 0], [first, 8, 30]] {
                let name = format!("ts-alone-{fixture}-{first}-{}-{}", shares[1], shares[2]);
                let mut pieces = whole.clone();
                pieces.share_sound(&shares);
                pieces.recount(true);
                let got = joined(&name, &pieces);
                let got = [got.video().shown(), got.audio().shown()];
                assert_eq!(got[0].len(), want[0].len(), "{name}");
                for (number, (got_at, want_at)) in got[0].iter().zip(&want[0]).enumerate() {
                    let due = (want_at - want[1][0]) as f64 / ts::SECOND as f64;
                    let at = got_at - got[1][0];
                    assert!(
                        (at - due).abs() < 0.001,
                        "{name}: picture {number} at {at}, not {due}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_missing_piece_takes_nothing_of_its_neighbours() {
    // Two pieces that are there say that the packets are counted on.
    for name in ["h264", "plain", "hevc"] {
        let mut pieces = Pieces::of(name);
        pieces.recount(true);
        let cuts: Vec<usize> = [20, 40, 60, 80].into();
        let mut pieces = pieces.cut_at(&cuts);
        pieces.0.remove(3);
        let got = joined("ts-counted-hole", &pieces);
        let (video, audio) = (got.video(), got.audio());
        let want = origin(name);
        let start = shifts(audio, want.audio(), 0..10)[0];
        let pictures = missing(video, want.video(), start, name);
        // 20 packets, and no more pictures than start in them.
        assert!((1..=20).contains(&pictures.len()), "{name}: {pictures:?}");
    }
}

#[test]
fn what_comes_before_the_first_key_picture_is_left_out() {
    // The stream from the middle of its first piece on.
    let mut pieces = Pieces::of("h264");
    let packets = pieces.0[0].len() / ts::PACKET;
    let first = pieces.0[0][..3 * ts::PACKET].to_vec();
    pieces.0[0].drain(..packets / 2 * ts::PACKET);
    pieces.0[0].splice(0..0, first);
    let (got, want) = (joined("ts-middle", &pieces), origin("h264"));
    let videos = got.video();
    assert!(videos.samples[0].keyframe);
    same_samples(videos, want.video(), 25..75, "picture");
    // In step with the sound, which is there from the start.
    let picture = shifts(videos, want.video(), 25..75);
    let sounds = got.audio().samples.len();
    let sound = shifts(got.audio(), want.audio(), 131 - sounds..131);
    assert!(sounds > 131 - 43 && sounds < 131);
    for shift in picture.iter().chain(&sound) {
        assert!((shift - picture[0]).abs() < 0.0005, "{shift}");
    }
}

#[test]
fn a_piece_that_is_something_else_is_named() {
    let mut random = Noise(7);
    let bytes: Vec<u8> = (0..20_000).map(|_| random.byte()).collect();
    for (name, at) in [("first", 0), ("later", 1)] {
        let mut pieces = Pieces::of("h264");
        pieces.0[at] = bytes.clone();
        let (file, reason) = refused(&format!("ts-random-{name}"), &pieces);
        assert_eq!(file, format!("piece-{at}.ts"));
        assert_eq!(reason, "damaged: it is not an MPEG transport stream");
    }
    let (_, reason) = refused("ts-random-all", &Pieces(vec![bytes]));
    assert_eq!(reason, "damaged: it is not an MPEG transport stream");
}

#[test]
fn a_stream_without_tables_or_media_says_what_it_lacks() {
    let mut pieces = Pieces::of("h264");
    pieces.keep(|_, packet| pid(packet) != ts::PMT);
    let (_, reason) = refused("ts-no-tables", &pieces);
    assert_eq!(
        reason,
        "damaged: it has no table that says which picture and sound it holds"
    );

    for (name, left_out, lacks) in [
        ("picture", ts::PICTURE, "it has no video track"),
        ("sound", ts::SOUND, "it has no audio track"),
    ] {
        let mut pieces = Pieces::of("h264");
        pieces.keep(|_, packet| pid(packet) != left_out);
        let (_, reason) = refused(&format!("ts-no-{name}"), &pieces);
        assert_eq!(reason, lacks);
    }
}

const SCRAMBLED: &str = "protected: scrambled";

#[test]
fn a_stream_with_some_packets_scrambled_is_refused_as_protected() {
    for which in [ts::PICTURE, ts::SOUND] {
        // Three of four, every other one, and every eighth.
        for (every, clear) in [(4, 1), (2, 1), (8, 7)] {
            let mut pieces = Pieces::of("h264");
            let mut number = 0;
            pieces.each(|_, packet| {
                if pid(packet) == which {
                    number += 1;
                    if number % every >= clear {
                        packet[3] |= 0x80;
                    }
                }
            });
            let (_, reason) = refused(&format!("ts-some-scrambled-{which}-{every}"), &pieces);
            assert_eq!(reason, SCRAMBLED, "{which}: {every}");
        }
    }
    // A track of which there is one packet, and that one scrambled.
    let mut pieces = Pieces::of("h264");
    pieces.keep(|_, packet| pid(packet) != ts::SOUND);
    let mut sound = ts::packets(ts::SOUND, &ts::pes(0xC0, 0, &[0; 100]), &mut 0);
    sound[3] |= 0x80;
    pieces.0[0].extend(sound);
    assert_eq!(refused("ts-one-scrambled", &pieces).1, SCRAMBLED);
}

#[test]
fn a_damaged_packet_that_looks_scrambled_is_no_protection() {
    // One in every piece.
    let mut pieces = Pieces::of("h264");
    let mut damaged = [false; 3];
    pieces.each(|number, packet| {
        if pid(packet) == ts::SOUND && !ts::starts(packet) && !damaged[number] {
            damaged[number] = true;
            packet[3] |= 0x40;
        }
    });
    assert_eq!(damaged, [true; 3]);
    let got = joined("ts-one-damaged", &pieces);
    assert_eq!(got.video().samples.len(), 75);
}

#[test]
fn a_scrambled_piece_is_refused_as_protected() {
    for from in [0, 1] {
        for which in [ts::PICTURE, ts::SOUND] {
            let mut pieces = Pieces::of("h264");
            pieces.each(|number, packet| {
                if number >= from && pid(packet) == which {
                    packet[3] |= 0x80;
                }
            });
            let name = format!("ts-scrambled-{from}-{which}");
            let (file, reason) = refused(&name, &pieces);
            assert_eq!(
                (file, reason.as_str()),
                (format!("piece-{from}.ts"), SCRAMBLED)
            );
        }
    }
}

#[test]
fn sample_encryption_is_refused_as_protected() {
    let tables = |picture, sound| {
        [
            ts::programs(&[(1, 0x200)]),
            ts::program(0x200, 1, &[(picture, ts::PICTURE), (sound, ts::SOUND)]),
        ]
    };
    for (picture, sound) in [(0xDB, 0xCF), (ts::H264, 0xCF), (0xDB, ts::AAC)] {
        // From the start, and from the second piece on.
        let (_, reason) = refused("ts-encrypted", &with_tables(&tables(picture, sound)));
        assert_eq!(reason, "protected: SAMPLE-AES");

        let mut later = with_tables(&tables(ts::H264, ts::AAC));
        later.0[1].splice(0..0, tables(picture, sound).concat());
        let (file, reason) = refused("ts-encrypted-later", &later);
        assert_eq!(file, "piece-1.ts");
        assert_eq!(reason, "protected: SAMPLE-AES");
    }
}

#[test]
fn sound_that_is_not_copied_is_named() {
    for (name, called) in [("mp3", "MPEG audio (MP3 or MP2)"), ("ac3", "AC-3")] {
        let file = fs::read(fixture(&format!("ts/{name}.ts"))).expect("read");
        let (_, reason) = refused(&format!("ts-{name}"), &Pieces(vec![file]));
        assert_eq!(
            reason,
            format!("its audio is {called}, which can't be copied yet")
        );
    }
    // What is there is told, so that it can be planned again. The tables have
    // one word for MP3 and MP2, and only the frames tell them apart.
    let dir = support::scratch("ts-holds");
    let mp3 = fs::read(fixture("ts/mp3.ts")).expect("read");
    let mut mp2 = mp3.clone();
    let starts = mp2.windows(4).enumerate();
    let starts = starts.filter(|(_, four)| *four == [0, 0, 1, 0xC0]);
    let starts: Vec<usize> = starts.map(|(at, _)| at).collect();
    assert!(!starts.is_empty());
    for at in starts {
        // Behind the header of its packet, a frame begins with its own.
        let frame = at + 9 + usize::from(mp2[at + 8]);
        assert_eq!(
            (mp2[frame], mp2[frame + 1] & 0b1110_0110),
            (0xFF, 0b1110_0010)
        );
        mp2[frame + 1] ^= 0b110;
    }
    let ac3 = fs::read(fixture("ts/ac3.ts")).expect("read");
    for (name, bytes, sound) in [
        ("mp3", mp3, Some(AudioCodec::Mp3)),
        ("mp2", mp2, None),
        ("ac3", ac3, None),
    ] {
        let file = dir.join(format!("{name}.ts"));
        fs::write(&file, bytes).expect("written");
        let error = support::run(MediaOp::Remux {
            input: Input::new(file, both(VideoCodec::H264)),
            out: Output::new(dir.join("out.mp4"), Container::Mp4),
        });
        let holds = [
            StreamDesc::video(VideoCodec::H264).in_container(Container::Ts),
            StreamDesc::audio(sound).in_container(Container::Ts),
        ];
        assert!(
            matches!(&error, Err(MediaError::InputUnfit { holds: there, .. }) if *there == holds),
            "{name}: {error:?}"
        );
    }
    // And when it changes to that on the way.
    let mut pieces = Pieces::of("h264");
    pieces.0[1] = fs::read(fixture("ts/mp3.ts")).expect("read");
    let (file, reason) = refused("ts-becomes-mp3", &pieces);
    assert_eq!(file, "piece-1.ts");
    assert_eq!(
        reason,
        "its audio changes part-way from AAC to MPEG audio (MP3 or MP2), which one MP4 track can't hold"
    );
}

#[test]
fn parameter_sets_that_change_go_among_the_pictures() {
    // Two encodings of the same moments, whose sets have the same numbers
    // and other contents.
    let (one, other) = (Pieces::of("plain"), Pieces::of("h264"));
    let pieces = Pieces(vec![one.0[0].clone(), other.0[1].clone(), one.0[2].clone()]);
    let got = joined("ts-sets", &pieces);
    let video = got.video();
    // Apple's players don't open a file that says avc3.
    assert_eq!(&video.entry, b"avc1");
    let (one, other) = (origin("plain"), origin("h264"));
    let (one, other) = (one.video(), other.video());
    // The description has the first ones.
    assert_eq!(video.extradata, one.extradata);
    for (number, sample) in video.samples.iter().enumerate() {
        let from = if (25..50).contains(&number) {
            other
        } else {
            one
        };
        let want = &from.samples[number];
        assert_eq!(
            ts::units(from, &sample.payload),
            ts::all_units(&want.payload),
            "{number}"
        );
        // Every key picture brings the sets it needs.
        let sets: Vec<Vec<u8>> = ts::all_units(&sample.payload)
            .into_iter()
            .filter(|unit| matches!(unit[0] & 0x1F, 7 | 8))
            .collect();
        assert_eq!(sets.len(), if want.keyframe { 2 } else { 0 }, "{number}");
        for set in sets {
            let mut known = from.extradata.windows(set.len());
            assert!(known.any(|part| part == set), "{number}");
        }
    }
}

#[test]
fn progress_does_not_go_back_when_the_copy_starts_over() {
    // The sets change near the end, so nearly all is done twice.
    let dir = support::scratch("ts-sets-progress");
    let one = Pieces::of("plain").write(&dir);
    let last = dir.join("last.ts");
    fs::write(&last, &Pieces::of("h264").0[0]).expect("write");
    let mut segments: Vec<_> = (0..700).flat_map(|_| one.clone()).collect();
    segments.push(last);
    let op = ts::join(segments, &dir, Container::Mp4);
    let reports = Mutex::new(Vec::new());
    let sink = |progress: Progress| match progress {
        Progress::Fraction(done) => reports.lock().expect("lock").push(done),
        Progress::Bytes(_) => panic!("the backend knows the size of its work"),
    };
    let backend = CutlassBackend::new();
    let run = backend.run(op, &sink, CancelToken::new());
    let output = support::block_on(run).expect("joined");
    let reports = reports.into_inner().expect("lock");
    assert!(reports.is_sorted(), "{reports:?}");
    assert_eq!(reports.last(), Some(&1.0));
    let got = read(&output.path).expect("read back");
    assert_eq!(got.video().samples.len(), 700 * 75 + 25);
    // Nothing is left of the first try.
    assert_eq!(listing(&dir).len(), 5);
}

#[test]
fn a_set_with_a_new_number_goes_into_the_description() {
    let mut pieces = Pieces::of("h264");
    pieces.0[1] = fs::read(fixture("ts/numbered.ts")).expect("read");
    let video = joined("ts-numbered", &pieces).video().clone();
    assert_eq!(&video.entry, b"avc1");
    // Two SPS.
    assert_eq!(video.extradata[5] & 0x1F, 2);
    assert_eq!(video.samples.len(), 25 + 5 + 25);
}

#[test]
fn another_picture_size_is_refused() {
    let mut pieces = Pieces::of("h264");
    pieces.0[1] = fs::read(fixture("ts/wide.ts")).expect("read");
    let (file, reason) = refused("ts-wide", &pieces);
    assert_eq!(file, "piece-1.ts");
    assert_eq!(
        reason,
        "its picture changes part-way from 64x48 to 96x64, which one MP4 track can't hold"
    );
}

/// Numbers that look random and are the same every time.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).expect("31 bits")
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

#[test]
fn damage_of_any_kind_gives_a_file_or_a_reason() {
    let mut random = Noise(0x5EED);
    let mut whole = 0;
    for round in 0..300 {
        let name = if round % 2 == 0 { "h264" } else { "hevc" };
        let mut pieces = Pieces::of(name);
        for _ in 0..1 + random.next() % 12 {
            let number = random.next() % 3;
            let piece = &mut pieces.0[number];
            if piece.is_empty() {
                continue;
            }
            let at = random.next() % piece.len();
            let to = (at + random.next() % 400).min(piece.len());
            match random.next() % 5 {
                0 => piece[at] = random.byte(),
                1 => piece[at] ^= 1 << (random.next() % 8),
                2 => piece.truncate(at),
                3 => drop(piece.drain(at..to)),
                _ => piece[at..to].iter_mut().for_each(|b| *b = random.byte()),
            }
        }
        let dir = support::scratch("ts-damage");
        match pieces.join(&dir) {
            Ok(output) => {
                support::plain_layout(&output.path, b"isom").expect("a plain file");
                let got = read(&output.path).expect("read back");
                assert!(got.tracks.iter().all(|track| !track.samples.is_empty()));
                whole += 1;
            }
            Err(MediaError::InputUnreadable { .. } | MediaError::InputUnfit { .. }) => {
                assert_eq!(listing(&dir).len(), 3, "round {round}");
            }
            Err(other) => panic!("round {round}: {other:?}"),
        }
    }
    // Most of it is read past.
    assert!(whole > 200, "{whole}");
}
