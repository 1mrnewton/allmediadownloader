//! What a waiting job says about its formats before the user chooses, and
//! that the choice is judged by the same.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::Path, sync::atomic::Ordering};

use allmedia_core::{
    AddRequest, Ask, Choice, Core, CoreError, CoreHandle, FailureKind, FormatPick, JobId, JobState,
    JobView, MediaRouter, Offers, Quality, selector_for,
};
use allmedia_extract::{
    Extraction, Url,
    types::{Format, Protocol},
};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};

const WIDEVINE: &str = "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",\
                        KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n";

fn named(mut format: Format, ext: &str, codec: &str) -> Format {
    format.ext = ext.into();
    for known in [&mut format.vcodec, &mut format.acodec] {
        *known = known.is_some().then(|| codec.into());
    }
    format
}

/// The stream of `fixtures/dash`: its manifest, and each file it names.
fn serve_film(server: &Server) -> Url {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dash");
    for name in files_in(&folder) {
        let body = std::fs::read(folder.join(&name)).unwrap();
        server.add_body(&format!("/film/{name}"), body, "\"film\"");
    }
    server.url_for("/film/film.mpd")
}

fn track(id: &str, format: Format) -> Format {
    Format {
        id: format!("dash-{id}"),
        protocol: Protocol::Dash,
        track: Some(id.into()),
        ..format
    }
}

/// A page with everything there is: a pair that can be joined here, one that
/// only ffmpeg joins, streams of both kinds, a protected one, and a manifest
/// that nobody took apart.
fn everything(server: &Server) -> Vec<Format> {
    for (path, body) in [
        ("/v.mp4", fixture("h264.mp4")),
        ("/a.m4a", fixture("aac.m4a")),
        ("/v.ogv", vec![1; 2000]),
        ("/a.webm", vec![2; 1000]),
        ("/drm/index.m3u8", playlist(WIDEVINE, "").into_bytes()),
    ] {
        server.add_body(path, body, "\"file\"");
    }
    let film = serve_film(server);
    let whole = Format {
        protocol: Protocol::Dash,
        ..mp4("manifest", 4320, film.clone())
    };
    vec![
        h264("h264", 1080, server.url_for("/v.mp4")),
        aac("aac", server.url_for("/a.m4a")),
        // Only ffmpeg joins this one.
        named(
            h264("theora", 2160, server.url_for("/v.ogv")),
            "ogv",
            "theora",
        ),
        named(aac("opus", server.url_for("/a.webm")), "webm", "opus"),
        hls("hls", 480, serve_stream(server, "/hls/", "")),
        hls("drm", 1440, server.url_for("/drm/index.m3u8")),
        track("0", h264("", 720, film.clone())),
        track("2", aac("", film)),
        whole,
    ]
}

/// A core with one site that offers these formats.
async fn core_for(dir: &TestDir, media: Option<MediaRouter>, formats: Vec<Format>) -> CoreHandle {
    let site = Site::new(move |url| page(url, "Film", formats.clone()));
    let mut cfg = config(dir);
    cfg.extractors = site.registry();
    if media.is_some() {
        cfg.media = media;
    }
    Core::spawn(cfg).await.unwrap()
}

fn waits(j: &JobView) -> bool {
    j.state == JobState::Paused && j.details.awaiting_choice
}

async fn waiting(core: &CoreHandle, server: &Server) -> JobId {
    let request = AddRequest {
        ask: Ask::Always,
        ..AddRequest::new(format!("{}/watch/1", server.base))
    };
    let id = core.add(request).await.unwrap();
    wait_for(core, id, "the question", waits).await;
    id
}

type Answer = Result<FormatPick, allmedia_core::Failure>;

/// What was said about one choice, in a few words.
fn words(answer: &Answer) -> String {
    match answer {
        Ok(pick) => format!("{} = {}", pick.ids.join("+"), pick.label),
        Err(why) => format!("{:?}", why.kind),
    }
}

/// What the job offers: each choice that a window can make of it, and what
/// is said about it.
async fn told(core: &CoreHandle, id: JobId, qualities: &[Quality]) -> Vec<(Choice, Answer)> {
    let offers = core.offers(id, qualities.to_vec()).await.unwrap();
    let Offers::Media {
        info,
        qualities: taken,
        formats,
        ..
    } = offers
    else {
        panic!("{offers:?}");
    };
    assert_eq!(taken.len(), qualities.len());
    assert_eq!(formats.len(), info.formats.len());
    let mut told: Vec<_> = (qualities.iter())
        .map(|quality| Choice::Selector(selector_for(quality)))
        .zip(taken)
        .collect();
    for (format, offer) in info.formats.iter().zip(formats) {
        told.push((Choice::Formats(vec![format.id.clone()]), offer.alone));
        let sounds = info.formats.iter().filter(|f| f.id != format.id);
        match offer.with_sound {
            Some(Ok(pick)) => told.push((Choice::Formats(pick.ids.clone()), Ok(pick))),
            // No sound goes with it, whichever was chosen.
            Some(Err(why)) => told.extend(sounds.filter(|f| !f.kind.has_video()).map(|sound| {
                let ids = vec![format.id.clone(), sound.id.clone()];
                (Choice::Formats(ids), Err(why.clone()))
            })),
            None => {}
        }
    }
    told
}

/// Makes every one of the choices, each for a job of its own: what is said
/// to be there is downloaded, and the rest refused for the same reason.
async fn choices_agree(core: &CoreHandle, server: &Server, qualities: &[Quality]) {
    let id = waiting(core, server).await;
    for (choice, answer) in told(core, id, qualities).await {
        let id = waiting(core, server).await;
        core.offers(id, qualities.to_vec()).await.unwrap();
        let chosen = core.choose(id, choice.clone()).await;
        match (answer, chosen) {
            (Ok(pick), Ok(())) => {
                let done = wait_for(core, id, "completion", is(JobState::Completed)).await;
                let label = Some(pick.label);
                assert_eq!(done.details.format, label, "{choice:?}");
                core.remove(id, true).await.unwrap();
            }
            (Err(why), Err(CoreError::Failed(no))) => {
                assert_eq!(why, no, "{choice:?}");
                assert!(waits(&job(core, id).await), "{choice:?}");
            }
            (answer, chosen) => panic!("{choice:?}: {answer:?}, and then {chosen:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_offered_is_what_a_choice_gets() {
    let qualities = [
        Quality::Best,
        Quality::UpTo(720),
        Quality::Compatible,
        Quality::Audio,
        Quality::Selector("ba".into()),
        Quality::Selector("bv".into()),
        Quality::Selector("b[height>=4000]".into()),
    ];
    for has_ffmpeg in [false, true] {
        let server = serve(ServerConfig::new(KIB)).await;
        let dir = temp_dir(&format!("offers-{has_ffmpeg}"));
        let media = has_ffmpeg.then(|| Tape::default().behind_cutlass());
        let core = core_for(&dir, media, everything(&server)).await;

        let id = waiting(&core, &server).await;
        let offers = core.offers(id, qualities.to_vec()).await.unwrap();
        let Offers::Media {
            qualities: taken,
            formats,
            ..
        } = offers
        else {
            panic!("{offers:?}");
        };
        let best = if has_ffmpeg {
            "theora+aac = 2160p mp4"
        } else {
            "h264+aac = 1080p mp4"
        };
        let taken: Vec<_> = taken.iter().map(words).collect();
        let expected = [
            best,
            "dash-0+aac = 720p mp4",
            "h264+aac = 1080p mp4",
            "aac = audio m4a",
            "aac = audio m4a",
            "theora = 2160p ogv, no sound",
            "NeedsStreams",
        ];
        assert_eq!(taken, expected);
        let formats: Vec<_> = (formats.iter())
            .map(|f| (words(&f.alone), f.with_sound.as_ref().map(words)))
            .collect();
        let joined = if has_ffmpeg { best } else { "NeedsFfmpeg" };
        let expected = [
            ("h264 = 1080p mp4, no sound", Some("h264+aac = 1080p mp4")),
            ("aac = audio m4a", None),
            ("theora = 2160p ogv, no sound", Some(joined)),
            ("opus = audio webm", None),
            ("hls = 480p mp4", None),
            ("Drm", None),
            ("dash-0 = 720p mp4, no sound", Some("dash-0+aac = 720p mp4")),
            ("dash-2 = audio m4a", None),
            ("NeedsStreams", None),
        ];
        let expected = expected.map(|(alone, with)| (alone.into(), with.map(str::to_owned)));
        assert_eq!(formats, expected);
        choices_agree(&core, &server, &qualities).await;
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_does_not_answer_is_no_reason_for_good() {
    let server = serve(ServerConfig::new(KIB)).await;
    server.state.expired_status.store(503, Ordering::SeqCst);
    let file = server.add_file("/360.mp4", KIB, "\"file\"");
    let mut formats: Vec<_> = (1..=8)
        .map(|n| {
            hls(
                &format!("hls-{n}"),
                700 + n,
                server.url_for(&format!("/{n}/index.m3u8")),
            )
        })
        .collect();
    formats.push(mp4("360", 360, server.url_for("/360.mp4")));
    let dir = temp_dir("offers-503");
    let core = core_for(&dir, None, formats).await;
    let id = waiting(&core, &server).await;

    let answers = told(&core, id, &[Quality::Best]).await;
    let kinds: Vec<_> = (answers.iter())
        .map(|(_, answer)| answer.as_ref().err().map(|why| why.kind))
        .collect();
    let mut expected = vec![Some(FailureKind::Server); 9];
    expected.push(None);
    assert_eq!(kinds, expected);
    // It is left alone after a few.
    let asked = |n: u32| {
        !server
            .state
            .requests_to(&format!("/{n}/index.m3u8"))
            .is_empty()
    };
    assert_eq!((1..=8).filter(|n| asked(*n)).count(), 3);
    for (choice, answer) in &answers[..9] {
        match core.choose(id, choice.clone()).await {
            Err(CoreError::Failed(why)) => assert_eq!(Some(&why), answer.as_ref().err()),
            other => panic!("{other:?}"),
        }
    }

    // When it answers again, so does the job.
    for n in 1..=8 {
        serve_stream(&server, &format!("/{n}/"), "");
    }
    for (_, answer) in told(&core, id, &[Quality::Best]).await {
        answer.unwrap();
    }
    core.choose(id, Choice::Formats(vec!["360".into()]))
        .await
        .unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *file);
    core.shutdown().await.unwrap();
}

/// A playlist whose pieces are named as sound without a container. That is not
/// known to be anything that is taken without ffmpeg.
const BARE_SOUND: &str = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n\
                                #EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:0.4,\nseg0.aac\n\
                                #EXT-X-ENDLIST\n";

/// How the stream at `/<height>/` is served in a test.
#[derive(Clone, Copy)]
enum Served {
    Mp4,
    /// Only ffmpeg makes a file of it.
    Bare,
    /// Something that is no playlist.
    Broken,
    /// The server refuses it for good (403).
    Refused,
}

/// A page with these streams by their heights, and a small file.
fn streams(server: &Server, kinds: &[(u32, Served)]) -> Vec<Format> {
    let mut formats: Vec<_> = (kinds.iter())
        .map(|(height, kind)| {
            let folder = format!("/{height}/");
            let path = format!("{folder}index.m3u8");
            let serve = |text: &str| {
                server.add_body(&path, text.as_bytes().to_vec(), "\"list\"");
            };
            match kind {
                Served::Mp4 => {
                    serve_stream(server, &folder, "");
                }
                Served::Bare => serve(BARE_SOUND),
                Served::Broken => serve("<html>"),
                Served::Refused => {}
            }
            hls(&format!("s{height}"), *height, server.url_for(&path))
        })
        .collect();
    server.add_body("/240.mp4", fixture("h264.mp4"), "\"file\"");
    formats.push(mp4("240", 240, server.url_for("/240.mp4")));
    formats
}

#[tokio::test(flavor = "multi_thread")]
async fn no_stream_is_refused_for_what_the_others_are() {
    use Served::{Bare, Broken, Mp4, Refused};
    let (ok, needs, other) = ("ok", "NeedsFfmpeg", "no");
    for (at, (kinds, expected, best)) in [
        // The good one is the best, then the least of all.
        (
            vec![(360, Bare), (480, Bare), (540, Bare), (1080, Mp4)],
            vec![needs, needs, needs, ok],
            "s1080 = 1080p mp4",
        ),
        (
            vec![
                (1080, Bare),
                (720, Bare),
                (540, Bare),
                (480, Bare),
                (360, Mp4),
            ],
            vec![needs, needs, needs, needs, ok],
            "s360 = 360p mp4",
        ),
        (
            vec![(360, Broken), (480, Refused), (540, Bare), (1080, Mp4)],
            vec![other, other, needs, ok],
            "s1080 = 1080p mp4",
        ),
        // Those that can be had say nothing about one that can't.
        (
            vec![(360, Mp4), (480, Mp4), (540, Mp4), (1080, Bare)],
            vec![ok, ok, ok, needs],
            "s540 = 540p mp4",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let server = serve(ServerConfig::new(KIB)).await;
        let dir = temp_dir(&format!("offers-mixed-{at}"));
        let core = core_for(&dir, None, streams(&server, &kinds)).await;
        // What a job takes that asks nobody.
        let link = format!("{}/watch/1", server.base);
        let id = core.add(AddRequest::new(link)).await.unwrap();
        let unasked = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        core.remove(id, true).await.unwrap();

        let qualities = [Quality::Best, Quality::UpTo(540)];
        let id = waiting(&core, &server).await;
        let told = told(&core, id, &qualities).await;
        assert_eq!(words(&told[0].1), best, "{at}");
        let label = told[0].1.as_ref().unwrap().label.clone();
        assert_eq!(unasked.details.format, Some(label), "{at}");
        let formats = &told[qualities.len()..];
        for ((_, answer), expected) in formats.iter().zip(&expected) {
            let is_so = match (*expected, answer) {
                ("ok", answer) => answer.is_ok(),
                ("NeedsFfmpeg", Err(why)) => why.kind == FailureKind::NeedsFfmpeg,
                (_, Err(why)) => why.kind != FailureKind::NeedsFfmpeg,
                _ => false,
            };
            assert!(is_so, "{at}: {expected}, and not {answer:?}");
        }
        choices_agree(&core, &server, &qualities).await;
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn of_many_streams_that_can_be_had_only_a_few_are_read() {
    let server = serve(ServerConfig::new(KIB)).await;
    let kinds: Vec<_> = (1..=10).map(|n| (n * 100, Served::Bare)).collect();
    let dir = temp_dir("offers-many");
    let media = Some(Tape::default().behind_cutlass());
    let core = core_for(&dir, media, streams(&server, &kinds)).await;
    let id = waiting(&core, &server).await;
    for (choice, answer) in told(&core, id, &[Quality::Best]).await {
        assert!(answer.is_ok(), "{choice:?}: {answer:?}");
    }
    let read = |(height, _): &&(u32, Served)| {
        let path = format!("/{height}/index.m3u8");
        !server.state.requests_to(&path).is_empty()
    };
    assert_eq!(kinds.iter().filter(read).count(), 3);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_that_fail_do_not_hide_the_others_for_good() {
    let server = serve(ServerConfig::new(KIB)).await;
    // Those the server can't serve are the first, and no quality takes one.
    let kinds = [(100, 500), (200, 500), (300, 500), (400, 0), (500, 0)];
    let mut formats = streams(&server, &kinds.map(|(height, _)| (height, Served::Mp4)));
    for (format, (height, status)) in formats.iter_mut().zip(kinds) {
        if status > 0 {
            format.url = server.url_for(&format!("/broken/{height}"));
        }
    }
    let answers = {
        let formats = formats.clone();
        move |url: &Url| page(url, "Film", formats.clone())
    };
    server.state.expired_status.store(500, Ordering::SeqCst);
    let dir = temp_dir("offers-hidden");
    let mut cfg = config(&dir);
    cfg.extractors = Site::new(answers).registry();
    let core = Core::spawn(cfg).await.unwrap();
    let id = waiting(&core, &server).await;
    let best = [Quality::Best];
    let first = told(&core, id, &best).await;
    assert_eq!(words(&first[0].1), "s500 = 500p mp4");
    let second = told(&core, id, &best).await;
    let can: Vec<_> = second.iter().map(|(_, answer)| answer.is_ok()).collect();
    assert_eq!(can, [true, false, false, false, true, true, true]);
    core.shutdown().await.unwrap();
}

/// How one playlist fails while the server is well otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fails {
    /// The connection is closed, and there was no answer.
    Unanswered,
    /// It says 200, and the body ends too early.
    CutShort,
    /// 503.
    Unavailable,
    /// 429.
    TooMany,
}

/// Has the playlist at `path` fail from now on. Gives the link for it.
fn fail(server: &Server, path: &str, how: Fails) -> Url {
    let state = &server.state;
    match how {
        Fails::Unanswered => {
            let closing = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let to = format!("http://{}/", closing.local_addr().unwrap());
            std::thread::spawn(move || closing.incoming().for_each(drop));
            return server.redirect(path, &to);
        }
        Fails::CutShort => {
            *state.valid_path.lock().unwrap() = path.into();
            state.announced_len.store(1 << 20, Ordering::SeqCst);
        }
        Fails::Unavailable => state.expired_status.store(503, Ordering::SeqCst),
        Fails::TooMany => state.expired_status.store(429, Ordering::SeqCst),
    }
    server.url_for(path)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playlist_that_breaks_off_does_not_hide_the_others() {
    use Fails::{CutShort, TooMany, Unanswered, Unavailable};
    for how in [Unanswered, CutShort, Unavailable, TooMany] {
        let server = serve(ServerConfig::new(KIB)).await;
        let heights = [360, 480, 720, 1080];
        let mut formats = streams(&server, &heights.map(|height| (height, Served::Mp4)));
        formats[3].url = fail(&server, "/failing/index.m3u8", how);
        let dir = temp_dir(&format!("offers-one-fails-{how:?}"));
        let core = core_for(&dir, None, formats).await;

        // What jobs take that ask nobody.
        let qualities = [Quality::Best, Quality::UpTo(480), Quality::UpTo(720)];
        let mut unasked = Vec::new();
        for quality in &qualities[1..] {
            let link = format!("{}/watch/1", server.base);
            let request = AddRequest {
                format: Some(selector_for(quality)),
                ..AddRequest::new(link)
            };
            let id = core.add(request).await.unwrap();
            let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
            unasked.push(done.details.format.unwrap());
            core.remove(id, true).await.unwrap();
        }
        assert_eq!(unasked, ["480p mp4", "720p mp4"], "{how:?}");

        // The one that fails is what the first quality takes.
        let id = waiting(&core, &server).await;
        for look in 1..=2 {
            let told = told(&core, id, &qualities).await;
            let (taken, formats) = told.split_at(qualities.len());
            assert!(taken[0].1.is_err(), "{how:?}, look {look}");
            let can: Vec<_> = formats.iter().map(|(_, answer)| answer.is_ok()).collect();
            let labels = taken[1..].iter().map(|(_, answer)| match answer {
                Ok(pick) => pick.label.clone(),
                Err(why) => format!("{:?}", why.kind),
            });
            let labels: Vec<_> = labels.collect();
            if (how, look) == (TooMany, 1) {
                // Whoever says that it is too much is asked for nothing more.
                assert_eq!(can, [false, false, false, false, true]);
                continue;
            }
            assert_eq!(labels, unasked, "{how:?}, look {look}");
            // The first of them was taken by no quality.
            let is_read = how != TooMany;
            assert_eq!(can, [is_read, true, true, false, true], "{how:?}, {look}");
        }
        if how != TooMany {
            choices_agree(&core, &server, &qualities).await;
        }
        let choice = Choice::Formats(vec!["s480".into()]);
        core.choose(id, choice).await.unwrap();
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_that_fails_is_one_failure_however_many_tracks_it_has() {
    let server = serve(ServerConfig::new(KIB)).await;
    server.state.expired_status.store(503, Ordering::SeqCst);
    let missing = server.url_for("/missing.mpd");
    let mut formats: Vec<_> = (1..=4)
        .map(|n| {
            let id = n.to_string();
            track(&id, h264(&id, 700 + n, missing.clone()))
        })
        .collect();
    formats.extend(streams(&server, &[(360, Served::Mp4)]));
    let dir = temp_dir("offers-manifest");
    let core = core_for(&dir, None, formats).await;
    let id = waiting(&core, &server).await;
    let told = told(&core, id, &[]).await;
    let can = |name: &str| {
        let choice = Choice::Formats(vec![name.into()]);
        let (_, answer) = told.iter().find(|(told, _)| *told == choice).unwrap();
        answer.is_ok()
    };
    let names = ["dash-1", "dash-4", "s360", "240"];
    assert_eq!(names.map(can), [false, false, true, true]);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_video_is_offered_as_it_is() {
    let server = serve(ServerConfig::new(KIB)).await;
    server.add_body("/v.mp4", fixture("h264.mp4"), "\"file\"");
    let dir = temp_dir("offers-silent");
    let silent = h264("clip", 1080, server.url_for("/v.mp4"));
    let core = core_for(&dir, None, vec![silent]).await;
    let id = waiting(&core, &server).await;
    let qualities = [Quality::Best, Quality::Selector("ba".into())];
    let offers = core.offers(id, qualities.to_vec()).await.unwrap();
    let Offers::Media {
        qualities: taken,
        formats,
        ..
    } = offers
    else {
        panic!("{offers:?}");
    };
    assert_eq!(words(&taken[0]), "clip = 1080p mp4, no sound");
    assert_eq!(words(&taken[1]), "Other");
    assert_eq!(formats[0].with_sound, None, "there is none");
    choices_agree(&core, &server, &qualities).await;

    // It can be asked for what can be read, while the job waits.
    let bad = core
        .offers(id, vec![Quality::Selector("best[".into())])
        .await;
    assert!(matches!(bad, Err(CoreError::InvalidFormat(_))), "{bad:?}");
    assert!(waits(&job(&core, id).await));
    core.choose(id, Choice::Selector("b".into())).await.unwrap();
    let late = core.offers(id, Vec::new()).await;
    assert!(matches!(late, Err(CoreError::NotAllowed(_))), "{late:?}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn of_a_broadcast_only_the_files_beside_it_are_offered() {
    let server = serve(ServerConfig::new(KIB)).await;
    let site = Site::new(|_| unreachable!("it has no answer yet"));
    let live = {
        let (stream, file) = (server.url_for("/live/index.m3u8"), server.url());
        move |url: &Url, has_file: bool| {
            let mut info = media(url, "Live", vec![hls("live", 720, stream.clone())]);
            info.is_live = true;
            if has_file {
                info.formats.push(mp4("trailer", 360, file.clone()));
            }
            Ok(Extraction::Media(Box::new(info)))
        }
    };
    let dir = temp_dir("offers-live");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();

    site.set({
        let live = live.clone();
        move |url| live(url, true)
    });
    let id = waiting(&core, &server).await;
    let kinds: Vec<_> = (told(&core, id, &[Quality::Best]).await.iter())
        .map(|(_, answer)| answer.as_ref().err().map(|why| why.kind))
        .collect();
    let live_now = Some(FailureKind::Unsupported);
    assert_eq!(kinds, [live_now, live_now, None]);
    choices_agree(&core, &server, &[Quality::Best]).await;

    // Where there is nothing else, nobody is asked.
    site.set(move |url| live(url, false));
    let request = AddRequest {
        ask: Ask::Always,
        ..AddRequest::new(format!("{}/watch/2", server.base))
    };
    let id = core.add(request).await.unwrap();
    expect_failure(&core, id, FailureKind::Unsupported).await;
    assert!(server.state.requests_to("/live/index.m3u8").is_empty());
    core.shutdown().await.unwrap();
}
