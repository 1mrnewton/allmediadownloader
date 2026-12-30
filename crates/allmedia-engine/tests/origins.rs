//! What belongs to a link's own origin and must not leave it, and files that
//! a server sends packed: the two ways in which a download could differ from
//! what the link's owner meant.

#![allow(clippy::unwrap_used)]

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use allmedia_engine::{
    DownloadOptions, DownloadRequest, Engine, Outcome, Packing, SourceRequest, UrlSource,
};
use allmedia_net::{
    HopHeaders, Net, NetConfig, RetryPolicy, Url,
    header::{COOKIE, HeaderMap},
};
use allmedia_testkit::{RequestRecord, Server, ServerConfig, serve};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

fn engine() -> Engine {
    let config = NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    Engine::new(Net::new(&config).unwrap())
}

/// A folder of its own per call, removed when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("origins-{}-{n}", std::process::id());
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    /// The names of the files in it.
    fn names(&self) -> Vec<String> {
        let files = std::fs::read_dir(&self.0).unwrap();
        let mut names: Vec<_> = files
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn request(source: SourceRequest, dest: PathBuf) -> DownloadRequest {
    let mut request = DownloadRequest::new(Arc::new(UrlSource(source)), dest);
    request.options = DownloadOptions {
        connections: 4,
        min_split: 64 * KIB as u64,
        write_buffer: 16 * KIB,
        retry_delay: Duration::from_millis(10),
        ..DownloadOptions::default()
    };
    request
}

// ---------------------------------------------------------------------------
// Headers
// ---------------------------------------------------------------------------

const GIVEN: [(&str, &str); 5] = [
    ("X-Token", "own-1"),
    ("Cookie", "own-2"),
    ("Referer", "https://site.example/own-3"),
    ("User-Agent", "own-4"),
    ("X-Client", "own-5"),
];

fn with_headers(link: &Url) -> SourceRequest {
    let mut link = link.clone();
    link.set_username("own-6").unwrap();
    GIVEN
        .iter()
        .fold(SourceRequest::new(link), |r, (k, v)| r.header(*k, *v))
}

fn log(server: &Server) -> Vec<RequestRecord> {
    server.state.request_log.lock().unwrap().clone()
}

fn has_all(asked: &RequestRecord) -> bool {
    GIVEN.iter().all(|(k, v)| asked.header(k) == Some(*v))
        && asked.header("authorization").is_some()
}

fn has_none(asked: &RequestRecord) -> bool {
    !format!("{asked:?}").contains("own-") && asked.header("authorization").is_none()
}

/// Downloads `link`, which leads to the file of `server`.
async fn download(link: &Url, server: &Server) {
    let folder = Folder::new();
    let dest = folder.0.join("f.bin");
    let handle = engine().start(request(with_headers(link), dest.clone()));
    handle.wait().await.unwrap();
    assert!(std::fs::read(dest).unwrap() == *server.body);
}

#[tokio::test]
async fn no_header_of_a_link_reaches_the_origin_it_redirects_to() {
    for ranges in [true, false] {
        let site = serve(ServerConfig::new(1)).await;
        let cdn = serve(ServerConfig {
            ranges,
            ..ServerConfig::new(MIB)
        })
        .await;
        // By way of a second link on the first server.
        let link = site.redirect("/second", cdn.url().as_str());
        let link = site.redirect("/first", link.as_str());
        download(&link, &cdn).await;

        let asked = log(&site);
        assert_eq!(asked.len(), 2, "only the probe goes through the redirects");
        assert!(asked.iter().all(has_all), "{asked:?}");
        let asked = log(&cdn);
        // The probe and the parts, more of them if one was split again.
        assert!(asked.len() >= if ranges { 1 + 4 } else { 1 + 1 });
        assert!(asked.iter().all(has_none), "{asked:?}");
    }
}

#[tokio::test]
async fn a_way_back_to_the_first_origin_does_not_bring_the_headers_back() {
    let site = serve(ServerConfig::new(MIB)).await;
    let other = serve(ServerConfig::new(1)).await;
    let link = other.redirect("/back", site.url().as_str());
    let link = site.redirect("/away", link.as_str());
    download(&link, &site).await;

    assert!(log(&other).iter().all(has_none));
    let asked = log(&site);
    let (first, rest) = asked.split_first().unwrap();
    assert!(has_all(first), "{first:?}");
    assert!(rest.len() > 4, "{rest:?}");
    assert!(rest.iter().all(has_none), "{rest:?}");
}

/// Such as the page's address, which an extractor sets as the `Referer` for
/// the host that has the video.
#[tokio::test]
async fn the_origin_the_headers_are_for_gets_them_with_every_request() {
    let site = serve(ServerConfig::new(MIB)).await;
    let link = site.redirect("/first", "/file.bin");
    for link in [link, site.url()] {
        site.state.request_log.lock().unwrap().clear();
        download(&link, &site).await;
        let asked = log(&site);
        assert!(asked.len() > 4 && asked.iter().all(has_all), "{asked:?}");
    }
}

/// A cookie that names the server it is for, by its port.
fn cookies() -> HopHeaders {
    HopHeaders::new(|url, _| {
        let cookie = format!("at={}", url.port().unwrap());
        HeaderMap::from_iter([(COOKIE, cookie.parse().unwrap())])
    })
}

#[tokio::test]
async fn every_request_gets_the_headers_made_for_its_link() {
    for ranges in [true, false] {
        let site = serve(ServerConfig {
            ranges,
            ..ServerConfig::new(MIB)
        })
        .await;
        let other = serve(ServerConfig::new(1)).await;
        let link = other.redirect("/back", site.url().as_str());
        let link = site.redirect("/away", link.as_str());
        let folder = Folder::new();
        // The link's own header stays on its origin, as ever.
        let source = SourceRequest::new(link)
            .header("X-Token", "own-1")
            .each_hop(cookies());
        let handle = engine().start(request(source, folder.0.join("f.bin")));
        handle.wait().await.unwrap();

        for (server, requests) in [(&other, 1), (&site, if ranges { 6 } else { 3 })] {
            let port = server.url().port().unwrap();
            let asked = log(server);
            assert!(asked.len() >= requests, "{asked:?}");
            for asked in asked {
                assert_eq!(asked.header("cookie"), Some(format!("at={port}").as_str()));
                assert_eq!(asked.header("x-token").is_some(), asked.path == "/away");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Packed files
// ---------------------------------------------------------------------------

/// Text that packs to a good half of its size, like a table does.
fn table(len: usize) -> Vec<u8> {
    let mut seed = 1u32;
    let mut text = Vec::with_capacity(len);
    while text.len() < len {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        text.extend_from_slice(format!("{},{}\n", seed >> 8, seed >> 20).as_bytes());
    }
    text.truncate(len);
    text
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    out.write_all(bytes).unwrap();
    out.finish().unwrap()
}

fn gunzip(path: &Path) -> Vec<u8> {
    let file = std::fs::File::open(path).unwrap();
    let mut out = Vec::new();
    let mut from = flate2::read::GzDecoder::new(file);
    from.read_to_end(&mut out).unwrap();
    out
}

/// A version from before packed files were kept as they are sent has saved
/// some of the file unpacked. Nothing in its state says so.
#[tokio::test]
async fn a_packed_file_from_an_older_version_starts_over() {
    let original = table(900 * KIB);
    let (server, link) = packing("/table.csv", "text/csv", &original, true).await;
    let total = gzip(&original).len();
    let folder = Folder::new();
    let dest = folder.0.join("table.csv");
    let mut part = original.clone();
    part.resize(total, 0);
    std::fs::write(folder.0.join("table.csv.part"), &part).unwrap();
    let state = format!(
        r#"{{"total":{total},"etag":"\"p\"","last_modified":null,
            "segments":[{{"start":0,"end":{},"downloaded":200000}}]}}"#,
        total - 1
    );
    let mut request = request(SourceRequest::new(link), dest);
    request.resume = Some(serde_json::from_str(&state).unwrap());

    let path = saved(engine().start(request).wait().await.unwrap());

    assert_eq!(folder.names(), ["table.csv.gz"]);
    assert!(gunzip(&path) == original);
    assert!(server.state.bytes_served.load(Ordering::SeqCst) >= total as u64);
}

/// A server that has `original` packed and sends it so, whatever it is asked.
async fn packing(path: &str, content_type: &str, original: &[u8], ranges: bool) -> (Server, Url) {
    let server = serve(ServerConfig {
        ranges,
        ..ServerConfig::new(1)
    })
    .await;
    let packed = gzip(original);
    assert!(packed.len() > 300 * KIB, "{} bytes", packed.len());
    server.add_body(path, packed, "\"p\"");
    server.set_header(path, "Content-Type", content_type);
    server.set_header(path, "Content-Encoding", "gzip");
    let link = server.url_for(path);
    (server, link)
}

/// Downloads `link` under the name `ask` with a pause in the middle, and
/// returns the file.
async fn with_a_pause(server: &Server, link: &Url, folder: &Folder, ask: &str) -> PathBuf {
    let engine = engine();
    let gate = server.hold(link.path(), 32 * KIB as u64);
    let request = request(SourceRequest::new(link.clone()), folder.0.join(ask));
    let handle = engine.start(request.clone());
    let ranges = server.state.ranges.load(Ordering::SeqCst);
    gate.holds(if ranges { 4 } else { 1 }).await;
    while handle.progress().downloaded == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    handle.pause();
    let Outcome::Paused(resume) = handle.wait().await.unwrap() else {
        panic!("it was held");
    };
    assert_eq!(resume.is_some(), ranges);
    if let Some(state) = &resume {
        assert!(state.downloaded() > 0);
    }
    gate.open();
    let handle = engine.start(DownloadRequest { resume, ..request });
    saved(handle.wait().await.unwrap())
}

fn saved(outcome: Outcome) -> PathBuf {
    match outcome {
        Outcome::Completed { path, .. } => path,
        paused => panic!("{paused:?}"),
    }
}

#[tokio::test]
async fn a_packed_file_is_saved_as_it_was_sent() {
    let original = table(900 * KIB);
    for ranges in [true, false] {
        for (path, content_type) in [
            ("/backup.tar.gz", "application/x-tar"),
            ("/backup.tgz", "application/octet-stream"),
        ] {
            let (server, link) = packing(path, content_type, &original, ranges).await;
            let source = SourceRequest::new(link.clone());
            let info = engine().probe(&UrlSource(source.clone())).await.unwrap();
            assert_eq!(format!("/{}", info.filename), path);
            assert_eq!(info.packed, None);

            let folder = Folder::new();
            let dest = folder.0.join(&info.filename);
            let handle = engine().start(request(source, dest.clone()));
            assert_eq!(saved(handle.wait().await.unwrap()), dest);
            assert!(gunzip(&dest) == original);
            std::fs::remove_file(&dest).unwrap();

            // The name the user gives it is the user's.
            let path = with_a_pause(&server, &link, &folder, "mine").await;
            assert_eq!(folder.names(), ["mine"]);
            assert!(gunzip(&path) == original);
        }
    }
}

#[tokio::test]
async fn a_file_the_server_packed_is_saved_under_a_name_that_says_so() {
    let original = table(900 * KIB);
    for ranges in [true, false] {
        let (server, link) = packing("/table.csv", "text/csv", &original, ranges).await;
        let source = SourceRequest::new(link.clone());
        let info = engine().probe(&UrlSource(source.clone())).await.unwrap();
        assert_eq!(info.filename, "table.csv.gz");
        assert_eq!(info.packed, Some(Packing::Gzip));

        // By the name from the server, and by one that knows nothing of it.
        for ask in ["table.csv.gz", "table.csv"] {
            let folder = Folder::new();
            let handle = engine().start(request(source.clone(), folder.0.join(ask)));
            let path = saved(handle.wait().await.unwrap());
            assert_eq!(folder.names(), ["table.csv.gz"]);
            assert!(gunzip(&path) == original);
        }
        let folder = Folder::new();
        let path = with_a_pause(&server, &link, &folder, "table.csv").await;
        assert_eq!(folder.names(), ["table.csv.gz"]);
        assert!(gunzip(&path) == original);

        // To replace `table.csv` is not to replace another file.
        let mut again = request(source, folder.0.join("table.csv"));
        again.options.replace = true;
        std::fs::write(&path, "mine").unwrap();
        let second = saved(engine().start(again).wait().await.unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
        assert!(second != path && gunzip(&second) == original);
    }
}

/// A server that packs every answer of at least `from` bytes anew, also each
/// range by itself, and calls the packing `name`. `Content-Range` counts the
/// bytes of the file, and no answer says how long it is. With an empty `name`,
/// the answers don't tell of the packing, but of their length. Returns the
/// link to its `/table.csv`.
async fn packing_each_answer(original: Arc<Vec<u8>>, from: usize, name: &'static str) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = format!("http://{}/table.csv", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let original = original.clone();
            tokio::spawn(async move {
                let mut asked = Vec::new();
                while !asked.ends_with(b"\r\n\r\n") {
                    match socket.read_buf(&mut asked).await {
                        Ok(n) if n > 0 => {}
                        _ => return,
                    }
                }
                let asked = String::from_utf8(asked).unwrap().to_ascii_lowercase();
                let range = asked
                    .lines()
                    .find_map(|line| line.strip_prefix("range: bytes="))
                    .and_then(|range| range.split_once('-'))
                    .map(|(from, to)| (from.parse().unwrap(), to.parse().unwrap()));
                let total = original.len();
                let (first, last): (usize, usize) = range.unwrap_or((0, total - 1));
                let mut head = match range {
                    Some(_) => {
                        format!("HTTP/1.1 206 -\r\nContent-Range: bytes {first}-{last}/{total}\r\n")
                    }
                    None => "HTTP/1.1 200 -\r\n".to_owned(),
                };
                let mut body = original[first..=last].to_vec();
                if body.len() >= from {
                    body = gzip(&body);
                    head.push_str(&match name {
                        "" => format!("Content-Length: {}\r\n", body.len()),
                        name => format!("Content-Encoding: {name}\r\n"),
                    });
                }
                head.push_str("Content-Type: text/csv\r\nConnection: close\r\n\r\n");
                // The client may have seen enough.
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    Url::parse(&link).unwrap()
}

#[tokio::test]
async fn a_server_that_packs_each_range_by_itself_damages_no_file() {
    let original = Arc::new(table(900 * KIB));
    let link = packing_each_answer(original.clone(), 0, "gzip").await;
    let source = SourceRequest::new(link);
    let info = engine().probe(&UrlSource(source.clone())).await.unwrap();
    assert_eq!((info.ranges, info.total), (false, None));
    assert_eq!(info.filename, "table.csv.gz");
    let folder = Folder::new();
    let handle = engine().start(request(source, folder.0.join("table.csv")));
    let path = saved(handle.wait().await.unwrap());
    assert_eq!(folder.names(), ["table.csv.gz"]);
    assert!(gunzip(&path) == *original);

    // No ending can say what nobody knows, so what is saved is the file in one
    // piece, as the server sent it.
    for name in ["weird", ""] {
        let link = packing_each_answer(original.clone(), 0, name).await;
        let source = SourceRequest::new(link);
        let info = engine().probe(&UrlSource(source.clone())).await.unwrap();
        assert_eq!((info.ranges, info.packed), (false, None), "{name:?}");
        let folder = Folder::new();
        let handle = engine().start(request(source, folder.0.join("table.csv")));
        let path = saved(handle.wait().await.unwrap());
        assert_eq!(folder.names(), ["table.csv"]);
        assert!(gunzip(&path) == *original, "{name:?}");
    }

    // One that sends a single byte as it is shows it only later.
    for (name, why) in [
        ("gzip", "packs each part"),
        ("weird", "packs each part"),
        ("", "isn't as long as it says"),
    ] {
        let link = packing_each_answer(original.clone(), 100, name).await;
        let folder = Folder::new();
        let mut request = request(SourceRequest::new(link), folder.0.join("table.csv"));
        request.options.max_retries = 1;
        let error = engine().start(request).wait().await.unwrap_err();
        assert!(error.to_string().contains(why), "{error}");
        assert!(!folder.0.join("table.csv").exists());
    }
}
