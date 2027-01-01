//! A job's format: its own selector, the choice that stays with it, and the
//! kind of file that comes of it.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;

use allmedia_core::{
    AddRequest, Ask, Choice, Core, CoreConfig, CoreError, CoreHandle, FailureKind, Inspection,
    JobId, JobState, MediaRouter, Offers,
};
use allmedia_extract::Url;
use allmedia_store::Store;
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};

#[tokio::test(flavor = "multi_thread")]
async fn a_job_downloads_the_format_its_own_selector_picks() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let small = server.add_file("/360.mp4", 100 * KIB, "\"small\"");
    let (low, high) = (server.url_for("/360.mp4"), server.url());
    let site = Site::new(move |url| {
        page(
            url,
            "Two sizes",
            vec![mp4("360", 360, low.clone()), mp4("720", 720, high.clone())],
        )
    });
    let dir = temp_dir("own-selector");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    assert_eq!(cfg.format, None, "the app wants the best");
    let core = Core::spawn(cfg).await.unwrap();
    let link = format!("{}/watch/1", server.base);

    let own = core
        .add(AddRequest {
            format: Some("b[height<=360]".into()),
            ..AddRequest::new(link.as_str())
        })
        .await
        .unwrap();
    let done = wait_for(&core, own, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *small);
    assert_eq!(done.details.format.as_deref(), Some("360p mp4"));

    // Without a selector of its own, a job takes what the app's picks.
    let default = core.add(AddRequest::new(link.as_str())).await.unwrap();
    let done = wait_for(&core, default, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(done.details.format.as_deref(), Some("720p mp4"));

    let before = core.list().await.unwrap().len();
    let refused = core
        .add(AddRequest {
            format: Some("b[height<=".into()),
            ..AddRequest::new(link.as_str())
        })
        .await;
    assert!(
        matches!(refused, Err(CoreError::InvalidFormat(_))),
        "{refused:?}"
    );
    let words = refused.unwrap_err().to_string();
    assert_eq!(words.matches("selector").count(), 1, "{words}");
    assert_eq!(
        core.list().await.unwrap().len(),
        before,
        "nothing was added"
    );
    core.shutdown().await.unwrap();
}

/// A selector of the job's own. The 1080p file that the page gains later
/// fits it too, and is better.
const OWN: &str = "b[height<=1080]";

/// Adds a page with one 720p file, the server's own, and pauses the job when
/// it has a part of it on disk. Returns the job and what it has downloaded.
/// Until then the server sends no more than the first 1 MiB.
async fn paused_part_way(core: &CoreHandle, server: &Server) -> (JobId, u64) {
    let hold = server.hold(server.url().path(), 1024 * KIB as u64);
    let link = format!("{}/watch/1", server.base);
    let id = core
        .add(AddRequest {
            format: Some(OWN.into()),
            ..AddRequest::new(link)
        })
        .await
        .unwrap();
    wait_for(core, id, "saved progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(core, id, "pause", is(JobState::Paused)).await;
    assert_eq!(paused.details.format.as_deref(), Some("720p mp4"));
    server.cut_connections();
    hold.open();
    (id, paused.downloaded)
}

/// What the database holds about the job: its selector, the id of its
/// format, and all the rest.
async fn saved(database: &Path, id: JobId) -> (String, String, serde_json::Value) {
    let store = Store::open(database).unwrap();
    let job = store.get_job(id).await.unwrap().unwrap();
    let meta: serde_json::Value = serde_json::from_str(&job.meta.unwrap()).unwrap();
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    assert_eq!(meta["format"]["ids"].as_array().unwrap().len(), 1);
    (
        text(&meta["selector"]),
        text(&meta["format"]["ids"][0]),
        meta,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_job_takes_its_format_again_after_a_restart() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    let file = server.url();
    let site = Site::new({
        let file = file.clone();
        move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())])
    });
    let dir = temp_dir("same-format");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = Some(1);
    cfg.extractors = site.registry();

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let (id, had) = paused_part_way(&core, &server).await;
    core.shutdown().await.unwrap();
    drop(core);
    let database = dir.join("amd.sqlite3");
    let (selector, format, _) = saved(&database, id).await;
    assert_eq!((selector.as_str(), format.as_str()), (OWN, "720"));

    // The page now lists a better format, and lists it first. It is another
    // file; the job must not move to it.
    let better: Url = server.url_for("/1080.mp4");
    server.add_file("/1080.mp4", 3000 * KIB, "\"better\"");
    site.set(move |url| {
        page(
            url,
            "Clip",
            vec![
                mp4("1080", 1080, better.clone()),
                mp4("720", 720, file.clone()),
            ],
        )
    });
    let before = server.state.range_log.lock().unwrap().len();
    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(job(&core, id).await.state, JobState::Paused);
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.format.as_deref(), Some("720p mp4"));
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(
        ranges_since(&server, before),
        [format!("bytes={had}-{}", 2048 * KIB - 1)],
        "the rest of the same file, and nothing of the other"
    );
    core.shutdown().await.unwrap();
    drop(core);
    let (selector, format, _) = saved(&database, id).await;
    assert_eq!((selector.as_str(), format.as_str()), (OWN, "720"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_format_is_gone_fails_instead_of_switching() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    let file = server.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())]));
    let dir = temp_dir("format-gone");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = Some(1);
    cfg.extractors = site.registry();

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let (id, had) = paused_part_way(&core, &server).await;
    core.shutdown().await.unwrap();
    drop(core);

    let other: Url = server.url_for("/1080.mp4");
    server.add_file("/1080.mp4", 3000 * KIB, "\"other\"");
    site.set(move |url| page(url, "Clip", vec![mp4("1080", 1080, other.clone())]));
    let requests = server
        .state
        .requests
        .load(std::sync::atomic::Ordering::SeqCst);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    core.resume(id).await.unwrap();
    let reason = expect_failure(&core, id, FailureKind::FormatGone).await;
    assert_eq!(
        reason,
        "the format this download started with (720p mp4) is no longer offered"
    );
    let failed = job(&core, id).await;
    assert_eq!(failed.downloaded, had, "what was downloaded is kept");
    assert_eq!(
        server
            .state
            .requests
            .load(std::sync::atomic::Ordering::SeqCst),
        requests,
        "the other format was not touched"
    );

    // Trying again does not change its mind either.
    core.resume(id).await.unwrap();
    expect_failure(&core, id, FailureKind::FormatGone).await;
    core.shutdown().await.unwrap();
    drop(core);

    // The kind of the failure is part of what is saved.
    let (selector, format, meta) = saved(&dir.join("amd.sqlite3"), id).await;
    assert_eq!((selector.as_str(), format.as_str()), (OWN, "720"));
    assert_eq!(meta["failure"], "format_gone");
}

/// A DASH stream whose tracks are whole files: what each is called in the
/// fixtures, its type and its codec.
fn stream_of(server: &Server, folder: &str, tracks: &[(&str, &str, &str)]) -> Url {
    let mut sets = String::new();
    for (index, (name, kind, codec)) in tracks.iter().enumerate() {
        server.add_body(&format!("{folder}{index}"), fixture(name), "\"track\"");
        sets += &format!(
            r#"<AdaptationSet mimeType="{kind}"><Representation id="{index}" codecs="{codec}"
               bandwidth="9000"><BaseURL>{index}</BaseURL></Representation></AdaptationSet>"#
        );
    }
    let manifest = format!(
        r#"<MPD type="static" mediaPresentationDuration="PT1S"><Period>{sets}</Period></MPD>"#
    );
    let path = format!("{folder}film.mpd");
    server.add_body(&path, manifest.into_bytes(), "\"mpd\"");
    server.url_for(&path)
}

/// By what is in a file, and not by its name.
fn kind_of(file: &Path) -> &'static str {
    let bytes = std::fs::read(file).unwrap();
    let has = |words: &[u8]| bytes.windows(words.len()).any(|here| here == words);
    match &bytes[..] {
        [0x1a, 0x45, 0xdf, 0xa3, ..] if has(b"webm") => "webm",
        [0x1a, 0x45, 0xdf, 0xa3, ..] => "mkv",
        [b'O', b'g', b'g', b'S', ..] => "ogg",
        [b'I', b'D', b'3', ..] | [0xff, 0xfa | 0xfb, ..] => "mp3",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] if has(b"vide") => "mp4",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "m4a",
        other => panic!("{:?}", &other[..other.len().min(16)]),
    }
}

/// What the list of formats says, what is offered and what comes out are one
/// kind of file, which the codecs decide. `media` are the backends.
async fn the_kind_is_kept(name: &str, media: impl Fn() -> Option<MediaRouter>) {
    const H264: (&str, &str, &str) = ("h264.mp4", "video/mp4", "avc1.64000a");
    const AAC: (&str, &str, &str) = ("aac.m4a", "audio/mp4", "mp4a.40.2");
    const VP9: (&str, &str, &str) = ("webm/vp9.webm", "video/webm", "vp09.00.10.08");
    const AV1: (&str, &str, &str) = ("webm/av1.webm", "video/webm", "av01.0.00M.08");
    const AV1_IN_MP4: (&str, &str, &str) = ("av1.mp4", "video/mp4", "av01.0.00M.08");
    const OPUS: (&str, &str, &str) = ("webm/opus.webm", "audio/webm", "opus");
    let server = serve(ServerConfig::new(KIB)).await;
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.extractors = CoreConfig::new("").extractors;
    cfg.media = media();
    let core = Core::spawn(cfg).await.unwrap();
    for (index, (tracks, kind)) in [
        (&[VP9][..], "webm"),
        (&[AV1, OPUS], "webm"),
        (&[AV1_IN_MP4, OPUS], "webm"),
        (&[OPUS], "webm"),
        (&[H264, AAC], "mp4"),
        (&[AV1_IN_MP4], "mp4"),
        (&[AAC], "m4a"),
    ]
    .into_iter()
    .enumerate()
    {
        let link = stream_of(&server, &format!("/{index}/"), tracks);
        let ids: Vec<String> = (0..tracks.len()).map(|id| format!("dash-{id}")).collect();

        // The list of `amd info`, and what it takes by default.
        let Inspection::Media { info, pick, .. } = core.inspect(link.as_str()).await.unwrap()
        else {
            panic!("no media at {link}");
        };
        if let [only] = info.formats.as_slice() {
            assert_eq!(only.ext, kind, "{tracks:?}");
        }
        let pick = pick.unwrap();
        let says = |label: &str| {
            let label = label.split(',').next().unwrap().to_owned();
            label.split(' ').next_back().unwrap().to_owned()
        };
        assert_eq!(says(&pick.label), kind, "{tracks:?}");

        // The sheet's.
        let mut request = AddRequest::new(link.as_str());
        request.ask = Ask::Always;
        let id = core.add(request).await.unwrap();
        wait_for(&core, id, "the question", |j| j.details.awaiting_choice).await;
        let Offers::Media { formats, .. } = core.offers(id, vec![]).await.unwrap() else {
            panic!("no media at {link}");
        };
        let offered = match formats[0].with_sound.clone() {
            Some(both) => both.unwrap(),
            None => formats[0].alone.clone().unwrap(),
        };
        assert_eq!(says(&offered.label), kind, "{tracks:?}");

        core.choose(id, Choice::Formats(ids)).await.unwrap();
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        let file = done.dest.unwrap();
        assert_eq!(file.extension().unwrap(), kind, "{tracks:?}");
        assert_eq!(kind_of(&file), kind, "{tracks:?}");
        core.remove(id, true).await.unwrap();
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kind_of_file_does_not_depend_on_ffmpeg() {
    the_kind_is_kept("kind-without", || config(Path::new("")).media).await;
    // One that could do all of it, and has no say in the kind.
    let ffmpeg = Tape::default();
    the_kind_is_kept("kind-with", || Some(ffmpeg.behind_cutlass())).await;
    assert_eq!(ffmpeg.done(), [""; 0]);
}

/// The same with the one of this computer.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn the_kind_of_file_is_the_same_with_a_real_ffmpeg() {
    the_kind_is_kept("kind-real", || None).await;
}
