//! One part fails.

mod support;

use std::{
    error::Error,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_assemble::{AssembleError, Part, PartError, PartRole, StreamFetch};
use allmedia_engine::EngineError;
use allmedia_media::Container;
use allmedia_net::StatusCode;
use allmedia_stream::{BoxFuture, FetchOptions, Fetched, PieceError, StreamError};
use support::*;
use tokio::sync::Notify;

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
async fn a_part_the_server_packs_is_refused() {
    let world = World::new("packed", 10, Duration::ZERO).await;
    world
        .server
        .set_header("/file.bin", "Content-Encoding", "gzip");
    let assembly = world.merge(vec![world.video(), world.sound()]);
    let ended = world.assembler.start(assembly, None).wait().await;
    let error = ended.expect_err("no backend reads it");
    assert_eq!(error.part().map(|part| part.role), Some(PartRole::Video));
    assert!(error.to_string().contains("packed"), "{error}");
    assert!(!world.dest().exists());
    allmedia_assemble::discard(&world.work())
        .await
        .expect("removed");
    world.clean_up();
}

#[tokio::test]
async fn a_file_without_ranges_is_tried_again_from_zero() {
    let world = World::new("no-ranges", 10, Duration::ZERO).await;
    let assembly = |server: &BreaksOff| {
        let mut assembly = world.merge(vec![server.video(), world.sound()]);
        assembly.options.files.max_retries = 2;
        assembly
    };
    let server = breaks_off(2);
    let handle = world.assembler.start(assembly(&server), None);
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == Tape::of("merge", Container::Mp4, &[&server.body, &world.sound]));
    assert_eq!(server.downloads.load(Ordering::SeqCst), 3);

    // Not more often than it was told to.
    let server = breaks_off(usize::MAX);
    std::fs::remove_file(world.dest()).expect("removed");
    let ended = world.assembler.start(assembly(&server), None).wait().await;
    let error = ended.expect_err("it never arrives");
    assert_eq!(error.part().map(|part| part.role), Some(PartRole::Video));
    assert_eq!(server.downloads.load(Ordering::SeqCst), 3);
    assert!(!format!("{error} {error:?}").contains("s3cr3t"));

    allmedia_assemble::discard(&world.work())
        .await
        .expect("removed");
    world.clean_up();
}

/// Nothing in the engine repeats such a download, so what it knows of a server
/// with too many requests has to count here as well.
#[tokio::test]
async fn a_file_without_ranges_is_not_asked_for_again_and_again() {
    let world = World::new("limited", 100_000, Duration::ZERO).await;
    let state = &world.server.state;
    state.ranges.store(false, Ordering::SeqCst);
    for (status, retry_after, times) in [(429, "3600", 1), (429, "", 3), (503, "", 3)] {
        state.cap_status.store(status, Ordering::SeqCst);
        *state.retry_after.lock().unwrap() = retry_after.to_owned();
        state.rejected.store(0, Ordering::SeqCst);
        // What the file is.
        world.server.answer_only(1);
        let mut assembly = world.merge(vec![world.video()]);
        assembly.options.files.max_retries = 9;
        let ended = world.assembler.start(assembly, None).wait().await;
        let AssembleError::Part { cause, .. } = ended.expect_err("it is limited") else {
            panic!("it is about a part");
        };
        match *cause {
            PartError::File(EngineError::RateLimited { wait, .. }) => {
                assert_eq!((status, wait.is_some()), (429, !retry_after.is_empty()));
            }
            PartError::File(EngineError::Net(e)) => {
                assert_eq!(status, 503);
                assert_eq!(e.status(), Some(StatusCode::SERVICE_UNAVAILABLE));
            }
            cause => panic!("{cause}"),
        }
        assert_eq!(state.rejected.load(Ordering::SeqCst), times, "{status}");
    }
    allmedia_assemble::discard(&world.work())
        .await
        .expect("removed");
    world.clean_up();
}

/// A stream that fails when it is told to.
#[derive(Debug, Default)]
struct FailsLater(Notify);

impl StreamFetch for FailsLater {
    fn fetch<'a>(
        &'a self,
        _: &'a Path,
        _: FetchOptions,
    ) -> BoxFuture<'a, Result<Fetched, StreamError>> {
        Box::pin(async {
            self.0.notified().await;
            Err(StreamError::Live)
        })
    }
}

#[tokio::test]
async fn a_failure_does_not_wait_until_another_part_is_tried_again() {
    let world = World::new("fails-later", 10, Duration::ZERO).await;
    let server = breaks_off_when_told();
    let sound = Arc::new(FailsLater::default());
    let stream = Part::stream(sound.clone(), vec![aac()]);
    let mut assembly = world.merge(vec![server.video(), stream]);
    assembly.options.files.retry_delay = Duration::from_secs(3600);
    let handle = world.assembler.start(assembly, None);
    server.until_waiting(&handle.control()).await;
    sound.0.notify_one();
    let ended = tokio::time::timeout(LONGEST_WAIT, handle.wait()).await;
    let error = ended.expect("not after an hour").expect_err("it failed");
    assert_eq!(error.part().map(|part| part.role), Some(PartRole::Sound));

    allmedia_assemble::discard(&world.work())
        .await
        .expect("removed");
    world.clean_up();
}

/// A stream whose fetcher panics in the middle, when it is told to.
#[derive(Debug)]
struct Panics {
    stream: Arc<dyn StreamFetch>,
    now: Notify,
}

impl StreamFetch for Panics {
    fn fetch<'a>(
        &'a self,
        folder: &'a Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Fetched, StreamError>> {
        Box::pin(async move {
            tokio::select! {
                fetched = self.stream.fetch(folder, options) => fetched,
                () = self.now.notified() => panic!("a fault in the fetcher"),
            }
        })
    }
}

#[tokio::test]
async fn a_part_that_panics_is_named() {
    let world = World::new("panics", 3_000_000, Duration::from_millis(40)).await;
    let panics = Arc::new(Panics {
        stream: Arc::new(world.assembler.hls(world.request())),
        now: Notify::new(),
    });
    let stream = Part::stream(panics.clone(), vec![aac()]);
    let assembly = world.merge(vec![world.video(), stream]);
    let handle = world.assembler.start(assembly, None);
    let control = handle.control();
    until_record(&control, |record| stream_pieces(record, 1) > 0).await;
    panics.now.notify_one();
    let error = handle.wait().await.expect_err("it panicked");
    let part = error.part().expect("it is about a part");
    assert_eq!((part.index, part.role), (1, PartRole::Sound));
    let AssembleError::Part { cause, .. } = &error else {
        panic!("{error}");
    };
    assert!(matches!(&**cause, PartError::Crashed(crash) if crash.is_panic()));
    assert_eq!(
        error.to_string(),
        "the sound could not be downloaded: the download stopped unexpectedly"
    );
    assert_eq!(control.progress().connections, 0, "nothing moves");
    assert!(stream_pieces(&control.resume_record(), 1) > 0);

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
