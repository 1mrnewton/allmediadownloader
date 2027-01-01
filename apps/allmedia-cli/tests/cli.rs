//! End-to-end tests: the `amd` binary, run as a process against local
//! servers. Its data, downloads, home and working folder are all inside the
//! build's output, so nothing else on the machine is touched.

#![allow(clippy::unwrap_used)]

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use allmedia_testkit::{Gate, Page, Server, ServerConfig, serve, serve_pages, serve_pages_logged};

#[path = "cli/torrents.rs"]
mod torrents;

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// One test's folder: `data`, `out`, `home` and `cwd`. Deleted when the test
/// passes, kept for a look when it fails.
struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["out", "home", "cwd"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        Self(dir)
    }

    fn path(&self, sub: &str) -> PathBuf {
        self.0.join(sub)
    }

    fn command<A: AsRef<OsStr>>(&self, args: &[A]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_amd"));
        c.args(args)
            .current_dir(self.path("cwd"))
            .env("HOME", self.path("home"))
            .env("USERPROFILE", self.path("home"))
            .env("ALLMEDIA_DATA_DIR", self.path("data"))
            .env("ALLMEDIA_DOWNLOAD_DIR", self.path("out"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn run<A: AsRef<OsStr>>(&self, args: &[A]) -> Ran {
        finish(self.command(args).spawn().unwrap())
    }

    /// The log, or nothing if there is none.
    fn log(&self) -> String {
        std::fs::read_to_string(self.path("data/logs/amd.log")).unwrap_or_default()
    }

    /// Every file under `sub`, as paths relative to it, sorted. Not the log,
    /// which every run writes to.
    fn files(&self, sub: &str) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, root, found);
                } else {
                    let path = path.strip_prefix(root).unwrap();
                    found.push(path.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let root = self.path(sub);
        let mut found = Vec::new();
        walk(&root, &root, &mut found);
        found.retain(|f| !f.ends_with("logs/amd.log"));
        found.sort();
        found
    }

    /// The databases of unfinished downloads.
    fn databases(&self) -> Vec<String> {
        let mut files = self.files("data");
        files.retain(|f| f.ends_with(".sqlite3"));
        files
    }

    /// Runs a command whose folder is away still, `gone` as it is told: it does
    /// nothing, and says how to start over. Returns what it says before that.
    #[cfg(unix)]
    #[track_caller]
    fn waits(&self, args: &[&str], gone: &str) -> String {
        let record = self.path("data").join(&self.databases()[0]);
        let ran = self.run(args).fails_with("");
        let (_, words) = (ran.err)
            .split_once(&format!("error: the {gone}\n"))
            .expect(&ran.err);
        let end = format!(", delete {}.\n", record.display());
        let words = words.strip_suffix(&end).expect(&ran.err);
        assert!(record.exists());
        words.to_owned()
    }

    /// Does what such a command says.
    #[cfg(unix)]
    fn delete_record(&self) {
        let record = self.path("data").join(&self.databases()[0]);
        std::fs::remove_file(record).unwrap();
    }

    /// Replaces the database of the only unfinished download with an empty
    /// one that takes a new download but no change to it, as on a disk that
    /// runs full meanwhile. It fails with the words SQLite has for that.
    /// Returns what is said about the disk.
    fn fill_disk(&self) -> String {
        let database = self.path("data").join(&self.databases()[0]);
        let full = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/allmedia-core/tests/fixtures/refuses-changes.sqlite3");
        std::fs::copy(full, database).unwrap();
        format!("the disk with {} is full", self.records())
    }

    /// The folder of the databases, as messages name it.
    fn records(&self) -> String {
        self.path("data").join("cli").display().to_string()
    }
}

/// The first words of a command that asks a server, as a line.
const LOOKING: &str = "Looking at the link…\n";

/// Waits for the process, at most a minute.
fn finish(mut child: Child) -> Ran {
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("amd didn't end: {:?}", child.wait_with_output());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    Ran {
        code: status.code(),
        out: String::from_utf8(stdout).unwrap(),
        err: String::from_utf8(stderr).unwrap(),
    }
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl Ran {
    #[track_caller]
    fn ok(self) -> Self {
        assert_eq!(
            self.code,
            Some(0),
            "stdout: {}\nstderr: {}",
            self.out,
            self.err
        );
        self
    }

    /// Exit code 1 and an error that contains `text`.
    #[track_caller]
    fn fails_with(self, text: &str) -> Self {
        self.refuses(1, text)
    }

    /// Exit code 2, for a command line that is wrong, and an error that
    /// contains `text`.
    #[track_caller]
    fn refused_with(self, text: &str) -> Self {
        self.refuses(2, text)
    }

    /// Stopped by Ctrl-C, which is no error.
    #[cfg(unix)]
    #[track_caller]
    fn stopped(self) -> Self {
        assert_eq!(self.code, Some(130), "stderr: {}", self.err);
        assert!(!self.err.contains("error: "), "{}", self.err);
        self
    }

    #[track_caller]
    fn refuses(self, code: i32, text: &str) -> Self {
        assert_eq!(
            self.code,
            Some(code),
            "stdout: {}\nstderr: {}",
            self.out,
            self.err
        );
        assert!(
            self.err.contains("error: ") && self.err.contains(text),
            "expected {text:?} in: {}",
            self.err
        );
        self
    }
}

async fn page(html: String) -> String {
    let base = serve_pages(vec![Page::new("/watch", "text/html; charset=utf-8", html)]).await;
    format!("{base}/watch")
}

/// The first bytes of the ranges asked for since `from` (an earlier length
/// of the log), without the one-byte probes.
fn range_starts(server: &Server, from: usize) -> Vec<usize> {
    server.state.range_log.lock().unwrap()[from..]
        .iter()
        .filter(|r| *r != "bytes=0-0")
        .map(|r| {
            let (start, _) = r.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            start.parse().unwrap()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_downloads_its_video_not_itself() {
    let media = serve(ServerConfig::new(10)).await;
    let video = media.add_file("/v/clip.mp4", 700 * KIB, "\"m\"");
    let link = page(format!(
        "<title>A day at the beach</title><video src=\"{}\"></video>",
        media.url_for("/v/clip.mp4")
    ))
    .await;
    let sandbox = Sandbox::new("page");

    let dir = sandbox.path("videos");
    let ran = sandbox
        .run(&["get", &link, "-d", dir.to_str().unwrap()])
        .ok();
    assert!(ran.err.contains("Saved "), "{}", ran.err);
    assert_eq!(sandbox.files("videos"), ["A day at the beach.mp4"]);
    assert_eq!(
        std::fs::read(dir.join("A day at the beach.mp4")).unwrap(),
        *video
    );
    assert!(sandbox.files("data").is_empty(), "nothing left to resume");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_with_several_videos_is_refused_with_their_number() {
    let media = serve(ServerConfig::new(10)).await;
    let videos: String = (1..=3)
        .map(|n| {
            let path = format!("/v/clip-{n}.mp4");
            media.add_file(&path, 10 * KIB, "\"m\"");
            format!("<video src=\"{}\"></video>", media.url_for(&path))
        })
        .collect();
    let link = page(format!("<title>Three clips</title>{videos}")).await;
    let sandbox = Sandbox::new("several");

    // The page is what this test takes it for.
    let info = sandbox.run(&["info", &link]).ok();
    assert!(info.out.contains("entries:     3\n"), "{}", info.out);
    for extra in [&[][..], &["-o", "one.mp4"]] {
        let args = [&["get", link.as_str()], extra].concat();
        let ran = sandbox.run(&args).fails_with("this link holds 3 items\n");
        assert!(ran.err.contains("`amd info <link>`"), "{}", ran.err);
        assert!(ran.err.contains("`--items 1,3-5`"), "{}", ran.err);
        assert!(sandbox.files("").is_empty(), "{:?}", sandbox.files(""));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_format_selector_picks_the_other_format() {
    let media = serve(ServerConfig::new(10)).await;
    let mp4 = media.add_file("/clip.mp4", 100 * KIB, "\"a\"");
    let webm = media.add_file("/clip.webm", 90 * KIB, "\"b\"");
    let link = page(format!(
        "<title>Two</title><video><source src=\"{}\"><source src=\"{}\"></video>",
        media.url_for("/clip.mp4"),
        media.url_for("/clip.webm")
    ))
    .await;
    let sandbox = Sandbox::new("format");
    sandbox.run(&["get", &link, "-f", "b[ext=webm]"]).ok();
    sandbox.run(&["get", &link, "--format", "b[ext=mp4]"]).ok();
    assert_eq!(sandbox.files("out"), ["Two.mp4", "Two.webm"]);
    assert_eq!(std::fs::read(sandbox.path("out/Two.webm")).unwrap(), *webm);
    assert_eq!(std::fs::read(sandbox.path("out/Two.mp4")).unwrap(), *mp4);

    sandbox
        .run(&["get", &link, "-f", "b[height>9000]"])
        .fails_with("no format matches");
}

/// What comes behind the error when the page has no such format.
#[tokio::test(flavor = "multi_thread")]
async fn a_format_that_is_not_there_is_told_with_those_that_are() {
    const ALL: &str = ". `amd info <link>` lists them all.\n";
    let sandbox = Sandbox::new("no-such-format");
    let refused = |link: &str, format: &str, why: &str| {
        let ran = sandbox.run(&["get", link, "-f", format]).fails_with(why);
        assert_eq!(sandbox.files(""), [""; 0]);
        let (_, next) = ran.err.split_once(why).unwrap();
        next.strip_prefix('\n').unwrap().to_owned()
    };
    let no_match = "error: no format matches the chosen quality";
    let separate = "error: the video and its sound are separate here, and the chosen quality \
                    asks for one file with both";

    let (server, link) = dash_page().await;
    let whole = "The best that this link offers: -f dash-0+dash-2 (720p mp4), \
                 -f dash-1+dash-2 (180p mp4)";
    let sound = "The best that this link offers: -f dash-2 (audio m4a)";
    for (format, why, named) in [
        ("nosuch", no_match, whole),
        ("bv[height>9000]+ba", no_match, whole),
        ("b", separate, whole),
        ("ba[tbr>500]", no_match, sound),
    ] {
        let next = refused(&link, format, why);
        assert_eq!(next, format!("{named}{ALL}"), "{format}");
    }
    // Of a list nobody knows which item is meant.
    let args = ["get", &link, "--items", "1", "-f", "nosuch"];
    let ran = sandbox.run(&args).fails_with(no_match);
    let next = "\n`amd info <link>` lists the formats there are.\n";
    assert!(ran.err.ends_with(next), "{}", ran.err);

    // No more than three, and the sound is in the pictures.
    let mut list = "#EXTM3U\n".to_owned();
    for (rate, size) in [
        (900, "1280x720"),
        (300, "640x360"),
        (2000, "1920x1080"),
        (100, "320x180"),
    ] {
        list += &format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={rate}000,RESOLUTION={size},\
             CODECS=\"avc1.42c00a,mp4a.40.2\"\n{rate}.m3u8\n"
        );
        let one = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n1.ts\n#EXT-X-ENDLIST\n";
        server.add_body(&format!("/v/{rate}.m3u8"), one.into(), "\"list\"");
    }
    server.add_body("/v/all.m3u8", list.into(), "\"all\"");
    let link = server.url_for("/v/all.m3u8").to_string();
    let named = "The best that this link offers: -f hls-1080p-2000 (1080p mp4), \
                 -f hls-720p-900 (720p mp4), -f hls-360p-300 (360p mp4)";
    let next = refused(&link, "nosuch", no_match);
    assert_eq!(next, format!("{named}{ALL}"));
    for format in ["ba", "ba[tbr>50]"] {
        let next = refused(&link, format, no_match);
        assert_eq!(next, format!("It has no sound on its own. {named}{ALL}"));
    }

    let clips = (1..=2).map(|n| {
        server.add_file(&format!("/clip-{n}.mp4"), KIB, "\"c\"");
        let clip = server.url_for(&format!("/clip-{n}.mp4"));
        format!("<video src=\"{clip}\"></video>")
    });
    let link = page(format!("<title>Clips</title>{}", clips.collect::<String>())).await;
    let args = ["get", &link, "--items", "1-2", "-f", "nosuch"];
    let ran = sandbox.run(&args).fails_with("2 of 2 items failed: 1-2\n");
    let next = "\nWithout -f, each item is downloaded in the best quality that it has.\n";
    assert!(ran.err.ends_with(next), "{}", ran.err);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_selector_fails_before_any_request() {
    let server = serve(ServerConfig::new(10)).await;
    let sandbox = Sandbox::new("bad-format");
    sandbox
        .run(&["get", server.url().as_str(), "-f", "b[height"])
        .refused_with("invalid format selector");
    assert_eq!(server.state.requests.load(Ordering::SeqCst), 0);
    assert!(sandbox.files("").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_file_uses_all_connections_and_sends_the_headers() {
    let server = serve(ServerConfig {
        chunk_delay: Duration::from_millis(5),
        ..ServerConfig::new(16 * MIB)
    })
    .await;
    let sandbox = Sandbox::new("plain");
    let out = sandbox.path("deep/er/my file.bin");
    sandbox
        .run(&[
            "get",
            server.url().as_str(),
            "-c",
            "8",
            "-H",
            "X-Test: yes",
            "-o",
            out.to_str().unwrap(),
        ])
        .ok();
    assert_eq!(sandbox.files("deep"), ["er/my file.bin"]);
    assert_eq!(std::fs::read(&out).unwrap(), *server.body);
    let starts = range_starts(&server, 0);
    for connection in 0..8 {
        assert!(starts.contains(&(connection * 2 * MIB)), "{starts:?}");
    }
    let requests = server.state.requests_to("/file.bin");
    assert!(requests.iter().all(|r| r.header("x-test") == Some("yes")));
}

#[tokio::test(flavor = "multi_thread")]
async fn as_many_connections_as_asked_for_are_open_at_once() {
    let server = serve(ServerConfig {
        chunk_delay: Duration::from_millis(20),
        ..ServerConfig::new(40 * MIB)
    })
    .await;
    let sandbox = Sandbox::new("connections");
    let link = server.url();
    let args = ["get", link.as_str(), "-c", "32"];
    let child = sandbox.command(&args).spawn().unwrap();
    // With a limit of 16 it is a few more than that at most: when one follows
    // another, the server counts both for a moment.
    until("32 connections", || {
        server.state.max_active_on("/file.bin") >= 32
    })
    .await;
    finish(child).ok();
    assert_eq!(
        std::fs::read(sandbox.path("out/file.bin")).unwrap(),
        *server.body
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn headers_go_to_the_page_and_its_server_only() {
    let other = serve(ServerConfig::new(10)).await;
    other.add_file("/clip.mp4", 50 * KIB, "\"m\"");
    let site = serve_pages_logged(vec![
        Page::new(
            "/away",
            "text/html",
            format!(
                "<title>Away</title><video src=\"{}\"></video>",
                other.url_for("/clip.mp4")
            ),
        ),
        Page::new(
            "/home",
            "text/html",
            "<title>Home</title><video src=\"/clip.mp4\"></video>",
        ),
        Page::new("/clip.mp4", "video/mp4", vec![7; 9 * KIB]),
    ])
    .await;
    let sandbox = Sandbox::new("headers");
    for path in ["/away", "/home", "/clip.mp4"] {
        let link = format!("{}{path}", site.base);
        sandbox.run(&["info", &link, "-H", "Cookie: a=b"]).ok();
        sandbox.run(&["get", &link, "-H", "Cookie: a=b"]).ok();
    }
    assert_eq!(sandbox.files("out"), ["Away.mp4", "Home.mp4", "clip.mp4"]);
    let asked = site.request_log.lock().unwrap().clone();
    assert!(asked.iter().all(|r| r.header("cookie") == Some("a=b")));
    let elsewhere = other.state.requests_to("/clip.mp4");
    assert!(!elsewhere.is_empty());
    assert!(elsewhere.iter().all(|r| r.header("cookie").is_none()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_link_with_headers_is_not_saved_as_the_video() {
    let hls = "#EXTM3U\n#EXTINF:4,\na.ts\n#EXT-X-ENDLIST\n";
    let dash = r#"<MPD><Period><AdaptationSet mimeType="video/mp4"><Representation id="1">
        <BaseURL>1.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#;
    let site = serve_pages_logged(vec![
        Page::new("/live.m3u8", "application/vnd.apple.mpegurl", hls),
        Page::new("/text.m3u8", "text/plain", hls),
        Page::new("/play", "application/x-mpegURL", hls),
        Page::new("/dash.mpd", "application/dash+xml", dash),
    ])
    .await;
    let sandbox = Sandbox::new("stream-headers");
    let video = sandbox.path("out/video.mp4");
    for path in ["/live.m3u8", "/text.m3u8", "/play", "/dash.mpd"] {
        let link = format!("{}{path}", site.base);
        let get = ["get", &link, "-H", "Referer: https://x.test/"];
        let ways = [
            &get[..],
            &[&get[..], &["-o", video.to_str().unwrap()]].concat(),
            // The same answer as without the header.
            &["get", &link],
        ];
        // A missing segment is asked for again a few times, which takes a
        // while: all the ways for one stream will do.
        let ways = match path {
            "/live.m3u8" | "/dash.mpd" => &ways[..],
            _ => &ways[..1],
        };
        for &args in ways {
            let ran = sandbox.run(args);
            if path == "/dash.mpd" {
                // Its one file is missing, and asked for all the same.
                ran.fails_with("404");
            } else {
                // Its only segment is missing, and where there is no ffmpeg
                // nobody asks for it.
                assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.err);
                assert!(
                    ran.err.contains("segment") || ran.err.contains("ffmpeg"),
                    "{args:?}: {}",
                    ran.err
                );
            }
            assert!(sandbox.files("out").is_empty(), "{args:?}");
        }
    }
}

/// The folder with the DASH stream that allmedia-core keeps for its tests.
fn film() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/allmedia-core/tests/fixtures/dash")
}

/// That stream on a server of its own, and a page with a link to its manifest:
/// two pictures, 720 and 180 high, and one sound.
async fn dash_page() -> (Server, String) {
    let server = serve(ServerConfig::new(10)).await;
    for entry in std::fs::read_dir(film()).unwrap() {
        let entry = entry.unwrap();
        let path = format!("/film/{}", entry.file_name().to_str().unwrap());
        let body = std::fs::read(entry.path()).unwrap();
        server.add_body(&path, body, "\"piece\"");
    }
    let manifest = server.url_for("/film/film.mpd");
    let link = page(format!("<title>Bars</title><video src=\"{manifest}\">")).await;
    (server, link)
}

/// The height of the picture in an MP4 file, if it has one, and whether it
/// has sound. Both are read from the descriptions of its tracks.
fn tracks_in(file: &Path) -> (Option<u16>, bool) {
    let bytes = std::fs::read(file).unwrap();
    // The first box names kinds of files, and one of those is called `avc1`.
    let first = u32::from_be_bytes(bytes[..4].try_into().unwrap());
    let bytes = &bytes[first as usize..];
    let find = |name: &[u8]| bytes.windows(4).position(|four| four == name);
    let height = find(b"avc1").map(|at| u16::from_be_bytes([bytes[at + 30], bytes[at + 31]]));
    (height, find(b"mp4a").is_some())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dash_stream_becomes_one_file_in_the_quality_asked_for() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("dash");
    let ran = sandbox.run(&["info", &link]).ok();
    assert!(ran.out.contains("1280x720"), "{}", ran.out);
    assert!(ran.out.contains("dash"), "{}", ran.out);

    let file = sandbox.path("out/Bars.mp4");
    let smaller = "b[height<=360]/bv[height<=360]+ba";
    for (format, height, other) in [
        (None, 720, "/film/1-1.m4s"),
        (Some(smaller), 180, "/film/0-1.m4s"),
    ] {
        let mut args = vec!["get", &link];
        args.extend(format.iter().flat_map(|format| ["-f", format]));
        let before = server.state.requests_to(other).len();
        sandbox.run(&args).ok();
        assert_eq!(tracks_in(&file), (Some(height), true));
        assert_eq!(server.state.requests_to(other).len(), before);
        assert_eq!(sandbox.files(""), ["out/Bars.mp4"]);
        std::fs::remove_file(&file).unwrap();
    }
}

/// Changes the manifest of the stream on [`dash_page`].
fn change_manifest(server: &Server, change: impl Fn(&str) -> String) {
    let manifest = change(&std::fs::read_to_string(film().join("film.mpd")).unwrap());
    let tag = format!("\"{}\"", manifest.len());
    server.add_body("/film/film.mpd", manifest.into_bytes(), &tag);
}

/// The size is in the first line, before anything has been downloaded.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_and_its_sound_have_one_size_from_the_start() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("dash-size");
    let file = sandbox.path("out/Bars.mp4");
    // What the manifest says of the picture and of the sound.
    let (picture, sound) = (r#"bandwidth="34000""#, r#"bandwidth="32000""#);
    let is = |of: &'static str, bytes: u32| (of, format!("{of} FBContentLength=\"{bytes}\""));
    let picture_is = is(picture, 3 << 20);
    let sound_is = is(sound, 1 << 20);
    for (known, size) in [
        // Both by the 34 and the 32 kbit/s that two seconds have.
        (vec![], "about 16.1 KB"),
        (vec![&picture_is], "about 3.01 MB"),
        (vec![&picture_is, &sound_is], "4.00 MB"),
    ] {
        change_manifest(&server, |manifest| {
            let say = |text: String, (from, to): &&(&str, String)| text.replace(from, to);
            known.iter().fold(manifest.to_owned(), say)
        });
        let ran = sandbox.run(&["get", &link]).ok();
        let begin = format!("Downloading {} ({size})\n", file.display());
        assert!(ran.err.contains(&begin), "{size}: {}", ran.err);
        std::fs::remove_file(&file).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn info_says_which_item_of_a_page_is_which() {
    let html = r#"<title>Concert</title>
        <script type="application/ld+json">{"@type":"VideoObject","name":"Interview",
          "contentUrl":"/a/talk.mp4?key=tok3n","duration":"PT1M30S"}</script>
        <video src="/a/first%20act.mp4?key=tok3n"></video>
        <audio src="/a/all.mp3?key=tok3n"></audio>"#;
    let link = page(html.into()).await;
    let sandbox = Sandbox::new("info-items");
    let ran = sandbox.run(&["info", &link]).ok();
    let rows = "
  1  Interview    video  1:30
  2  Concert (2)  video        first act.mp4
  3  Concert (3)  sound        all.mp3
";
    assert!(ran.out.contains(rows), "{}", ran.out);
    let all = [ran.out, ran.err, sandbox.log()].concat();
    assert!(!all.contains("tok3n") && !all.contains('?'), "{all}");

    // Alike in all but their links, which the page gives no names to.
    let object = |file: &str| {
        format!(
            r#"{{"@type":"VideoObject","contentUrl":"/a/{file}?key=tok3n","duration":"PT1M30S"}}"#
        )
    };
    let objects = ["a.mp4", "b.mp4", "c.mp3"].map(object).join(",");
    let files = page(format!(
        r#"<title>Lecture</title><script type="application/ld+json">[{objects}]</script>"#
    ));
    let (server, _) = dash_page().await;
    let manifest = std::fs::read(film().join("film.mpd")).unwrap();
    let links = ["intro", "outro"].map(|name| {
        let path = &format!("/x/t/{name}.mpd?key=tok3n");
        server.add_body(path, manifest.clone(), "\"film\"");
        format!("<video src=\"{}\"></video>", server.url_for(path))
    });
    let streams = page(format!("<title>Lecture</title>{}", links.concat()));
    for (link, rows) in [
        (
            files.await,
            "
  1  Lecture (1)  video  1:30  a.mp4
  2  Lecture (2)  video  1:30  b.mp4
  3  Lecture (3)  sound  1:30  c.mp3
",
        ),
        (
            streams.await,
            "
  1  Lecture (1)  video  0:02  about 16.1 KB  intro.mpd
  2  Lecture (2)  video  0:02  about 16.1 KB  outro.mpd
",
        ),
    ] {
        let ran = sandbox.run(&["info", &link]).ok();
        assert!(ran.out.contains(rows), "{}", ran.out);
        assert!(!ran.out.contains("tok3n"), "{}", ran.out);
    }
}

/// The codecs of the stream on [`dash_page`], its larger picture first, and
/// some that only ffmpeg can put into a file.
const CODECS: [&str; 3] = ["avc1.640032", "avc1.640015", "mp4a.40.2"];
const ODD: [&str; 3] = ["mp4v.20.9", "mp4v.20.8", "opus"];

/// What a command says about a download that needs ffmpeg, before the advice.
const NEEDS_FFMPEG: &str =
    "this format needs ffmpeg to become one file, and there is none here that can be used";

/// Runs the command with no other ffmpeg than one in the folder `programs`,
/// where there is none if the test doesn't put it there.
fn without_ffmpeg(sandbox: &Sandbox, args: &[&str]) -> Ran {
    let mut command = sandbox.command(args);
    command.env("ALLMEDIA_FFMPEG_DIR", sandbox.path("programs"));
    finish(command.spawn().unwrap())
}

/// The `-f` that the advice names, with the words behind it.
fn named(text: &str) -> Option<(&str, &str)> {
    let (_, way) = text.split_once("Without ffmpeg, -f ")?;
    way.lines().next()?.split_once(' ')
}

#[tokio::test(flavor = "multi_thread")]
async fn a_format_that_needs_ffmpeg_is_refused_with_what_would_do() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("no-ffmpeg");
    let pieces = || {
        let asked = FILM.map(|name| server.state.requests_to(&format!("/film/{name}")).len());
        asked.iter().sum::<usize>()
    };
    // Which of the three are odd, the `-f` of the command, the one that is
    // named instead, and what comes of that: a picture so high, and sound.
    let whole = "(180p mp4) works.";
    let sound = "(audio m4a) gets the sound alone.";
    for (odd, asked, instead, made) in [
        // Nothing can be had.
        (&[0, 1, 2][..], None, None, (None, false)),
        (&[0, 1, 2], Some("dash-2"), None, (None, false)),
        // The other picture can.
        (
            &[0],
            Some("dash-0"),
            Some(("dash-1+dash-2", whole)),
            (Some(180), true),
        ),
        (
            &[0],
            Some("bv[height>200]+ba"),
            Some(("dash-1+dash-2", whole)),
            (Some(180), true),
        ),
        // The sound can, and its picture can't.
        (&[0, 1], None, Some(("dash-2", sound)), (None, true)),
    ] {
        change_manifest(&server, |manifest| {
            let say = |text: String, at: &usize| text.replace(CODECS[*at], ODD[*at]);
            odd.iter().fold(manifest.to_owned(), say)
        });
        let before = pieces();
        let mut args = vec!["get", &link];
        args.extend(asked.iter().flat_map(|format| ["-f", format]));
        let ran = without_ffmpeg(&sandbox, &args).fails_with(NEEDS_FFMPEG);
        // Whoever can have all of it without is not sent to get any.
        let is_enough = instead.is_some_and(|(_, words)| words.ends_with(" works."));
        let is_advised = ran.err.contains("\nInstall it with ");
        assert_eq!(is_advised, !is_enough, "{}", ran.err);
        assert_eq!(named(&ran.err), instead, "{}", ran.err);
        assert_eq!(ran.err.matches("-f ").count(), instead.iter().count());
        assert!(!ran.err.contains("another format"), "{}", ran.err);
        assert_eq!(pieces(), before, "nothing is downloaded for that");
        assert_eq!(sandbox.files(""), [""; 0]);

        if asked.is_none() {
            // `info` says the same.
            let info = without_ffmpeg(&sandbox, &["info", &link]).ok().out;
            let begin = "\nThis format needs ffmpeg to become one file, ";
            assert!(info.contains(begin), "{info}");
            assert_eq!(info.contains("\nInstall it with "), !is_enough, "{info}");
            assert_eq!(named(&info), instead, "{info}");
        }
        let Some((format, _)) = instead else {
            continue;
        };
        without_ffmpeg(&sandbox, &["get", &link, "-f", format]).ok();
        let files = sandbox.files("");
        let [file] = files.as_slice() else {
            panic!("{files:?}");
        };
        assert_eq!(tracks_in(&sandbox.path(file)), made);
        std::fs::remove_file(sandbox.path(file)).unwrap();
    }

    // As an item of a list it is told with the way to get it.
    let args = ["get", &link, "--items", "1"];
    let ran = without_ffmpeg(&sandbox, &args).fails_with("ffmpeg");
    assert!(ran.err.contains(NEEDS_FFMPEG), "{}", ran.err);
    assert!(ran.err.contains("\nInstall it with "), "{}", ran.err);
}

/// Adds a better sound with this codec to the stream on [`dash_page`]:
/// `dash-3`.
fn add_sound(server: &Server, codec: &str) {
    change_manifest(server, |manifest| {
        let from = manifest.rfind("<AdaptationSet").unwrap();
        let to = manifest.find("</Period>").unwrap();
        let other = manifest[from..to].replace(r#"id="2""#, r#"id="3""#);
        assert!(other.contains(CODECS[2]), "{other}");
        let other = other.replace(r#"bandwidth="32000""#, r#"bandwidth="96000""#);
        assert!(other.contains("96000"), "{other}");
        let other = other.replace(CODECS[2], codec);
        format!("{}{other}{}", &manifest[..to], &manifest[to..])
    });
}

/// Whoever asks for sound alone, in whatever words, is told of neither a film
/// nor a silent picture.
#[tokio::test(flavor = "multi_thread")]
async fn another_sound_is_named_for_one_that_needs_ffmpeg() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("other-sound");
    let refused = |format, instead| {
        let args = ["get", &link, "-f", format];
        let ran = without_ffmpeg(&sandbox, &args).fails_with(NEEDS_FFMPEG);
        assert_eq!(named(&ran.err), instead, "{format}: {}", ran.err);
    };
    add_sound(&server, ODD[2]);
    for format in ["dash-3", "ba[tbr>50]"] {
        refused(format, Some(("dash-2", "(audio m4a) works.")));
    }
    // The only sound, beside pictures that can be had.
    change_manifest(&server, |manifest| manifest.replace(CODECS[2], ODD[2]));
    for format in ["dash-2", "ba", "ba[tbr>20]"] {
        refused(format, None);
    }
}

/// The core would join each picture with the best sound, and the page doesn't
/// say what that one is. That it is AC-3 shows in its pieces. So the other
/// picture is named with the sound of which more is known.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_is_named_with_the_sound_that_is_sure() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("sure-sound");
    change_manifest(&server, |manifest| {
        let from = manifest.rfind("<AdaptationSet").unwrap();
        let to = manifest.find("</Period>").unwrap();
        let other = manifest[from..to].replace(r#"id="2""#, r#"id="3""#);
        let other = other.replace(r#"bandwidth="32000""#, r#"bandwidth="96000""#);
        let other = other.replace(&format!(r#" codecs="{}""#, CODECS[2]), "");
        assert!(!other.contains("codecs"), "{other}");
        format!("{}{other}{}", &manifest[..to], &manifest[to..])
    });
    let mut init = std::fs::read(film().join("init-2.m4s")).unwrap();
    let at = init.windows(4).position(|four| four == b"mp4a").unwrap();
    init[at..at + 4].copy_from_slice(b"ac-3");
    server.add_body("/film/init-3.m4s", init, "\"piece\"");
    for n in 1..=5 {
        let piece = std::fs::read(film().join(format!("2-{n}.m4s"))).unwrap();
        server.add_body(&format!("/film/3-{n}.m4s"), piece, "\"piece\"");
    }

    let ran = without_ffmpeg(&sandbox, &["get", &link]).fails_with(NEEDS_FFMPEG);
    let instead = Some(("dash-1+dash-2", "(180p mp4) works."));
    assert_eq!(named(&ran.err), instead, "{}", ran.err);
    // What is wrong with the first one is not on the page.
    assert!(ran.err.contains("\nInstall it with "), "{}", ran.err);
    without_ffmpeg(&sandbox, &["get", &link, "-f", "dash-1+dash-2"]).ok();
    assert_eq!(tracks_in(&sandbox.path("out/Bars.mp4")), (Some(180), true));
}

/// That only ffmpeg can put this sound, MP3, into a file shows in the pieces,
/// where the playlist does not say what is in them. The format that has just
/// failed is not advised, nor another one that may be no better.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_known_of_a_format_is_not_promised() {
    let server = serve(ServerConfig::new(KIB)).await;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/allmedia-media-cutlass/tests/fixtures/ts");
    for (name, fixture) in [("odd", "mp3"), ("odd-2", "mp3"), ("plain", "plain-0")] {
        let piece = std::fs::read(fixtures.join(format!("{fixture}.ts"))).unwrap();
        server.add_body(&format!("/v/{name}.ts"), piece, "\"piece\"");
        let list = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{name}.ts\n\
             #EXT-X-ENDLIST\n"
        );
        server.add_body(&format!("/v/{name}.m3u8"), list.into_bytes(), "\"list\"");
    }
    let said = ",CODECS=\"avc1.42c00a,mp4a.40.2\"";
    let master = |name: &str, qualities: [(&str, &str); 2]| {
        let [(better, by_better), (other, by_other)] = qualities;
        let text = format!(
            "#EXTM3U\n\
             #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=1280x720{by_better}\n{better}.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=640x360{by_other}\n{other}.m3u8\n"
        );
        server.add_body(&format!("/v/{name}.m3u8"), text.into_bytes(), "\"master\"");
    };
    master("silent", [("odd", ""), ("odd-2", "")]);
    master("half", [("odd", ""), ("plain", said)]);
    master("wrong", [("odd", said), ("plain", said)]);
    let pieces = || {
        let asked = ["odd", "odd-2", "plain"].map(|name| format!("/v/{name}.ts"));
        let asked = asked.map(|path| server.state.requests_to(&path).len());
        asked.iter().sum::<usize>()
    };
    for (index, (name, asked, instead)) in [
        ("odd", None, None),
        ("odd", Some("direct"), None),
        ("silent", None, None),
        ("silent", Some("hls-360p-300"), None),
        ("half", None, Some(("hls-360p-300", "(360p mp4) works."))),
        // It says of the one that failed what can't be so.
        ("wrong", None, None),
    ]
    .into_iter()
    .enumerate()
    {
        let sandbox = Sandbox::new(&format!("not-known-{index}"));
        let link = server.url_for(&format!("/v/{name}.m3u8")).to_string();
        let mut args = vec!["get", &link];
        args.extend(asked.iter().flat_map(|format| ["-f", format]));
        let before = pieces();
        // The second time goes on with what the first has left.
        for _ in 0..2 {
            let ran = without_ffmpeg(&sandbox, &args).fails_with(NEEDS_FFMPEG);
            assert!(ran.err.contains("\nInstall it with "), "{}", ran.err);
            assert!(ran.err.contains("\nProgress kept ("), "{}", ran.err);
            assert_eq!(named(&ran.err), instead, "{name}: {}", ran.err);
            let named = ran.err.matches("-f ").count();
            assert_eq!(named, instead.iter().count(), "{name}: {}", ran.err);
            assert_eq!(pieces(), before + 1);
        }
        let Some((format, _)) = instead else {
            continue;
        };
        without_ffmpeg(&sandbox, &["get", &link, "-f", format]).ok();
        assert_eq!(sandbox.files("out"), ["half.mp4"]);
        assert!(tracks_in(&sandbox.path("out/half.mp4")).1);
    }
}

/// Nobody makes a file of this sound alone, so nobody is sent to get ffmpeg
/// for it.
#[tokio::test(flavor = "multi_thread")]
async fn ffmpeg_is_not_advised_where_it_would_not_help() {
    const DOLBY: &str = "ec-3";
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("no-use-of-it");
    let refused = |format| {
        let args = ["get", &link, "-f", format];
        let why = "error: E-AC-3 sound can't be saved as a file of its own yet\n";
        let ran = without_ffmpeg(&sandbox, &args).fails_with(why);
        assert!(!ran.err.contains("ffmpeg"), "{}", ran.err);
    };
    add_sound(&server, DOLBY);
    refused("dash-3");
    // It is the only one, beside pictures that can be had and that can't.
    change_manifest(&server, |manifest| manifest.replace(CODECS[2], DOLBY));
    refused("ba");
    change_manifest(&server, |manifest| {
        let odd = [(CODECS[0], ODD[0]), (CODECS[1], ODD[1]), (CODECS[2], DOLBY)];
        let say = |text: String, (from, to)| text.replace(from, to);
        odd.into_iter().fold(manifest.to_owned(), say)
    });
    refused("ba");

    // A stream that doesn't say it, so that it shows in the pieces.
    let sound = "../../crates/allmedia-media-cutlass/tests/fixtures/ts/eac3-alone.ts";
    let sound = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(sound)).unwrap();
    server.add_body("/v/1.ts", sound, "\"piece\"");
    let list = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n1.ts\n\
        #EXT-X-ENDLIST\n";
    server.add_body("/v/sound.m3u8", list.into(), "\"list\"");
    let link = server.url_for("/v/sound.m3u8");
    let ran = without_ffmpeg(&sandbox, &["get", link.as_str()]).fails_with("E-AC-3");
    assert!(!ran.err.contains("ffmpeg"), "{}", ran.err);
}

/// Radio and podcasts: pieces of AAC or MP3, and nothing around them.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_of_raw_sound_is_listed_and_saved_as_sound() {
    let server = serve(ServerConfig::new(10)).await;
    let sandbox = Sandbox::new("raw-sound");
    let pieces = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/allmedia-core/tests/fixtures/sound");
    for (ext, kind) in [("aac", "m4a"), ("mp3", "mp3")] {
        let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n".to_owned();
        for index in 0..3 {
            let name = format!("{index}.{ext}");
            let body = std::fs::read(pieces.join(&name)).unwrap();
            server.add_body(&format!("/radio/{name}"), body, "\"piece\"");
            list += &format!("#EXTINF:0.97,\n{name}\n");
        }
        let path = format!("/radio/{ext}.m3u8");
        server.add_body(&path, (list + "#EXT-X-ENDLIST\n").into(), "\"list\"");
        let link = server.url_for(&path);

        let ran = without_ffmpeg(&sandbox, &["info", link.as_str()]).ok();
        let row: Vec<&str> = (ran.out.lines())
            .find_map(|line| line.strip_prefix("* "))
            .map(|row| row.split_whitespace().collect())
            .unwrap();
        assert_eq!(row[1..4], [kind, "audio", "only"], "{}", ran.out);
        without_ffmpeg(&sandbox, &["get", link.as_str()]).ok();
        let bytes = std::fs::read(sandbox.path(&format!("out/{ext}.{kind}"))).unwrap();
        let start: &[u8] = if kind == "m4a" {
            b"ftyp"
        } else {
            &[0xFF, 0xFB]
        };
        assert!(bytes[..8].ends_with(start) || bytes.starts_with(start));

        // Under a name of the user's the MP3 is one all the same.
        let named = sandbox.path("out/mine.mp4");
        let args = [
            "get",
            link.as_str(),
            "--force",
            "-o",
            named.to_str().unwrap(),
        ];
        let ran = without_ffmpeg(&sandbox, &args).ok();
        assert!(std::fs::read(&named).unwrap() == bytes);
        let note = "\nNote: mine.mp4 is an MP3 file, whatever its name says. ";
        assert_eq!(ran.err.contains(note), kind == "mp3", "{}", ran.err);
    }
}

/// The same command does work when ffmpeg is there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn what_needs_ffmpeg_can_be_had_with_it() {
    let (server, link) = dash_page().await;
    change_manifest(&server, |manifest| {
        let odd = CODECS.iter().zip(ODD);
        odd.fold(manifest.to_owned(), |text, (from, to)| {
            text.replace(from, to)
        })
    });
    let sandbox = Sandbox::new("with-ffmpeg");
    for (format, made) in [
        ("dash-0+dash-2", (Some(720), true)),
        ("dash-1", (Some(180), false)),
        ("dash-2", (None, true)),
    ] {
        let args = ["get", &link, "-f", format];
        without_ffmpeg(&sandbox, &args).fails_with(NEEDS_FFMPEG);
        sandbox.run(&args).ok();
        let files = sandbox.files("");
        let [file] = files.as_slice() else {
            panic!("{files:?}");
        };
        assert_eq!(tracks_in(&sandbox.path(file)), made, "{format}: {file}");
        std::fs::remove_file(sandbox.path(file)).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_ffmpeg_that_is_too_old_is_named() {
    use std::os::unix::fs::PermissionsExt;

    let (server, link) = dash_page().await;
    change_manifest(&server, |manifest| {
        let odd = CODECS.iter().zip(ODD);
        odd.fold(manifest.to_owned(), |text, (from, to)| {
            text.replace(from, to)
        })
    });
    let sandbox = Sandbox::new("old-ffmpeg");
    let program = sandbox.path("programs/ffmpeg");
    std::fs::create_dir(sandbox.path("programs")).unwrap();
    let says = "#!/bin/sh\necho 'ffmpeg version 2.8.1 Copyright (c) 2000-2015 the developers'\n";
    std::fs::write(&program, says).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ran = without_ffmpeg(&sandbox, &["get", &link]).fails_with(NEEDS_FFMPEG);
    let why = format!(
        "\n{} can't be used: ffmpeg 2.8.1 is too old. Install it with ",
        program.display()
    );
    assert!(ran.err.contains(&why), "{}", ran.err);
}

/// Runs `amd get` for the link of [`dash_page`] until everything but the last
/// piece of the picture is there and that is saved, and kills it.
async fn kill_part_way(server: &Server, link: &str, sandbox: &Sandbox) {
    // That piece never ends.
    let last = "/film/0-4.m4s";
    let folder = "../../crates/allmedia-core/tests/fixtures/dash/0-4.m4s";
    let mut body = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(folder)).unwrap();
    let empty = 1024 * KIB as u32;
    body.extend(empty.to_be_bytes());
    body.extend(b"free");
    body.resize(body.len() + empty as usize - 8, 0);
    server.add_body(last, body, "\"piece\"");
    server.set_chunk_delay(last, Duration::from_secs(3600));

    let mut child = sandbox.command(&["get", link]).spawn().unwrap();
    // Progress is saved every two seconds. The record says how many pieces of
    // the picture there are, and that the sound is complete.
    let is_saved = || {
        let files = sandbox.files("data");
        let mut saved = files.iter().filter(|file| file.contains(".sqlite3"));
        saved.any(|file| {
            let bytes = std::fs::read(sandbox.path("data").join(file)).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            text.contains(r#""pieces":4,"#) && text.contains(r#""complete":"#)
        })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !is_saved() {
        assert!(Instant::now() < deadline, "{:?}", sandbox.files("data"));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    child.kill().unwrap();
    child.wait().unwrap();
    server.set_chunk_delay(last, Duration::ZERO);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dash_download_that_was_killed_is_gone_on_with() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("dash-killed");
    kill_part_way(&server, &link, &sandbox).await;
    let asked = |file: &str| server.state.requests_to(&format!("/film/{file}")).len();
    let pieces = ["init-0.m4s", "0-1.m4s", "0-3.m4s", "init-2.m4s", "2-5.m4s"];
    let before = pieces.map(asked);
    let ran = sandbox.run(&["get", &link]).ok();
    assert!(!ran.err.contains("can't be used"), "{}", ran.err);
    assert_eq!(pieces.map(asked), before, "only what was missing");
    assert_eq!(tracks_in(&sandbox.path("out/Bars.mp4")), (Some(720), true));
    assert_eq!(sandbox.files(""), ["out/Bars.mp4"]);
}

/// Every path of the stream on [`dash_page`] that a run asks for, but for the
/// manifest and the picture nobody takes.
const FILM: [&str; 11] = [
    "init-0.m4s",
    "0-1.m4s",
    "0-2.m4s",
    "0-3.m4s",
    "0-4.m4s",
    "init-2.m4s",
    "2-1.m4s",
    "2-2.m4s",
    "2-3.m4s",
    "2-4.m4s",
    "2-5.m4s",
];

/// Lets a download through `gates`, one after the other, that is to have
/// `most` connections. What it asks for stands still at the server, so what
/// that holds is what is open there: always as much as there can be, and
/// never more.
async fn let_through(mut gates: Vec<Gate>, most: usize) {
    while !gates.is_empty() {
        until("requests", || {
            let open = gates.iter().map(|gate| gate.held()).sum::<usize>();
            assert!(open <= most, "{open}");
            open == most.min(gates.len())
        })
        .await;
        let held = gates.iter().position(|gate| gate.held() > 0);
        gates.remove(held.unwrap()).open();
    }
}

/// With one, the picture and the sound take turns.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_has_no_more_connections_than_asked_for() {
    for connections in ["1", "2", "3"] {
        let (server, link) = dash_page().await;
        let sandbox = Sandbox::new(&format!("dash-connections-{connections}"));
        let gates = FILM.map(|name| server.hold(&format!("/film/{name}"), 0));
        let args = ["get", &link, "-c", connections];
        let child = sandbox.command(&args).spawn().unwrap();
        let_through(gates.into(), connections.parse().unwrap()).await;
        finish(child).ok();
        assert_eq!(tracks_in(&sandbox.path("out/Bars.mp4")), (Some(720), true));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playlist_has_no_more_connections_than_asked_for() {
    let server = serve(ServerConfig::new(KIB)).await;
    let [map, piece] = hls_pieces("h264.frag.mp4");
    server.add_body("/v/map.mp4", map, "\"map\"");
    let mut list = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:9\n\
        #EXT-X-MAP:URI=\"map.mp4\"\n"
        .to_owned();
    let paths: Vec<String> = (0..8).map(|index| format!("/v/{index}.m4s")).collect();
    for path in &paths {
        server.add_body(path, piece.clone(), "\"piece\"");
        list.push_str(&format!("#EXTINF:9,\n{path}\n"));
    }
    list.push_str("#EXT-X-ENDLIST\n");
    server.add_body("/v/list.m3u8", list.into_bytes(), "\"list\"");
    let link = server.url_for("/v/list.m3u8").to_string();

    for connections in ["1", "2"] {
        let sandbox = Sandbox::new(&format!("hls-connections-{connections}"));
        let gates = paths.iter().map(|path| server.hold(path, 0)).collect();
        let args = ["get", &link, "-c", connections];
        let child = sandbox.command(&args).spawn().unwrap();
        let_through(gates, connections.parse().unwrap()).await;
        finish(child).ok();
    }
}

/// A stream of so many pieces that each take up `size`, and its link. Most of
/// them is in a box that players skip, so the file comes out small.
#[cfg(target_os = "macos")]
async fn stream_of(pieces: usize, size: usize) -> (Server, String) {
    let server = serve(ServerConfig::new(KIB)).await;
    let [map, mut piece] = hls_pieces("h264.frag.mp4");
    let rest = u32::try_from(size - piece.len()).unwrap();
    piece.extend(rest.to_be_bytes());
    piece.extend(b"free");
    piece.resize(size, 0);
    server.add_body("/v/map.mp4", map, "\"map\"");
    let mut list = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:9\n\
        #EXT-X-MAP:URI=\"map.mp4\"\n"
        .to_owned();
    for index in 0..pieces {
        server.add_body(&format!("/v/{index}.m4s"), piece.clone(), "\"piece\"");
        list.push_str(&format!("#EXTINF:9,\n{index}.m4s\n"));
    }
    list.push_str("#EXT-X-ENDLIST\n");
    server.add_body("/v/list.m3u8", list.into_bytes(), "\"list\"");
    let link = server.url_for("/v/list.m3u8").to_string();
    (server, link)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_does_not_fit_is_told_with_the_folder() {
    // At least 182 TB by its own words, and as much again for the file.
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=4000000000000,RESOLUTION=64x64,\
        CODECS=\"avc1.64000a\"\nlist.m3u8\n";
    let list = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:800\n\
        #EXT-X-MAP:URI=\"map.mp4\"\n#EXTINF:800,\npiece.m4s\n#EXT-X-ENDLIST\n";
    let hls = "application/vnd.apple.mpegurl";
    let [map, piece] = hls_pieces("h264.frag.mp4");
    let base = serve_pages(vec![
        Page::new("/show.m3u8", hls, master),
        Page::new("/list.m3u8", hls, list),
        Page::new("/map.mp4", "video/mp4", map),
        Page::new("/piece.m4s", "video/mp4", piece),
    ])
    .await;
    let sandbox = Sandbox::new("stream-no-room");
    let ran = sandbox.run(&["get", &format!("{base}/show.m3u8")]);
    let why = format!(
        "error: not enough space on the disk with {}: about ",
        sandbox.path("out").display()
    );
    let err = ran.fails_with(&why).err;
    assert!(err.contains(": about 364 TB needed, "), "{err}");
    assert!(err.contains("; free up about 3"), "{err}");
    assert_eq!(sandbox.files("out"), [""; 0]);
}

/// Stops `amd get` once `is_time`, and looks at what is left.
#[cfg(unix)]
async fn is_stopped_with_nothing(sandbox: &Sandbox, link: &str, is_time: impl Fn() -> bool) {
    let child = sandbox.command(&["get", link]).spawn().unwrap();
    until("requests", is_time).await;
    assert_ne!(sandbox.files("out"), [""; 0]);
    interrupt(&child);
    let ran = finish(child);
    assert_ne!(ran.code, Some(0));
    assert!(ran.err.contains("Nothing could be kept"), "{}", ran.err);
    let mut left = std::fs::read_dir(sandbox.path("out")).unwrap();
    assert!(left.next().is_none());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_is_stopped_before_its_first_piece_leaves_nothing() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("dash-nothing");
    let gates = FILM.map(|name| server.hold(&format!("/film/{name}"), 0));
    let asked = || gates.iter().any(|gate| gate.held() > 0);
    is_stopped_with_nothing(&sandbox, &link, asked).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_has_no_more_than_its_first_boxes_leaves_nothing() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("dash-boxes");
    let segments = FILM.iter().filter(|name| !name.starts_with("init"));
    let gates: Vec<_> = segments
        .map(|name| server.hold(&format!("/film/{name}"), 0))
        .collect();
    // Each of the two parts is saved in a folder of its own.
    let has_boxes = || {
        let files = sandbox.files("out");
        let boxes = files.iter().filter(|file| file.ends_with("/init.m4s"));
        boxes.count() == 2 && gates.iter().any(|gate| gate.held() > 0)
    };
    is_stopped_with_nothing(&sandbox, &link, has_boxes).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_download_that_is_protected_now_leaves_nothing() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("dash-killed-drm");
    kill_part_way(&server, &link, &sandbox).await;
    assert!(!sandbox.files("out").is_empty());

    let mark =
        r#"<ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>"#;
    change_manifest(&server, |manifest| {
        manifest.replace("<Representation ", &format!("{mark}<Representation "))
    });
    let ran = sandbox.run(&["get", &link]).fails_with("DRM");
    assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
    assert_eq!(sandbox.files("out"), [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exact_name_is_kept_exactly() {
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let sandbox = Sandbox::new("exact");
    // The core would drop the leading dot, and moves aside for a partial
    // file it doesn't know.
    let out = sandbox.path("out/.hidden.bin");
    std::fs::write(sandbox.path("out/hidden.bin.amdpart"), b"someone else's").unwrap();
    sandbox
        .run(&["get", server.url().as_str(), "-o", out.to_str().unwrap()])
        .ok();
    assert_eq!(sandbox.files("out"), [".hidden.bin", "hidden.bin.amdpart"]);
    assert_eq!(std::fs::read(&out).unwrap(), *server.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn destinations_that_cannot_work_fail_before_anything_is_written() {
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let link = server.url();
    let sandbox = Sandbox::new("bad-dest");
    std::fs::create_dir(sandbox.path("out/folder")).unwrap();
    std::fs::write(sandbox.path("out/file"), b"old").unwrap();
    let folder = sandbox.path("out/folder");
    let file = sandbox.path("out/file");
    let below = sandbox.path("out/file/below");

    for (option, path, text) in [
        ("-o", folder.to_str().unwrap(), "is a folder"),
        ("-o", below.to_str().unwrap(), "is a file, not a folder"),
        ("-o", file.to_str().unwrap(), "--force"),
        ("-d", file.to_str().unwrap(), "is a file, not a folder"),
    ] {
        sandbox
            .run(&["get", link.as_str(), option, path])
            .fails_with(text);
    }
    assert_eq!(server.state.requests.load(Ordering::SeqCst), 0);
    assert_eq!(sandbox.files(""), ["out/file"]);
    assert_eq!(std::fs::read(&file).unwrap(), b"old");

    let ran = sandbox
        .run(&[
            "get",
            link.as_str(),
            "--force",
            "-o",
            file.to_str().unwrap(),
        ])
        .ok();
    assert!(!ran.err.contains("(1)"), "{}", ran.err);
    assert_eq!(sandbox.files(""), ["out/file"]);
    assert_eq!(std::fs::read(&file).unwrap(), *server.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_without_a_file_is_a_failure_with_its_own_words() {
    let base = serve_pages(vec![
        Page::new("/a.zip", "application/zip", "").with_status(204),
    ])
    .await;
    let sandbox = Sandbox::new("no-content");
    sandbox
        .run(&["get", &format!("{base}/a.zip")])
        .fails_with("the server has no file at this link (it answered 204 No Content)");
    assert!(sandbox.files("").is_empty(), "{:?}", sandbox.files(""));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_is_too_long_is_refused_before_any_request() {
    let server = serve(ServerConfig::new(KIB)).await;
    let sandbox = Sandbox::new("long-name");
    let get = |name: String| {
        let out = sandbox.path("out").join(name);
        sandbox.run(&["get", server.url().as_str(), "-o", out.to_str().unwrap()])
    };
    let ran = get("n".repeat(260) + ".bin").fails_with("` is too long: 264 ");
    assert!(ran.err.contains(", and 255 is the most\n"), "{}", ran.err);
    assert_eq!(server.state.requests.load(Ordering::SeqCst), 0);
    assert!(sandbox.files("").is_empty(), "{:?}", sandbox.files(""));

    // The longest one works, also where the core itself takes a shorter one.
    let longest = "n".repeat(251) + ".bin";
    get(longest.clone()).ok();
    assert_eq!(sandbox.files(""), [format!("out/{longest}")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_overrides_are_honoured() {
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let sandbox = Sandbox::new("folders");
    sandbox.run(&["get", server.url().as_str()]).ok();
    // Not in the home folder, not in the current one.
    assert_eq!(sandbox.files(""), ["out/file.bin"]);

    let mut command = sandbox.command(&["get", server.url().as_str()]);
    command.env_remove("ALLMEDIA_DOWNLOAD_DIR");
    finish(command.spawn().unwrap()).ok();
    assert_eq!(sandbox.files(""), ["cwd/file.bin", "out/file.bin"]);

    // A name that is taken gets a number.
    sandbox.run(&["get", server.url().as_str()]).ok();
    assert_eq!(sandbox.files("out"), ["file (1).bin", "file.bin"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_file_keeps_both_endings_of_a_packed_archive() {
    let server = serve(ServerConfig::new(KIB)).await;
    let sandbox = Sandbox::new("second-archive");
    let longest = format!("{}.tar.gz", "n".repeat(233));
    for name in ["same.tar.gz", "a.b.zip", &longest] {
        server.add_body(&format!("/f/{name}"), vec![7; 100], "\"file\"");
    }
    for (name, second) in [
        ("same.tar.gz", "same (1).tar.gz"),
        ("a.b.zip", "a.b (1).zip"),
        // It gives way to the number.
        (&longest, &format!("{} (1).tar.gz", "n".repeat(229))),
    ] {
        let link = server.url_for(&format!("/f/{name}")).to_string();
        for _ in 0..2 {
            sandbox.run(&["get", &link]).ok();
        }
        assert_eq!(sandbox.files("out"), [second, name]);
        std::fs::remove_dir_all(sandbox.path("out")).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_with_nothing_saved_leaves_nothing_and_can_be_retried() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let sandbox = Sandbox::new("retry");
    let link = server.url();
    *server.state.valid_path.lock().unwrap() = "/elsewhere".into();
    let ran = sandbox.run(&["get", link.as_str()]).fails_with("403");
    assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
    assert!(sandbox.files("").is_empty(), "nothing to continue");

    *server.state.valid_path.lock().unwrap() = "/file.bin".into();
    sandbox.run(&["get", link.as_str()]).ok();
    assert_eq!(
        std::fs::read(sandbox.path("out/file.bin")).unwrap(),
        *server.body
    );
    assert!(sandbox.files("data").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_does_not_fit_is_told_in_one_kind_of_unit() {
    let server = serve(ServerConfig::new(KIB)).await;
    // More than any disk has: 4 PiB.
    server.state.announced_len.store(4 << 50, Ordering::SeqCst);
    let sandbox = Sandbox::new("no-room");
    let ran = sandbox.run(&["get", server.url().as_str()]);
    let folder = sandbox.path("out");
    let why = format!(
        "error: not enough space on the disk with {}: 4097 TB needed, ",
        folder.display()
    );
    let err = ran.fails_with(&why).err;
    assert!(err.contains("; free up 40"), "{err}");
    // Such as `KiB`.
    assert!(!err.contains("iB"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_can_go_by_the_exit_code() {
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let nothing = serve_pages(Vec::new()).await;
    let sandbox = Sandbox::new("codes");
    let link = server.url();
    assert_eq!(sandbox.run(&["get", link.as_str()]).code, Some(0));
    let gone = format!("{nothing}/gone.zip");
    sandbox.run(&["get", &gone]).fails_with("404");
    sandbox
        .run(&["get", "--bogus", &gone])
        .refused_with("--bogus");
    sandbox.run(&["get"]).refused_with("needs a URL");
    // Ctrl-C is in `interrupted`. All of them are in the help.
    let help = sandbox.run(&["--help"]).ok().out;
    let (_, codes) = help.split_once("EXIT CODES:\n").unwrap();
    let listed: Vec<&str> = codes
        .lines()
        .take_while(|line| !line.is_empty())
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(listed, ["0", "1", "2", "130"]);
}

/// As in `amd get … 2>&1 | head -1`, once `head` has its line.
#[tokio::test(flavor = "multi_thread")]
async fn the_exit_code_is_the_same_when_nobody_reads_the_messages() {
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let sandbox = Sandbox::new("no-reader");
    // A file stands where the data folder should be, so there is a warning
    // about the log too.
    let no_log = sandbox.path("no-log");
    std::fs::write(&no_log, "").unwrap();
    let link = server.url();
    let gone = server.url_for("/gone");
    for (args, data, code) in [
        (&["info", link.as_str()][..], &no_log, 0),
        (&["get", link.as_str()], &sandbox.path("data"), 0),
        (&["get", gone.as_str()], &sandbox.path("data"), 1),
        (&["get", "x.test/a"], &sandbox.path("data"), 2),
        (&["get"], &sandbox.path("data"), 2),
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut command = sandbox.command(args);
        command.env("ALLMEDIA_DATA_DIR", data).stderr(writer);
        let ran = finish(command.spawn().unwrap());
        assert_eq!(ran.code, Some(code), "{args:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_without_https_is_shown_with_it() {
    let sandbox = Sandbox::new("no-https");
    for command in ["get", "info"] {
        let ran = sandbox
            .run(&[command, "www.example.com/a.zip"])
            .refused_with("`https://` is missing in front of the link\n");
        let fixed = format!("\nTry: amd {command} https://www.example.com/a.zip\n");
        assert!(ran.err.ends_with(&fixed), "{}", ran.err);
    }
    // The header is a secret, and without the rest it is another command.
    let args = ["-o", "x.zip", "-c", "4", "-H", "Cookie: s=t0psecret"];
    let ran = sandbox
        .run(&[&["get", "www.example.com/a.zip"], &args[..]].concat())
        .refused_with("`https://` is missing in front of the link\n");
    let fixed = "\nTry the same command with https://www.example.com/a.zip\n";
    assert!(ran.err.ends_with(fixed), "{}", ran.err);
    assert!(!ran.err.contains("t0psecret"), "{}", ran.err);
    assert!(sandbox.files("").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn help_and_refused_arguments() {
    let sandbox = Sandbox::new("args");
    for args in [&["get", "--help"][..], &["info", "--help"], &["--help"]] {
        let ran = sandbox.run(args).ok();
        assert!(ran.out.contains("USAGE:") && ran.out.contains("--format"));
    }
    for args in [
        &["get", "http://127.0.0.1:9/a", "-l", "0.0001K"][..],
        &["get", "http://127.0.0.1:9/a", "--force"],
        &["get", "http://127.0.0.1:9/a", "-H", "Bad Name: x"],
        &["get", "http://127.0.0.1:9/a", "-o", ""],
        &["get", "http://127.0.0.1:9/a", "-d", ""],
        &["info", "http://127.0.0.1:9/a", "extra"],
    ] {
        let ran = sandbox.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.err);
    }
    assert!(sandbox.files("").is_empty());
}

#[cfg(unix)]
#[test]
fn an_argument_that_is_no_text_is_refused_and_not_repeated() {
    use std::os::unix::ffi::OsStrExt;

    let sandbox = Sandbox::new("no-text");
    let link = "http://127.0.0.1:9/a".as_bytes();
    let header = b"Cookie: s=t0psecret\xe9";
    for (args, wrong) in [
        (&[b"get", link, b"-H", header][..], 4),
        (&[b"info", b"-H", header, link], 3),
        (&[b"get", link, b"-o", b"\xff\xfe.bin"], 4),
        (&[b"get", b"http://a:t0psecret@127.0.0.1:9/\xe9"], 2),
        (&[b"\xe9"], 1),
    ] {
        let args: Vec<&OsStr> = args.iter().map(|a| OsStr::from_bytes(a)).collect();
        let ran = sandbox
            .run(&args)
            .refused_with(&format!("error: argument {wrong} isn't valid text"));
        assert!(!ran.err.contains("t0psecret"), "{}", ran.err);
        assert!(!ran.err.contains("panicked"), "{}", ran.err);
    }
    assert!(sandbox.files("").is_empty());
    assert!(!sandbox.log().contains("t0psecret"));
}

#[tokio::test(flavor = "multi_thread")]
async fn info_marks_only_what_can_be_downloaded() {
    let sandbox = Sandbox::new("info");
    // A manifest that is not there: nobody knows what is in it.
    let link = page("<title>Live</title><video src=\"/live.mpd\"></video>".into()).await;
    let ran = sandbox.run(&["info", &link]).ok();
    assert!(ran.out.contains("dash"), "{}", ran.out);
    assert!(!ran.out.contains('*'), "{}", ran.out);
    assert!(
        ran.out.contains("only offered as a DASH stream"),
        "{}",
        ran.out
    );
    sandbox
        .run(&["get", &link])
        .fails_with("only offered as a DASH stream");

    let link =
        page("<title>Both</title><video><source src=\"/a.m3u8\"><source src=\"/a.mp4\">".into())
            .await;
    let ran = sandbox.run(&["info", &link]).ok();
    let marked: Vec<_> = ran.out.lines().filter(|l| l.starts_with("* ")).collect();
    assert_eq!(marked.len(), 2, "one format and the legend: {}", ran.out);
    assert!(marked[0].contains("mp4"), "{}", ran.out);
}

#[tokio::test(flavor = "multi_thread")]
async fn info_lists_every_quality_of_a_stream() {
    let hls = "application/vnd.apple.mpegurl";
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",LANGUAGE=\"en\",URI=\"en\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,AUDIO=\"a\"\n360\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,AUDIO=\"a\"\n720\n\
        #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,AUDIO=\"a\"\n1080\n";
    // MP4 pieces, which need no ffmpeg.
    let quality = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:8\n\
        #EXT-X-MAP:URI=\"i.mp4\"\n#EXTINF:8,\na.m4s\n#EXT-X-ENDLIST\n";
    let base = serve_pages(vec![
        Page::new(
            "/watch",
            "text/html",
            "<title>Show</title><video src=\"/v/master.m3u8\"></video>",
        ),
        Page::new("/v/master.m3u8", hls, master),
        Page::new("/v/360", hls, quality),
        Page::new("/v/1080", hls, quality),
        Page::new("/v/en", hls, quality),
    ])
    .await;
    let sandbox = Sandbox::new("info-stream");
    let ran = sandbox.run(&["info", &format!("{base}/watch")]).ok();
    let rows: Vec<Vec<&str>> = ran
        .out
        .lines()
        .filter_map(|line| line.get(2..).filter(|row| row.starts_with("hls-")))
        .map(|row| row.split_whitespace().take(4).collect())
        .collect();
    assert_eq!(
        rows,
        [
            ["hls-360p-800", "mp4", "640x360", "hls"],
            ["hls-720p-2500", "mp4", "1280x720", "hls"],
            ["hls-1080p-5000", "mp4", "1920x1080", "hls"],
            ["hls-audio-en", "m4a", "audio", "only"],
        ],
        "{}",
        ran.out
    );
    // The best picture, and the sound that goes with it.
    let marked = ran.out.lines().filter(|line| line.starts_with("* hls-"));
    let marked: Vec<_> = marked.filter_map(|line| line.split(' ').nth(1)).collect();
    assert_eq!(marked, ["hls-1080p-5000", "hls-audio-en"]);
    assert!(
        ran.out.contains("about 4.77 MB"),
        "5 Mbit/s for 8 s: {}",
        ran.out
    );
}

/// Both commands say that something of the page can't be had.
#[tokio::test(flavor = "multi_thread")]
async fn a_protected_video_of_a_list_is_told() {
    let hls = "application/vnd.apple.mpegurl";
    let film = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:9\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://1\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
        #EXT-X-MAP:URI=\"i.mp4\"\n#EXTINF:9,\na.m4s\n#EXT-X-ENDLIST\n";
    let clip = |path| Page::new(path, "video/mp4", vec![b'x'; 20 * KIB]);
    let base = serve_pages(vec![
        Page::new(
            "/watch",
            "text/html",
            "<title>Three</title><video src=\"/1.mp4\"></video>\
             <video src=\"/film.m3u8\"></video><video src=\"/2.mp4\"></video>",
        ),
        Page::new("/film.m3u8", hls, film),
        clip("/1.mp4"),
        clip("/2.mp4"),
    ])
    .await;
    let link = format!("{base}/watch");
    let sandbox = Sandbox::new("one-protected");
    let words = "1 video is DRM-protected and can't be downloaded";
    let ran = sandbox.run(&["info", &link]).ok();
    let line = format!("\nentries:     2\nleft out:    {words}\n");
    assert!(ran.out.contains(&line), "{}", ran.out);
    let ran = sandbox.run(&["get", &link, "--items", "all"]).ok();
    assert_eq!(ran.err.matches(words).count(), 1, "{}", ran.err);
    assert!(ran.err.contains(&format!("\n{words}.\n")), "{}", ran.err);
    assert_eq!(sandbox.files("out").len(), 2);
}

/// The page of a film with a free trailer: the trailer is no list, and is not
/// taken for the film in silence.
#[tokio::test(flavor = "multi_thread")]
async fn a_protected_video_beside_the_only_free_one_is_told() {
    let film = "#EXTM3U\n#EXT-X-TARGETDURATION:9\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://1\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
        #EXTINF:9,\na.ts\n#EXT-X-ENDLIST\n";
    let base = serve_pages(vec![
        Page::new(
            "/watch",
            "text/html",
            "<title>Film</title><video src=\"/film.m3u8\"></video>\
             <video title=\"Trailer\" src=\"/trailer.mp4\"></video>",
        ),
        Page::new("/film.m3u8", "application/vnd.apple.mpegurl", film),
        Page::new("/trailer.mp4", "video/mp4", vec![b'x'; 20 * KIB]),
    ])
    .await;
    let link = format!("{base}/watch");
    let sandbox = Sandbox::new("only-free");
    let words = "1 video is DRM-protected and can't be downloaded";
    let ran = sandbox.run(&["info", &link]).ok();
    let lines = format!("title:       Trailer\nsite:        generic\nleft out:    {words}\n\n");
    assert!(ran.out.starts_with(&lines), "{}", ran.out);
    for more in [&[][..], &["--items", "all"]] {
        let ran = sandbox.run(&[&["get", &link], more].concat()).ok();
        assert_eq!(ran.err.matches(words).count(), 1, "{}", ran.err);
        assert!(ran.err.contains(&format!("\n{words}.\n")), "{}", ran.err);
        assert_eq!(sandbox.files("out"), ["Trailer.mp4"]);
        std::fs::remove_file(sandbox.path("out/Trailer.mp4")).unwrap();
    }
}

/// Three digits of it, and the same three.
#[tokio::test(flavor = "multi_thread")]
async fn both_commands_tell_one_size_in_one_unit() {
    let server = serve(ServerConfig::new(3 * MIB / 2)).await;
    let sandbox = Sandbox::new("one-size");
    let link = server.url();
    let out = sandbox.run(&["info", link.as_str()]).ok().out;
    let size = out.lines().find_map(|line| line.strip_prefix("size: "));
    let (size, exact) = size.unwrap().trim().split_once(" (").unwrap();
    assert_eq!((size, exact), ("1.50 MB", "1572864 bytes)"));
    let err = sandbox.run(&["get", link.as_str()]).ok().err;
    for line in ["Downloading ", "Saved "] {
        let line = err.lines().find(|l| l.starts_with(line)).unwrap();
        assert!(line.contains(&format!("({size}")), "{line}");
    }
    for text in [&out, &err] {
        assert!(!text.contains("iB"), "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn info_on_a_plain_file() {
    let server = serve(ServerConfig {
        content_disposition: Some("attachment; filename=\"report v2.zip\"".into()),
        ..ServerConfig::new(1536)
    })
    .await;
    let sandbox = Sandbox::new("info-file");
    let ran = sandbox.run(&["info", server.url().as_str()]).ok();
    for line in [
        "name:        report v2.zip",
        "size:        1.50 KB (1536 bytes)",
        "resumable:   yes (multi-connection)",
    ] {
        assert!(ran.out.contains(line), "{line:?} in {}", ran.out);
    }
    assert!(!ran.out.contains("final url"), "{}", ran.out);
    assert!(!ran.out.contains("type"), "it has none: {}", ran.out);
    let page = Page::new("/login.zip", "text/html; charset=utf-8", "<html>");
    let link = serve_pages(vec![page]).await + "/login.zip";
    let ran = sandbox.run(&["info", &link]).ok();
    let line = "\ntype:        text/html (a web page, and not what the name says)\n";
    assert!(ran.out.contains(line), "{}", ran.out);

    server.state.ranges.store(false, Ordering::SeqCst);
    let mut with_login = server.url();
    with_login.set_username("alice").unwrap();
    with_login.set_password(Some("hunter2")).unwrap();
    for to in ["/file.bin", with_login.as_str()] {
        let moved = server.redirect("/latest", to);
        let ran = sandbox.run(&["info", moved.as_str()]).ok();
        for line in [
            "resumable:   no (single connection)\n".to_owned(),
            format!("final url:   {}\n", server.url()),
        ] {
            assert!(ran.out.contains(&line), "{line:?} in {}", ran.out);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn info_marks_the_format_that_get_downloads() {
    let media = serve(ServerConfig::new(10)).await;
    let files = [
        (
            "/clip.webm",
            media.add_file("/clip.webm", 90 * KIB, "\"a\""),
        ),
        ("/clip.mp4", media.add_file("/clip.mp4", 100 * KIB, "\"b\"")),
        ("/clip.m4a", media.add_file("/clip.m4a", 20 * KIB, "\"c\"")),
    ];
    let sources: String = files
        .iter()
        .map(|(path, _)| format!("<source src=\"{}\">", media.url_for(path)))
        .collect();
    let link = page(format!("<title>Three</title><video>{sources}</video>")).await;
    let sandbox = Sandbox::new("info-pick");

    let ran = sandbox.run(&["info", &link]).ok();
    assert!(ran.out.contains("title:       Three\n"), "{}", ran.out);
    // The table: a line per format, below its heading.
    let table: Vec<&str> = ran
        .out
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("id "))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .collect();
    assert_eq!(table.len(), 3, "{}", ran.out);
    let marked: Vec<&&str> = table.iter().filter(|l| l.starts_with("* ")).collect();
    assert_eq!(marked.len(), 1, "{}", ran.out);
    let ext = marked[0].split_whitespace().nth(2).unwrap();

    sandbox.run(&["get", &link]).ok();
    assert_eq!(sandbox.files("out"), [format!("Three.{ext}")]);
    let (_, body) = files.iter().find(|(p, _)| p.ends_with(ext)).unwrap();
    let saved = std::fs::read(sandbox.path("out").join(format!("Three.{ext}"))).unwrap();
    assert_eq!(saved, **body);
}

#[tokio::test(flavor = "multi_thread")]
async fn info_on_a_dead_link_is_an_error_in_words() {
    let base = serve_pages(Vec::new()).await;
    let sandbox = Sandbox::new("info-dead");
    let ran = sandbox
        .run(&["info", &format!("{base}/gone")])
        .fails_with("server returned 404 Not Found for ");
    assert!(ran.out.is_empty(), "{}", ran.out);
    // Nobody answers on a port that was free a moment ago.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let link = format!("http://{}/a", listener.local_addr().unwrap());
    drop(listener);
    sandbox
        .run(&["info", &link])
        .fails_with("connection refused");
}

#[tokio::test(flavor = "multi_thread")]
async fn info_downloads_and_writes_nothing() {
    let media = serve_pages_logged(vec![Page::new(
        "/watch",
        "text/html",
        "<title>T</title><video src=\"/clip.mp4\"></video>",
    )])
    .await;
    let sandbox = Sandbox::new("info-only");
    sandbox
        .run(&["info", &format!("{}/watch", media.base)])
        .ok();
    assert!(media.requests_to("/clip.mp4").is_empty());
    assert!(sandbox.files("").is_empty());
}

/// Whether a line on stderr is one of the log's: they start with a time.
fn is_log_line(line: &str) -> bool {
    let b = line.as_bytes();
    b.len() > 24 && b[4] == b'-' && b[10] == b'T' && b[23] == b'Z' && b[24] == b' '
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_has_the_warnings_of_a_download_that_works_in_the_end() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.state.drops_left.store(3, Ordering::SeqCst);
    let sandbox = Sandbox::new("log-warning");
    let ran = sandbox.run(&["get", server.url().as_str(), "-c", "1"]).ok();
    assert_eq!(
        std::fs::read(sandbox.path("out/file.bin")).unwrap(),
        *server.body
    );
    let log = sandbox.log();
    let warning = log.lines().find(|l| l.contains(" WARN "));
    let warning = warning.unwrap_or_else(|| panic!("no warning in {log}"));
    assert!(warning.contains("allmedia_engine"), "{warning}");
    assert!(warning.contains("connection failed, retrying"), "{warning}");
    // One line says which command this was.
    assert!(log.contains(" allmedia_cli amd get version="), "{log}");
    // Without -v, none of it is on the screen.
    assert!(!ran.err.lines().any(is_log_line), "{}", ran.err);
}

#[tokio::test(flavor = "multi_thread")]
async fn verbose_shows_the_log_while_it_is_written() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let sandbox = Sandbox::new("verbose");
    let link = server.url();
    for args in [
        ["get", link.as_str(), "-v"],
        ["info", "--verbose", link.as_str()],
    ] {
        let before = sandbox.log().len();
        let ran = sandbox.run(&args).ok();
        // The core's last line comes after it has answered, so the program may
        // end before that line is on the screen, or in the file.
        let ours = |l: &&str| is_log_line(l) && !l.ends_with(" core stopped");
        let shown: Vec<&str> = ran.err.lines().filter(ours).collect();
        let log = sandbox.log();
        let written: Vec<&str> = log[before..].lines().filter(ours).collect();
        assert_eq!(shown, written, "{args:?}");
        // More than without it.
        assert!(shown.iter().any(|l| l.contains(" DEBUG ")), "{shown:?}");
    }
    // The answer of `info` is alone on standard output.
    let ran = sandbox.run(&["info", "-v", link.as_str()]).ok();
    assert!(
        ran.out.starts_with("name:        file.bin\n"),
        "{}",
        ran.out
    );
    assert!(!ran.out.lines().any(is_log_line), "{}", ran.out);
    let ran = sandbox.run(&["info", link.as_str()]).ok();
    assert_eq!(ran.err, LOOKING);

    // The level can be set from outside.
    let before = sandbox.log().len();
    let mut command = sandbox.command(&["info", link.as_str()]);
    command.env("ALLMEDIA_LOG", "error");
    finish(command.spawn().unwrap()).ok();
    assert_eq!(sandbox.log().len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_tells_no_secrets() {
    let site = serve_pages(vec![
        Page::new("/text?token=t0psecret", "text/html", "<title>None</title>"),
        Page::new("/away?token=t0psecret", "text/plain", "")
            .with_status(302)
            .with_header("Location", "/gone?sig=t0psecret"),
    ])
    .await;
    let refused = serve(ServerConfig::new(10)).await;
    // Cuts the download, so that the engine warns, then refuses it.
    let cut = serve(ServerConfig::new(64 * KIB)).await;
    cut.state.drops_left.store(usize::MAX, Ordering::SeqCst);
    *cut.state.valid_path.lock().unwrap() = "/file.bin?token=t0psecret".into();
    let state = cut.state.clone();
    tokio::spawn(async move {
        // The probe and the first try.
        while state.range_requests.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        *state.valid_path.lock().unwrap() = "/elsewhere".into();
    });
    let sandbox = Sandbox::new("secrets");

    let links = [
        (format!("{}/text", site), "no video or audio found on "),
        (format!("{}/away", site), "404"),
        (format!("{}/file.bin", refused.base), "403"),
        (
            format!("{}/file.bin", cut.base),
            "the download link expired",
        ),
    ];
    for (link, why) in links {
        let link = link.replace("http://", "http://alice:hunter2@") + "?token=t0psecret";
        let ran = sandbox
            .run(&["get", &link, "-v", "-H", "Cookie: s=ch0colate"])
            .fails_with(why);
        let log = sandbox.log();
        assert!(log.contains(" ERROR allmedia_cli "), "{log}");
        for secret in ["alice", "hunter2", "t0psecret", "ch0colate"] {
            assert!(!ran.err.contains(secret), "{secret} in {}", ran.err);
            assert!(!log.contains(secret), "{secret} in {log}");
        }
    }

    assert!(sandbox.log().contains("connection failed, retrying"));

    // Links that are broken, with a login in them.
    for link in [
        "alice:hunter2@h.test/v?token=t0psecret",
        "ftp:/alice:hunter2@h.test/v",
        "http//alice:hunter2@h.test/v",
        "http://alice:hunter2@:x/v",
        "h.test/v?token=t0psecret",
        // The rest of a header without quotes.
        "s=ch0colate",
    ] {
        for command in ["get", "info"] {
            let ran = sandbox.run(&[command, "-v", link]).refused_with("");
            for text in [&ran.err, &sandbox.log()] {
                assert!(
                    !text.contains("alice") && !text.contains("hunter2"),
                    "{link}: {text}"
                );
                for secret in ["t0psecret", "ch0colate"] {
                    assert!(!text.contains(secret), "{link}: {text}");
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn info_works_without_a_log() {
    let server = serve(ServerConfig::new(1536)).await;
    let sandbox = Sandbox::new("no-log");
    let look = || {
        let ran = sandbox.run(&["info", server.url().as_str()]).ok();
        assert!(ran.out.contains("1.50 KB (1536 bytes)"), "{}", ran.out);
        let lines: Vec<&str> = ran.err.lines().collect();
        assert_eq!(lines.len(), 2, "{}", ran.err);
        assert!(lines[0].starts_with("warning: "), "{}", ran.err);
        assert!(lines[0].contains("amd.log"), "{}", ran.err);
        assert!(!ran.err.contains("os error"), "{}", ran.err);
    };
    // A file stands where the data folder should be.
    std::fs::write(sandbox.path("data"), "").unwrap();
    look();
    #[cfg(unix)]
    {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        std::fs::remove_file(sandbox.path("data")).unwrap();
        std::fs::create_dir(sandbox.path("data")).unwrap();
        let rights = |mode| {
            std::fs::set_permissions(sandbox.path("data"), Permissions::from_mode(mode)).unwrap();
        };
        rights(0o555);
        // Root may write anywhere, so there is nothing to see as root.
        let root = std::fs::write(sandbox.path("data/probe"), "").is_ok();
        if !root {
            look();
        }
        rights(0o755);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_at_the_same_time_share_the_log() {
    const RUNS: usize = 8;
    let server = serve(ServerConfig::new(1536)).await;
    let sandbox = Sandbox::new("shared-log");
    let children: Vec<Child> = (0..RUNS)
        .map(|_| {
            let mut command = sandbox.command(&["info", server.url().as_str()]);
            command.env("ALLMEDIA_LOG", "debug").spawn().unwrap()
        })
        .collect();
    let pids: Vec<u32> = children.iter().map(Child::id).collect();
    for child in children {
        finish(child).ok();
    }
    let log = sandbox.log();
    // No line lands inside another one. An empty line between two is rare, and
    // does no harm.
    let mut lines = log.lines().filter(|l| !l.is_empty());
    assert!(lines.all(is_log_line), "{log}");
    for pid in pids {
        assert!(log.contains(&format!(" pid={pid} ")), "{pid} in {log}");
    }
}

/// Splits a file made of fragments into what an HLS playlist calls the map,
/// and one piece with the rest.
fn hls_pieces(name: &str) -> [Vec<u8>; 2] {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/allmedia-media-cutlass/tests/fixtures");
    let mut map = std::fs::read(folder.join(name)).unwrap();
    // The first fragment starts where the length of its box is.
    let fragment = map.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let piece = map.split_off(fragment);
    [map, piece]
}

/// A stream whose picture and sound are apart, and its link.
async fn picture_and_sound() -> String {
    let hls = "application/vnd.apple.mpegurl";
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Akan\",DEFAULT=YES,URI=\"/a/list.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=90000,RESOLUTION=64x64,\
        CODECS=\"avc1.64000a,mp4a.40.2\",AUDIO=\"a\"\n/v/list.m3u8\n";
    let mut pages = vec![Page::new("/show.m3u8", hls, master)];
    for (folder, file) in [("v", "h264.frag.mp4"), ("a", "aac.frag.m4a")] {
        let list = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:9\n\
            #EXT-X-MAP:URI=\"map.mp4\"\n#EXTINF:9,\npiece.m4s\n#EXT-X-ENDLIST\n";
        let [map, piece] = hls_pieces(file);
        pages.push(Page::new(&format!("/{folder}/list.m3u8"), hls, list));
        pages.push(Page::new(&format!("/{folder}/map.mp4"), "video/mp4", map));
        pages.push(Page::new(
            &format!("/{folder}/piece.m4s"),
            "video/mp4",
            piece,
        ));
    }
    format!("{}/show.m3u8", serve_pages(pages).await)
}

#[tokio::test(flavor = "multi_thread")]
async fn separate_video_and_sound_become_one_file() {
    let link = picture_and_sound().await;
    let sandbox = Sandbox::new("pair");
    sandbox.run(&["get", &link, "-f", "bv+ba"]).ok();
    let files = sandbox.files("");
    assert_eq!(files.len(), 1, "{files:?}");
    let made = std::fs::read(sandbox.path(&files[0])).unwrap();
    // The names of the two kinds of track in an MP4 file.
    for kind in [b"vide", b"soun"] {
        assert!(made.windows(4).any(|w| w == kind), "{files:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_format_without_sound_is_told_once_with_the_way_to_it() {
    let link = picture_and_sound().await;
    let sandbox = Sandbox::new("no-sound");
    let get = |format: &[&str]| {
        let args = [&["get", link.as_str()], format].concat();
        sandbox.run(&args).ok().err
    };
    let err = get(&["-f", "bv"]);
    let note = "\nNote: this format is the picture alone, so the file will have no sound. \
                If the page has sound, use -f 'bv+ba' to get both.\n";
    assert_eq!(err.matches(note).count(), 1, "{err}");
    // What it says works, and has nothing to add.
    for format in [&["-f", "bv+ba"][..], &["-f", "ba"], &[]] {
        let err = get(format);
        assert!(!err.contains("Note: "), "{err}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_page_in_place_of_the_file_is_told_and_kept() {
    let login = "<!doctype html>\n<title>Log in</title><form></form>";
    let page = |path, name| {
        let disposition = format!("attachment; filename=\"{name}\"");
        Page::new(path, "text/html", login).with_header("Content-Disposition", &disposition)
    };
    let html = |path, body: &str| Page::new(path, "text/html", body);
    let latin = "text/html; charset=iso-8859-1";
    let not_found = "\u{feff}Not found".encode_utf16();
    let not_found: Vec<u8> = not_found.flat_map(u16::to_le_bytes).collect();
    let base = serve_pages(vec![
        html("/login.zip", login),
        Page::new("/latin.zip", latin, b"Fichier non trouv\xe9."),
        Page::new("/pre.zip", latin, b"<pre>Fichier non trouv\xe9</pre>"),
        Page::new("/utf16.zip", "text/html; charset=utf-16", not_found),
        page("/video", "clip.mp4"),
        page("/page", "page.html"),
        html("/text.zip", "File not found."),
        html(
            "/meta.zip",
            "<meta http-equiv=\"refresh\" content=\"0; /login\">",
        ),
        html("/center.zip", "<center><h1>403 Forbidden</h1></center>"),
        html("/h2.mp4", "<h2>Your link has expired</h2>"),
        html("/form.mp4", "<form action=/login method=post></form>"),
        // Some servers call every file a web page.
        html("/real.zip", "PK\u{3}\u{4} and more"),
    ])
    .await;
    let sandbox = Sandbox::new("login");
    for (path, name, is) in [
        ("login.zip", "login.zip", Some("a web page")),
        ("video", "clip.mp4", Some("a web page")),
        ("page", "page.html", None),
        ("text.zip", "text.zip", Some("text")),
        ("latin.zip", "latin.zip", Some("text")),
        ("pre.zip", "pre.zip", Some("text")),
        ("utf16.zip", "utf16.zip", Some("text")),
        ("meta.zip", "meta.zip", Some("a web page")),
        ("center.zip", "center.zip", Some("a web page")),
        ("h2.mp4", "h2.mp4", Some("a web page")),
        ("form.mp4", "form.mp4", Some("a web page")),
        ("real.zip", "real.zip", None),
    ] {
        let ran = sandbox.run(&["get", &format!("{base}/{path}")]).ok();
        if let Some(is) = is {
            let warning = format!("\nWarning: {name} is {is} and not what its name says. ");
            assert!(ran.err.contains(&warning), "{}", ran.err);
        }
        let warnings = ran.err.matches("Warning").count();
        assert_eq!(warnings, usize::from(is.is_some()), "{}", ran.err);
        assert!(sandbox.path("out").join(name).exists(), "it is kept");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_for_another_kind_of_file_is_told() {
    let media = serve(ServerConfig::new(10)).await;
    let webm = b"\x1a\x45\xdf\xa3\x9f\x42\x82\x84webm and more";
    media.add_body("/clip.webm", webm.into(), "\"m\"");
    media.add_body("/clip.mp4", b"\0\0\0\x14ftypisom\0\0\0\0".into(), "\"n\"");
    media.add_body("/song.mp3", b"\xff\xfb\x90d\0\x0f\xf0".into(), "\"o\"");
    let sandbox = Sandbox::new("other-kind");
    for (clip, name, is, better) in [
        ("/clip.webm", "x.mp4", "a WebM file", "x.webm"),
        ("/clip.mp4", "x.mp3", "an MP4 file", "x.mp4"),
        ("/song.mp3", "y.mp4", "an MP3 file", "y.mp3"),
        ("/clip.webm", "x.webm", "", ""),
    ] {
        let clip = media.url_for(clip);
        let link = page(format!("<title>Clip</title><video src=\"{clip}\"></video>")).await;
        let out = sandbox.path("out").join(name);
        let ran = sandbox
            .run(&["get", &link, "-o", out.to_str().unwrap()])
            .ok();
        // The name is the user's choice, so it stays.
        assert!(out.exists());
        let note = format!(
            "\nNote: {name} is {is}, whatever its name says. \
             A program that goes by the name may refuse it; {better} would be right.\n"
        );
        assert_eq!(ran.err.ends_with(&note), !is.is_empty(), "{}", ran.err);
        assert_eq!(ran.err.contains("Note"), !is.is_empty(), "{}", ran.err);
    }
}

/// A server with five clips, a page that has all of them, and what is in each.
async fn five_clips(len: usize) -> (Server, String, Vec<Arc<Vec<u8>>>) {
    let media = serve(ServerConfig::new(10)).await;
    let bodies = (1..=5)
        .map(|n| media.add_file(&format!("/clip-{n}.mp4"), len + n, &format!("\"{n}\"")))
        .collect();
    let videos: String = (1..=5)
        .map(|n| {
            let src = media.url_for(&format!("/clip-{n}.mp4"));
            format!("<video src=\"{src}\"></video>")
        })
        .collect();
    let link = page(format!("<title>Five clips</title>{videos}")).await;
    (media, link, bodies)
}

/// Where the lines say that the items were saved, and that the files there
/// are the right ones.
#[track_caller]
fn assert_saved(err: &str, bodies: &[Arc<Vec<u8>>], items: &[usize]) {
    let saved: Vec<(usize, &str)> = err
        .lines()
        .filter_map(|line| line.strip_prefix("Item ")?.split_once(": saved "))
        .map(|(item, rest)| (item.parse().unwrap(), rest.rsplit_once(" (").unwrap().0))
        .collect();
    let told: Vec<usize> = saved.iter().map(|(item, _)| *item).collect();
    assert_eq!(told, items, "{err}");
    for (item, path) in saved {
        assert!(
            std::fs::read(path).unwrap() == *bodies[item - 1],
            "item {item}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn chosen_items_of_a_list_are_saved() {
    let (media, link, bodies) = five_clips(300 * KIB).await;
    let sandbox = Sandbox::new("items");
    let asked = || -> Vec<bool> {
        let was_asked = |n| {
            !media
                .state
                .requests_to(&format!("/clip-{n}.mp4"))
                .is_empty()
        };
        (1..=5).map(was_asked).collect()
    };

    // One that isn't there: nothing is downloaded, and nothing left behind.
    let ran = sandbox
        .run(&["get", &link, "--items", "9"])
        .refused_with("error: there is no item 9: this link holds 5 items\n");
    assert!(ran.err.contains("`amd info <link>`"), "{}", ran.err);
    sandbox
        .run(&["get", &link, "--items", "4-6"])
        .refused_with("there is no item 6: this link holds 5 items");
    assert_eq!(asked(), [false; 5]);
    assert!(sandbox.files("").is_empty(), "{:?}", sandbox.files(""));

    let ran = sandbox.run(&["get", &link, "--items", "2,4-5"]).ok();
    assert_saved(&ran.err, &bodies, &[2, 4, 5]);
    assert_eq!(asked(), [false, true, false, true, true]);
    assert_eq!(sandbox.files("out").len(), 3);
    assert_eq!(sandbox.files("data"), [""; 0], "nothing is left to do");
    // The numbers are those of `info`.
    let info = sandbox.run(&["info", &link]).ok();
    assert!(info.out.contains("--items 1,3-5"), "{}", info.out);

    // All, into a folder that is made for them.
    let dir = sandbox.path("new/folder");
    let args = ["get", &link, "--items", "all", "-d", dir.to_str().unwrap()];
    let ran = sandbox.run(&args).ok();
    assert_saved(&ran.err, &bodies, &[1, 2, 3, 4, 5]);
    assert_eq!(sandbox.files("new/folder").len(), 5);

    // One can have a path of its own, and several can't.
    let one = sandbox.path("one.mp4");
    let one = one.to_str().unwrap();
    for force in [&[][..], &["--force"]] {
        let args = [&["get", &link, "--items", "3", "-o", one], force].concat();
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[3]);
        assert!(std::fs::read(one).unwrap() == *bodies[2]);
    }
    assert_eq!(
        sandbox.files("").len(),
        3 + 5 + 1,
        "{:?}",
        sandbox.files("")
    );
    let args = ["get", &link, "--items", "3", "-o", one];
    sandbox.run(&args).fails_with("use --force to replace it");
    let args = ["get", &link, "--items", "2-3", "-o", one];
    sandbox.run(&args).refused_with("--output names one file");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_can_be_a_stream() {
    let show = picture_and_sound().await;
    let media = serve(ServerConfig::new(10)).await;
    let clip = media.add_file("/clip.mp4", 100 * KIB, "\"c\"");
    let link = page(format!(
        "<title>Mixed</title><video src=\"{}\"></video><video src=\"{show}\"></video>",
        media.url_for("/clip.mp4")
    ))
    .await;
    let sandbox = Sandbox::new("items-stream");
    let ran = sandbox.run(&["get", &link, "--items", "all"]).ok();
    assert!(ran.err.contains("\nItem 1: saved "), "{}", ran.err);
    assert!(ran.err.contains("\nItem 2: saved "), "{}", ran.err);
    let files = sandbox.files("out");
    assert_eq!(files.len(), 2, "{files:?}");
    let read = |file: &String| std::fs::read(sandbox.path("out").join(file)).unwrap();
    assert!(files.iter().any(|file| read(file) == *clip));
    assert!(files.iter().any(|file| &read(file)[4..8] == b"ftyp"));
}

#[tokio::test(flavor = "multi_thread")]
async fn items_of_a_link_that_is_no_list() {
    let file = serve(ServerConfig::new(100 * KIB)).await;
    let media = serve(ServerConfig::new(10)).await;
    media.add_file("/clip.mp4", 100 * KIB, "\"c\"");
    let link = page(format!(
        "<title>One</title><video src=\"{}\"></video>",
        media.url_for("/clip.mp4")
    ))
    .await;
    let sandbox = Sandbox::new("items-one");
    for (link, name) in [(file.url().as_str(), "file.bin"), (&link, "One.mp4")] {
        sandbox
            .run(&["get", link, "--items", "2"])
            .refused_with("there is no item 2: this link holds one item");
        assert!(sandbox.files("").is_empty(), "{:?}", sandbox.files(""));
        for items in ["1", "all"] {
            let ran = sandbox.run(&["get", link, "--items", items]).ok();
            assert!(ran.err.contains("\nItem 1: saved "), "{}", ran.err);
            assert_eq!(sandbox.files(""), [format!("out/{name}")]);
            std::fs::remove_file(sandbox.path("out").join(name)).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_item_that_fails_leaves_the_others_and_is_tried_again() {
    let (media, link, bodies) = five_clips(200 * KIB).await;
    media.expire("/clip-4.mp4");
    let sandbox = Sandbox::new("items-failed");
    let args = ["get", &link, "--items", "2,4-5"];
    let ran = sandbox
        .run(&args)
        .fails_with("error: 1 of 3 items failed: 4\n");
    assert_saved(&ran.err, &bodies, &[2, 5]);
    assert_eq!(
        ran.err.matches("\nItem 4: failed").count(),
        1,
        "{}",
        ran.err
    );
    assert!(ran.err.ends_with("only that.\n"), "{}", ran.err);

    // The next run asks only for that one.
    let before = media.state.requests_to("/clip-2.mp4").len();
    let ran = sandbox.run(&args).fails_with("1 of 3 items failed: 4");
    assert!(ran.err.contains("has saved 2 of 3 items."), "{}", ran.err);
    assert_eq!(media.state.requests_to("/clip-2.mp4").len(), before);
    let fixed = media.add_file("/clip-4.mp4", 100 * KIB, "\"new\"");
    let mut bodies = bodies;
    bodies[3] = fixed;
    let ran = sandbox.run(&args).ok();
    assert_saved(&ran.err, &bodies, &[2, 4, 5]);
    assert_eq!(media.state.requests_to("/clip-2.mp4").len(), before);
    assert_eq!(sandbox.files("out").len(), 3);
    assert!(sandbox.files("data").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_item_that_is_gone_is_not_called_saved() {
    let (media, link, bodies) = five_clips(2 * MIB).await;
    let sandbox = Sandbox::new("items-moved");
    let args = ["get", &link, "--items", "2,4"];
    let gate = media.hold("/clip-4.mp4", 0);
    let child = sandbox.command(&args).spawn().unwrap();
    gate.holds(1).await;
    let is_whole = |file: &String| !file.ends_with(".amdpart");
    let first = sandbox.files("out").into_iter().find(is_whole).unwrap();
    let first = sandbox.path("out").join(first);
    std::fs::remove_file(&first).unwrap();
    gate.open();
    let ran = finish(child).fails_with("error: 1 of 2 items failed: 2\n");
    let gone = format!(
        "\nItem 2: failed: {} was saved, and isn't there any more\n",
        first.display()
    );
    assert!(ran.err.contains(&gone), "{}", ran.err);
    // It may have been on a disk that went away before the other began.
    let next = format!(
        "\nThe same command tries again what failed, and only that. If the folder {} was on a \
         disk that is not connected now, connect that first.\n",
        sandbox.path("out").display()
    );
    assert!(ran.err.ends_with(&next), "{}", ran.err);
    assert_saved(&ran.err, &bodies, &[4]);
    let ran = sandbox.run(&args).ok();
    assert_saved(&ran.err, &bodies, &[2, 4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_is_a_list_itself_counts_as_one() {
    let (media, _, bodies) = five_clips(100 * KIB).await;
    let clip = |n: usize| media.url_for(&format!("/clip-{n}.mp4"));
    let video = |at: String| format!("{{\"@type\":\"VideoObject\",\"name\":\"One\",{at}}}");
    let first = video(format!("\"contentUrl\":\"{}\"", clip(1)));
    let album = video("\"embedUrl\":\"/album\"".into());
    let last = video(format!("\"contentUrl\":\"{}\"", clip(5)));
    let all = format!(
        "<title>All</title><script type=\"application/ld+json\">[{first},{album},{last}]</script>"
    );
    let videos = [2, 3, 4].map(|n| format!("<video src=\"{}\"></video>", clip(n)));
    let inner = format!("<title>Album</title>{}", videos.concat());
    let base = serve_pages(vec![
        Page::new("/all", "text/html", all),
        Page::new("/album", "text/html", inner),
    ])
    .await;
    let link = format!("{base}/all");
    let sandbox = Sandbox::new("items-nested");
    let info = sandbox.run(&["info", &link]).ok();
    assert!(info.out.contains("entries:     3\n"), "{}", info.out);

    let args = ["get", &link, "--items", "2-3"];
    media.expire("/clip-3.mp4");
    let ran = sandbox
        .run(&args)
        .fails_with("error: 1 of 2 items failed: 2\n");
    let lines = |err: &str| -> Vec<String> {
        let ends = err.lines().filter(|l| l.starts_with("Item "));
        let ends = ends.filter_map(|l| l.split_whitespace().nth(2).map(|w| (l, w)));
        ends.filter(|(_, word)| *word != "downloading")
            .map(|(line, word)| format!("{}{word}", &line[5..7]))
            .collect()
    };
    let end = ["2:saved", "2:failed:", "2:saved", "3:saved"];
    assert_eq!(lines(&ran.err), end, "{}", ran.err);
    assert_eq!(sandbox.files("out").len(), 3);
    assert!(media.state.requests_to("/clip-1.mp4").is_empty());

    // The next run knows which files belong to which item.
    let before = media.state.requests_to("/clip-2.mp4").len();
    media.add_file("/clip-3.mp4", 100 * KIB, "\"3\"");
    let ran = sandbox.run(&args).ok();
    let end = ["2:saved", "2:saved", "2:saved", "3:saved"];
    assert_eq!(lines(&ran.err), end, "{}", ran.err);
    assert_eq!(media.state.requests_to("/clip-2.mp4").len(), before);
    assert_eq!(sandbox.files("").len(), 4, "{:?}", sandbox.files(""));

    // One path is no place for three files.
    let one = sandbox.path("one.mp4");
    let args = ["get", &link, "--items", "2", "-o", one.to_str().unwrap()];
    sandbox
        .run(&args)
        .refused_with("error: item 2 is a list itself, and holds 3 items; use --dir instead");
    assert_eq!(sandbox.files("").len(), 4, "{:?}", sandbox.files(""));
    let args = ["get", &link, "--items", "3", "-o", one.to_str().unwrap()];
    sandbox.run(&args).ok();
    assert!(std::fs::read(one).unwrap() == *bodies[4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn items_that_all_fail_leave_nothing_behind() {
    let videos = "<video src=\"/a.mp4\"></video><video src=\"/b.mp4\"></video>";
    let link = page(format!("<title>Gone</title>{videos}")).await;
    let sandbox = Sandbox::new("items-gone");
    let ran = sandbox
        .run(&["get", &link, "--items", "all"])
        .fails_with("error: 2 of 2 items failed: 1-2\n");
    for item in 1..=2 {
        let line = format!("\nItem {item}: failed: ");
        assert!(ran.err.contains(&line), "{}", ran.err);
    }
    assert!(!ran.err.contains("only that"), "{}", ran.err);
    assert!(sandbox.files("").is_empty(), "{:?}", sandbox.files(""));
}

/// Presses Ctrl-C. That can only be done with the tools at hand on Unix.
#[cfg(unix)]
fn interrupt(child: &Child) {
    send("-INT", child);
}

#[cfg(unix)]
fn send(signal: &str, child: &Child) {
    let sent = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
}

/// What there is to read while nothing arrives. Needs Ctrl-C to end, and a
/// terminal.
#[cfg(unix)]
mod waiting {
    use std::{
        fs::File,
        io::{Read, Write},
        net::TcpListener,
        os::{fd::OwnedFd, unix::ffi::OsStrExt},
        sync::Mutex,
        thread::JoinHandle,
    };

    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

    use super::*;

    /// A command whose standard error is read while it runs.
    struct Watched {
        child: Child,
        started: Instant,
        seen: Arc<Mutex<Vec<u8>>>,
        reader: JoinHandle<()>,
        /// The end of the terminal that the command writes to. As long as it
        /// is open, nothing written to it gets lost.
        terminal: Option<File>,
    }

    impl Watched {
        fn start(mut command: Command, on_terminal: bool) -> Self {
            let mut from = None;
            let mut terminal = None;
            if on_terminal {
                let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
                grantpt(&ours).unwrap();
                unlockpt(&ours).unwrap();
                let name = ptsname(&ours, Vec::new()).unwrap();
                let theirs = File::options()
                    .read(true)
                    .write(true)
                    .open(OsStr::from_bytes(name.as_bytes()))
                    .unwrap();
                command.stderr(theirs.try_clone().unwrap());
                terminal = Some(theirs);
                from = Some(ours);
            }
            let started = Instant::now();
            let mut child = command.spawn().unwrap();
            let from: OwnedFd = from.unwrap_or_else(|| child.stderr.take().unwrap().into());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let to = seen.clone();
            let reader = std::thread::spawn(move || {
                let mut from = File::from(from);
                let mut piece = [0; 1024];
                // Linux ends a terminal with an error.
                while let Ok(n @ 1..) = from.read(&mut piece) {
                    to.lock().unwrap().extend(&piece[..n]);
                }
            });
            Self {
                child,
                started,
                seen,
                reader,
                terminal,
            }
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.seen.lock().unwrap()).into_owned()
        }

        /// Waits until this has been written, and returns after how long.
        async fn until(&self, text: &str) -> Duration {
            until(text, || self.text().contains(text)).await;
            self.started.elapsed()
        }

        /// Ctrl-C, and what is left to read on the screen after it.
        async fn stop(self) -> Vec<String> {
            const END: &str = "the end";
            interrupt(&self.child);
            let is_terminal = self.terminal.is_some();
            assert_eq!(finish(self.child).code, Some(130));
            // Everything has been read when this has.
            if let Some(mut terminal) = self.terminal {
                terminal.write_all(END.as_bytes()).unwrap();
                until(END, || self.seen.lock().unwrap().ends_with(END.as_bytes())).await;
            } else {
                self.reader.join().unwrap();
            }
            let text = String::from_utf8(self.seen.lock().unwrap().clone()).unwrap();
            let text = text.trim_end_matches(END);
            assert_eq!(is_terminal, text.contains('\r'), "{text:?}");
            let line = |line: &str| {
                let line = line.trim_end_matches('\r');
                let last = line.rsplit('\r').next().unwrap();
                last.replace("\x1b[K", "")
            };
            text.lines().map(line).collect()
        }
    }

    /// The link to a server that takes every connection and never says a
    /// word.
    fn silent_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("http://{}/file.bin", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for connection in listener.incoming() {
                open.push(connection);
            }
        });
        link
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_never_answers() {
        let link = silent_server();
        let mut runs = Vec::new();
        for command in ["get", "info"] {
            for on_terminal in [false, true] {
                let sandbox = Sandbox::new(&format!("silent-{command}-{on_terminal}"));
                let run = Watched::start(sandbox.command(&[command, &link]), on_terminal);
                run.until("Looking at the link…").await;
                runs.push((command, on_terminal, run, sandbox));
            }
        }
        for (command, on_terminal, run, sandbox) in runs {
            let time = run
                .until("Looking at the link… still waiting after 1")
                .await;
            assert!(time >= Duration::from_secs(10), "{command}: {time:?}");
            let mut lines = run.stop().await;
            if on_terminal {
                // It was replaced.
                assert!(!lines.concat().contains("Looking"), "{lines:?}");
                lines.retain(|line| !line.is_empty());
            } else {
                let looking = ["Looking at the link…", lines[1].as_str()];
                assert_eq!(lines[..2], looking);
                lines.drain(..2);
            }
            let said: &[&str] = match command {
                "get" => &[
                    "Pausing… (press Ctrl-C again to stop immediately)",
                    "Cancelled before the download started.",
                ],
                _ => &[],
            };
            assert_eq!(lines, said, "{command}");
            assert!(sandbox.files("out").is_empty());
            assert!(sandbox.databases().is_empty());
        }
    }

    /// By the clock, so not for a machine that has other things to do. Run
    /// with `cargo test -p allmedia-cli --test cli -- --ignored first_words`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "measures time"]
    async fn the_first_words_come_within_a_second() {
        let link = silent_server();
        let sandbox = Sandbox::new("first-words");
        // The first start of a new program can take a while.
        sandbox.run(&["--version"]).ok();
        for command in ["get", "info"] {
            for on_terminal in [false, true] {
                let run = Watched::start(sandbox.command(&[command, &link]), on_terminal);
                let time = run.until("Looking at the link…").await;
                println!("{command}, on a terminal: {on_terminal}: {time:?}");
                assert!(time < Duration::from_secs(1), "{command}: {time:?}");
                run.stop().await;
            }
        }
    }

    /// The progress of one after the other in one line, and one line that
    /// stays for each at the end.
    #[tokio::test(flavor = "multi_thread")]
    async fn several_items_on_a_terminal() {
        let (media, link, _) = five_clips(2 * MIB).await;
        for n in [1, 3] {
            // Time to draw something.
            media.set_chunk_delay(&format!("/clip-{n}.mp4"), Duration::from_millis(20));
        }
        let gate = media.hold("/clip-4.mp4", MIB as u64);
        let sandbox = Sandbox::new("items-terminal");
        let args = ["get", &link, "--items", "1,3-4", "-c", "1"];
        let run = Watched::start(sandbox.command(&args), true);
        run.until("Item 4: downloading ").await;
        gate.holds(1).await;
        run.until("\r3 of 3   50.0%").await;
        let text = run.text();
        for place in ["\r1 of 3  ", "\r2 of 3  "] {
            assert!(text.contains(place), "{text:?}");
        }
        let progress = text
            .split(['\r', '\n'])
            .filter(|line| line.contains(" of 3  "));
        for line in progress {
            assert!(line.replace("\x1b[K", "").chars().count() < 80, "{line:?}");
        }
        let lines = run.stop().await;
        let starts = [
            "Item 1: downloading ",
            "Item 3: downloading ",
            "Item 4: downloading ",
            "Pausing… ",
            "Item 1: saved ",
            "Item 3: saved ",
            "Item 4: stopped at 1.00 MB of 2.00 MB",
            "Paused. Run the same command again to go on from here.",
        ];
        assert_eq!(lines.len(), starts.len(), "{lines:#?}");
        for (line, start) in lines.iter().zip(starts) {
            assert!(line.starts_with(start), "{lines:#?}");
        }
    }

    /// Nobody waits until the time is over: that it is told is what counts.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_asks_for_a_wait() {
        for status in [429, 503] {
            let server = serve(ServerConfig::new(MIB)).await;
            server.state.cap_status.store(status, Ordering::SeqCst);
            *server.state.retry_after.lock().unwrap() = "29".into();
            server.answer_only(0);
            let sandbox = Sandbox::new(&format!("limited-{status}"));
            let run = Watched::start(sandbox.command(&["get", server.url().as_str()]), false);
            let why = match status {
                429 => "127.0.0.1 is limiting downloads, waiting ",
                _ => "127.0.0.1 is too busy for now, waiting ",
            };
            run.until(why).await;
            let lines = run.stop().await;
            assert!(lines[1].contains(why), "{lines:?}");
            assert!(!lines.concat().contains("still waiting"), "{lines:?}");
            assert_eq!(server.state.rejected.load(Ordering::SeqCst), 1);
        }
    }

    /// One connection is served and the others are refused. `amd` doesn't wait
    /// for those, so neither the start nor a stall has to do with them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_limit_for_the_other_connections_is_no_reason_for_a_silence() {
        let mut runs = Vec::new();
        for wait in ["3600", "29", ""] {
            let server = serve(ServerConfig::new(5 * MIB)).await;
            // The first place is taken by the look at the link, which the
            // server holds as well.
            server.state.max_conns.store(2, Ordering::SeqCst);
            *server.state.retry_after.lock().unwrap() = wait.into();
            let gate = server.hold("/file.bin", 300 * 1024);
            let sandbox = Sandbox::new(&format!("one-served-{wait}"));
            let run = Watched::start(sandbox.command(&["get", server.url().as_str()]), false);
            gate.holds(2).await;
            runs.push((wait, server, gate, run, sandbox));
        }
        for (wait, server, _gate, run, _sandbox) in runs {
            run.until("server stopped sending ").await;
            assert!(server.state.rejected.load(Ordering::SeqCst) > 0);
            let lines = run.stop().await;
            assert!(!lines.concat().contains("limiting"), "{wait}: {lines:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_stops_sending() {
        let mut runs = Vec::new();
        for on_terminal in [false, true] {
            let server = serve(ServerConfig {
                chunk_delay: Duration::from_millis(10),
                ..ServerConfig::new(64 * MIB)
            })
            .await;
            let sandbox = Sandbox::new(&format!("stall-{on_terminal}"));
            let link = server.url();
            let args = ["get", link.as_str(), "-c", "1"];
            let run = Watched::start(sandbox.command(&args), on_terminal);
            until("some data", || {
                server.state.bytes_served_on("/file.bin") > MIB as u64
            })
            .await;
            server.set_chunk_delay("/file.bin", Duration::from_secs(60));
            runs.push((on_terminal, server, run, sandbox));
        }
        for (on_terminal, _server, run, _sandbox) in runs {
            run.until("server stopped sending ").await;
            let lines = run.stop().await;
            let stalls: Vec<&String> = lines
                .iter()
                .filter(|line| line.contains("server stopped sending "))
                .collect();
            if on_terminal {
                assert!(stalls.is_empty(), "{lines:?}");
            } else {
                // Such as `  1.7%  1.10 MB / 64.0 MB  server …`.
                assert!(stalls[0].contains(" / 64.0 MB  "), "{lines:?}");
                assert!(stalls[0].ends_with(" s ago, still trying"), "{lines:?}");
                assert!(!stalls[0].contains(" 0 B/s"), "{lines:?}");
            }
            assert!(lines.last().unwrap().starts_with("Paused at "), "{lines:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_asks_for_an_hour_is_named_with_the_time() {
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = server.hold("/file.bin", MIB as u64);
    let sandbox = Sandbox::new("rate-limited");
    let link = server.url();
    let args = ["get", link.as_str(), "-c", "1"];
    *server.state.retry_after.lock().unwrap() = "3600".into();
    let child = sandbox.command(&args).spawn().unwrap();
    gate.holds(1).await;
    server.answer_only(0);
    server.cut_connections();
    gate.open();
    let ran = finish(child).fails_with("127.0.0.1 is limiting downloads\nTry again after ");
    let (_, next) = ran.err.split_once("Try again after ").unwrap();
    let (time, next) = next.split_at(5);
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    assert!(digits(&time[..2]) && &time[2..3] == ":" && digits(&time[3..]));
    let next = next.trim_start_matches(" UTC");
    let goes_on = ". The same command goes on from what is saved (";
    assert!(next.starts_with(goes_on), "{}", ran.err);
    assert_eq!(server.state.rejected.load(Ordering::SeqCst), 1);

    // One that comes too early is told the same, and loses nothing.
    let ran = sandbox.run(&args).fails_with(" is limiting downloads\n");
    assert!(ran.err.contains(goes_on), "{}", ran.err);

    server.answer_only(None);
    let before = server.state.range_log.lock().unwrap().len();
    sandbox.run(&args).ok();
    let asked = server.state.range_log.lock().unwrap()[before..].to_vec();
    assert!(
        asked
            .iter()
            .all(|range| !range.starts_with("bytes=0-") || range == "bytes=0-0"),
        "{asked:?}"
    );
    assert!(std::fs::read(sandbox.path("out/file.bin")).unwrap() == *server.body);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_refuses_the_file_is_named() {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};

    let server = serve(ServerConfig::new(20 * KIB)).await;
    let sandbox = Sandbox::new("read-only");
    let locked = sandbox.path("locked");
    std::fs::create_dir(&locked).unwrap();
    let rights = |mode| std::fs::set_permissions(&locked, Permissions::from_mode(mode)).unwrap();
    rights(0o555);
    // Root may write anywhere, so there is nothing to see as root.
    if std::fs::write(locked.join("probe"), "").is_err() {
        let link = server.url();
        let shown = locked.display().to_string();
        let run = |option: &str, path: &Path| {
            let args = ["get", link.as_str(), option, path.to_str().unwrap()];
            let ran = sandbox.run(&args).fails_with("");
            assert!(!ran.err.contains("os error"), "{}", ran.err);
            assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
            ran.err.lines().last().unwrap().to_owned()
        };
        let words = format!("error: no permission to write in the folder {shown}");
        assert_eq!(run("-d", &locked), words);
        assert_eq!(run("-o", &locked.join("a.bin")), words);
        assert_eq!(
            run("-d", &locked.join("new")),
            format!(
                "error: couldn't make the folder {shown}/new: no permission to write in {shown}"
            )
        );
    }
    rights(0o755);
    assert!(sandbox.files("").is_empty());
}

#[cfg(unix)]
#[test]
fn a_current_folder_that_is_gone_is_told_without_a_number() {
    let sandbox = Sandbox::new("no-cwd");
    let gone = sandbox.path("cwd/gone");
    std::fs::create_dir(&gone).unwrap();
    // The shell takes the folder away and becomes `amd`.
    let mut command = Command::new("sh");
    let amd = sandbox.command(&["get", "http://127.0.0.1:9/a"]);
    command
        .args(["-c", "rmdir ../gone && exec \"$0\" \"$@\""])
        .arg(amd.get_program())
        .args(amd.get_args())
        .current_dir(&gone)
        .env("HOME", sandbox.path("home"))
        .env("ALLMEDIA_DATA_DIR", sandbox.path("data"))
        .env_remove("ALLMEDIA_DOWNLOAD_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let ran = finish(command.spawn().unwrap())
        .fails_with("error: the current folder can't be used: No such file or directory\n");
    assert!(!ran.err.contains("os error"), "{}", ran.err);
}

/// Failures in the middle of a download, and what is said to come next.
mod midway {
    use super::*;

    /// So long that what happens after the first MiB happens in time: the
    /// rest would take the server ten seconds.
    const LEN: usize = 16 * MIB;

    /// Runs `amd get <link> -c 2` until some of the file is there, does
    /// `then`, and waits for the end.
    async fn get(sandbox: &Sandbox, server: &Server, then: impl FnOnce()) -> Ran {
        server.set_chunk_delay("/file.bin", Duration::from_millis(20));
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        let before = server.state.bytes_served_on("/file.bin");
        let child = sandbox.command(&args).spawn().unwrap();
        until("some data", || {
            server.state.bytes_served_on("/file.bin") > before + MIB as u64
        })
        .await;
        then();
        server.set_chunk_delay("/file.bin", Duration::ZERO);
        tokio::task::block_in_place(|| finish(child))
    }

    /// The same command again, which has to work now.
    fn again(sandbox: &Sandbox, server: &Server, body: &[u8]) -> Ran {
        let ran = sandbox.run(&["get", server.url().as_str(), "-c", "2"]).ok();
        assert_eq!(sandbox.files(""), ["out/file.bin"]);
        let file = std::fs::read(sandbox.path("out/file.bin")).unwrap();
        assert!(file == body, "the file is another one");
        ran
    }

    /// Runs it again, and says whether it went on from what was there: a new
    /// start asks for the first byte again.
    fn goes_on(sandbox: &Sandbox, server: &Server) -> bool {
        let from = server.state.range_log.lock().unwrap().len();
        again(sandbox, server, &server.body);
        !range_starts(server, from).contains(&0)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_file_changes_on_the_server() {
        let server = serve(ServerConfig::new(LEN)).await;
        let sandbox = Sandbox::new("changed");
        let mut new = None;
        let ran = get(&sandbox, &server, || {
            new = Some(server.replace_file(2 * MIB, "\"new\""));
            server.cut_connections();
        })
        .await
        .fails_with("the file changed on the server");
        assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
        let next = "Run the same command to download the new one.\n";
        assert!(ran.err.ends_with(next), "{}", ran.err);
        // The useless part is gone.
        assert!(sandbox.files("").is_empty());
        let ran = again(&sandbox, &server, &new.unwrap());
        assert!(!ran.err.contains("saved"), "{}", ran.err);
    }

    // Windows keeps a folder in its place while a file in it is open.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_folder_goes_away() {
        let server = serve(ServerConfig::new(LEN)).await;
        let sandbox = Sandbox::new("folder-gone");
        let out = sandbox.path("out");
        let ran = get(&sandbox, &server, || std::fs::remove_dir_all(&out).unwrap())
            .await
            .fails_with(&format!("error: the folder {} is gone\n", out.display()));
        assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
        // It may be on a disk that was pulled out: nobody can tell.
        let next = " was in it. Connect its disk again, or put the folder back, and the same command \
                    goes on from there.\n";
        assert!(ran.err.ends_with(next), "{}", ran.err);
        // So the next run doesn't take it for deleted, until it is told to.
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        let words = sandbox.waits(&args, &format!("folder {} is gone", out.display()));
        assert!(words.starts_with("The saved part ("), "{words}");
        assert!(
            words.ends_with(" from there. To start over instead"),
            "{words}"
        );
        assert!(!out.exists());
        sandbox.delete_record();
        assert!(!goes_on(&sandbox, &server));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_folder_comes_back() {
        let server = serve(ServerConfig::new(LEN)).await;
        let sandbox = Sandbox::new("folder-back");
        let (out, away) = (sandbox.path("out"), sandbox.path("away"));
        get(&sandbox, &server, || std::fs::rename(&out, &away).unwrap())
            .await
            .fails_with(" is gone\n");
        std::fs::rename(&away, &out).unwrap();
        assert!(goes_on(&sandbox, &server));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_partial_file_goes_away() {
        let server = serve(ServerConfig::new(LEN)).await;
        let sandbox = Sandbox::new("part-gone");
        let part = sandbox.path("out/file.bin.amdpart");
        let ran = get(&sandbox, &server, || std::fs::remove_file(&part).unwrap())
            .await
            .fails_with("file.bin.amdpart was moved or deleted");
        assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
        let next = "\nNothing could be kept, so the same command starts over.\n";
        assert!(ran.err.ends_with(next), "{}", ran.err);
        assert!(!goes_on(&sandbox, &server));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_server_fails() {
        let server = serve(ServerConfig::new(LEN)).await;
        let sandbox = Sandbox::new("server-fails");
        let valid = |path: &str| *server.state.valid_path.lock().unwrap() = path.into();
        let ran = get(&sandbox, &server, || {
            valid("/elsewhere");
            server.cut_connections();
        })
        .await
        .fails_with("");
        assert!(ran.err.contains("\nProgress kept ("), "{}", ran.err);
        valid("/file.bin");
        assert!(goes_on(&sandbox, &server));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_server_fails_and_the_progress_cannot_be_saved() {
        let server = serve(ServerConfig::new(LEN)).await;
        let sandbox = Sandbox::new("fails-unsaved");
        let valid = |path: &str| *server.state.valid_path.lock().unwrap() = path.into();
        let fail = || {
            valid("/elsewhere");
            server.cut_connections();
        };
        get(&sandbox, &server, fail).await.fails_with("");
        let full = sandbox.fill_disk();
        valid("/file.bin");
        let ran = get(&sandbox, &server, fail).await.fails_with("");
        assert!(ran.err.contains("\nThe progress ("), "{}", ran.err);
        let end = format!(" of 16.0 MB) couldn't be saved: {full}. The next run may start over.\n");
        assert!(ran.err.ends_with(&end), "{}", ran.err);
        assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
    }
}

const PACKED: &str = "The server sent the file packed with gzip, so its name ends in .gz.";

/// Bytes that are packed are never saved under a name that says otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_server_packs_gets_its_ending_after_an_exact_name() {
    let server = serve(ServerConfig::new(20 * KIB)).await;
    server.set_header("/file.bin", "Content-Encoding", "gzip");
    let sandbox = Sandbox::new("packed");
    let out = sandbox.path("out/t.csv");
    std::fs::write(&out, b"mine").unwrap();
    let link = server.url();
    let args = ["get", link.as_str(), "--force", "-o", out.to_str().unwrap()];
    for names in [
        &["t.csv", "t.csv.gz"][..],
        // The one from before is not what `--force` is about.
        &["t.csv", "t.csv (1).gz", "t.csv.gz"],
    ] {
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains(PACKED), "{}", ran.err);
        assert_eq!(sandbox.files("out"), names);
        let new = names[1];
        assert!(ran.err.contains(&format!("{new} (20.0 KB)")), "{}", ran.err);
        let saved = std::fs::read(sandbox.path("out").join(new)).unwrap();
        assert_eq!(saved, *server.body);
    }
    assert_eq!(std::fs::read(&out).unwrap(), b"mine");

    // The longest name a disk takes has no room for the ending.
    let sandbox = Sandbox::new("packed-long");
    for length in [253, 255] {
        let stem = "n".repeat(length - 4);
        let out = sandbox.path(&format!("out/{stem}.csv"));
        let ran = sandbox
            .run(&["get", link.as_str(), "-o", out.to_str().unwrap()])
            .ok();
        assert!(ran.err.contains(PACKED), "{}", ran.err);
        let [name] = &sandbox.files("out")[..] else {
            panic!("{:?}", sandbox.files("out"));
        };
        assert_eq!(*name, format!("{}.csv.gz", &stem[..248]));
        let saved = sandbox.path("out").join(name);
        assert_eq!(std::fs::read(&saved).unwrap(), *server.body);
        std::fs::remove_file(saved).unwrap();
    }

    // A name that says it already is kept.
    let sandbox = Sandbox::new("packed-already");
    let out = sandbox.path("out/u.csv.gz");
    let ran = sandbox
        .run(&["get", link.as_str(), "-o", out.to_str().unwrap()])
        .ok();
    assert!(!ran.err.contains(PACKED), "{}", ran.err);
    assert_eq!(std::fs::read(&out).unwrap(), *server.body);
}

/// The same for one item of a list.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_the_server_packs_gets_its_ending_too() {
    let (media, link, bodies) = five_clips(20 * KIB).await;
    media.set_header("/clip-3.mp4", "Content-Encoding", "gzip");
    let sandbox = Sandbox::new("packed-item");
    let one = sandbox.path("out/one.mp4");
    let args = ["get", &link, "--items", "3", "-o", one.to_str().unwrap()];
    let ran = sandbox.run(&args).ok();
    assert_saved(&ran.err, &bodies, &[3]);
    assert!(ran.err.contains(PACKED), "{}", ran.err);
    assert_eq!(sandbox.files("out"), ["one.mp4.gz"]);
}

/// Ctrl-C can only be sent with the tools at hand on Unix.
#[cfg(unix)]
mod interrupted {
    use super::*;

    /// Runs the command until the server has sent `bytes`, then Ctrl-C.
    async fn stop_after(sandbox: &Sandbox, server: &Server, args: &[&str], bytes: usize) -> Ran {
        let child = sandbox.command(args).spawn().unwrap();
        until("some data", || {
            server.state.bytes_served.load(Ordering::SeqCst) > bytes as u64
        })
        .await;
        interrupt(&child);
        finish(child)
    }

    async fn slow_server(len: usize) -> Server {
        serve(ServerConfig {
            chunk_delay: Duration::from_millis(10),
            ..ServerConfig::new(len)
        })
        .await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_command_continues() {
        let server = slow_server(8 * MIB).await;
        let sandbox = Sandbox::new("resume");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2", "-l", "1G"];

        let ran = stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        assert!(ran.err.contains("Downloading "), "{}", ran.err);
        assert!(ran.err.contains("Paused at "), "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);
        let left = sandbox.files("data");
        assert!(!left.iter().any(|f| f.ends_with("-wal")), "{left:?}");
        assert_eq!(sandbox.files("out"), ["file.bin.amdpart"]);
        let begun = range_starts(&server, 0);
        assert_eq!(begun.len(), 2, "{begun:?}");

        let from = server.state.range_log.lock().unwrap().len();
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains("(8.00 MB; "), "{}", ran.err);
        assert!(ran.err.contains(" saved by the last run)"), "{}", ran.err);
        assert!(!ran.err.contains("starting over"), "{}", ran.err);
        let asked = range_starts(&server, from);
        assert!(!asked.is_empty());
        assert!(
            asked.iter().all(|start| !begun.contains(start)),
            "{asked:?} asks again for what {begun:?} brought"
        );
        assert_eq!(sandbox.files(""), ["out/file.bin"]);
        assert_eq!(
            std::fs::read(sandbox.path("out/file.bin")).unwrap(),
            *server.body
        );
    }

    /// `kill`, a logout, and a terminal that is closed.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_command_continues_after_any_signal() {
        for signals in [&["-TERM"][..], &["-HUP"], &["-HUP", "-HUP"]] {
            let server = slow_server(8 * MIB).await;
            let sandbox = Sandbox::new(&format!("resume{}", signals.concat()));
            let link = server.url();
            let args = ["get", link.as_str(), "-c", "2"];
            let child = sandbox.command(&args).spawn().unwrap();
            until("some data", || {
                server.state.bytes_served.load(Ordering::SeqCst) > 2 * MIB as u64
            })
            .await;
            for signal in signals {
                send(signal, &child);
            }
            let ran = finish(child).stopped();
            let (_, saved) = ran.err.split_once("\nPaused at ").expect(&ran.err);
            let (saved, _) = saved.split_once(" of 8.00 MB.").expect(&ran.err);

            let served = server.state.bytes_served.load(Ordering::SeqCst);
            let ran = sandbox.run(&args).ok();
            let goes_on = format!("(8.00 MB; {saved} saved by the last run)");
            assert!(ran.err.contains(&goes_on), "{saved}: {}", ran.err);
            let served = server.state.bytes_served.load(Ordering::SeqCst) - served;
            assert!(served < 7 * MIB as u64, "{served} is nearly all of it");
            assert_eq!(sandbox.files(""), ["out/file.bin"]);
            assert!(std::fs::read(sandbox.path("out/file.bin")).unwrap() == *server.body);
        }
    }

    /// That is what `nohup` is for.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_that_is_to_outlive_its_terminal_does() {
        let server = serve(ServerConfig::new(4 * MIB)).await;
        let sandbox = Sandbox::new("nohup");
        let gate = server.hold("/file.bin", MIB as u64);
        let link = server.url();
        let plain = sandbox.command(&["get", link.as_str(), "-c", "1"]);
        let mut command = Command::new("nohup");
        command.arg(plain.get_program()).args(plain.get_args());
        command.envs(plain.get_envs().filter_map(|(k, v)| Some((k, v?))));
        command
            .current_dir(sandbox.path("cwd"))
            .stdin(Stdio::null());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        gate.holds(1).await;
        send("-HUP", &child);
        gate.open();
        let ran = finish(child).ok();
        assert!(!ran.err.contains("Pausing"), "{}", ran.err);
        assert!(std::fs::read(sandbox.path("out/file.bin")).unwrap() == *server.body);
    }

    /// Every file and folder at `path`, and who may do what with it.
    fn rights(path: &Path, found: &mut Vec<(String, u32)>) {
        use std::os::unix::fs::PermissionsExt;

        // One of a run that is under way can be gone again.
        let Ok(about) = std::fs::metadata(path) else {
            return;
        };
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        found.push((name, about.permissions().mode() & 0o777));
        if about.is_dir() {
            for entry in std::fs::read_dir(path).unwrap() {
                rights(&entry.unwrap().path(), found);
            }
        }
    }

    /// Lets others read the only file whose name ends like this, as an older
    /// version did.
    fn open_to_others(sandbox: &Sandbox, end: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let mut files = sandbox.files("data");
        files.retain(|file| file.ends_with(end));
        let [file] = files.as_slice() else {
            panic!("{files:?}");
        };
        let path = sandbox.path("data").join(file);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        path
    }

    /// Links can hold what gives access to somebody's account.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_its_owner_can_read_what_is_kept() {
        #[track_caller]
        fn assert_private(sandbox: &Sandbox, notes: &[&str]) {
            let mut found = Vec::new();
            rights(&sandbox.path("data"), &mut found);
            for (name, mode) in &found {
                let is_folder = ["data", "cli", "logs"].contains(&name.as_str());
                let right = if is_folder { 0o700 } else { 0o600 };
                assert_eq!(*mode, right, "{name} has {mode:o}");
            }
            for note in notes {
                let is_there = found.iter().any(|(name, _)| name.ends_with(note));
                assert!(is_there, "{note}: {found:?}");
            }
        }
        let server = slow_server(8 * MIB).await;
        let sandbox = Sandbox::new("private");
        let link = server.url();
        let args = ["get", link.as_str()];
        stop_after(&sandbox, &server, &args, MIB).await.stopped();
        assert_private(&sandbox, &[".sqlite3", ".sqlite3.options", "amd.log"]);

        // What is set aside too.
        open_to_others(&sandbox, ".options");
        let database = open_to_others(&sandbox, ".sqlite3");
        std::fs::write(&database, "no database").unwrap();
        let served = server.state.bytes_served.load(Ordering::SeqCst) as usize;
        let ran = stop_after(&sandbox, &server, &args, served + MIB).await;
        let err = ran.stopped().err;
        assert!(err.contains("is damaged"), "{err}");
        let aside = ["damaged.sqlite3", "damaged.sqlite3.options"];
        assert_private(&sandbox, &aside);

        let (media, list, _) = five_clips(4 * MIB).await;
        let gate = media.hold("/clip-2.mp4", MIB as u64);
        let sandbox = Sandbox::new("private-items");
        for run in 1..=2 {
            let args = ["get", &list, "--items", "2-3", "-c", "1"];
            let child = sandbox.command(&args).spawn().unwrap();
            // Of a run that has saved nothing yet, nothing is kept.
            gate.holds(run).await;
            until("some of the clip on the disk", || {
                let files = sandbox.files("out");
                let part = files.iter().find(|file| file.ends_with(".amdpart"));
                part.is_some_and(|part| {
                    let part = std::fs::read(sandbox.path("out").join(part)).unwrap();
                    part.iter().any(|byte| *byte != 0)
                })
            })
            .await;
            interrupt(&child);
            finish(child).stopped();
            assert_private(&sandbox, &[".sqlite3.items"]);
            open_to_others(&sandbox, ".items");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chosen_items_go_on_after_a_pause() {
        let (media, link, bodies) = five_clips(4 * MIB).await;
        // The first goes through, the second stops in the middle.
        let gate = media.hold("/clip-4.mp4", MIB as u64);
        let sandbox = Sandbox::new("items-pause");
        let args = ["get", &link, "--items", "2,4-5", "-c", "2"];
        let child = sandbox.command(&args).spawn().unwrap();
        gate.holds(2).await;
        until("the partial file", || {
            let files = sandbox.files("out");
            files.iter().any(|f| f.ends_with(".amdpart"))
        })
        .await;
        interrupt(&child);
        let ran = finish(child).stopped();
        assert_saved(&ran.err, &bodies, &[2]);
        assert!(ran.err.contains("\nItem 4: stopped at "), "{}", ran.err);
        assert!(ran.err.contains("\nNot begun: 5\n"), "{}", ran.err);
        assert!(ran.err.ends_with(" to go on from here.\n"), "{}", ran.err);
        let asked = |n| media.state.requests_to(&format!("/clip-{n}.mp4")).len();
        let before = [asked(2), asked(4)];
        assert_eq!(asked(5), 0);
        assert!(!ran.err.contains("earlier run"), "{}", ran.err);

        // With other items it is another download, and this one stays.
        let left = sandbox.files("data");
        let earlier = "An earlier run with --items 2,4-5 isn't finished. To go on with that \
                       one, give the same items.\n";
        let ran = sandbox.run(&["get", &link, "--items", "1"]).ok();
        assert!(ran.err.starts_with(earlier), "{}", ran.err);
        assert_saved(&ran.err, &bodies, &[1]);
        let ran = sandbox.run(&["get", &link]).fails_with("5 items");
        assert!(ran.err.starts_with(earlier), "{}", ran.err);
        let elsewhere = sandbox.path("elsewhere");
        let elsewhere = elsewhere.to_str().unwrap();
        let ran = sandbox.run(&["get", &link, "--items", "1", "-d", elsewhere]);
        assert!(!ran.ok().err.contains("earlier run"));
        assert_eq!(sandbox.files("data"), left);

        gate.open();
        // Time for a word about it.
        media.set_chunk_delay("/clip-4.mp4", Duration::from_millis(20));
        let served = media.state.bytes_served_on("/clip-4.mp4");
        let ran = sandbox.run(&args).ok();
        assert!(!ran.err.contains("earlier run"), "{}", ran.err);
        assert_saved(&ran.err, &bodies, &[2, 4, 5]);
        assert!(ran.err.contains("has saved 1 of 3 items."), "{}", ran.err);
        assert!(ran.err.contains(" saved by the last run)"), "{}", ran.err);
        assert_eq!(asked(2), before[0], "the finished one isn't asked for");
        assert!(asked(4) > before[1]);
        let rest = media.state.bytes_served_on("/clip-4.mp4") - served;
        assert!(rest < 4 * MIB as u64, "{rest} is all of it again");
        assert_eq!(sandbox.files("out").len(), 4, "{:?}", sandbox.files("out"));
        assert!(sandbox.files("data").is_empty());
    }

    /// Runs the command until the server holds one connection to this clip
    /// back, does `then`, and presses Ctrl-C.
    async fn stop_at_clip(
        sandbox: &Sandbox,
        media: &Server,
        args: &[&str],
        clip: usize,
        then: impl FnOnce(),
    ) -> Ran {
        let path = format!("/clip-{clip}.mp4");
        let gate = media.hold(&path, MIB as u64);
        let child = sandbox.command(args).spawn().unwrap();
        gate.holds(1).await;
        then();
        interrupt(&child);
        let ran = finish(child).stopped();
        gate.open();
        until("the end of the transfer", || {
            media.state.active_on(&path) == 0
        })
        .await;
        ran
    }

    /// The folder goes away while one of the items is downloaded.
    #[tokio::test(flavor = "multi_thread")]
    async fn items_whose_folder_went_away_are_told_as_they_are() {
        let (media, link, bodies) = five_clips(4 * MIB).await;
        let sandbox = Sandbox::new("items-folder-gone");
        let (out, away) = (sandbox.path("out"), sandbox.path("away"));
        let shown = out.display();
        let args = ["get", &link, "--items", "2,4-5", "-c", "1"];
        // How far it was is up to the moment. Whether that was deleted with
        // the folder, nobody can tell.
        let end = |ran: &Ran, item: usize, not_begun: &str| {
            let (_, end) = ran
                .err
                .split_once(&format!("Item {item}: stopped at "))
                .unwrap();
            let (_, end) = end.split_once(" of 4.00 MB\n").unwrap();
            let next = format!(
                "Not begun: {not_begun}\nStopped. The folder {shown} is gone. \
                 Connect its disk again, "
            );
            assert!(end.starts_with(&next), "{}", ran.err);
        };
        let not_there = " was saved, and isn't there any more\n";
        let wrong = |ran: &Ran| {
            ["Cancelled", "Paused", ": saved "]
                .into_iter()
                .find(|words| ran.err.contains(words))
        };

        let delete = || std::fs::remove_dir_all(&out).unwrap();
        let ran = stop_at_clip(&sandbox, &media, &args, 2, delete).await;
        end(&ran, 2, "4-5");
        assert_eq!(wrong(&ran), None, "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);

        // The next run can't know that it was deleted. What it says to do
        // then works.
        let gone = format!("folder {shown} is gone");
        let words = sandbox.waits(&args, &gone);
        assert!(
            words.starts_with("What the last run saved was in it. "),
            "{words}"
        );
        assert!(!out.exists());
        sandbox.delete_record();

        // The second. The first is complete, and went with the folder.
        let ran = stop_at_clip(&sandbox, &media, &args, 4, delete).await;
        assert!(ran.err.contains(not_there), "{}", ran.err);
        end(&ran, 4, "5");
        assert!(ran.err.contains("\nItem 2: failed: "), "{}", ran.err);
        assert_eq!(wrong(&ran), None, "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);

        // Another folder in its place changes nothing.
        std::fs::create_dir(&out).unwrap();
        sandbox.waits(&args, &format!("{gone}, and another one is in its place"));
        assert_eq!(sandbox.files("out"), [""; 0]);
        sandbox.delete_record();

        // It comes back, and what was complete is used.
        let asked = || media.state.requests_to("/clip-2.mp4").len();
        let hide = || std::fs::rename(&out, &away).unwrap();
        stop_at_clip(&sandbox, &media, &args, 4, hide).await;
        std::fs::rename(&away, &out).unwrap();
        let before = asked();
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[2, 4, 5]);
        assert_eq!(asked(), before);
        assert!(sandbox.files("data").is_empty());
    }

    /// As with a disk that is unplugged and comes back: a run in between must
    /// not take what is on it for deleted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_while_the_folder_is_away_forgets_no_item() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        let (media, link, bodies) = five_clips(4 * MIB).await;
        let sandbox = Sandbox::new("items-away");
        let (disk, folder) = (sandbox.path("disk"), sandbox.path("disk/clips"));
        std::fs::create_dir(&disk).unwrap();
        let shown = folder.to_str().unwrap();
        let args = ["get", &link, "--items", "all", "-c", "1", "-d", shown];
        let ran = stop_at_clip(&sandbox, &media, &args, 4, || {}).await;
        assert_saved(&ran.err, &bodies, &[1, 2, 3]);

        let away = sandbox.path("away");
        std::fs::rename(&folder, &away).unwrap();
        let requests = || media.state.requests.load(Ordering::SeqCst);
        let before = requests();
        let other_format = [&args[..], &["-f", "b"]].concat();
        let rights = |mode| std::fs::set_permissions(&disk, Permissions::from_mode(mode)).unwrap();
        // Whether or not the folder could be made again.
        for mode in [0o555, 0o755] {
            rights(mode);
            for args in [&args[..], &other_format] {
                let ran = sandbox
                    .run(args)
                    .fails_with(&format!("error: the folder {shown} isn't there\n"));
                assert!(ran.err.contains(" connect that first. "), "{}", ran.err);
                assert_eq!(sandbox.databases().len(), 1);
                assert!(!folder.exists());
            }
        }
        assert_eq!(requests(), before, "nothing is asked for");

        std::fs::rename(&away, &folder).unwrap();
        let asked = |n| media.state.requests_to(&format!("/clip-{n}.mp4")).len();
        let finished = [asked(1), asked(2), asked(3)];
        let served = media.state.bytes_served_on("/clip-4.mp4");
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains("has saved 3 of 5 items."), "{}", ran.err);
        assert_saved(&ran.err, &bodies, &[1, 2, 3, 4, 5]);
        assert_eq!([asked(1), asked(2), asked(3)], finished);
        let rest = media.state.bytes_served_on("/clip-4.mp4") - served;
        assert!(rest < 4 * MIB as u64, "{rest} is all of it again");
        assert_eq!(sandbox.files("").len(), 5, "{:?}", sandbox.files(""));
    }

    /// What is finished is on a disk that is out, and there is another folder
    /// in its place. The other item has nothing that it could wait for.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_finished_item_is_waited_for_when_another_folder_is_in_its_place() {
        let (media, link, bodies) = five_clips(64 * KIB).await;
        let sandbox = Sandbox::new("items-another-folder");
        let (folder, away) = (sandbox.path("clips"), sandbox.path("away"));
        let shown = folder.to_str().unwrap();
        let args = ["get", &link, "--items", "1-2", "-d", shown];
        media.state.expired_status.store(410, Ordering::SeqCst);
        media.expire("/clip-2.mp4");
        let ran = sandbox.run(&args).fails_with("1 of 2 items failed: 2\n");
        assert_saved(&ran.err, &bodies, &[1]);

        std::fs::rename(&folder, &away).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let mut notes = sandbox.files("data");
        notes.retain(|file| file.ends_with(".sqlite3.disk"));
        let note = sandbox.path("data").join(&notes[0]);
        let own = std::fs::read(&note).unwrap();
        // As if the folder that is away were on a disk of its own.
        std::fs::write(&note, "disk-1 5 5\n").unwrap();
        media.add_body("/clip-2.mp4", bodies[1].to_vec(), "\"2\"");
        let requests = || media.state.requests.load(Ordering::SeqCst);
        let before = requests();
        let record = sandbox.path("data").join(&sandbox.databases()[0]);
        let next = format!(
            "error: the folder {shown} is gone, and another one is in its place\nWhat the last \
             run saved was in it. Connect its disk again, or put the folder back, and the same \
             command goes on from there. To start over instead, delete {}.\n",
            record.display()
        );
        for _ in 0..2 {
            let ran = sandbox.run(&args).fails_with(&next);
            assert!(!ran.err.contains("Saved"), "{}", ran.err);
        }
        assert_eq!(requests(), before, "nothing is asked for");
        assert_eq!(sandbox.files("clips"), [""; 0]);

        std::fs::remove_dir(&folder).unwrap();
        std::fs::rename(&away, &folder).unwrap();
        std::fs::write(&note, own).unwrap();
        let asked = media.state.requests_to("/clip-1.mp4").len();
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[1, 2]);
        assert_eq!(media.state.requests_to("/clip-1.mp4").len(), asked);
        assert_eq!(sandbox.files("").len(), 2, "{:?}", sandbox.files(""));
    }

    /// The disk is unplugged in the middle of a run that goes on to its end.
    #[tokio::test(flavor = "multi_thread")]
    async fn items_that_fail_as_the_folder_went_away_name_it() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        let (media, link, bodies) = five_clips(2 * MIB).await;
        let sandbox = Sandbox::new("items-unplugged");
        let (disk, folder) = (sandbox.path("disk"), sandbox.path("disk/clips"));
        std::fs::create_dir(&disk).unwrap();
        let rights = |mode| std::fs::set_permissions(&disk, Permissions::from_mode(mode)).unwrap();
        rights(0o555);
        let may_write_anywhere = std::fs::write(disk.join("probe"), "").is_ok();
        rights(0o755);
        if may_write_anywhere {
            return; // As root the folder is made again.
        }
        let shown = folder.to_str().unwrap();
        let args = ["get", &link, "--items", "1-3", "-c", "1", "-d", shown];
        let away = sandbox.path("away");
        // Runs the command, and the folder goes away during this item.
        let words = sandbox.path("words");
        let run = async |item: usize| {
            let gate = media.hold(&format!("/clip-{item}.mp4"), MIB as u64);
            let mut command = sandbox.command(&args);
            command.stderr(std::fs::File::create(&words).unwrap());
            let child = command.spawn().unwrap();
            let read = || std::fs::read_to_string(&words).unwrap();
            gate.holds(1).await;
            let begins = format!("Item {item}: downloading ");
            until(&begins, || read().contains(&begins)).await;
            std::fs::rename(&folder, &away).unwrap();
            rights(0o555);
            gate.open();
            let mut ran = finish(child);
            ran.err = read();
            std::fs::remove_file(&words).unwrap();
            rights(0o755);
            ran.fails_with("error: 3 of 3 items failed: 1-3\n")
        };
        let goes_on = format!(
            "\nThe folder {shown} is gone. Connect its disk again, or put the folder back, and \
             the same command goes on with what is in it.\n"
        );
        let starts_over = format!(
            "\nThe folder {shown} is gone, and nothing could be kept, so the same command starts \
             over. If the folder was on a disk, connect that first; if it was deleted, make it \
             again.\n"
        );
        let asked = |n| media.state.requests_to(&format!("/clip-{n}.mp4")).len();

        // The first item, and of that the server sends no parts: whatever
        // there is in the folder is of no use.
        media.state.ranges.store(false, Ordering::SeqCst);
        let ran = run(1).await;
        assert!(ran.err.ends_with(&starts_over), "{}", ran.err);
        assert!(!ran.err.contains("kept)"), "{}", ran.err);
        std::fs::rename(&away, &folder).unwrap();

        // Now it sends them, so there is something to go on with.
        media.state.ranges.store(true, Ordering::SeqCst);
        let ran = run(1).await;
        assert!(ran.err.ends_with(&goes_on), "{}", ran.err);
        std::fs::rename(&away, &folder).unwrap();
        assert_eq!(sandbox.files("disk/clips").len(), 1);

        let ran = run(2).await;
        assert!(ran.err.ends_with(&goes_on), "{}", ran.err);
        std::fs::rename(&away, &folder).unwrap();
        let before = asked(1);
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[1, 2, 3]);
        assert_eq!(asked(1), before);
        assert_eq!(sandbox.files("").len(), 3, "{:?}", sandbox.files(""));
    }

    /// For a moment the page has other things than the items that the last run
    /// has begun. A command that is refused for that changes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_list_that_is_short_for_a_moment_costs_no_progress() {
        let (media, link, bodies) = five_clips(4 * MIB).await;
        let clip = |n: usize| media.url_for(&format!("/clip-{n}.mp4"));
        let short = page(format!("<video src=\"{}\"></video>", clip(1))).await;
        let two = [1, 2].map(|n| format!("<video src=\"{}\"></video>", clip(n)));
        let two = page(two.concat()).await;
        let show = |page: &str| {
            *media.state.redirects.lock().unwrap() = vec![("/list".into(), page.to_owned())];
        };
        show(&link);
        let list = media.url_for("/list");
        let sandbox = Sandbox::new("items-short-list");
        let args = ["get", list.as_str(), "--items", "1-3", "-c", "1"];
        let ran = stop_at_clip(&sandbox, &media, &args, 2, || {}).await;
        assert!(ran.err.contains("\nItem 2: stopped at "), "{}", ran.err);
        // The first has to be chosen again, so the list is looked at.
        let first = sandbox.files("out");
        let first = first.iter().find(|file| !file.ends_with(".amdpart"));
        std::fs::remove_file(sandbox.path("out").join(first.unwrap())).unwrap();

        let left = sandbox.files("");
        for (page, item, holds) in [(&short, 2, "one item"), (&two, 3, "2 items")] {
            show(page);
            let ran = sandbox
                .run(&args)
                .refused_with(&format!("there is no item {item}: this link holds {holds}"));
            assert!(!ran.err.contains("downloaded again"), "{}", ran.err);
            assert_eq!(sandbox.files(""), left);
        }
        show(&link);
        let served = media.state.bytes_served_on("/clip-2.mp4");
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[1, 2, 3]);
        let rest = media.state.bytes_served_on("/clip-2.mp4") - served;
        assert!(rest < 4 * MIB as u64, "{rest} is all of it again");
        assert_eq!(sandbox.files("").len(), 3, "{:?}", sandbox.files(""));
    }

    /// Without ranges a server can't go on in the middle of a file.
    #[tokio::test(flavor = "multi_thread")]
    async fn items_that_have_to_start_over_are_told_so() {
        let (media, link, bodies) = five_clips(4 * MIB).await;
        media.state.ranges.store(false, Ordering::SeqCst);
        let sandbox = Sandbox::new("items-no-ranges");
        let line = "\nItem 2: stopped; nothing could be kept, so it starts over\n";
        for (items, end) in [
            (
                "2",
                "Stopped. Nothing could be kept, so the next run starts over.\n",
            ),
            (
                "1-3",
                "Not begun: 3\nPaused. Run the same command again to go on from here.\n",
            ),
        ] {
            let args = ["get", &link, "--items", items];
            let ran = stop_at_clip(&sandbox, &media, &args, 2, || {}).await;
            assert!(ran.err.ends_with(&format!("{line}{end}")), "{}", ran.err);
            assert!(!ran.err.contains("Cancelled"), "{}", ran.err);
            // Only what the next run can use is left.
            let left = if items == "2" { 0 } else { 1 };
            assert_eq!(sandbox.databases().len(), left);
            assert_eq!(sandbox.files("out").len(), left);
        }
        let ran = sandbox.run(&["get", &link, "--items", "1-3"]).ok();
        assert_saved(&ran.err, &bodies, &[1, 2, 3]);
        assert_eq!(sandbox.files("").len(), 3, "{:?}", sandbox.files(""));
    }

    /// The second run has to look at the list again and is stopped while it
    /// does. The third must not take what that left for one of the items.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_while_the_list_is_looked_at_again() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::atomic::AtomicBool,
        };

        let (media, _, bodies) = five_clips(2 * MIB).await;
        let videos = [1, 2].map(|n| {
            let src = media.url_for(&format!("/clip-{n}.mp4"));
            format!("<video src=\"{src}\"></video>")
        });
        let html = format!("<title>Two</title>{}", videos.concat());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("http://{}/watch", listener.local_addr().unwrap());
        // While this is set, the page takes connections and says nothing.
        let silent = Arc::new(AtomicBool::new(false));
        let asked = Arc::new(AtomicBool::new(false));
        let (is_silent, was_asked) = (silent.clone(), asked.clone());
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for connection in listener.incoming() {
                let mut connection = connection.unwrap();
                let _ = connection.read(&mut [0; 4096]);
                if is_silent.load(Ordering::SeqCst) {
                    was_asked.store(true, Ordering::SeqCst);
                    open.push(connection);
                    continue;
                }
                let _ = write!(
                    connection,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{html}",
                    html.len()
                );
            }
        });

        let sandbox = Sandbox::new("items-look-again");
        let args = ["get", &link, "--items", "all", "-c", "2"];
        // The second item is complete, the first is not.
        media.expire("/clip-1.mp4");
        sandbox.run(&args).fails_with("1 of 2 items failed: 1");
        // Now the second has to be chosen again.
        for file in sandbox.files("out") {
            std::fs::remove_file(sandbox.path("out").join(file)).unwrap();
        }
        silent.store(true, Ordering::SeqCst);
        let child = sandbox.command(&args).spawn().unwrap();
        until("the page", || asked.load(Ordering::SeqCst)).await;
        interrupt(&child);
        finish(child).stopped();

        silent.store(false, Ordering::SeqCst);
        media.add_body("/clip-1.mp4", bodies[0].to_vec(), "\"1\"");
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[1, 2]);
        assert_eq!(sandbox.files("out").len(), 2, "{:?}", sandbox.files("out"));
        assert!(sandbox.files("data").is_empty());
    }

    /// Another format makes other files of all items, and a fresh cookie only
    /// matters to those that are not finished.
    #[tokio::test(flavor = "multi_thread")]
    async fn chosen_items_with_other_options() {
        let (media, link, bodies) = five_clips(2 * MIB).await;
        let sandbox = Sandbox::new("items-options");
        let args = ["get", &link, "--items", "1-2", "-c", "2"];
        let asked = |n| media.state.requests_to(&format!("/clip-{n}.mp4")).len();
        let mut finished = 0;
        for (more, words, first_again) in [
            (&[][..], "", true),
            (
                &["-H", "Cookie: a=b"],
                "The last run used other headers; its partial downloads are replaced.",
                false,
            ),
            (
                &["-H", "Cookie: a=b", "-f", "b"],
                "The last run used another format, so all items are downloaded again.",
                true,
            ),
        ] {
            let args = [&args[..], more].concat();
            let gate = media.hold("/clip-2.mp4", MIB as u64);
            let child = sandbox.command(&args).spawn().unwrap();
            gate.holds(2).await;
            interrupt(&child);
            let ran = finish(child).stopped();
            assert!(ran.err.contains(words), "{}", ran.err);
            assert_saved(&ran.err, &bodies, &[1]);
            assert_eq!(asked(1) > finished, first_again, "{}", ran.err);
            finished = asked(1);
            gate.open();
            // The next one is not for those that were held here.
            until("the end of the old transfers", || {
                media.state.active_on("/clip-2.mp4") == 0
            })
            .await;
        }
        let ran = sandbox
            .run(&[&args[..], &["-H", "Cookie: a=b", "-f", "b"]].concat())
            .ok();
        assert_saved(&ran.err, &bodies, &[1, 2]);
        assert_eq!(asked(1), finished);
        // Of the first item two files, as it was finished twice.
        assert_eq!(sandbox.files("out").len(), 3, "{:?}", sandbox.files("out"));
        assert!(sandbox.files("data").is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_the_server_packs_gets_its_ending_after_a_pause_too() {
        let server = slow_server(8 * MIB).await;
        server.set_header("/file.bin", "Content-Encoding", "gzip");
        let sandbox = Sandbox::new("packed-pause");
        let (link, out) = (server.url(), sandbox.path("out/t.csv"));
        let args = ["get", link.as_str(), "-o", out.to_str().unwrap()];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains(PACKED), "{}", ran.err);
        assert_eq!(sandbox.files(""), ["out/t.csv.gz"]);
        let saved = std::fs::read(sandbox.path("out/t.csv.gz")).unwrap();
        assert!(saved == *server.body);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pause_that_cannot_be_saved_promises_nothing() {
        let server = slow_server(16 * MIB).await;
        let sandbox = Sandbox::new("pause-unsaved");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        let full = sandbox.fill_disk();

        let served = server.state.bytes_served.load(Ordering::SeqCst) as usize;
        let ran = stop_after(&sandbox, &server, &args, served + 2 * MIB)
            .await
            .stopped();
        assert!(ran.err.contains("\nStopped at "), "{}", ran.err);
        let end = format!(
            " of 16.0 MB, but the progress couldn't be saved: {full}. \
             The next run may start over.\n"
        );
        assert!(ran.err.ends_with(&end), "{}", ran.err);
        for promise in ["Paused at", "to resume"] {
            assert!(!ran.err.contains(promise), "{}", ran.err);
        }

        // The next command can't change it either. When the disk is full
        // before it starts, SQLite has other words for that:
        // `a_data_disk_without_room_is_named`.
        sandbox.run(&args).fails_with(&format!("error: {full}\n"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn records_that_cannot_be_opened_are_named_and_kept() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("no-records");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        // In the way of a file that SQLite makes beside the database.
        let log = format!("{}-wal", sandbox.databases()[0]);
        let log = sandbox.path("data").join(log);
        std::fs::create_dir(&log).unwrap();
        let words = format!(
            "error: the records in {} can't be used: ",
            sandbox.records()
        );
        let ran = sandbox.run(&args).fails_with(&words);
        assert!(!ran.err.contains("database error"), "{}", ran.err);

        std::fs::remove_dir(&log).unwrap();
        let from = server.state.range_log.lock().unwrap().len();
        sandbox.run(&args).ok();
        assert!(!range_starts(&server, from).contains(&0));
    }

    /// The SQLite database `good` as it would be without its tables: only the
    /// first page is left, and the list of tables on it is empty.
    fn without_tables(good: &[u8]) -> Vec<u8> {
        let size = usize::from(u16::from_be_bytes([good[16], good[17]]));
        let mut page = vec![0; size];
        page[..100].copy_from_slice(&good[..100]);
        page[28..32].copy_from_slice(&1_u32.to_be_bytes());
        // No free pages, and no tree but the one on this page.
        page[32..40].fill(0);
        page[52..56].fill(0);
        // A leaf of a table without a row. Its rows would start at the end.
        page[100] = 13;
        page[105..107].copy_from_slice(&good[16..18]);
        page
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_damaged_record_is_set_aside_and_the_download_starts_over() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("damaged");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        for n in 1..=7 {
            let served = server.state.bytes_served.load(Ordering::SeqCst) as usize;
            stop_after(&sandbox, &server, &args, served + 2 * MIB)
                .await
                .stopped();
            let database = sandbox.path("data").join(
                sandbox
                    .databases()
                    .into_iter()
                    .find(|f| !f.contains("damaged"))
                    .unwrap(),
            );
            let mut damaged = std::fs::read(&database).unwrap();
            assert_eq!(damaged[60..64], [0, 0, 0, 3], "the version of the core's");
            match n {
                // Text in its place, or only its first page is good.
                1 => damaged = b"no database".into(),
                2 => damaged[4096..].fill(b'x'),
                // The number of a format that SQLite doesn't have.
                3 => damaged[47] = 9,
                // The version of the core's is too low. One that is too high
                // can be right: `a_record_of_a_newer_version_is_named_and_stays`.
                4 => damaged[63] = 0,
                5 => damaged[63] = 1,
                6 => damaged[63] = 2,
                // A sound one of the right version, with nothing in it.
                _ => damaged = without_tables(&damaged),
            }
            std::fs::write(&database, &damaged).unwrap();
            let aside = match n {
                1 => database.with_extension("damaged.sqlite3"),
                n => database.with_extension(format!("damaged-{n}.sqlite3")),
            };

            let ran = sandbox.run(&args).ok();
            let said = format!(
                "The record of the last run is damaged and can't be used; it is now {}. \
                 The download starts over. ",
                aside.display()
            );
            assert!(ran.err.contains(&said), "{}", ran.err);
            assert!(std::fs::read(&aside).unwrap() == damaged);
            // Its notes went with it, and the new record is gone.
            let mut options = aside.into_os_string();
            options.push(".options");
            assert!(Path::new(&options).exists());
            assert!(!database.exists());
            let saved = ran.err.split_once("Saved ").unwrap().1;
            let (saved, _) = saved.split_once(" (4.00 MB)").unwrap();
            assert!(std::fs::read(saved).unwrap() == *server.body);
            std::fs::remove_dir_all(sandbox.path("out")).unwrap();
        }
    }

    /// The number of the version can be damaged too, and nothing tells.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_record_of_a_newer_version_is_named_and_stays() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("newer-record");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        let database = sandbox.path("data").join(&sandbox.databases()[0]);
        let mut newer = std::fs::read(&database).unwrap();
        newer[60..64].fill(1);
        std::fs::write(&database, &newer).unwrap();
        let ran = sandbox.run(&args).fails_with(&format!(
            "error: the record of this download was made by a newer version of amd, \
             or is damaged ({})\n",
            database.display()
        ));
        assert!(ran.err.ends_with(" delete the file.\n"), "{}", ran.err);
        assert!(std::fs::read(&database).unwrap() == newer);
        // What it says works.
        std::fs::remove_file(&database).unwrap();
        sandbox.run(&args).ok();
        assert!(sandbox.files("data").is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_record_that_is_in_use_or_not_to_be_read_stays() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("not-damaged");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        let database = sandbox.path("data").join(&sandbox.databases()[0]);
        let good = std::fs::read(&database).unwrap();
        let left = sandbox.files("data");

        // This process has it. Even a damaged one is not looked at then.
        std::fs::write(&database, "not mine").unwrap();
        let mut lock = database.clone().into_os_string();
        lock.push(".lock");
        let lock = std::fs::File::create(&lock).unwrap();
        lock.lock().unwrap();
        sandbox
            .run(&args)
            .fails_with("error: this download is already running in another terminal\n");
        assert_eq!(std::fs::read(&database).unwrap(), b"not mine");
        drop(lock);
        std::fs::write(&database, good).unwrap();

        let rights = |mode| std::fs::set_permissions(&database, Permissions::from_mode(mode));
        rights(0o000).unwrap();
        // Root may read anything, so there is nothing to see as root.
        if std::fs::read(&database).is_err() {
            sandbox.run(&args).fails_with(&format!(
                "error: no permission to read the record of this download ({})\n",
                database.display()
            ));
        }
        rights(0o644).unwrap();
        assert_eq!(sandbox.files("data"), left);
        let from = server.state.range_log.lock().unwrap().len();
        sandbox.run(&args).ok();
        assert!(!range_starts(&server, from).contains(&0), "it goes on");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_saved_part_that_is_gone_is_not_called_resuming() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("start-over");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        std::fs::remove_file(sandbox.path("out/file.bin.amdpart")).unwrap();

        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains("starting over"), "{}", ran.err);
        assert!(!ran.err.contains("saved by the last run"), "{}", ran.err);
        assert_eq!(
            std::fs::read(sandbox.path("out/file.bin")).unwrap(),
            *server.body
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_small_saved_part_that_is_gone_is_not_claimed_to_be_used() {
        // The new run is fast enough to pass the saved amount before the
        // first progress report.
        // The old one gets its data bit by bit: all at once, it could lie in
        // the sockets when the run is stopped, and then nothing is saved.
        let server = slow_server(64 * MIB).await;
        let sandbox = Sandbox::new("small-start-over");
        let link = server.url();
        let slow = ["get", link.as_str(), "-c", "2", "-l", "300K"];
        stop_after(&sandbox, &server, &slow, 600 * KIB)
            .await
            .stopped();
        server.state.chunk_delay_ms.store(0, Ordering::SeqCst);
        std::fs::remove_file(sandbox.path("out/file.bin.amdpart")).unwrap();

        let ran = sandbox.run(&slow[..4]).ok();
        assert!(!ran.err.contains("Resuming"), "{}", ran.err);
        assert_eq!(
            std::fs::read(sandbox.path("out/file.bin")).unwrap(),
            *server.body
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn other_headers_take_the_place_of_the_unfinished_download() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("fresh-cookie");
        let link = server.url();
        let get = |more: &[&'static str]| {
            let mut args = vec!["get", link.as_str(), "-c", "2"];
            args.extend(more);
            args.into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        let old = get(&["-H", "Cookie: s=old"]);
        let old: Vec<&str> = old.iter().map(String::as_str).collect();
        stop_after(&sandbox, &server, &old, MIB).await.stopped();
        assert_eq!(sandbox.databases().len(), 1);

        let from = server.state.requests_to("/file.bin").len();
        let ran = sandbox.run(&get(&["-H", "Cookie: s=new"])).ok();
        assert!(ran.err.contains("is replaced"), "{}", ran.err);
        let asked = server.state.requests_to("/file.bin").split_off(from);
        assert!(asked.iter().all(|r| r.header("cookie") == Some("s=new")));
        assert_eq!(sandbox.files(""), ["out/file.bin"], "nothing left behind");
        assert_eq!(
            std::fs::read(sandbox.path("out/file.bin")).unwrap(),
            *server.body
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn another_format_takes_the_place_of_the_unfinished_download() {
        let server = slow_server(10).await;
        server.add_file("/clip.mp4", 4 * MIB, "\"a\"");
        let webm = server.add_file("/clip.webm", 90 * KIB, "\"b\"");
        let link = page(format!(
            "<title>Two</title><video><source src=\"{}\"><source src=\"{}\"></video>",
            server.url_for("/clip.mp4"),
            server.url_for("/clip.webm")
        ))
        .await;
        let sandbox = Sandbox::new("other-format");
        let mp4 = ["get", &link, "-f", "b[ext=mp4]"];
        stop_after(&sandbox, &server, &mp4, MIB).await.stopped();
        assert_eq!(sandbox.files("out"), ["Two.mp4.amdpart"]);

        sandbox.run(&["get", &link, "-f", "b[ext=webm]"]).ok();
        assert_eq!(sandbox.files(""), ["out/Two.webm"]);
        assert_eq!(std::fs::read(sandbox.path("out/Two.webm")).unwrap(), *webm);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_run_of_a_running_command_is_refused() {
        let server = slow_server(8 * MIB).await;
        let sandbox = Sandbox::new("twice");
        let link = server.url();
        let args = ["get", link.as_str()];
        let first = sandbox.command(&args).spawn().unwrap();
        until("some data", || {
            server.state.bytes_served.load(Ordering::SeqCst) > MIB as u64
        })
        .await;
        sandbox
            .run(&args)
            .fails_with("error: this download is already running in another terminal\n");
        finish(first).ok();
        assert_eq!(sandbox.files(""), ["out/file.bin"]);
        assert_eq!(
            std::fs::read(sandbox.path("out/file.bin")).unwrap(),
            *server.body
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_forced_replacement_keeps_the_old_file_until_it_is_complete() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("force-resume");
        let out = sandbox.path("out/a.bin");
        std::fs::write(&out, b"old").unwrap();
        let link = server.url();
        let args = ["get", link.as_str(), "--force", "-o", out.to_str().unwrap()];
        stop_after(&sandbox, &server, &args, MIB).await.stopped();
        assert_eq!(std::fs::read(&out).unwrap(), b"old");

        // Without --force the download is finished, but nothing is replaced.
        let without = ["get", link.as_str(), "-o", out.to_str().unwrap()];
        let ran = sandbox.run(&without).fails_with("--force");
        assert!(ran.err.contains("saved by the last run"), "{}", ran.err);
        assert_eq!(std::fs::read(&out).unwrap(), b"old");

        // While the folder is away, nobody can tell whether the finished
        // file is still in it.
        let before = server.state.requests.load(Ordering::SeqCst);
        let (folder, away) = (sandbox.path("out"), sandbox.path("away"));
        std::fs::rename(&folder, &away).unwrap();
        let gone = format!("error: the folder {} isn't there\n", folder.display());
        sandbox.run(&args).fails_with(&gone);
        std::fs::rename(&away, &folder).unwrap();

        // With --force, the finished download only has to move into place.
        sandbox.run(&args).ok();
        assert_eq!(server.state.requests.load(Ordering::SeqCst), before);
        assert_eq!(sandbox.files(""), ["out/a.bin"]);
        assert_eq!(std::fs::read(&out).unwrap(), *server.body);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failure_reports_what_the_core_kept() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("fail-late");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        *server.state.valid_path.lock().unwrap() = "/elsewhere".into();
        let ran = sandbox.run(&args).fails_with("403");
        assert!(ran.err.contains("Progress kept ("), "{}", ran.err);
        assert!(!ran.err.contains("saved by the last run"), "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);
    }

    /// As with a disk that is unplugged and comes back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_that_is_away_for_a_while_costs_no_progress() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("away");
        let link = server.url();
        let (disk, folder) = (sandbox.path("disk"), sandbox.path("disk/videos"));
        std::fs::create_dir(&disk).unwrap();
        let shown = folder.to_str().unwrap();
        let args = ["get", link.as_str(), "-c", "2", "-d", shown];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        let away = sandbox.path("away");
        std::fs::rename(&folder, &away).unwrap();

        // Whatever happens meanwhile, it is said where the saved part is.
        let next = " of 4.00 MB) was in it. Connect its disk again, or put the folder back, and \
                    the same command goes on from there.";
        let not_there = format!("The folder {shown} isn't there now. ");
        let is_kept = |ran: &Ran, before: &str| {
            let (_, words) = ran.err.split_once(before).expect(&ran.err);
            assert!(words.starts_with("The saved part ("), "{}", ran.err);
            assert!(words.trim_end().ends_with(next), "{}", ran.err);
            assert_eq!(sandbox.databases().len(), 1);
        };
        // A try that is stopped before it gets anywhere.
        let stopped = async || {
            let requests = || server.state.requests.load(Ordering::SeqCst);
            let before = requests();
            server.state.header_delay_ms.store(60_000, Ordering::SeqCst);
            let child = sandbox.command(&args).spawn().unwrap();
            until("a request", || requests() > before).await;
            interrupt(&child);
            let ran = finish(child).stopped();
            is_kept(&ran, &format!("\nStopped. {not_there}"));
            server.state.header_delay_ms.store(0, Ordering::SeqCst);
        };
        // The core has not looked for the folder yet. Then it has, and doesn't
        // make it again, whether or not it could.
        stopped().await;
        *server.state.valid_path.lock().unwrap() = "/elsewhere".into();
        let ran = sandbox.run(&args).fails_with("403");
        is_kept(&ran, &format!("\n{not_there}"));
        *server.state.valid_path.lock().unwrap() = "/file.bin".into();
        for mode in [0o555, 0o755] {
            std::fs::set_permissions(&disk, Permissions::from_mode(mode)).unwrap();
            let words = sandbox.waits(&args, &format!("folder {shown} is gone"));
            let words = words.strip_suffix(" To start over instead").unwrap();
            assert!(words.starts_with("The saved part ("), "{words}");
            assert!(words.ends_with(next), "{words}");
            assert!(!folder.exists());
        }

        std::fs::rename(&away, &folder).unwrap();
        let from = server.state.range_log.lock().unwrap().len();
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains(" saved by the last run)"), "{}", ran.err);
        assert!(!range_starts(&server, from).contains(&0));
        assert_eq!(sandbox.files(""), ["disk/videos/file.bin"]);
        let made = std::fs::read(folder.join("file.bin")).unwrap();
        assert!(made == *server.body);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_that_was_deleted_is_a_new_start() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("away-for-good");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB)
            .await
            .stopped();
        std::fs::remove_dir_all(sandbox.path("out")).unwrap();
        // Its disk is there, and nobody has said that it is waited for.
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains("starting over"), "{}", ran.err);
        assert_eq!(sandbox.files(""), ["out/file.bin"]);
        assert!(std::fs::read(sandbox.path("out/file.bin")).unwrap() == *server.body);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_that_went_away_before_the_stop_is_named() {
        let server = slow_server(16 * MIB).await;
        let sandbox = Sandbox::new("stop-folder-gone");
        let out = sandbox.path("out");
        let link = server.url();
        let args = ["get", link.as_str()];
        let child = sandbox.command(&args).spawn().unwrap();
        until("some data", || {
            server.state.bytes_served.load(Ordering::SeqCst) > MIB as u64
        })
        .await;
        std::fs::remove_dir_all(&out).unwrap();
        interrupt(&child);
        let ran = finish(child).stopped();
        let folder = format!("Stopped. The folder {} ", out.display());
        assert!(ran.err.contains(&folder), "{}", ran.err);
        server.set_chunk_delay("/file.bin", Duration::ZERO);
        sandbox.waits(&args, &format!("folder {} is gone", out.display()));
        sandbox.delete_record();
        sandbox.run(&args).ok();
        assert!(std::fs::read(out.join("file.bin")).unwrap() == *server.body);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancelling_before_the_start_leaves_nothing() {
        // A server that accepts and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("http://{}/a", listener.local_addr().unwrap());
        let sandbox = Sandbox::new("cancel");
        let child = sandbox.command(&["get", &link]).spawn().unwrap();
        let connection = tokio::task::spawn_blocking(move || listener.accept().unwrap());
        let _connection = connection.await.unwrap();
        interrupt(&child);
        let ran = finish(child).stopped();
        assert!(
            ran.err.contains("Cancelled before the download started."),
            "{}",
            ran.err
        );
        assert!(sandbox.files("").is_empty());
    }
}

/// A small disk that can be pulled out. It is for as long as this lives.
#[cfg(target_os = "macos")]
struct Disk {
    image: PathBuf,
    /// Where it is when it is connected. There is an empty folder in its
    /// place meanwhile.
    at: PathBuf,
}

#[cfg(target_os = "macos")]
impl Disk {
    /// `system` is what it is formatted with.
    fn new(sandbox: &Sandbox, system: &str, size: &str, at: &Path) -> Self {
        std::fs::create_dir_all(at).unwrap();
        let disk = Self {
            image: sandbox.path("disk.dmg"),
            at: at.to_owned(),
        };
        let image = disk.image.to_str().unwrap();
        let name = "amd-test";
        disk.hdiutil(&[
            "create", "-size", size, "-fs", system, "-volname", name, image,
        ]);
        disk
    }

    fn connect(&self) {
        let (at, image) = (self.at.to_str().unwrap(), self.image.to_str().unwrap());
        self.hdiutil(&["attach", "-nobrowse", "-mountpoint", at, image]);
    }

    /// Without asking whoever writes to it.
    fn pull_out(&self) {
        self.hdiutil(&["detach", "-force", self.at.to_str().unwrap()]);
    }

    /// Fills it to the last byte. Returns the file that does.
    fn fill(&self) -> PathBuf {
        let filler = self.at.join("filler");
        let mut file = std::fs::File::create(&filler).unwrap();
        for size in [MIB, 4 * KIB, 1] {
            while std::io::Write::write_all(&mut file, &vec![1; size]).is_ok() {}
        }
        let _ = file.sync_all();
        filler
    }

    fn hdiutil(&self, args: &[&str]) {
        let done = Command::new("hdiutil").args(args).output().unwrap();
        assert!(done.status.success(), "{args:?}: {done:?}");
    }
}

#[cfg(target_os = "macos")]
impl Drop for Disk {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;

        // It may be out already. If not, it must not stay, and somebody can be
        // looking at it just now.
        let number = |path: &Path| path.metadata().map(|found| found.dev()).ok();
        let here = self.image.parent().and_then(number);
        let is_in = || number(&self.at).is_some_and(|at| Some(at) != here);
        for _ in 0..10 {
            if !is_in() {
                break;
            }
            let mut detach = Command::new("hdiutil");
            let _ = detach.args(["detach", "-force"]).arg(&self.at).output();
        }
    }
}

/// Two streams: one that is too large for the disk, and one that would fit if
/// nobody else wrote to it.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "mounts disk images"]
async fn a_disk_that_is_full_during_a_stream_is_named() {
    let sandbox = Sandbox::new("full-stream");
    let at = sandbox.path("disk");
    let disk = Disk::new(&sandbox, "HFS+", "48m", &at);
    disk.connect();
    let folder = at.join("clips");
    let shown = folder.to_str().unwrap();
    let why = format!("error: not enough space on the disk with {shown}: about ");

    let (_large, link) = stream_of(12, 3 * MIB).await;
    let ran = sandbox.run(&["get", &link, "-c", "1", "-d", shown]);
    let err = ran.fails_with(&why).err;
    assert!(err.contains(" MB free; free up about "), "{err}");
    assert!(!err.contains(".amd-"), "names a piece: {err}");

    let (server, link) = stream_of(5, 2 * MIB).await;
    let args = ["get", &link, "-c", "1", "-d", shown];
    let gate = server.hold("/v/3.m4s", MIB as u64);
    let child = sandbox.command(&args).spawn().unwrap();
    gate.holds(1).await;
    let filler = disk.fill();
    gate.open();
    let err = finish(child).fails_with(&why).err;
    assert!(err.contains(" free; free up about "), "{err}");
    assert!(!err.contains(".amd-"), "names a piece: {err}");

    // With that much room it goes on.
    std::fs::remove_file(filler).unwrap();
    sandbox.run(&args).ok();
    for index in 0..3 {
        let asked = server.state.requests_to(&format!("/v/{index}.m4s"));
        assert_eq!(asked.len(), 1, "piece {index}");
    }
}

/// The disk is pulled out while a file is written to it, and comes back.
#[cfg(unix)]
mod unplugged {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};

    use super::*;

    const LEN: usize = 6 * MIB;

    fn set_rights(folder: &Path, mode: u32) {
        std::fs::set_permissions(folder, Permissions::from_mode(mode)).unwrap();
    }

    /// Whether this user can write into a folder that nobody may write to, as
    /// root can. Then a folder that is gone is made again.
    fn may_write_anywhere(sandbox: &Sandbox) -> bool {
        let locked = sandbox.path("locked");
        std::fs::create_dir(&locked).unwrap();
        set_rights(&locked, 0o555);
        std::fs::create_dir(locked.join("x")).is_ok()
    }

    /// The names of the files in it, but for those that the system keeps on
    /// every disk, and beside a file on one that has no room for its marks.
    fn files(folder: &Path) -> Vec<String> {
        let names = std::fs::read_dir(folder).unwrap();
        let all: Vec<String> = names
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        let of_system = |name: &String| {
            let of_disk = [".fseventsd", ".Trashes", ".Spotlight-V100"];
            let marks_of = name.strip_prefix("._");
            of_disk.contains(&&**name) || marks_of.is_some_and(|file| all.iter().any(|f| f == file))
        };
        let mut names: Vec<_> = all
            .iter()
            .filter(|name| !of_system(name))
            .cloned()
            .collect();
        names.sort();
        names
    }

    /// Waits until the record knows that some of the file with this many bytes
    /// is safe on the disk. What was not is lost when the disk is pulled out.
    async fn some_is_safe(sandbox: &Sandbox, len: usize) {
        let before = format!("{{\"start\":0,\"end\":{},\"downloaded\":", len - 1);
        let is_safe = |record: Vec<u8>| {
            let mut found = record.windows(before.len() + 1);
            found.any(|at| at.starts_with(before.as_bytes()) && at.last() != Some(&b'0'))
        };
        until("saved progress", || {
            let mut records = sandbox.files("data").into_iter();
            // It can be deleted in between.
            let read = |file| std::fs::read(sandbox.path("data").join(file));
            records.any(|file| read(file).is_ok_and(is_safe))
        })
        .await;
    }

    /// What there is at the place of the folder while its disk is out.
    #[derive(Clone, Copy, PartialEq)]
    enum Meanwhile {
        Nothing,
        /// Another folder, that nobody may write to.
        Closed,
        /// Another folder, and the next download is saved there.
        Open,
    }

    impl Meanwhile {
        /// What is said of `folder`.
        fn gone(self, folder: &str) -> String {
            match self {
                Self::Nothing => format!("folder {folder} is gone"),
                _ => format!("folder {folder} is gone, and another one is in its place"),
            }
        }
    }

    /// Not yet back: the command says the same, which is what comes before the
    /// new line in `words`, and does nothing.
    fn waits(
        sandbox: &Sandbox,
        folder: &Path,
        args: &[&str],
        gone: &str,
        server: &Server,
        words: &str,
    ) {
        let there = || folder.is_dir().then(|| files(folder));
        let requests = || server.state.requests.load(Ordering::SeqCst);
        let before = (there(), requests());
        for _ in 0..2 {
            let said = sandbox.waits(args, gone);
            let said = said.strip_suffix(" To start over instead").unwrap();
            assert!(said.ends_with(words.trim_end()), "{said}");
            assert_eq!((there(), requests()), before);
        }
    }

    /// `folder` is on the disk that `pull_out` and `connect` are about. Returns
    /// the first byte that is asked for in the end, if any is missing then: a
    /// file that is only moved is still written to.
    async fn one_file_goes_on(
        sandbox: &Sandbox,
        folder: &Path,
        meanwhile: Meanwhile,
        pull_out: impl FnOnce(),
        connect: impl FnOnce(),
    ) -> Option<usize> {
        let server = serve(ServerConfig::new(LEN)).await;
        let link = server.url();
        let shown = folder.to_str().unwrap();
        let args = ["get", link.as_str(), "-c", "1", "-d", shown];
        // A third of the file.
        let gate = server.hold("/file.bin", LEN as u64 / 3);
        let child = sandbox.command(&args).spawn().unwrap();
        gate.holds(1).await;
        some_is_safe(sandbox, LEN).await;
        pull_out();
        gate.open();
        let gone = meanwhile.gone(shown);
        let ran = finish(child).fails_with(&format!("error: the {gone}\n"));
        let end = " of 6.00 MB) was in it. Connect its disk again, or put the folder back, and \
                   the same command goes on from there.\n";
        assert!(ran.err.ends_with(end), "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);

        waits(sandbox, folder, &args, &gone, &server, end);

        connect();
        let from = server.state.range_log.lock().unwrap().len();
        let served = server.state.bytes_served_on("/file.bin");
        sandbox.run(&args).ok();
        // It asks only for what is missing.
        let first = range_starts(&server, from).into_iter().min();
        assert!(first.is_none_or(|first| first > 0), "{first:?}");
        let served = server.state.bytes_served_on("/file.bin") - served;
        assert!(served < LEN as u64, "{served} is all of it again");
        assert_eq!(files(folder), ["file.bin"]);
        assert!(std::fs::read(folder.join("file.bin")).unwrap() == *server.body);
        assert!(sandbox.databases().is_empty());
        first
    }

    /// The last words about items when the disk of some is out. The `others`
    /// were saved in the folder that is in its place.
    fn goes_on(gone: &str, others: &[usize]) -> String {
        format!(
            "\nThe {gone}. Connect its disk again, or put the folder back, and the same command \
             goes on with what is in it.{}\n",
            start_over_then(others)
        )
    }

    fn start_over_then(items: &[usize]) -> String {
        match items {
            [] => String::new(),
            [item] => format!(
                " Item {item} starts over then: what was saved of it is in the folder that is \
                 there now."
            ),
            _ => unreachable!("no test has more"),
        }
    }

    /// What the next run says of items while the disk is out.
    const WAS_IN_IT: &str = "What the last run saved was in it. Connect its disk again, or put \
                             the folder back, and the same command goes on from there.";

    /// Whether a clip was asked for from its beginning, and not only for its
    /// first byte, which tells what the server can do.
    fn is_from_start(request: &allmedia_testkit::RequestRecord) -> bool {
        let is_start = |range: &str| range.starts_with("bytes=0-") && range != "bytes=0-0";
        request.method == "GET" && request.header("range").is_none_or(is_start)
    }

    async fn items_go_on(
        sandbox: &Sandbox,
        folder: &Path,
        meanwhile: Meanwhile,
        pull_out: impl FnOnce(),
        connect: impl FnOnce(),
    ) {
        let (media, link, bodies) = five_clips(LEN).await;
        let shown = folder.to_str().unwrap();
        let args = ["get", &link, "--items", "1,3,5", "-c", "1", "-d", shown];
        let gate = media.hold("/clip-3.mp4", LEN as u64 / 3);
        let child = sandbox.command(&args).spawn().unwrap();
        gate.holds(1).await;
        some_is_safe(sandbox, bodies[2].len()).await;
        pull_out();
        gate.open();
        let failed = match meanwhile {
            Meanwhile::Open => "error: 2 of 3 items failed: 1,3\n",
            _ => "error: 3 of 3 items failed: 1,3,5\n",
        };
        let ran = finish(child).fails_with(failed);
        let gone = meanwhile.gone(shown);
        let of_item = format!("\nItem 3: failed: the {gone}\n");
        assert!(ran.err.contains(&of_item), "{}", ran.err);
        let others = match meanwhile {
            Meanwhile::Open => &[5][..],
            _ => &[],
        };
        let end = goes_on(&gone, others);
        assert!(ran.err.ends_with(&end), "{}", ran.err);
        waits(sandbox, folder, &args, &gone, &media, WAS_IN_IT);

        connect();
        let asked = |n| media.state.requests_to(&format!("/clip-{n}.mp4"));
        let before = [1, 3, 5].map(|n| asked(n).len());
        let served = media.state.bytes_served_on("/clip-3.mp4");
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains("has saved 1 of 3 items."), "{}", ran.err);
        assert_saved(&ran.err, &bodies, &[1, 3, 5]);
        assert_eq!(asked(1).len(), before[0], "it was complete");
        let again = asked(3).split_off(before[1]);
        assert!(!again.iter().any(is_from_start), "{again:?}");
        let served = media.state.bytes_served_on("/clip-3.mp4") - served;
        assert!(served < LEN as u64, "{served} is all of it again");
        assert!(asked(5).len() > before[2]);
        assert_eq!(files(folder).len(), 3, "{:?}", files(folder));
        assert!(sandbox.databases().is_empty());
    }

    /// The next item is under way in another folder at the same place, and then
    /// the command is stopped.
    async fn stopped_items_go_on(
        sandbox: &Sandbox,
        folder: &Path,
        pull_out: impl FnOnce(),
        connect: impl FnOnce(),
    ) {
        let (media, link, bodies) = five_clips(LEN).await;
        let shown = folder.to_str().unwrap();
        let args = ["get", &link, "--items", "1,2", "-c", "1", "-d", shown];
        let first = media.hold("/clip-1.mp4", LEN as u64 / 3);
        let next = media.hold("/clip-2.mp4", MIB as u64);
        let child = sandbox.command(&args).spawn().unwrap();
        first.holds(1).await;
        some_is_safe(sandbox, bodies[0].len()).await;
        pull_out();
        first.open();
        next.holds(1).await;
        interrupt(&child);
        let ran = finish(child).stopped();
        next.open();
        let gone = Meanwhile::Open.gone(shown);
        let of_item = format!("\nItem 1: failed: the {gone}\n");
        assert!(ran.err.contains(&of_item), "{}", ran.err);
        assert!(ran.err.contains("\nItem 2: stopped at "), "{}", ran.err);
        let end = goes_on(&gone, &[2]).replacen("The", "Stopped. The", 1);
        assert!(ran.err.ends_with(&end), "{}", ran.err);
        waits(sandbox, folder, &args, &gone, &media, WAS_IN_IT);

        connect();
        let asked = |n| media.state.requests_to(&format!("/clip-{n}.mp4"));
        let before = [1, 2].map(|n| asked(n).len());
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[1, 2]);
        let again = [1, 2].map(|n| asked(n).split_off(before[n - 1]));
        let is_from_start = again
            .each_ref()
            .map(|asked| asked.iter().any(is_from_start));
        assert_eq!(is_from_start, [false, true], "{again:?}");
        let names = files(folder);
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(!names.iter().any(|name| name.contains(") (")), "{names:?}");
        assert!(sandbox.databases().is_empty());
    }

    /// What is downloaded that is of no use, and whether the user stops it.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum OfNoUse {
        File {
            is_stopped: bool,
        },
        Item {
            is_stopped: bool,
        },
        /// And another one, that is begun only when the disk is out.
        TwoItems,
    }

    const WAYS: [OfNoUse; 5] = [
        OfNoUse::File { is_stopped: false },
        OfNoUse::File { is_stopped: true },
        OfNoUse::Item { is_stopped: false },
        OfNoUse::Item { is_stopped: true },
        OfNoUse::TwoItems,
    ];

    /// The server sends the file only as a whole. So none of it is of use when
    /// the folder is back, and the partial file is in there all the same.
    async fn a_file_of_no_use_makes_room(
        sandbox: &Sandbox,
        folder: &Path,
        meanwhile: Meanwhile,
        way: OfNoUse,
        pull_out: impl FnOnce(),
        connect: impl FnOnce(),
    ) {
        const CLIP: &str = "/clip-2.mp4";

        let (media, page, bodies) = five_clips(LEN).await;
        media.state.ranges.store(false, Ordering::SeqCst);
        let file = media.url_for(CLIP);
        let shown = folder.to_str().unwrap();
        let mut args = vec!["get", "-c", "1", "-d", shown];
        match way {
            OfNoUse::File { .. } => args.push(file.as_str()),
            OfNoUse::Item { .. } => args.extend([&*page, "--items", "2"]),
            OfNoUse::TwoItems => args.extend([&*page, "--items", "2-3"]),
        }
        let is_stopped = matches!(
            way,
            OfNoUse::File { is_stopped } | OfNoUse::Item { is_stopped } if is_stopped
        );
        let gate = media.hold(CLIP, LEN as u64 / 3);
        let child = sandbox.command(&args).spawn().unwrap();
        gate.holds(1).await;
        let partial = || {
            let begun = files(folder).into_iter().find(|name| {
                let file = folder.join(name).metadata();
                name.ends_with(".amdpart") && file.is_ok_and(|file| file.len() > 0)
            });
            Some(begun?.strip_suffix(".amdpart")?.to_owned())
        };
        until("some of it", || partial().is_some()).await;
        let name = partial().unwrap();
        pull_out();
        if is_stopped {
            interrupt(&child);
        } else {
            gate.open();
        }
        let ran = finish(child);
        gate.open();

        let gone = meanwhile.gone(shown);
        // The second item has been saved in the other folder, if there is one
        // that lets it.
        let is_apart = way == OfNoUse::TwoItems && meanwhile == Meanwhile::Open;
        let starts_over = match meanwhile {
            Meanwhile::Nothing => format!(
                "The {gone}, and nothing could be kept, so the same command starts over. If the \
                 folder was on a disk, connect that first; if it was deleted, make it again.\n"
            ),
            _ if is_apart => format!(
                "The {gone}. If it was on a disk, connect that first, and the same command starts \
                 over.{}\n",
                start_over_then(&[3])
            ),
            _ => format!(
                "The {gone}. Nothing could be kept, so the same command starts over. If the \
                 folder was on a disk, connect that first.\n"
            ),
        };
        let failed = match way {
            OfNoUse::TwoItems if is_apart => "1 of 2 items failed: 2",
            OfNoUse::TwoItems => "2 of 2 items failed: 2-3",
            _ => "1 of 1 item failed: 2",
        };
        let of_items = format!("error: {failed}\n{starts_over}");
        let (code, end) = match way {
            _ if is_stopped => (130, format!("\nStopped. {starts_over}")),
            OfNoUse::File { .. } => (
                1,
                format!(
                    "error: the {gone}\nWhat was downloaded went with it, so the same command \
                     starts over. If the folder is on a disk that is not connected, connect that \
                     first.\n"
                ),
            ),
            _ => (1, of_items.clone()),
        };
        assert_eq!(ran.code, Some(code), "{}", ran.err);
        assert!(ran.err.ends_with(&end), "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);

        if meanwhile == Meanwhile::Open {
            // It would leave the file on the disk, and make another one here.
            let here = files(folder);
            assert_eq!(here.len(), usize::from(is_apart), "{here:?}");
            for _ in 0..2 {
                let words = sandbox.waits(&args, &gone);
                assert_eq!(
                    words,
                    "The last run left a file in it that can't be used. Connect its disk first, \
                     and the same command starts over there. To start over without it"
                );
                assert_eq!(files(folder), here);
            }
        } else {
            // Its disk is there, so nobody has to wait. These tries don't get as
            // far as the folder. A 403 would be asked again for a while.
            media.state.expired_status.store(410, Ordering::SeqCst);
            media.expire(CLIP);
            for _ in 0..2 {
                let ran = sandbox.run(&args).fails_with("410");
                let end = match way {
                    OfNoUse::File { .. } => &starts_over,
                    _ => &of_items,
                };
                assert!(ran.err.ends_with(end), "{}", ran.err);
                assert_eq!(sandbox.databases().len(), 1);
            }
            media.add_body(CLIP, bodies[1].to_vec(), "\"2\"");
        }

        connect();
        let ran = sandbox.run(&args).ok();
        let made = files(folder);
        if way == OfNoUse::TwoItems {
            assert_saved(&ran.err, &bodies, &[2, 3]);
            assert_eq!(made.len(), 2, "{made:?}");
            assert!(made.contains(&name), "{made:?}");
        } else {
            assert_eq!(made, [&*name]);
        }
        assert!(std::fs::read(folder.join(name)).unwrap() == *bodies[1]);
        assert!(sandbox.databases().is_empty());
    }

    /// A folder that is moved away and back, where the next item makes it
    /// again.
    #[tokio::test(flavor = "multi_thread")]
    async fn items_go_on_when_another_folder_was_made_meanwhile() {
        for is_stopped in [false, true] {
            let sandbox = Sandbox::new(&format!("made-again-{is_stopped}"));
            let (folder, away) = (sandbox.path("clips"), sandbox.path("away"));
            let pull_out = || std::fs::rename(&folder, &away).unwrap();
            let connect = || {
                std::fs::remove_dir_all(&folder).unwrap();
                std::fs::rename(&away, &folder).unwrap();
            };
            if is_stopped {
                stopped_items_go_on(&sandbox, &folder, pull_out, connect).await;
            } else {
                items_go_on(&sandbox, &folder, Meanwhile::Open, pull_out, connect).await;
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum What {
        File,
        Items,
        OfNoUse(OfNoUse),
    }

    /// A folder that is moved away and back, where it can't be made again.
    async fn moved(name: &str, what: What) {
        let sandbox = Sandbox::new(name);
        if may_write_anywhere(&sandbox) {
            return;
        }
        let (disks, away) = (sandbox.path("disks"), sandbox.path("away"));
        let folder = disks.join("clips");
        std::fs::create_dir(&disks).unwrap();
        let pull_out = || {
            std::fs::rename(&folder, &away).unwrap();
            set_rights(&disks, 0o555);
        };
        let connect = || {
            set_rights(&disks, 0o755);
            std::fs::rename(&away, &folder).unwrap();
        };
        let meanwhile = Meanwhile::Nothing;
        match what {
            What::Items => items_go_on(&sandbox, &folder, meanwhile, pull_out, connect).await,
            What::File => {
                one_file_goes_on(&sandbox, &folder, meanwhile, pull_out, connect).await;
            }
            What::OfNoUse(way) => {
                a_file_of_no_use_makes_room(&sandbox, &folder, meanwhile, way, pull_out, connect)
                    .await;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_goes_on_when_its_folder_is_back() {
        moved("moved-file", What::File).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn items_go_on_when_their_folder_is_back() {
        moved("moved-items", What::Items).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_of_no_use_makes_room_when_its_folder_is_back() {
        for way in WAYS {
            moved(&format!("moved-no-use-{way:?}"), What::OfNoUse(way)).await;
        }
    }

    /// The same with a disk. Run with
    /// `cargo test -p allmedia-cli --test cli -- --ignored disk`.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "mounts disk images"]
    async fn a_disk_that_is_pulled_out_costs_no_progress() {
        for (system, is_list) in [
            ("APFS", false),
            ("HFS+", false),
            ("ExFAT", false),
            ("APFS", true),
            ("ExFAT", true),
        ] {
            let name = format!("unplugged-{}-{is_list}", system.trim_end_matches('+'));
            let sandbox = Sandbox::new(&name);
            if may_write_anywhere(&sandbox) {
                return;
            }
            let (disks, at) = (sandbox.path("disks"), sandbox.path("disks/usb"));
            let disk = Disk::new(&sandbox, system, "48m", &at);
            if is_list {
                // Its place stays, as on many a Linux system. That can't be
                // written to from the start: the next item begins as soon as
                // the disk is out, and would make the folder again.
                set_rights(&at, 0o555);
                disk.connect();
                let folder = at.join("clips");
                let (pull_out, connect) = (|| disk.pull_out(), || disk.connect());
                items_go_on(&sandbox, &folder, Meanwhile::Nothing, pull_out, connect).await;
            } else {
                disk.connect();
                // Its place goes with it, as in /Volumes.
                let pull_out = || {
                    disk.pull_out();
                    std::fs::remove_dir(&at).unwrap();
                    set_rights(&disks, 0o555);
                };
                let connect = || {
                    set_rights(&disks, 0o755);
                    std::fs::create_dir(&at).unwrap();
                    disk.connect();
                };
                let meanwhile = Meanwhile::Nothing;
                let first = one_file_goes_on(&sandbox, &at, meanwhile, pull_out, connect).await;
                assert!(first.is_some_and(|first| first <= LEN / 3), "{first:?}");
            }
        }
    }

    /// The one item is complete and the other one has nothing, so the core
    /// waits for neither of them.
    #[cfg(target_os = "macos")]
    async fn a_finished_item_is_waited_for(sandbox: &Sandbox, disk: &Disk) {
        let (media, link, bodies) = five_clips(64 * KIB).await;
        let shown = disk.at.to_str().unwrap();
        let args = ["get", &link, "--items", "1-2", "-d", shown];
        media.state.expired_status.store(410, Ordering::SeqCst);
        media.expire("/clip-2.mp4");
        let ran = sandbox.run(&args).fails_with("1 of 2 items failed: 2\n");
        assert_saved(&ran.err, &bodies, &[1]);
        media.add_body("/clip-2.mp4", bodies[1].to_vec(), "\"2\"");

        disk.pull_out();
        let gone = Meanwhile::Open.gone(shown);
        waits(sandbox, &disk.at, &args, &gone, &media, WAS_IN_IT);
        disk.connect();
        let asked = media.state.requests_to("/clip-1.mp4").len();
        let ran = sandbox.run(&args).ok();
        assert_saved(&ran.err, &bodies, &[1, 2]);
        assert_eq!(media.state.requests_to("/clip-1.mp4").len(), asked);
        assert_eq!(files(&disk.at).len(), 2, "{:?}", files(&disk.at));
    }

    /// A stream, of which each piece is a file.
    #[cfg(target_os = "macos")]
    async fn one_stream_goes_on(sandbox: &Sandbox, disk: &Disk) {
        let shown = disk.at.to_str().unwrap();
        let (server, link) = stream_of(6, MIB).await;
        let args = ["get", &link, "-c", "1", "-d", shown];
        let gate = server.hold("/v/3.m4s", MIB as u64 / 2);
        let child = sandbox.command(&args).spawn().unwrap();
        gate.holds(1).await;
        disk.pull_out();
        gate.open();
        let gone = Meanwhile::Open.gone(shown);
        let ran = finish(child).fails_with(&format!("error: the {gone}\n"));
        let end = " was in it. Connect its disk again, or put the folder back, and the same \
                   command goes on from there.\n";
        assert!(ran.err.ends_with(end), "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);
        assert_eq!(files(&disk.at), [""; 0], "on the wrong disk");

        disk.connect();
        sandbox.run(&args).ok();
        for index in 0..3 {
            let asked = server.state.requests_to(&format!("/v/{index}.m4s"));
            assert_eq!(asked.len(), 1, "piece {index}");
        }
        assert_eq!(files(&disk.at).len(), 1, "{:?}", files(&disk.at));
        assert!(sandbox.databases().is_empty());
    }

    /// The download is paused, and only then the disk is taken out.
    #[cfg(target_os = "macos")]
    async fn a_paused_file_goes_on(sandbox: &Sandbox, disk: &Disk) {
        let server = serve(ServerConfig::new(LEN)).await;
        let link = server.url();
        let shown = disk.at.to_str().unwrap();
        let args = ["get", link.as_str(), "-c", "1", "-d", shown];
        let gate = server.hold("/file.bin", LEN as u64 / 3);
        let child = sandbox.command(&args).spawn().unwrap();
        gate.holds(1).await;
        some_is_safe(sandbox, LEN).await;
        interrupt(&child);
        let ran = finish(child).stopped();
        assert!(ran.err.contains("\nPaused at "), "{}", ran.err);
        gate.open();
        disk.pull_out();
        let gone = Meanwhile::Open.gone(shown);
        let words = " of 6.00 MB) was in it. Connect its disk again, or put the folder back, and \
                     the same command goes on from there.";
        waits(sandbox, &disk.at, &args, &gone, &server, words);

        disk.connect();
        let from = server.state.range_log.lock().unwrap().len();
        sandbox.run(&args).ok();
        assert!(!range_starts(&server, from).contains(&0));
        assert_eq!(files(&disk.at), ["file.bin"]);
        assert!(sandbox.databases().is_empty());
    }

    /// The files go right to the place where the disk is connected, and that
    /// is a folder also without it, as with a drive on the network.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "mounts disk images"]
    async fn a_disk_that_leaves_its_folder_costs_no_progress() {
        for system in ["APFS", "ExFAT"] {
            for what in [
                "file", "locked", "paused", "stream", "items", "finished", "stopped",
            ] {
                let sandbox = Sandbox::new(&format!("leaves-{system}-{what}"));
                let at = sandbox.path("usb");
                let disk = Disk::new(&sandbox, system, "48m", &at);
                disk.connect();
                let (pull_out, connect) = (|| disk.pull_out(), || disk.connect());
                let open = Meanwhile::Open;
                match what {
                    "file" => {
                        one_file_goes_on(&sandbox, &at, open, pull_out, connect).await;
                    }
                    "locked" if may_write_anywhere(&sandbox) => {}
                    "locked" => {
                        let pull_out = || {
                            disk.pull_out();
                            set_rights(&at, 0o555);
                        };
                        let closed = Meanwhile::Closed;
                        one_file_goes_on(&sandbox, &at, closed, pull_out, connect).await;
                    }
                    "paused" => a_paused_file_goes_on(&sandbox, &disk).await,
                    "stream" => one_stream_goes_on(&sandbox, &disk).await,
                    "items" => items_go_on(&sandbox, &at, open, pull_out, connect).await,
                    "finished" => a_finished_item_is_waited_for(&sandbox, &disk).await,
                    _ => stopped_items_go_on(&sandbox, &at, pull_out, connect).await,
                }
            }
        }
    }

    /// The same before anything was saved.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "mounts disk images"]
    async fn a_disk_that_leaves_its_folder_keeps_no_file_of_no_use() {
        for system in ["APFS", "ExFAT"] {
            for way in WAYS {
                let sandbox = Sandbox::new(&format!("leaves-no-use-{system}-{way:?}"));
                let at = sandbox.path("usb");
                let disk = Disk::new(&sandbox, system, "48m", &at);
                disk.connect();
                let (pull_out, connect) = (|| disk.pull_out(), || disk.connect());
                let open = Meanwhile::Open;
                a_file_of_no_use_makes_room(&sandbox, &at, open, way, pull_out, connect).await;
            }
        }
    }
}

/// On disks that really have no room left, which SQLite reports in more ways
/// than one. Run with `cargo test -p allmedia-cli --test cli -- --ignored disk`.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "mounts disk images"]
async fn a_data_disk_without_room_is_named() {
    for system in ["HFS+", "APFS"] {
        let server = serve(ServerConfig::new(16 * MIB)).await;
        let sandbox = Sandbox::new(&format!("full-{}", system.trim_end_matches('+')));
        let data = sandbox.path("data");
        let disk = Disk::new(&sandbox, system, "16m", &data);
        disk.connect();

        server.set_chunk_delay("/file.bin", Duration::from_millis(20));
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        let child = sandbox.command(&args).spawn().unwrap();
        until("some data", || {
            server.state.bytes_served_on("/file.bin") > 2 * MIB as u64
        })
        .await;
        interrupt(&child);
        finish(child).stopped();
        server.set_chunk_delay("/file.bin", Duration::ZERO);

        let filler = disk.fill();
        let full = format!("error: the disk with {} is full\n", sandbox.records());
        sandbox.run(&args).fails_with(&full);
        let left = sandbox.files("data");
        assert!(!left.iter().any(|f| f.contains("amd-try")), "{left:?}");

        std::fs::remove_file(&filler).unwrap();
        let from = server.state.range_log.lock().unwrap().len();
        sandbox.run(&args).ok();
        assert!(!range_starts(&server, from).contains(&0), "{system}");
        drop(disk);
    }
}

/// Six requests or so, and nothing is downloaded. Run with
/// `cargo test -p allmedia-cli --test cli -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "talks to github.com and mediafire.com"]
async fn info_shows_the_size_of_shared_files() {
    let sandbox = Sandbox::new("live-sizes");
    for (link, size) in [
        (
            "https://github.com/BurntSushi/ripgrep/releases/download/14.1.1/\
             ripgrep-14.1.1-x86_64-apple-darwin.tar.gz",
            "(2082672 bytes)",
        ),
        (
            "https://www.mediafire.com/file/jbbbncd27n5mukh/test.zip",
            "(882 bytes)",
        ),
    ] {
        let ran = sandbox.run(&["info", link]).ok();
        assert!(ran.out.contains(size), "{}", ran.out);
    }
}
