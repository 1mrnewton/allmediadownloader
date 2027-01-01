//! A job's format: its own selector, the choice that stays with it, and the
//! kind of file that comes of it.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;

use allmedia_core::{
    AddRequest, Ask, Choice, Core, CoreConfig, CoreError, CoreHandle, FailureKind, Inspection,
    JobId, JobState, MediaRouter, Offers,
};
use allmedia_extract::{Url, types::FormatKind};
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

/// VP9 and Opus are in MP4 pieces now and then, and only ffmpeg gets them out.
/// They are listed as the WebM that they become, and that doesn't make the
/// offer take them for what Cutlass can read.
#[tokio::test(flavor = "multi_thread")]
async fn the_kind_that_is_listed_is_not_taken_for_that_of_the_pieces() {
    let server = serve(ServerConfig::new(KIB)).await;
    let tracks = [
        ("av1.mp4", "video/mp4", "vp09.00.10.08"),
        ("aac.m4a", "audio/mp4", "opus"),
    ];
    let link = stream_of(&server, "/vp9/", &tracks);
    let ffmpeg = Tape::default();
    for (name, media, has_ffmpeg) in [
        ("pieces-without", config(Path::new("")).media, false),
        ("pieces-with", Some(ffmpeg.behind_cutlass()), true),
    ] {
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.extractors = CoreConfig::new("").extractors;
        cfg.media = media;
        let core = Core::spawn(cfg).await.unwrap();
        let mut request = AddRequest::new(link.as_str());
        request.ask = Ask::Always;
        let id = core.add(request).await.unwrap();
        wait_for(&core, id, "the question", |j| j.details.awaiting_choice).await;
        let Offers::Media { info, formats, .. } = core.offers(id, vec![]).await.unwrap() else {
            panic!("no media at {link}");
        };
        for (format, offer) in info.formats.iter().zip(formats) {
            assert_eq!(format.ext, "webm");
            for offered in [Some(offer.alone), offer.with_sound].into_iter().flatten() {
                match offered {
                    Ok(pick) => assert!(has_ffmpeg && pick.label.contains("webm"), "{pick:?}"),
                    Err(why) => {
                        assert!(!has_ffmpeg, "{why:?}");
                        assert_eq!(why.kind, FailureKind::NeedsFfmpeg);
                    }
                }
            }
        }
        core.shutdown().await.unwrap();
    }
}

/// A file of `fixtures/sound`.
fn sound(name: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sound");
    std::fs::read(folder.join(name)).unwrap()
}

/// The tag that HLS has in front of sound without a container: when it plays.
fn with_time(piece: Vec<u8>) -> Vec<u8> {
    const OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
    let frame = [
        &b"PRIV\0\0\0\x35\0\0"[..],
        OWNER,
        &900_000_u64.to_be_bytes(),
    ]
    .concat();
    [&b"ID3\x04\0\0\0\0\0\x3f"[..], &frame, &piece].concat()
}

/// Serves three pieces as `<folder>0<ending>` and so on, and their playlist.
fn stream_of_sound(server: &Server, folder: &str, ending: &str, pieces: &[Vec<u8>]) -> Url {
    let mut list = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n".to_owned();
    for (index, piece) in pieces.iter().enumerate() {
        server.add_body(&format!("{folder}{index}{ending}"), piece.clone(), "\"p\"");
        list += &format!("#EXTINF:0.97,\n{index}{ending}\n");
    }
    let path = format!("{folder}index.m3u8");
    let list = (list + "#EXT-X-ENDLIST\n").into_bytes();
    server.add_body(&path, list, "\"list\"");
    server.url_for(&path)
}

/// The same as a DASH stream, where `mime` says what the pieces are.
fn dash_of_sound(server: &Server, folder: &str, mime: &str, pieces: &[Vec<u8>]) -> Url {
    let mut list = String::new();
    for (index, piece) in pieces.iter().enumerate() {
        server.add_body(&format!("{folder}{index}"), piece.clone(), "\"p\"");
        list += &format!(r#"<SegmentURL media="{index}"/>"#);
    }
    let manifest = format!(
        r#"<MPD type="static" mediaPresentationDuration="PT3S"><Period>
           <AdaptationSet mimeType="{mime}"><Representation id="a" bandwidth="32000">
           <SegmentList duration="1">{list}</SegmentList>
           </Representation></AdaptationSet></Period></MPD>"#
    );
    let path = format!("{folder}film.mpd");
    server.add_body(&path, manifest.into_bytes(), "\"mpd\"");
    server.url_for(&path)
}

/// The frames of raw AAC, by the lengths in their headers.
fn aac_frames(mut raw: &[u8]) -> usize {
    let mut frames = 0;
    while let [0xff, _, _, high, middle, low, ..] = raw {
        let len = (high & 3, *middle, low >> 5);
        let len = usize::from(len.0) << 11 | usize::from(len.1) << 3 | usize::from(len.2);
        raw = &raw[len..];
        frames += 1;
    }
    assert!(raw.is_empty() && frames > 0);
    frames
}

/// The codec and the length as ffprobe sees them, if it is installed.
fn probed(file: &Path) -> Option<(String, f64)> {
    let show = "stream=codec_type,codec_name:format=duration";
    let ran = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-of", "csv=p=0", "-show_entries", show])
        .arg(file)
        .output()
        .ok()?;
    let said = String::from_utf8(ran.stdout).unwrap();
    let complaint = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success() && complaint.is_empty(), "{complaint}");
    let (streams, duration) = said.trim().rsplit_once('\n').unwrap();
    Some((streams.to_owned(), duration.parse().unwrap()))
}

/// Radio and podcasts: the pieces of the stream are AAC or MP3, and that is
/// all they are. Names that say nothing make it a video in the list, and the
/// file is the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_of_raw_sound_is_sound_and_needs_no_ffmpeg() {
    let server = serve(ServerConfig::new(KIB)).await;
    let dir = temp_dir("raw-sound");
    let mut cfg = config(&dir);
    cfg.extractors = CoreConfig::new("").extractors;
    let core = Core::spawn(cfg).await.unwrap();
    let all = |ext: &str| [0, 1, 2].map(|index| sound(&format!("{index}.{ext}")));
    let (aac, mp3) = (all("aac"), all("mp3"));
    let frames = aac_frames(&aac.concat());
    let aac = aac.map(with_time);
    for (folder, ending, pieces, kind) in [
        ("/aac/", ".aac", &aac, "m4a"),
        ("/mp3/", ".mp3", &mp3, "mp3"),
        ("/aac-unnamed/", "", &aac, "m4a"),
        ("/mp3-unnamed/", "", &mp3, "mp3"),
        // The name of another sound.
        ("/aac-misnamed/", ".mp3", &aac, "m4a"),
        ("/mp3-misnamed/", ".aac", &mp3, "mp3"),
        ("/aac-dash/", "audio/aac", &aac, "m4a"),
        ("/mp3-dash/", "audio/mpeg", &mp3, "mp3"),
    ] {
        let is_dash = ending.starts_with("audio/");
        let link = if is_dash {
            dash_of_sound(&server, folder, ending, pieces)
        } else {
            stream_of_sound(&server, folder, ending, pieces)
        };
        let is_named = is_dash || [(".aac", "m4a"), (".mp3", "mp3")].contains(&(ending, kind));
        if is_named {
            let Inspection::Media { info, pick, .. } = core.inspect(link.as_str()).await.unwrap()
            else {
                panic!("no media at {link}");
            };
            let [only] = info.formats.as_slice() else {
                panic!("{info:?}");
            };
            assert_eq!((only.kind, &*only.ext), (FormatKind::AudioOnly, kind));
            let label = pick.unwrap().label;
            assert!(label.contains(&format!("audio {kind}")), "{label}");
        }

        let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
        let done = wait_for(&core, id, "an end", |j| j.state.is_terminal()).await;
        assert_eq!(done.state, JobState::Completed, "{folder}");
        let file = done.dest.unwrap();
        assert_eq!(file.extension().unwrap(), kind, "{folder}");
        assert_eq!(kind_of(&file), kind, "{folder}");
        let bytes = std::fs::read(&file).unwrap();
        if kind == "m4a" {
            assert_eq!(movie(&bytes).sound, [frames], "{folder}");
        } else {
            // One file, which says once how long it is, and not three behind
            // each other.
            let count = |words: &[u8]| {
                let all = bytes.windows(words.len());
                all.filter(|here| *here == words).count()
            };
            assert_eq!((count(b"ID3"), count(b"Info")), (0, 1), "{folder}");
            assert!(bytes.len() > pieces.concat().len() * 9 / 10, "{folder}");
        }
        if let Some((streams, seconds)) = probed(&file) {
            let codec = if kind == "m4a" { "aac" } else { "mp3" };
            assert_eq!(streams, format!("{codec},audio"), "{folder}");
            assert!((2.85..3.05).contains(&seconds), "{folder}: {seconds}");
        }
        core.remove(id, true).await.unwrap();
    }
    core.shutdown().await.unwrap();
}

/// A server whose links run out in the middle, or that mixes up its streams: a
/// piece that is something else is never in a file that counts as complete.
/// Which one it is and what, is said the same with and without ffmpeg.
async fn a_foreign_piece_is_named(name: &str, media: Option<MediaRouter>) {
    let server = serve(ServerConfig::new(KIB)).await;
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.extractors = CoreConfig::new("").extractors;
    cfg.media = media;
    let core = Core::spawn(cfg).await.unwrap();
    let page = b"<!DOCTYPE html><title>Your link has expired</title>".to_vec();
    let ts = fixture("ts/plain-0.ts");
    let zeros = vec![0; 3000];
    for (ext, mime, own, others) in [
        ("aac", "audio/aac", "raw AAC", ("mp3", "MP3")),
        ("mp3", "audio/mpeg", "MP3", ("aac", "raw AAC")),
    ] {
        let good = |index: usize| sound(&format!("{index}.{ext}"));
        let other = with_time(sound(&format!("1.{}", others.0)));
        let before = format!("and the ones before it are {own}");
        let web = "a web page, not media".to_owned();
        for (case, pieces, is) in [
            (
                "middle",
                [good(0), page.clone(), good(1)],
                format!("2 of 3 is {web}"),
            ),
            (
                "end",
                [good(0), good(1), page.clone()],
                format!("3 of 3 is {web}"),
            ),
            (
                "first",
                [page.clone(), good(0), good(1)],
                format!("1 of 3 is {web}"),
            ),
            (
                "codec",
                [good(0), other, good(1)],
                format!("2 of 3 is {}, {before}", others.1),
            ),
            (
                "ts",
                [good(0), good(1), ts.clone()],
                format!("3 of 3 is MPEG-TS, {before}"),
            ),
            (
                "zeros",
                [good(0), zeros.clone(), good(1)],
                format!("2 of 3 is not {own}"),
            ),
        ] {
            let folder = |kind: &str| format!("/{ext}-{case}-{kind}/");
            // Nothing tells of sound in names without an ending, until the
            // first piece does.
            let unnamed = (case != "first")
                .then(|| stream_of_sound(&server, &folder("unnamed"), "", &pieces));
            for link in [
                stream_of_sound(&server, &folder("hls"), &format!(".{ext}"), &pieces),
                dash_of_sound(&server, &folder("dash"), mime, &pieces),
            ]
            .into_iter()
            .chain(unnamed)
            {
                let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
                let why = expect_failure(&core, id, FailureKind::Server).await;
                assert_eq!(
                    why,
                    format!("the sound can't be used: piece {is}"),
                    "{link}"
                );
                core.remove(id, true).await.unwrap();
            }
        }
        // The playlist says nothing of a DRM system, and the sound does.
        let mark = b"com.apple.streaming.audioDescription";
        let mut locked = with_time(good(1));
        locked[20..20 + mark.len()].copy_from_slice(mark);
        for pieces in [vec![good(0), locked.clone()], vec![locked]] {
            let folder = format!("/{ext}-locked-{}/", pieces.len());
            let link = stream_of_sound(&server, &folder, &format!(".{ext}"), &pieces);
            let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
            expect_failure(&core, id, FailureKind::Drm).await;
            core.remove(id, true).await.unwrap();
        }
        // One that holds nothing does no harm.
        let pieces = [good(0), with_time(Vec::new()), good(1)];
        let folder = format!("/{ext}-nothing/");
        let link = stream_of_sound(&server, &folder, &format!(".{ext}"), &pieces);
        let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
        core.remove(id, true).await.unwrap();
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_piece_of_raw_sound_is_not_saved() {
    a_foreign_piece_is_named("foreign-without", config(Path::new("")).media).await;
    // One that would take anything.
    let ffmpeg = Tape::default();
    a_foreign_piece_is_named("foreign-with", Some(ffmpeg.behind_cutlass())).await;
    let done = ffmpeg.done();
    assert!(done.iter().all(|op| op.contains("MP3")), "{done:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn a_foreign_piece_of_raw_sound_is_not_saved_with_a_real_ffmpeg() {
    a_foreign_piece_is_named("foreign-real", None).await;
}

/// What becomes of E-AC-3 without a picture. An M4A holds only AAC for every
/// backend there is, so a stream of it is refused before a byte is downloaded,
/// by name, and nobody is sent to get ffmpeg. A file that has it is a file.
async fn dolby_alone(name: &str, media: Option<MediaRouter>) {
    let server = serve(ServerConfig::new(KIB)).await;
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.extractors = CoreConfig::new("").extractors;
    cfg.media = media;
    let core = Core::spawn(cfg).await.unwrap();
    let file = server.url_for("/file/sound.mp4");
    server.add_body("/file/sound.mp4", sound("eac3.mp4"), "\"file\"");

    for (codec, called) in [("ec-3", "E-AC-3"), ("ac-3", "AC-3")] {
        let folder = format!("/{codec}/");
        let link = stream_of(&server, &folder, &[("aac.m4a", "audio/mp4", codec)]);
        let words = format!("{called} sound can't be saved as a file of its own yet");
        let Inspection::Media { info, pick, .. } = core.inspect(link.as_str()).await.unwrap()
        else {
            panic!("no media at {link}");
        };
        assert_eq!(info.formats[0].kind, FormatKind::AudioOnly);
        assert_eq!(pick.unwrap_err().message, words);
        let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
        let why = expect_failure(&core, id, FailureKind::Unsupported).await;
        assert_eq!(why, words);
    }

    // Nobody said it, and it shows in the media.
    let link = stream_of(&server, "/wrong/", &[("aac.m4a", "audio/mp4", "mp4a.40.2")]);
    server.add_body("/wrong/0", sound("eac3.mp4"), "\"dolby\"");
    let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
    let (_, why) = wait_for_failure(&core, id).await;
    assert!(why.contains("E-AC-3") && !why.contains("ffmpeg"), "{why}");

    let id = core.add(AddRequest::new(file.as_str())).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(
        std::fs::read(done.dest.unwrap()).unwrap(),
        sound("eac3.mp4")
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn dolby_sound_alone_is_refused_by_name() {
    dolby_alone("dolby", config(Path::new("")).media).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn dolby_sound_alone_is_refused_by_name_with_ffmpeg_too() {
    dolby_alone("dolby-ffmpeg", None).await;
}
