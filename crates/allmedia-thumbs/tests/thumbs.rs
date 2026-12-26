//! From a link to a file, against servers on this machine.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

mod common;

use std::{fs, pin::pin, time::Duration};

use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages_logged};
use allmedia_thumbs::{Error, Format, Limits, ThumbRequest, Thumbs};
use tokio::time::timeout;

use common::*;

/// For what must not happen: how long to look. A slow machine sees less, and
/// finds no fault that is not there.
const SHORT: Duration = Duration::from_millis(100);

#[tokio::test]
async fn every_format_arrives_with_its_size() {
    let files = [
        ("/a", JPEG, Format::Jpeg, (48, 27)),
        ("/b", PNG, Format::Png, (33, 17)),
        ("/c", LOSSY, Format::WebP, (40, 30)),
        ("/d", LOSSLESS, Format::WebP, (21, 35)),
        ("/e", EXTENDED, Format::WebP, (37, 23)),
        ("/f", GIF, Format::Gif, (64, 36)),
    ];
    // All of them are said to be JPEG. The bytes decide.
    let pages = files.map(|(path, file, ..)| picture(path, file));
    let server = serve_pages_logged(pages.into()).await;
    let folder = TempFolder::new("formats");
    let thumbs = folder.thumbs(Limits::default());
    for (path, file, format, size) in files {
        let request = local(&format!("{}{path}", server.base));
        let thumb = soon(thumbs.get(request)).await.unwrap().unwrap();
        assert_eq!(thumb.format, format, "{path}");
        assert_eq!((thumb.width, thumb.height), size, "{path}");
        assert_eq!(thumb.path.extension().unwrap(), format.extension());
        assert_eq!(fs::read(&thumb.path).unwrap(), file, "{path}");
    }
    let asked = server.request_log.lock().unwrap();
    let accept = asked[0].header("accept").unwrap();
    assert!(!accept.contains("avif") && !accept.contains('*'));
}

/// `PNG` with other sides in its header.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut png = PNG.to_vec();
    png[16..20].copy_from_slice(&width.to_be_bytes());
    png[20..24].copy_from_slice(&height.to_be_bytes());
    png
}

#[tokio::test]
async fn what_is_no_fit_picture_is_refused_and_not_asked_for_again() {
    let mut large = PNG.to_vec();
    large.resize(3 * 1024 * 1024, 0);
    let mut many_frames = b"GIF89a\xe8\x03\xe8\x03\0\0\0".to_vec();
    for _ in 0..17 {
        many_frames.extend_from_slice(b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0");
    }
    many_frames.push(b';');
    let refused: [(&str, Vec<u8>); 10] = [
        ("/html", b"<!doctype html><p>Not found".to_vec()),
        (
            "/svg",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec(),
        ),
        ("/avif", b"\0\0\0\x1cftypavif\0\0\0\0avifmif1".to_vec()),
        ("/empty", Vec::new()),
        ("/short", PNG[..20].to_vec()),
        ("/large", large),
        ("/huge", png(60_000, 60_000)),
        ("/wide", png(4097, 1)),
        ("/points", png(4000, 4001)),
        ("/frames", many_frames),
    ];
    let mut pages: Vec<Page> = refused
        .iter()
        .map(|(path, body)| Page::new(path, "image/png", body.clone()))
        .collect();
    pages.push(Page::new("/most", "image/png", png(4000, 4000)));
    let server = serve_pages_logged(pages).await;
    let folder = TempFolder::new("refused");
    let thumbs = folder.thumbs(Limits::default());
    for (path, _) in &refused {
        let request = local(&format!("{}{path}", server.base));
        for _ in 0..3 {
            let answer = soon(thumbs.get(request.clone())).await;
            assert!(matches!(answer, Ok(None)), "{path}: {answer:?}");
        }
        assert_eq!(server.requests_to(path).len(), 1, "{path}");
    }
    assert_eq!(folder.names().len(), 0);

    let most = soon(thumbs.get(local(&format!("{}/most", server.base)))).await;
    assert_eq!(most.unwrap().unwrap().width, 4000);
}

#[tokio::test]
async fn a_body_without_end_is_left_after_two_megabytes() {
    let server = OddServer::start(Odd::Endless(PNG)).await;
    let folder = TempFolder::new("endless");
    let thumbs = folder.thumbs(Limits::default());
    let answer = soon(thumbs.get(local(&server.base))).await;
    assert!(matches!(answer, Ok(None)), "{answer:?}");
    server.hung_up().await;
    // What was read, and what the two ends of the connection hold.
    assert!(server.sent() < 32 * 1024 * 1024, "{}", server.sent());
    assert_eq!(folder.names().len(), 0);
}

#[tokio::test]
async fn a_page_is_left_after_its_first_bytes() {
    let server = OddServer::start(Odd::Endless(b"<!doctype html><html>")).await;
    let folder = TempFolder::new("page");
    // Only the kind of file can end this before the time is over.
    let thumbs = folder.thumbs(Limits {
        file_bytes: usize::MAX,
        ..Limits::default()
    });
    let answer = soon(thumbs.get(local(&server.base))).await;
    assert!(matches!(answer, Ok(None)), "{answer:?}");
    server.hung_up().await;
    assert!(server.sent() < 32 * 1024 * 1024, "{}", server.sent());
}

#[tokio::test]
async fn a_server_that_takes_its_time_is_left() {
    let folder = TempFolder::new("slow");
    let thumbs = folder.thumbs(Limits {
        time: Duration::from_millis(500),
        ..Limits::default()
    });
    // The whole picture would take almost two minutes, and `soon` allows one.
    for odd in [Odd::Drip(PNG), Odd::Silent] {
        let server = OddServer::start(odd).await;
        for _ in 0..2 {
            let answer = soon(thumbs.get(local(&server.base))).await;
            assert!(matches!(answer, Ok(None)), "{answer:?}");
        }
        // On a very busy machine the time can be over before there is one.
        assert!(server.count() <= 1);
    }
}

#[tokio::test]
async fn twenty_calls_make_one_request() {
    let server = OddServer::start(Odd::Held(PNG)).await;
    let folder = TempFolder::new("twenty");
    let thumbs = folder.thumbs(Limits::default());
    let calls: Vec<_> = (0..20)
        .map(|n| {
            let thumbs = thumbs.clone();
            // The part behind `#` is no other link.
            let request = local(&format!("{}/a.png#{n}", server.base));
            tokio::spawn(async move { thumbs.get(request).await })
        })
        .collect();
    server.asked().await;
    server.release();
    let mut answers = Vec::new();
    for call in calls {
        answers.push(soon(call).await.unwrap().unwrap().unwrap());
    }
    assert!(answers.iter().all(|thumb| *thumb == answers[0]));
    assert_eq!(server.count(), 1);
    assert_eq!(folder.names().len(), 1);
}

#[tokio::test]
async fn a_host_is_asked_for_two_pictures_at_once() {
    let server = OddServer::start(Odd::Held(PNG)).await;
    let folder = TempFolder::new("slots");
    let thumbs = folder.thumbs(Limits::default());
    let calls: Vec<_> = (0..6)
        .map(|n| {
            let thumbs = thumbs.clone();
            let request = local(&format!("{}/{n}.png", server.base));
            tokio::spawn(async move { thumbs.get(request).await })
        })
        .collect();
    for released in 0..6 {
        server.asked().await;
        assert!(server.count() <= released + 2, "{}", server.count());
        if released > 0 {
            server.release();
        }
    }
    server.release();
    for call in calls {
        assert!(soon(call).await.unwrap().unwrap().is_some());
    }
}

#[tokio::test]
async fn a_host_full_of_downloads_is_waited_for() {
    let server = serve_pages_logged(vec![picture("/a.jpg", JPEG)]).await;
    let request = local(&format!("{}/a.jpg", server.base));
    let net = Net::new(&NetConfig::default()).unwrap();
    let mut downloads = Vec::new();
    for _ in 0..net.limiter().max_per_host() {
        downloads.push(net.limiter().acquire(&request.url).await.unwrap());
    }

    // The wait does not count as time that the server took.
    let folder = TempFolder::new("full");
    let no_time = Limits {
        time: Duration::ZERO,
        ..Limits::default()
    };
    let thumbs = Thumbs::new(net.clone(), folder.path(), no_time).unwrap();
    let answer = timeout(SHORT, thumbs.get(request.clone())).await;
    assert!(answer.is_err(), "{answer:?}");

    // Nor does it hold up the pictures of other hosts.
    let one_at_once = Limits {
        at_once: 1,
        ..Limits::default()
    };
    let thumbs = Thumbs::new(net, folder.path(), one_at_once).unwrap();
    let mut waiting = pin!(thumbs.get(request));
    assert!(timeout(SHORT, &mut waiting).await.is_err());
    let other = serve_pages_logged(vec![picture("/b.jpg", JPEG)]).await;
    let other = format!("{}/b.jpg", other.base).replace("127.0.0.1", "localhost");
    assert!(soon(thumbs.get(local(&other))).await.unwrap().is_some());

    assert_eq!(asked(&server), 0);
    downloads.pop();
    assert!(soon(waiting).await.unwrap().is_some());
    assert_eq!(asked(&server), 1);
}

#[tokio::test]
async fn if_the_first_caller_goes_the_next_one_takes_over() {
    let server = OddServer::start(Odd::Held(PNG)).await;
    let folder = TempFolder::new("takeover");
    let thumbs = folder.thumbs(Limits::default());
    let request = local(&server.base);
    let call = || {
        let (thumbs, request) = (thumbs.clone(), request.clone());
        tokio::spawn(async move { thumbs.get(request).await })
    };
    let first = call();
    server.asked().await;
    let second = call();
    first.abort();
    server.asked().await;
    // One for the connection that was given up, if that still counts.
    server.release();
    server.release();
    assert!(soon(second).await.unwrap().unwrap().is_some());
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn a_second_start_finds_the_file_without_a_request() {
    let server = serve_pages_logged(vec![picture("/a.jpg", JPEG)]).await;
    let folder = TempFolder::new("second");
    let request = local(&format!("{}/a.jpg", server.base));
    let thumbs = folder.thumbs(Limits::default());
    assert_eq!(thumbs.cached(&request.url), None);
    let thumb = soon(thumbs.get(request.clone())).await.unwrap().unwrap();
    drop(thumbs);

    let thumbs = folder.thumbs(Limits::default());
    assert_eq!(thumbs.cached(&request.url).as_ref(), Some(&thumb));
    let again = soon(thumbs.get(request.clone())).await.unwrap();
    assert_eq!(again.as_ref(), Some(&thumb));
    assert_eq!(asked(&server), 1);

    // A file that went is fetched again.
    fs::remove_file(&thumb.path).unwrap();
    assert_eq!(thumbs.cached(&request.url), None);
    let again = soon(thumbs.get(request)).await.unwrap();
    assert_eq!(again, Some(thumb));
    assert_eq!(asked(&server), 2);
}

#[tokio::test]
async fn past_the_cap_the_oldest_go() {
    let paths: Vec<String> = (0..6).map(|n| format!("/{n}.jpg")).collect();
    let pages = paths.iter().map(|path| picture(path, JPEG)).collect();
    let server = serve_pages_logged(pages).await;
    let folder = TempFolder::new("cap");
    let thumbs = folder.thumbs(Limits {
        folder_bytes: 3 * JPEG.len() as u64,
        ..Limits::default()
    });
    let requests: Vec<ThumbRequest> = paths
        .iter()
        .map(|path| local(&format!("{}{path}", server.base)))
        .collect();
    for request in &requests[..5] {
        soon(thumbs.get(request.clone())).await.unwrap().unwrap();
        // Shown all the time.
        assert!(thumbs.cached(&requests[0].url).is_some());
    }
    soon(thumbs.get(requests[5].clone())).await.unwrap();
    let there: Vec<bool> = requests
        .iter()
        .map(|request| thumbs.cached(&request.url).is_some())
        .collect();
    assert_eq!(there, [true, false, false, false, true, true]);
    assert_eq!(folder.names().len(), 3);

    // The same for a folder that became too large behind our back.
    fs::copy(
        thumbs.cached(&requests[0].url).unwrap().path,
        folder.path().join(format!("{}-48x27.jpg", "0".repeat(64))),
    )
    .unwrap();
    soon(thumbs.trim()).await.unwrap();
    assert_eq!(folder.names().len(), 3);

    soon(thumbs.clear()).await.unwrap();
    assert_eq!(folder.names().len(), 0);
    assert_eq!(thumbs.cached(&requests[0].url), None);
}

#[tokio::test]
async fn no_link_is_written_to_the_disk() {
    let path = "/private-holiday.jpg?token=hunter2";
    let server = serve_pages_logged(vec![picture(path, JPEG)]).await;
    let folder = TempFolder::new("secret");
    let thumbs = folder.thumbs(Limits::default());
    let request = local(&format!("{}{path}", server.base));
    let thumb = soon(thumbs.get(request)).await.unwrap().unwrap();
    assert_eq!(fs::read(&thumb.path).unwrap(), JPEG);
    let names = folder.names().join(" ");
    assert!(!names.contains("holiday") && !names.contains("hunter2"));
    assert!(!format!("{thumbs:?}").contains("hunter2"));
}

#[tokio::test]
async fn a_refusal_is_remembered_until_the_folder_is_cleared() {
    let server = serve_pages_logged(vec![
        Page::new("/500", "text/plain", "").with_status(500),
        Page::new("/206", "image/jpeg", JPEG).with_status(206),
    ])
    .await;
    let folder = TempFolder::new("remembered");
    let thumbs = folder.thumbs(Limits::default());
    for path in ["/404", "/500", "/206"] {
        let request = local(&format!("{}{path}", server.base));
        for _ in 0..5 {
            assert_eq!(soon(thumbs.get(request.clone())).await.unwrap(), None);
        }
        assert_eq!(server.requests_to(path).len(), 1, "{path}");
        soon(thumbs.clear()).await.unwrap();
        assert_eq!(soon(thumbs.get(request)).await.unwrap(), None);
        assert_eq!(server.requests_to(path).len(), 2, "{path}");
    }

    // When the time is over, the server is asked again: here at once.
    let thumbs = folder.thumbs(Limits {
        refused_for: Duration::ZERO,
        ..Limits::default()
    });
    for (path, requests) in [("/404", 3), ("/500", 5)] {
        for _ in 0..3 {
            let request = local(&format!("{}{path}", server.base));
            assert_eq!(soon(thumbs.get(request)).await.unwrap(), None);
        }
        assert_eq!(server.requests_to(path).len(), requests, "{path}");
    }
}

#[tokio::test]
async fn a_new_signature_does_not_inherit_the_refusal_of_the_old_one() {
    let signed = |by: &str| format!("/a.jpg?X-Amz-Credential=c&X-Amz-Signature={by}");
    let server = serve_pages_logged(vec![
        picture(&signed("old"), b"Request has expired").with_status(403),
        picture(&signed("new"), JPEG),
    ])
    .await;
    let old = local(&format!("{}{}", server.base, signed("old")));
    let new = local(&format!("{}{}", server.base, signed("new")));

    let folder = TempFolder::new("signed");
    let thumbs = folder.thumbs(Limits::default());
    for _ in 0..2 {
        assert_eq!(soon(thumbs.get(old.clone())).await.unwrap(), None);
    }
    assert_eq!(asked(&server), 1);
    let thumb = soon(thumbs.get(new.clone())).await.unwrap();
    assert!(thumb.is_some());
    // It is one picture, so the old link leads to the file as well.
    assert_eq!(soon(thumbs.get(old.clone())).await.unwrap(), thumb);
    assert_eq!(thumbs.cached(&old.url), thumb);
    assert_eq!(asked(&server), 2);
    assert_eq!(folder.names().len(), 1);

    // Nor do both share one request.
    let folder = TempFolder::new("signed-at-once");
    let thumbs = folder.thumbs(Limits::default());
    let both = async { tokio::join!(thumbs.get(old), thumbs.get(new)) };
    let (_, new) = soon(both).await;
    assert!(new.unwrap().is_some());
}

#[tokio::test]
async fn no_reply_is_an_error_and_not_a_missing_picture() {
    let folder = TempFolder::new("away");
    for failed_for in [Duration::ZERO, Duration::from_secs(3600)] {
        let server = OddServer::start(Odd::AwayAtFirst(JPEG)).await;
        let thumbs = folder.thumbs(Limits {
            failed_for,
            ..Limits::default()
        });
        let request = local(&server.base);
        let error = soon(thumbs.get(request.clone())).await.unwrap_err();
        assert!(matches!(error, Error::Network(_)), "{error:?}");
        // The server is back, which is seen when the time is over.
        let again = soon(thumbs.get(request)).await;
        assert_eq!(again.is_ok(), failed_for.is_zero(), "{again:?}");
        assert_eq!(server.count(), if failed_for.is_zero() { 2 } else { 1 });
    }
}

#[tokio::test]
async fn half_a_picture_is_not_kept() {
    for file in [PNG, JPEG, GIF, LOSSY, LOSSLESS, EXTENDED] {
        let server = OddServer::start(Odd::CutAtFirst(file)).await;
        let folder = TempFolder::new("half");
        // Not as long as for a file that is no picture at all.
        let thumbs = folder.thumbs(Limits {
            refused_for: Duration::ZERO,
            ..Limits::default()
        });
        let request = local(&server.base);
        assert_eq!(soon(thumbs.get(request.clone())).await.unwrap(), None);
        assert_eq!(folder.names().len(), 0);
        let thumb = soon(thumbs.get(request)).await.unwrap().unwrap();
        assert_eq!(fs::read(&thumb.path).unwrap(), file);
        assert_eq!(server.count(), 2);
    }
}

#[tokio::test]
async fn a_folder_that_can_not_be_written_is_an_error() {
    let server = serve_pages_logged(vec![picture("/a.jpg", JPEG)]).await;
    let folder = TempFolder::new("unwritable");
    let thumbs = folder.thumbs(Limits::default());
    fs::remove_dir(folder.path()).unwrap();
    fs::write(folder.path(), "a file").unwrap();
    let request = local(&format!("{}/a.jpg", server.base));
    for _ in 0..3 {
        let error = soon(thumbs.get(request.clone())).await.unwrap_err();
        assert!(matches!(error, Error::Folder(_)), "{error:?}");
    }
    // The site is not made to send it each time.
    assert_eq!(asked(&server), 1);
    fs::remove_file(folder.path()).unwrap();
}
