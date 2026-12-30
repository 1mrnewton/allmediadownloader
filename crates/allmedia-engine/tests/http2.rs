//! Downloads from servers with HTTP/2, where requests share a connection
//! unless something is done about it.

#![allow(clippy::unwrap_used)]

mod https;

use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_engine::{DownloadOptions, DownloadRequest, Engine, UrlSource};
use allmedia_net::{Net, NetConfig, NetError, RetryPolicy, SendOptions, Url};
use allmedia_testkit::{ServerConfig, body};
use http::Version;
use https::{Server, Speaks, serve};

const MIB: usize = 1024 * 1024;

fn net(server: &Server) -> Net {
    Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        trusted_certificates: vec![server.certificate.clone()],
        ..NetConfig::default()
    })
    .unwrap()
}

/// Downloads `path` on eight connections and compares it with the original.
async fn download(server: &Server, path: &str, original: &[u8]) {
    let options = DownloadOptions {
        max_retries: 0,
        ..DownloadOptions::default()
    };
    download_with(&net(server), options, server, path, original).await;
}

async fn download_with(
    net: &Net,
    options: DownloadOptions,
    server: &Server,
    path: &str,
    original: &[u8],
) {
    let name = format!("http2-{}.bin", server.base.port().unwrap());
    let dest = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let source = UrlSource::new(server.base.join(path).unwrap());
    let mut request = DownloadRequest::new(Arc::new(source), &dest);
    request.options = DownloadOptions {
        connections: 8,
        replace: true,
        ..options
    };
    let done = Engine::new(net.clone()).start(request).wait().await;
    let saved = std::fs::read(&dest);
    let _ = std::fs::remove_file(&dest);
    done.unwrap();
    assert!(saved.unwrap() == original, "another file");
}

#[tokio::test]
async fn each_range_has_a_connection_of_its_own() {
    let original = Arc::new(body(8 * MIB));
    let server = serve(Speaks::Both, original.clone()).await;
    // The server answers when all eight have asked, so they are all open at
    // the same time.
    download(&server, "/together/8/f", &original).await;

    let asked = server.state.asked();
    let (probe, ranges) = asked.split_first().unwrap();
    assert_eq!(probe.0, Version::HTTP_2);
    assert_eq!(ranges.len(), 8);
    assert!(ranges.iter().all(|r| r.0 == Version::HTTP_11), "{ranges:?}");
    let connections = server.state.connections.load(Ordering::SeqCst);
    println!("TCP connections: {connections}");
    assert_eq!(connections, 1 + 8);
}

/// What would happen if nothing was done about it.
#[tokio::test]
async fn requests_for_files_share_one_connection_otherwise() {
    for (options, connections) in [
        (SendOptions::new().file(), 1),
        (SendOptions::new().file_part(), 8),
    ] {
        let server = serve(Speaks::Both, Arc::new(body(1000))).await;
        let net = net(&server);
        let get = |range: &str| {
            let request = net.get(server.base.join("/together/8/f").unwrap());
            request.header("Range", range).build().unwrap()
        };
        // One connection is open already, as after a probe.
        let probe = net.send_with(get("bytes=0-0"), &options).await.unwrap();
        probe.bytes().await.unwrap();
        let mut asked = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let (net, request, options) = (net.clone(), get("bytes=0-99"), options.clone());
            asked.spawn(async move { net.send_with(request, &options).await.unwrap() });
        }
        // All held until all are here.
        assert_eq!(asked.join_all().await.len(), 8);
        assert_eq!(server.state.connections.load(Ordering::SeqCst), connections);
    }
}

#[tokio::test]
async fn a_server_with_http2_only_is_downloaded_from() {
    for speaks in [
        Speaks::Http2,
        Speaks::Http2OrHangsUp,
        Speaks::Http2OrSays505,
    ] {
        let original = Arc::new(body(8 * MIB));
        let server = serve(speaks, original.clone()).await;
        download(&server, "/f", &original).await;
        let asked = server.state.asked();
        assert!(asked.iter().all(|r| r.0 == Version::HTTP_2));

        // It is asked with HTTP/1.1 once, and not again.
        let net = net(&server);
        let before = server.state.connections.load(Ordering::SeqCst);
        for _ in 0..5 {
            let request = net.get(server.base.clone()).build().unwrap();
            let options = SendOptions::new().file_part();
            let reply = net.send_with(request, &options).await.unwrap();
            assert_eq!(reply.bytes().await.unwrap().len(), original.len());
        }
        let connections = server.state.connections.load(Ordering::SeqCst) - before;
        assert_eq!(connections, 2);
    }
}

/// One connection that fails says nothing about the server, and no download may
/// pay for it for long.
#[tokio::test]
async fn one_dropped_connection_does_not_take_the_others_from_a_server() {
    let original = Arc::new(body(8 * MIB));
    // The probe's is the first. Of the parts, the first, one in the middle and
    // the last are dropped.
    for after in [1, 4, 8] {
        let server = serve(Speaks::Both, original.clone()).await;
        server.state.hang_up_after.store(after, Ordering::SeqCst);
        let net = net(&server);
        let options = DownloadOptions {
            max_retries: 0,
            ..DownloadOptions::default()
        };
        let by_version = async |path: &str| {
            server.state.asked.lock().unwrap().clear();
            download_with(&net, options.clone(), &server, path, &original).await;
            let asked = server.state.asked();
            let http1 = asked.iter().filter(|r| r.0 == Version::HTTP_11).count();
            (http1, asked.len() - http1)
        };
        // The part it was for came over the connection of the probe.
        assert_eq!(by_version("/together/8/a").await, (7, 1 + 1));
        assert_eq!(server.state.refused.load(Ordering::SeqCst), 1);
        assert_eq!(by_version("/together/8/b").await, (8, 1));
    }
}

/// The connection that brought the page with the link is the only one there is.
/// It must be the one that brings the file, too.
#[tokio::test]
async fn a_server_with_http1_only_that_allows_one_connection_is_downloaded_from() {
    let original = Arc::new(body(8 * MIB));
    let server = serve(Speaks::Http1, original.clone()).await;
    server.state.most_open.store(1, Ordering::SeqCst);
    let net = net(&server);
    let get = |range: &str| {
        let request = net.get(server.base.clone());
        request.header("Range", range).build().unwrap()
    };
    for options in [
        SendOptions::new(),
        SendOptions::new().file(),
        SendOptions::new().file_part(),
    ] {
        let reply = net.send_with(get("bytes=0-0"), &options).await.unwrap();
        assert_eq!(reply.bytes().await.unwrap().len(), 1);
    }
    assert_eq!(server.state.refused.load(Ordering::SeqCst), 0);

    // Eight want one. Those it has no room for are turned away until there is.
    let options = DownloadOptions {
        max_retries: 500,
        retry_delay: Duration::from_millis(5),
        ..DownloadOptions::default()
    };
    download_with(&net, options, &server, "/f", &original).await;
}

#[tokio::test]
async fn a_step_that_is_not_https_is_refused_before_it_is_sent() {
    let plain = allmedia_testkit::serve(ServerConfig::new(1000)).await;
    let server = serve(Speaks::Both, Arc::new(body(1000))).await;
    let net = net(&server);
    let get = |link: Url| net.get(link).build().unwrap();
    let options = SendOptions::new().https_only();

    // Through plain http and back to https.
    let back = plain.redirect("/back", server.base.as_str());
    let link = server.base.join(&format!("/to/{back}")).unwrap();
    let err = net.send_any_with(get(link.clone()), &options).await;
    assert!(
        matches!(&err, Err(NetError::NotHttps { url }) if *url == back),
        "{err:?}"
    );
    assert_eq!(plain.state.requests.load(Ordering::SeqCst), 0);
    assert_eq!(server.state.asked().len(), 1);

    // It works without the option, and with it where every step is https.
    net.send(get(link)).await.unwrap();
    assert_eq!(plain.state.requests.load(Ordering::SeqCst), 1);
    let link = server.base.join(&format!("/to/{}", server.base)).unwrap();
    net.send_with(get(link), &options).await.unwrap();
}
