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

fn webm(mut format: Format, codec: &str) -> Format {
    format.ext = "webm".into();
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
        ("/v.webm", vec![1; 2000]),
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
        webm(h264("vp9", 2160, server.url_for("/v.webm")), "vp9"),
        webm(aac("opus", server.url_for("/a.webm")), "opus"),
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
            "vp9+aac = 2160p mp4"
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
            "vp9 = 2160p webm, no sound",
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
            ("vp9 = 2160p webm, no sound", Some(joined)),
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
