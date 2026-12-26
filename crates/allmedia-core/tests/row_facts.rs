//! What the rows of a list show beside the downloads: their small pictures.

#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, path::Path};

use allmedia_core::{
    AddRequest, Ask, Core, CoreConfig, CoreError, CoreEvent, FailureKind, JobState, Url,
};
use allmedia_extract::{ExtractError, Extraction, types::Thumbnail};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::*;

const PNG: &[u8] = include_bytes!("../../allmedia-thumbs/tests/pictures/plain.png");

/// What a page with one video and `picture` answers.
fn page_with(picture: Url, video: Url) -> impl Fn(&Url) -> Result<Extraction, ExtractError> {
    move |url| {
        let mut info = media(url, "Sunset", vec![mp4("hd", 1080, video.clone())]);
        info.thumbnails = vec![thumbnail(picture.clone())];
        Ok(Extraction::Media(Box::new(info)))
    }
}

fn thumbnail(url: Url) -> Thumbnail {
    Thumbnail {
        url,
        width: Some(640),
        height: Some(360),
    }
}

fn site_with(picture: &str, server: &Server) -> Site {
    Site::new(page_with(server.url_for(picture), server.url()))
}

fn with_database(dir: &Path, site: &Site) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.database = Some(dir.join("data").join("amd.sqlite3"));
    fs::create_dir_all(dir.join("data")).unwrap();
    cfg.extractors = site.registry();
    cfg
}

fn page_of(server: &Server) -> AddRequest {
    AddRequest::new(format!("{}/watch/1", server.base))
}

/// The files in the folder of the pictures.
fn kept(dir: &Path) -> Vec<String> {
    let folder = dir.join("data").join("thumbnails");
    let names = fs::read_dir(folder).unwrap();
    names
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_has_its_picture_as_a_file_also_after_a_restart() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture");
    let cfg = with_database(&dir, &site);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut events = core.subscribe();
    let mut request = page_of(&server);
    // The picture is on the page's own origin.
    request.headers = vec![("Cookie".into(), "k=1".into())];
    let id = core.add(request).await.unwrap();
    let done = wait_for(&core, id, "the file and the picture", |j| {
        j.state == JobState::Completed && j.details.picture.is_some()
    })
    .await;

    let picture = done.details.picture.clone().unwrap();
    assert_eq!(fs::read(&picture.path).unwrap(), PNG);
    let dimensions = |at: usize| u32::from_be_bytes(PNG[at..at + 4].try_into().unwrap());
    let size = (dimensions(16), dimensions(20));
    assert_eq!((picture.width, picture.height), size);
    assert!(picture.path.starts_with(dir.join("data")));
    let asked = server.state.requests_to("/t.png");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].header("cookie"), Some("k=1"));
    // One event tells of it. Those after it only repeat it.
    let mut news = 0;
    let mut had_one = false;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Added(j) | CoreEvent::Changed(j) = event {
            let has_one = j.details.picture.is_some();
            news += usize::from(has_one && !had_one);
            had_one = has_one;
        }
    }
    assert_eq!((news, had_one), (1, true));
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    // At once, with the first answer.
    assert_eq!(job(&core, id).await, done);
    core.shutdown().await.unwrap();
    assert_eq!(server.state.requests_to("/t.png").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_with_a_new_link_for_its_picture_keeps_the_one_that_is_here() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-link");
    let cfg = with_database(&dir, &site);
    let gate = server.hold("/file.bin", 0);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = core.add(page_of(&server)).await.unwrap();
    let has_picture = |j: &allmedia_core::JobView| j.details.picture.is_some();
    let first = wait_for(&core, id, "the picture", has_picture).await;

    core.pause(id).await.unwrap();
    wait_for(&core, id, "the pause", is(JobState::Paused)).await;
    site.set(page_with(server.url_for("/signed-anew.png"), server.url()));
    gate.open();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.picture, first.details.picture);
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(job(&core, id).await.details.picture, first.details.picture);
    core.shutdown().await.unwrap();
    assert_eq!(server.state.requests_to("/signed-anew.png").len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_cannot_be_had_changes_nothing_about_the_download() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/silent.png", PNG.to_vec(), "\"t\"");
    let silent = server.hold("/silent.png", 0);
    for (name, path) in [("gone", "/gone.png"), ("silent", "/silent.png")] {
        let site = site_with(path, &server);
        let dir = temp_dir(&format!("picture-{name}"));
        let core = Core::spawn(with_database(&dir, &site)).await.unwrap();
        let id = core.add(page_of(&server)).await.unwrap();
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(done.details.picture, None);
        assert_eq!(done.details.failure, None);
        let file = done.dest.unwrap();
        assert_eq!(fs::read(file).unwrap(), *server.body);
        wait_until("the picture to be asked for", || {
            server.state.requests_to(path).len() == 1
        })
        .await;
        core.shutdown().await.unwrap();
        assert_eq!(kept(&dir), [""; 0]);
    }
    silent.open();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_is_removed_leaves_nothing_of_its_picture() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let picture = server.hold("/t.png", 0);
    let file = server.hold("/file.bin", 0);
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-removed");
    let core = Core::spawn(with_database(&dir, &site)).await.unwrap();
    let id = core.add(page_of(&server)).await.unwrap();
    picture.holds(1).await;
    core.remove(id, true).await.unwrap();
    let mut events = core.subscribe();
    picture.open();
    file.open();

    // Another job, which comes after all that was left of the first.
    server.add_body("/other.png", PNG.to_vec(), "\"o\"");
    let link = server.url_for("/other.png");
    let found = core.picture(link.as_str(), &server.base).await.unwrap();
    let found = found.unwrap();
    assert_eq!(core.list().await.unwrap(), []);
    core.shutdown().await.unwrap();
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, CoreEvent::Changed(_)), "{event:?}");
    }
    // The first one may have come in whole before it was called off.
    let kept = kept(&dir);
    let name = found.path.file_name().unwrap().to_str().unwrap();
    assert!(kept.iter().any(|n| n == name), "{kept:?}");
    let is_whole = |n: &String| n.ends_with(".png");
    assert!(kept.len() <= 2 && kept.iter().all(is_whole), "{kept:?}");
    let left: Vec<_> = fs::read_dir(dir.join("downloads"))
        .map(|names| names.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    assert_eq!(left, [""; 0].map(std::path::PathBuf::from));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_items_of_a_list_have_theirs_before_they_run() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let video = server.url();
    let base = server.url_for("/");
    let site = Site::new(move |url| {
        let item = |n: usize| {
            let mut info = media(
                url,
                &format!("Item {n}"),
                vec![mp4("hd", 720, video.clone())],
            );
            info.id = n.to_string();
            let picture = base.join(&format!("/{n}.png")).unwrap();
            info.thumbnails = vec![thumbnail(picture)];
            whole(info)
        };
        list(url, Some("Album"), (0..6).map(item).collect())
    });
    for n in 0..6 {
        server.add_body(&format!("/{n}.png"), PNG.to_vec(), "\"t\"");
    }
    let gate = server.hold("/file.bin", 0);
    let dir = temp_dir("picture-list");
    let mut cfg = with_database(&dir, &site);
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    core.add(page_of(&server)).await.unwrap();
    let jobs = wait_for_list(&core, "every picture", |jobs| {
        jobs.len() == 6 && jobs.iter().all(|j| j.details.picture.is_some())
    })
    .await;
    assert!(jobs[1..].iter().all(|j| j.state == JobState::Queued));
    gate.open();
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_waits_for_a_choice_has_its_picture() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-choice");
    let core = Core::spawn(with_database(&dir, &site)).await.unwrap();
    let mut request = page_of(&server);
    request.ask = Ask::Always;
    let id = core.add(request).await.unwrap();
    wait_for(&core, id, "the question with a picture", |j| {
        j.details.awaiting_choice && j.details.picture.is_some()
    })
    .await;
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_can_be_had_without_a_job() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let link = server.url_for("/t.png");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-alone");
    let cfg = with_database(&dir, &site);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let page = format!("{}/watch/1", server.base);
    let picture = core.picture(link.as_str(), &page).await.unwrap().unwrap();
    assert_eq!(fs::read(&picture.path).unwrap(), PNG);
    assert_eq!(
        core.picture(link.as_str(), &page).await.unwrap(),
        Some(picture)
    );
    assert_eq!(server.state.requests_to("/t.png").len(), 1);

    // A page on the internet has no business with this machine.
    let other = server.url_for("/other.png");
    let public = "https://site.example/watch/1";
    assert_eq!(core.picture(other.as_str(), public).await.unwrap(), None);
    assert_eq!(server.state.requests_to("/other.png").len(), 0);
    let gone = server.url_for("/gone.png");
    assert_eq!(core.picture(gone.as_str(), &page).await.unwrap(), None);
    // Nothing listens at the port of a listener that is gone.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = format!("http://{}/t.png", closed.local_addr().unwrap());
    drop(closed);
    let Err(CoreError::Failed(failure)) = core.picture(&nobody, &page).await else {
        panic!("a picture from nowhere");
    };
    assert_eq!(failure.kind, FailureKind::Network);
    core.shutdown().await.unwrap();
    drop(core);

    // Nor does a core have any that keeps nothing, or is told to have none.
    let without = CoreConfig {
        pictures: false,
        ..cfg.clone()
    };
    let in_memory = CoreConfig {
        database: None,
        ..cfg
    };
    for cfg in [without, in_memory] {
        let core = Core::spawn(cfg).await.unwrap();
        assert_eq!(core.picture(link.as_str(), &page).await.unwrap(), None);
        core.shutdown().await.unwrap();
    }
    assert_eq!(server.state.requests_to("/t.png").len(), 1);
}
