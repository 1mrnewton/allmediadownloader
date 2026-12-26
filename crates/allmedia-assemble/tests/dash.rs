//! Tracks of one DASH manifest as the parts of an assembly.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_assemble::{AssembleError, DashStream, Outcome, Part};
use allmedia_stream::StreamRequest;
use support::*;

/// The files of a real stream, which allmedia-core keeps and says how it was
/// made. One picture and the sound.
const FILES: [&str; 11] = [
    "init-1.m4s",
    "1-1.m4s",
    "1-2.m4s",
    "1-3.m4s",
    "1-4.m4s",
    "init-2.m4s",
    "2-1.m4s",
    "2-2.m4s",
    "2-3.m4s",
    "2-4.m4s",
    "2-5.m4s",
];

fn film(name: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../allmedia-core/tests/fixtures/dash");
    std::fs::read(folder.join(name)).unwrap()
}

/// Serves the stream and gives the request for its manifest, changed by
/// `change`.
fn serve_film(world: &World, change: impl Fn(String) -> String) -> StreamRequest {
    for name in FILES {
        let path = format!("/film/{name}");
        world.server.add_body(&path, film(name), "\"piece\"");
    }
    let manifest = change(String::from_utf8(film("film.mpd")).unwrap());
    let path = "/film/film.mpd";
    world
        .server
        .add_body(path, manifest.into_bytes(), "\"mpd\"");
    StreamRequest::new(world.server.url_for(path)).identity("job 1")
}

fn both(stream: DashStream) -> Vec<Part> {
    let stream = Arc::new(stream);
    vec![
        Part::stream(Arc::new(stream.track("1")), vec![h264()]),
        Part::stream(Arc::new(stream.track("2")), vec![aac()]),
    ]
}

/// The bytes that went into a merge, one after the other.
fn laid_out() -> Vec<u8> {
    let of = |names: &[&str]| {
        names
            .iter()
            .flat_map(|name| film(name))
            .collect::<Vec<u8>>()
    };
    let (picture, sound) = (of(&FILES[..5]), of(&FILES[5..]));
    Tape::of("merge", allmedia_media::Container::Mp4, &[&picture, &sound])
}

#[tokio::test]
async fn two_tracks_are_merged_and_the_manifest_is_asked_for_once() {
    let world = World::new("dash", 10, Duration::ZERO).await;
    let request = serve_film(&world, |manifest| manifest);
    let assembly = world.merge(both(world.assembler.dash(request)));
    let handle = world.assembler.start(assembly, None);
    let made = result(handle.wait().await.expect("finished"));
    // This stream begins at zero, so its times are what they were.
    assert!(made == laid_out());
    assert_eq!(
        world.tape.done(),
        ["merge H.264 (MP4) + AAC (MP4) into MP4"]
    );
    assert_eq!(world.server.state.requests_to("/film/film.mpd").len(), 1);
    assert_eq!(world.results(), ["clip.mp4"]);
    world.clean_up();
}

#[tokio::test]
async fn both_tracks_carry_on_with_one_fresh_link() {
    let world = World::new("dash-fresh-link", 10, Duration::ZERO).await;
    let fresh = serve_film(&world, |manifest| manifest);
    // The server knows no such path and answers 403.
    let old = StreamRequest::new(world.server.url_for("/old/film.mpd")).identity("job 1");
    let looks = Arc::new(AtomicUsize::new(0));
    let stream = world.assembler.dash(old).refresh_with({
        let looks = looks.clone();
        move || {
            looks.fetch_add(1, Ordering::SeqCst);
            let fresh = fresh.clone();
            Box::pin(async move { Ok(fresh) })
        }
    });
    let handle = world.assembler.start(world.merge(both(stream)), None);
    assert!(result(handle.wait().await.expect("finished")) == laid_out());
    assert_eq!(looks.load(Ordering::SeqCst), 1);
    assert_eq!(world.server.state.requests_to("/film/film.mpd").len(), 1);
    world.clean_up();
}

#[tokio::test]
async fn a_finish_that_was_paused_needs_no_segment_again() {
    let mut world = World::new("dash-paused", 10, Duration::ZERO).await;
    let request = serve_film(&world, |manifest| manifest);
    world.tape.hang.store(true, Ordering::SeqCst);
    let assembly = world.merge(both(world.assembler.dash(request.clone())));
    let handle = world.assembler.start(assembly, None);
    let control = handle.control();
    until_hanging(&world, &control).await;
    control.pause();
    let Outcome::Paused(record) = handle.wait().await.expect("paused") else {
        panic!("it was not paused");
    };
    // The copies go; the pieces are what is gone on with.
    let left = names(&world.work());
    assert!(
        !left.iter().any(|name| name.ends_with(".joined")),
        "{left:?}"
    );

    world.tape.hang.store(false, Ordering::SeqCst);
    world.restart();
    world.forget();
    let assembly = world.merge(both(world.assembler.dash(request)));
    let handle = world.assembler.start(assembly, Some(record));
    assert!(result(handle.wait().await.expect("finished")) == laid_out());
    let asked = world.requests();
    assert!(
        !asked.iter().any(|path| path.ends_with(".m4s")),
        "{asked:?}"
    );
    world.clean_up();
}

#[tokio::test]
async fn tracks_that_can_not_be_kept_in_step_are_refused() {
    let world = World::new("dash-steps", 10, Duration::ZERO).await;
    for name in FILES {
        let path = format!("/film/again/{name}");
        world.server.add_body(&path, film(name), "\"piece\"");
    }
    // The stream twice, and the second time is said to begin before the
    // first is over.
    let request = serve_film(&world, |manifest| {
        let (from, to) = (
            manifest.find("<Period").unwrap(),
            manifest.find("</MPD>").unwrap(),
        );
        let period = &manifest[from..to];
        let first = period.replace("PT0.0S", "PT0.0S\" duration=\"PT2.0S");
        let second = period
            .replace("PT0.0S", "PT2.0S")
            .replace("media=\"", "media=\"again/")
            .replace("timescale=", "presentationTimeOffset=\"96000\" timescale=");
        manifest.replace(period, &(first + &second))
    });
    let assembly = world.merge(both(world.assembler.dash(request)));
    let ended = world.assembler.start(assembly, None).wait().await;
    let error = ended.expect_err("out of step");
    assert!(
        matches!(error, AssembleError::OutOfStep { .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("several parts"), "{error}");
    assert!(world.results().is_empty() && world.tape.done().is_empty());
    allmedia_assemble::discard(&world.work()).await.unwrap();
    world.clean_up();
}
