//! One part fails.

mod support;

use std::{error::Error, time::Duration};

use allmedia_assemble::{AssembleError, PartError, PartRole};
use allmedia_engine::EngineError;
use allmedia_media::Container;
use allmedia_net::StatusCode;
use allmedia_stream::{PieceError, StreamError};
use support::*;

#[tokio::test]
async fn a_stream_that_fails_stops_the_file_and_keeps_its_progress() {
    // The last segment is on no server.
    let broken = |base: &str| {
        let whole = playlist(base, 3);
        whole.replace(&format!("{base}{}", segment_path(2)), "gone.m4s?sig=s3cr3t")
    };
    let slow = Duration::from_millis(8);
    let world = World::with_playlist("stream-fails", 3_000_000, slow, broken).await;
    // The file has some seconds to get going before the stream fails.
    world
        .server
        .set_chunk_delay("/file.bin", Duration::from_millis(100));
    let first = segment_path(0);
    world
        .server
        .set_chunk_delay(&first, Duration::from_millis(500));
    let mut assembly = world.merge(vec![world.video(), world.stream(aac())]);
    assembly.options.streams.parallel = 1;
    let handle = world.assembler.start(assembly, None);
    let control = handle.control();
    hold_video(&world, &control, 0).await;
    let error = handle.wait().await.expect_err("a segment is missing");

    let part = error.part().expect("it is about a part");
    assert_eq!((part.index, part.role), (1, PartRole::Sound));
    assert!(!error.is_expired());
    let AssembleError::Part { cause, .. } = &error else {
        panic!("{error}");
    };
    assert!(matches!(
        &**cause,
        PartError::Stream(StreamError::Piece {
            cause: PieceError::Status(404),
            ..
        })
    ));
    let text = error.to_string();
    assert!(
        text.starts_with("the sound could not be downloaded: "),
        "{text}"
    );
    assert!(!format!("{text} {error:?}").contains("s3cr3t"));

    // The other one has stopped, and both have kept what they had.
    let there = control.progress();
    assert_eq!(there.connections, 0);
    let record = control.resume_record();
    let video = file_bytes(&record, 0);
    assert!(video > 0 && video < 3_000_000, "{video}");
    assert_eq!(stream_pieces(&record, 1), 3);
    tokio::time::sleep(Duration::from_millis(100)).await;
    world.forget();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(control.progress(), there);
    assert_eq!(world.requests(), Vec::<String>::new());

    allmedia_assemble::discard(&world.work())
        .await
        .expect("removed");
    world.clean_up();
}

#[tokio::test]
async fn a_file_that_fails_stops_the_stream() {
    let world = World::new("file-fails", 10, Duration::from_millis(8)).await;
    let assembly = world.merge(vec![world.stream(h264()), world.missing()]);
    let ended = world.assembler.start(assembly, None).wait().await;
    let error = ended.expect_err("the sound is missing");
    assert_eq!(error.part().map(|part| part.role), Some(PartRole::Sound));
    let AssembleError::Part { cause, .. } = &error else {
        panic!("{error}");
    };
    let PartError::File(EngineError::Net(net)) = &**cause else {
        panic!("{cause}");
    };
    assert_eq!(net.status(), Some(StatusCode::NOT_FOUND));
    assert!(error.source().is_some());
    assert!(!format!("{error} {error:?}").contains("s3cr3t"));

    allmedia_assemble::discard(&world.work())
        .await
        .expect("removed");
    world.clean_up();
}

#[tokio::test]
async fn a_finish_that_fails_keeps_the_parts() {
    let world = World::new("finish-fails", 1000, Duration::ZERO).await;
    let assembly = || world.merge(vec![world.video(), world.sound()]);
    // A folder in the place of the result: it can't be replaced by a file.
    std::fs::create_dir_all(world.dest().join("full")).expect("a folder");
    let mut replacing = assembly();
    replacing.options.overwrite = true;
    let handle = world.assembler.start(replacing, None);
    let control = handle.control();
    let error = handle.wait().await.expect_err("nowhere to put it");
    assert!(matches!(error, AssembleError::Io { .. }), "{error}");
    assert_eq!(world.results(), ["clip.mp4"], "no temporary file is left");

    std::fs::remove_dir_all(world.dest()).expect("removed");
    world.forget();
    let handle = world
        .assembler
        .start(assembly(), Some(control.resume_record()));
    let made = result(handle.wait().await.expect("finished"));
    let wanted = Tape::of("merge", Container::Mp4, &[&world.server.body, &world.sound]);
    assert!(made == wanted);
    assert_eq!(world.requests(), Vec::<String>::new());
    world.clean_up();
}
