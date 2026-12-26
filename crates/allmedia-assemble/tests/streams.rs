//! A stream part behaves like a file: its size, its connections, the room it
//! needs, and what is left of it after a pause or a kill.

mod support;

use std::{fs, path::Path, sync::Arc, time::Duration};

use allmedia_assemble::{AssembleError, Outcome, Part, PartError, ResumeRecord, recover};
use allmedia_media::Container;
use allmedia_stream::StreamError;
use support::*;

const MP4: Container = Container::Mp4;

fn paused(outcome: Outcome) -> ResumeRecord {
    match outcome {
        Outcome::Paused(record) => record,
        Outcome::Completed { .. } => panic!("it was finished"),
    }
}

/// The requests for segments since they were last forgotten.
fn segments_asked(world: &World) -> usize {
    let is_segment = |path: &&String| path.starts_with("/hls/seg-");
    world.requests().iter().filter(is_segment).count()
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("a folder");
    for entry in fs::read_dir(from).expect("a folder") {
        let entry = entry.expect("an entry");
        let to = to.join(entry.file_name());
        if entry.file_type().expect("a type").is_dir() {
            copy(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).expect("copied");
        }
    }
}

#[tokio::test]
async fn the_parts_never_have_more_connections_than_the_whole_may_have() {
    for most in [1, 2, 5] {
        let name = format!("connections-{most}");
        let world = World::new(&name, 700_000, Duration::ZERO).await;
        let mut paths = vec!["/file.bin".to_owned(), "/hls/init.mp4".to_owned()];
        paths.extend((0..SEGMENTS).map(segment_path));
        let gates: Vec<_> = paths
            .iter()
            .map(|path| world.server.hold(path, 0))
            .collect();

        let mut assembly = world.merge(vec![world.video(), world.stream(aac())]);
        assembly.options.connections = Some(most);
        let handle = world.assembler.start(assembly, None);
        let control = handle.control();
        // Everything that is asked for stands still at the server, so what
        // it holds is what is open. One path after the other goes on.
        for (index, gate) in gates.iter().enumerate() {
            until(&control, |_| {
                let open: usize = gates[index..]
                    .iter()
                    .map(allmedia_testkit::Gate::held)
                    .sum();
                assert!(open <= most, "{open} of {most}");
                gate.held() > 0 || open == most
            })
            .await;
            gate.open();
        }
        let made = result(handle.wait().await.expect("finished"));
        let joined = world.joined(Container::M4a);
        assert!(made == Tape::of("merge", MP4, &[&world.server.body, &joined]));
        world.clean_up();
    }
}

#[tokio::test]
async fn a_pause_keeps_the_estimate_and_the_next_run_starts_with_it() {
    let world = World::new("estimate", 10, Duration::ZERO).await;
    let real: u64 = world.pieces.iter().map(|piece| piece.len() as u64).sum();
    let gates: Vec<_> = (5..SEGMENTS)
        .map(|index| world.server.hold(&segment_path(index), 32 * 1024))
        .collect();
    for index in [5, 6] {
        let path = segment_path(index);
        world.server.set_header(&path, "Accept-Ranges", "bytes");
    }
    let handle = world
        .assembler
        .start(world.merge(vec![world.stream(h264())]), None);
    let control = handle.control();
    // Five segments, and the beginning of two more.
    let there: u64 = (world.pieces[..6].iter())
        .map(|piece| piece.len() as u64)
        .sum::<u64>()
        + 2 * 32 * 1024;
    let before = until(&control, |now| now.downloaded == there).await;
    let total = before.total.expect("an estimate");
    assert!(before.estimated);
    assert!(total.abs_diff(real) * 100 < real * 15, "{total} for {real}");

    handle.pause();
    let record = paused(handle.wait().await.expect("paused"));
    let after = control.progress();
    assert_eq!(after.downloaded, there, "the beginnings are kept");
    assert_eq!(after.total, before.total);
    assert_eq!(record.downloaded(), there);
    assert_eq!(record.total(), Some((total, true)));

    world.forget();
    gates.iter().for_each(allmedia_testkit::Gate::open);
    let handle = world
        .assembler
        .start(world.merge(vec![world.stream(h264())]), Some(record));
    let now = handle.progress();
    assert_eq!((now.downloaded, now.total), (there, Some(total)));
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == world.joined(MP4));
    assert_eq!(segments_asked(&world), SEGMENTS - 5);
    for index in [5, 6] {
        let asked = world.server.state.requests_to(&segment_path(index));
        let range = asked[0].header("range").expect("a range");
        assert!(range.starts_with("bytes=32768-"), "{range}");
    }
    world.clean_up();
}

#[tokio::test]
async fn the_pieces_of_a_run_that_was_killed_are_found_without_a_record() {
    let mut world = World::new("killed", 10, Duration::ZERO).await;
    let gate = world.server.hold(&segment_path(7), 0);
    let last = world.server.hold(&segment_path(8), 0);
    let parts = |world: &World| world.merge(vec![world.stream(h264()), world.sound()]);
    let handle = world.assembler.start(parts(&world), None);
    let control = handle.control();
    until_record(&control, |record| {
        stream_pieces(record, 0) == 8 && saved(record, 1)["complete"].is_object()
    })
    .await;
    // What a kill leaves at this moment.
    let copied = world.work().with_file_name("copy");
    copy(&world.work(), &copied);
    handle.pause();
    let old = paused(handle.wait().await.expect("paused"));
    fs::remove_dir_all(world.work()).expect("removed");
    fs::rename(&copied, world.work()).expect("renamed");

    let there: u64 = world.pieces[..8].iter().map(|p| p.len() as u64).sum();
    let found = recover(&world.work(), None).expect("something is there");
    assert_eq!(
        found.downloaded(),
        there,
        "a file is told by a record alone"
    );
    let found = recover(&world.work(), Some(old)).expect("something is there");
    assert_eq!(found.downloaded(), there + world.sound.len() as u64);
    assert!(recover(&world.work().join("gone"), None).is_none());

    world.restart();
    world.forget();
    gate.open();
    last.open();
    let handle = world.assembler.start(parts(&world), None);
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == Tape::of("merge", MP4, &[&world.joined(MP4), &world.sound]));
    assert_eq!(segments_asked(&world), SEGMENTS - 7);
    world.clean_up();
}

#[tokio::test]
async fn the_folder_of_other_parts_is_not_carried_on() {
    let world = World::new("others", 10, Duration::ZERO).await;
    let _gate = world.server.hold(&segment_path(7), 0);
    let one = world.merge(vec![world.stream(h264())]);
    let handle = world.assembler.start(one, None);
    let control = handle.control();
    until_record(&control, |record| stream_pieces(record, 0) >= 8).await;
    handle.pause();
    paused(handle.wait().await.expect("paused"));

    world.forget();
    let handle = world
        .assembler
        .start(world.merge(vec![world.sound(), world.video()]), None);
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == Tape::of("merge", MP4, &[&world.sound, &world.server.body]));
    world.clean_up();
}

#[tokio::test]
async fn a_stream_that_cannot_fit_is_refused_before_its_first_segment() {
    let world = World::new("no-room", 10, Duration::ZERO).await;
    // Some petabytes, by what is said about it.
    let stream = world.assembler.hls(world.request());
    let stream = stream.with_bandwidth(Some(1_000_000_000_000_000));
    let part = Part::stream(Arc::new(stream), vec![h264()]);
    let handle = world.assembler.start(world.merge(vec![part]), None);
    let error = handle.wait().await.expect_err("no disk has that");
    let AssembleError::Part { cause, .. } = &error else {
        panic!("{error}");
    };
    let PartError::Stream(StreamError::NoRoom { needed, free }) = &**cause else {
        panic!("{error}");
    };
    // The pieces and the result.
    assert!(*needed > 6_000_000_000_000_000, "{needed}");
    assert!(*free > 0 && free < needed, "{free}");
    assert_eq!(world.requests(), ["/v/index.m3u8"]);
    world.clean_up();
}

#[tokio::test]
async fn a_small_sound_does_not_begin_when_its_picture_cannot_fit() {
    let world = World::new("no-room-pair", 10, Duration::ZERO).await;
    let part = |bandwidth, holds| {
        let stream = world.assembler.hls(world.request());
        Part::stream(
            Arc::new(stream.with_bandwidth(Some(bandwidth))),
            vec![holds],
        )
    };
    let large = part(1_000_000_000_000_000, h264());
    let parts = vec![large, part(1000, aac())];
    let handle = world.assembler.start(world.merge(parts), None);
    let error = handle.wait().await.expect_err("no disk has that");
    assert!(error.to_string().contains("the disk is full"), "{error}");
    assert_eq!(segments_asked(&world), 0);
    world.clean_up();
}

#[tokio::test]
async fn a_pause_before_the_first_piece_leaves_nothing() {
    let world = World::new("nothing", 10, Duration::ZERO).await;
    let gate = world.server.hold("/hls/init.mp4", 0);
    let first = world.server.hold(&segment_path(0), 16 * 1024);
    let handle = world
        .assembler
        .start(world.merge(vec![world.stream(h264())]), None);
    let control = handle.control();
    until(&control, |now| now.downloaded == 16 * 1024).await;
    gate.holds(1).await;
    assert!(world.work().exists());
    handle.pause();
    let record = paused(handle.wait().await.expect("paused"));
    assert_eq!(record.downloaded(), 0);
    assert_eq!(control.progress().downloaded, 0);
    assert!(!world.work().exists());
    assert_eq!(world.results(), Vec::<String>::new());

    gate.open();
    first.open();
    let again = world.merge(vec![world.stream(h264())]);
    let handle = world.assembler.start(again, Some(record));
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == world.joined(MP4));
    world.clean_up();
}
