//! Whether parts with links from somewhere else are the ones in a work folder.

mod support;

use std::{sync::Arc, time::Duration};

use allmedia_assemble::{InWork, Outcome, Part, ResumeRecord, discard, recover};
use allmedia_engine::UrlSource;
use allmedia_stream::{StreamRequest, Url};
use allmedia_testkit::{Page, PageServer, body_salted, serve_pages_logged};
use support::*;

fn paused(outcome: Outcome) -> ResumeRecord {
    match outcome {
        Outcome::Paused(record) => record,
        Outcome::Completed { .. } => panic!("it was finished"),
    }
}

/// Playlists on another host: the stream of `world`, one whose pieces have the
/// same names and sizes, and one that begins with the same pieces and is
/// shorter.
async fn elsewhere(world: &World) -> PageServer {
    let base = &world.server.base;
    for (index, piece) in world.pieces.iter().enumerate() {
        let path = match index {
            0 => "/other/hls/init.mp4".to_owned(),
            _ => format!("/other{}", segment_path(index - 1)),
        };
        let body = body_salted(piece.len(), 5);
        world.server.add_body(&path, body, "\"other\"");
    }
    let page = |path: &str, text| Page::new(path, "application/vnd.apple.mpegurl", text);
    serve_pages_logged(vec![
        page("/moved.m3u8", playlist(base, SEGMENTS)),
        page("/other.m3u8", playlist(&format!("{base}/other"), SEGMENTS)),
        page("/shorter.m3u8", playlist(base, SEGMENTS - 1)),
    ])
    .await
}

/// The stream of a playlist elsewhere, taken for the one of the job.
fn stream(world: &World, pages: &PageServer, name: &str) -> Part {
    let link = Url::parse(&format!("{}/{name}.m3u8", pages.base)).expect("a url");
    let request = StreamRequest::new(link).identity("job 1, format hls-720");
    Part::stream(Arc::new(world.assembler.hls(request)), vec![h264()])
}

/// A sound file with bytes of its own.
fn other_sound(world: &World) -> Part {
    let body = body_salted(world.sound.len(), 5);
    world.server.add_body("/other.m4a", body, "\"other\"");
    let source = UrlSource::new(world.server.url_for("/other.m4a"));
    Part::file(Arc::new(source), vec![aac()])
}

#[tokio::test]
async fn parts_are_known_by_their_bytes() {
    let world = World::new("same-parts", 10, Duration::ZERO).await;
    let pages = elsewhere(&world).await;
    let _held = world.server.hold(&segment_path(7), 0);
    let parts = vec![world.stream(h264()), world.sound()];
    let handle = world.assembler.start(world.merge(parts), None);
    let control = handle.control();
    until_record(&control, |record| {
        stream_pieces(record, 0) >= 8 && saved(record, 1)["complete"].is_object()
    })
    .await;
    handle.pause();
    let record = paused(handle.wait().await.expect("paused"));

    let stream = |name| stream(&world, &pages, name);
    for (what, parts, expected) in [
        ("same", vec![stream("moved"), world.sound()], InWork::Same),
        (
            "stream",
            vec![stream("other"), world.sound()],
            InWork::Another,
        ),
        (
            "length",
            vec![stream("shorter"), world.sound()],
            InWork::Another,
        ),
        (
            "sound",
            vec![stream("moved"), other_sound(&world)],
            InWork::Another,
        ),
        // A start would throw away what is there.
        ("shape", vec![stream("moved")], InWork::Another),
    ] {
        let stored = Some(record.clone());
        let found = world.assembler.holds(&world.work(), &parts, stored).await;
        assert_eq!(found.expect("an answer"), expected, "{what}");
    }
    // Without the record, what a killed app leaves.
    let parts = [stream("other"), world.sound()];
    let found = world.assembler.holds(&world.work(), &parts, None).await;
    assert_eq!(found.expect("an answer"), InWork::Another);

    // Nothing was changed: the job goes on where it was.
    assert_eq!(recover(&world.work(), Some(record.clone())), Some(record));
    discard(&world.work()).await.expect("discarded");
    world.clean_up();
}

#[tokio::test]
async fn the_beginning_of_a_file_is_compared() {
    let world = World::new("same-file", 2_000_000, Duration::from_millis(1)).await;
    let parts = || vec![world.video(), world.sound()];
    let handle = world.assembler.start(world.merge(parts()), None);
    let control = handle.control();
    hold_video(&world, &control, 0).await;
    handle.pause();
    let record = paused(handle.wait().await.expect("paused"));
    world.server.set_chunk_delay("/file.bin", Duration::ZERO);

    let body = body_salted(world.server.body.len(), 9);
    world.server.add_body("/other.bin", body, "\"other\"");
    let link = world.server.url_for("/other.bin");
    let other = Part::file(Arc::new(UrlSource::new(link)), vec![h264()]);
    for (parts, expected) in [
        (parts(), InWork::Same),
        (vec![other, world.sound()], InWork::Another),
    ] {
        let stored = Some(record.clone());
        let found = world.assembler.holds(&world.work(), &parts, stored).await;
        assert_eq!(found.expect("an answer"), expected);
    }
    discard(&world.work()).await.expect("discarded");
    world.clean_up();
}

#[tokio::test]
async fn where_there_is_nothing_no_link_is_asked() {
    let world = World::new("same-nothing", 10, Duration::ZERO).await;
    let parts = [world.stream(h264()), world.missing()];
    let found = world.assembler.holds(&world.work(), &parts, None).await;
    assert_eq!(found.expect("an answer"), InWork::Nothing);
    assert!(world.requests().is_empty());
    world.clean_up();
}
