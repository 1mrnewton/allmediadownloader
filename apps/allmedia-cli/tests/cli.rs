//! End-to-end tests: the `amd` binary, run as a process against local
//! servers. Its data, downloads, home and working folder are all inside the
//! build's output, so nothing else on the machine is touched.

#![allow(clippy::unwrap_used)]

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use allmedia_testkit::{Page, Server, ServerConfig, serve, serve_pages, serve_pages_logged};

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
}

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
        assert_eq!(
            self.code,
            Some(1),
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
        sandbox.run(&args).fails_with(
            "this link holds 3 items, but only one can be downloaded this way; \
             use an item's own link, if it has one",
        );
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

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_selector_fails_before_any_request() {
    let server = serve(ServerConfig::new(10)).await;
    let sandbox = Sandbox::new("bad-format");
    sandbox
        .run(&["get", server.url().as_str(), "-f", "b[height"])
        .fails_with("invalid format selector");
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

/// The DASH stream that allmedia-core keeps for its tests, on a server of its
/// own, and a page with a link to its manifest: two pictures, 720 and 180
/// high, and one sound.
async fn dash_page() -> (Server, String) {
    let server = serve(ServerConfig::new(10)).await;
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/allmedia-core/tests/fixtures/dash");
    for entry in std::fs::read_dir(folder).unwrap() {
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
    sandbox.run(&["get", &link]).ok();
    assert_eq!(pieces.map(asked), before, "only what was missing");
    assert_eq!(tracks_in(&sandbox.path("out/Bars.mp4")), (Some(720), true));
    assert_eq!(sandbox.files(""), ["out/Bars.mp4"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_download_that_is_protected_now_leaves_nothing() {
    let (server, link) = dash_page().await;
    let sandbox = Sandbox::new("dash-killed-drm");
    kill_part_way(&server, &link, &sandbox).await;
    assert!(!sandbox.files("out").is_empty());

    let folder = "../../crates/allmedia-core/tests/fixtures/dash/film.mpd";
    let manifest =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(folder)).unwrap();
    let mark =
        r#"<ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>"#;
    let manifest = manifest.replace("<Representation ", &format!("{mark}<Representation "));
    server.add_body("/film/film.mpd", manifest.into_bytes(), "\"drm\"");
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
        ("-o", "", "needs the name of a file"),
        ("-o", below.to_str().unwrap(), "is a file, not a folder"),
        ("-o", file.to_str().unwrap(), "--force"),
        ("-d", file.to_str().unwrap(), "is a file, not a folder"),
        ("-d", "", "needs the name of a folder"),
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
        &["info", "http://127.0.0.1:9/a", "extra"],
    ] {
        let ran = sandbox.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.err);
    }
    assert!(sandbox.files("").is_empty());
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
        ran.out.contains("~4.8 MiB"),
        "5 Mbit/s for 8 s: {}",
        ran.out
    );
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
        "size:        1.5 KiB (1536 bytes)",
        "resumable:   yes (multi-connection)",
    ] {
        assert!(ran.out.contains(line), "{line:?} in {}", ran.out);
    }
    assert!(!ran.out.contains("final url"), "{}", ran.out);

    server.state.ranges.store(false, Ordering::SeqCst);
    let moved = server.redirect("/latest", "/file.bin");
    let ran = sandbox.run(&["info", moved.as_str()]).ok();
    for line in [
        "resumable:   no (single connection)".to_owned(),
        format!("final url:   {}", server.url()),
    ] {
        assert!(ran.out.contains(&line), "{line:?} in {}", ran.out);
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
    assert!(ran.err.is_empty(), "{}", ran.err);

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
    ] {
        for command in ["get", "info"] {
            let ran = sandbox.run(&[command, "-v", link]).fails_with("");
            for text in [&ran.err, &sandbox.log()] {
                assert!(
                    !text.contains("alice") && !text.contains("hunter2"),
                    "{link}: {text}"
                );
                assert!(!text.contains("t0psecret"), "{link}: {text}");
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
        assert!(ran.out.contains("1.5 KiB (1536 bytes)"), "{}", ran.out);
        let lines: Vec<&str> = ran.err.lines().collect();
        assert_eq!(lines.len(), 1, "{}", ran.err);
        assert!(lines[0].starts_with("warning: "), "{}", ran.err);
        assert!(lines[0].contains("amd.log"), "{}", ran.err);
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

/// Ctrl-C can only be sent with the tools at hand on Unix.
#[cfg(unix)]
mod interrupted {
    use super::*;

    fn interrupt(child: &Child) {
        let sent = Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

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

        let ran = stop_after(&sandbox, &server, &args, 2 * MIB).await.ok();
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
        assert!(ran.err.contains("(8.0 MiB; "), "{}", ran.err);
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

    #[tokio::test(flavor = "multi_thread")]
    async fn a_saved_part_that_is_gone_is_not_called_resuming() {
        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("start-over");
        let link = server.url();
        let args = ["get", link.as_str(), "-c", "2"];
        stop_after(&sandbox, &server, &args, 2 * MIB).await.ok();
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
        stop_after(&sandbox, &server, &slow, 600 * KIB).await.ok();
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
        stop_after(&sandbox, &server, &old, MIB).await.ok();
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
        stop_after(&sandbox, &server, &mp4, MIB).await.ok();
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
        let ran = sandbox.run(&args);
        assert_eq!(ran.code, Some(1), "{}", ran.err);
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
        stop_after(&sandbox, &server, &args, MIB).await.ok();
        assert_eq!(std::fs::read(&out).unwrap(), b"old");

        // Without --force the download is finished, but nothing is replaced.
        let without = ["get", link.as_str(), "-o", out.to_str().unwrap()];
        let ran = sandbox.run(&without).fails_with("--force");
        assert!(ran.err.contains("saved by the last run"), "{}", ran.err);
        assert_eq!(std::fs::read(&out).unwrap(), b"old");

        // With it, the finished download only has to move into place.
        let before = server.state.requests.load(Ordering::SeqCst);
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
        stop_after(&sandbox, &server, &args, 2 * MIB).await.ok();
        *server.state.valid_path.lock().unwrap() = "/elsewhere".into();
        let ran = sandbox.run(&args).fails_with("403");
        assert!(ran.err.contains("Progress kept ("), "{}", ran.err);
        assert!(!ran.err.contains("saved by the last run"), "{}", ran.err);
        assert_eq!(sandbox.databases().len(), 1);
    }

    /// As with a disk that is unplugged and comes back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_that_is_away_for_a_while_costs_no_progress() {
        use std::os::unix::fs::PermissionsExt;

        let server = slow_server(4 * MIB).await;
        let sandbox = Sandbox::new("away");
        let link = server.url();
        let (disk, folder) = (sandbox.path("disk"), sandbox.path("disk/videos"));
        std::fs::create_dir(&disk).unwrap();
        let dir = folder.to_str().unwrap();
        let args = ["get", link.as_str(), "-c", "2", "-d", dir];
        stop_after(&sandbox, &server, &args, 2 * MIB).await.ok();
        let away = sandbox.path("away");
        std::fs::rename(&folder, &away).unwrap();

        // Whatever a try fails for meanwhile.
        let writable = |mode| {
            std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let fails_with = |text: &str| {
            let ran = sandbox.run(&args).fails_with(text);
            assert!(!ran.err.contains("Progress kept"), "{}", ran.err);
            assert!(ran.err.contains("isn't there now"), "{}", ran.err);
            assert!(ran.err.contains(" of 4.0 MiB"), "{}", ran.err);
            assert_eq!(sandbox.databases().len(), 1);
        };
        writable(0o555);
        fails_with("couldn't create");
        writable(0o755);
        *server.state.valid_path.lock().unwrap() = "/elsewhere".into();
        fails_with("403");
        *server.state.valid_path.lock().unwrap() = "/file.bin".into();

        // Nor does a try that is stopped before it gets anywhere.
        let requests = || server.state.requests.load(Ordering::SeqCst);
        let before = requests();
        server.state.header_delay_ms.store(60_000, Ordering::SeqCst);
        let child = sandbox.command(&args).spawn().unwrap();
        until("a request", || requests() > before).await;
        interrupt(&child);
        let ran = finish(child).ok();
        assert!(ran.err.contains("with the saved part ("), "{}", ran.err);
        server.state.header_delay_ms.store(0, Ordering::SeqCst);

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
        stop_after(&sandbox, &server, &args, 2 * MIB).await.ok();
        std::fs::remove_dir_all(sandbox.path("out")).unwrap();
        *server.state.valid_path.lock().unwrap() = "/elsewhere".into();
        let ran = sandbox.run(&args).fails_with("403");
        assert!(ran.err.contains("isn't there now"), "{}", ran.err);

        *server.state.valid_path.lock().unwrap() = "/file.bin".into();
        let ran = sandbox.run(&args).ok();
        assert!(ran.err.contains("starting over"), "{}", ran.err);
        assert_eq!(sandbox.files(""), ["out/file.bin"]);
        assert!(std::fs::read(sandbox.path("out/file.bin")).unwrap() == *server.body);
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
        let ran = finish(child).ok();
        assert!(
            ran.err.contains("Cancelled before the download started."),
            "{}",
            ran.err
        );
        assert!(sandbox.files("").is_empty());
    }
}
