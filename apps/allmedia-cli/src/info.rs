//! `amd info`: what is behind a link, without downloading it.
//!
//! The link that was given is printed with its query: that is what was asked
//! for. One that a site gave can have a key in there, and is printed without
//! ([`of_site`]). A login is left out of both.

use std::{
    fmt::Write,
    iter,
    path::{Path, PathBuf},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreError, CoreHandle, DEFAULT_FORMAT, Failure, FailureKind,
    FileInfo, Format, FormatKind, Inspection, LiveFixes, MediaInfo, Playlist, PlaylistEntry,
    Protocol, Url,
};
use allmedia_extract::ExtractCx;
use allmedia_net::{Net, NetResponse, header::CONTENT_TYPE};
use tokio::time::timeout;

use crate::{
    Result,
    args::InfoArgs,
    ffmpeg, kind,
    link::{of_site, without_login},
    paths,
    stop::{Stop, interrupts},
    ui::{self, Screen, Size},
    wait::Look,
};

/// How long to wait for the size or the type of a file when the first look
/// didn't bring it. The rest is printed without it.
const EXTRA_WAIT: Duration = Duration::from_secs(10);

/// Of a core that only looks. The download folder is never used, and all but
/// the live fixes stays in memory.
pub(crate) fn config() -> CoreConfig {
    let mut config = CoreConfig::new(PathBuf::new());
    config.timetable = false;
    config.live_fixes = LiveFixes::built_in(&paths::data());
    config.ffmpeg_folders = paths::ffmpeg();
    config
}

/// Looks at the link and returns the text to print.
pub(crate) async fn info(url: Url, args: InfoArgs) -> Result<String> {
    let mut interrupts = interrupts()?;
    let mut screen = Screen::new(args.verbose);
    let mut look = Look::start(&mut screen);
    let config = config();
    let net = Net::new(&config.net).map_err(|e| Stop::failed(e.to_string()))?;
    let core = Core::spawn(config).await?;
    let answer = look_at(&core, net, &url, args.headers.clone());
    let found = tokio::select! {
        found = look.wait_for(&mut screen, answer) => found,
        // Nothing is lost, so there is nothing to say.
        Some(()) = interrupts.recv() => return Err(Stop::Interrupted),
    };
    // An error means it has stopped already.
    let _ = core.shutdown().await;
    let (found, kind) = found?;
    let mut text = describe(&url, &found, kind.as_deref())?;
    if let Inspection::Media { pick: Err(why), .. } = &found
        && why.kind == FailureKind::NeedsFfmpeg
    {
        let mut link = AddRequest::new(url);
        link.headers = args.headers;
        let advice = ffmpeg::advice(link, None);
        tokio::select! {
            advice = look.wait_for(&mut screen, advice) => text = format!("{text}{advice}\n"),
            Some(()) = interrupts.recv() => return Err(Stop::Interrupted),
        }
    }
    Ok(text)
}

/// The text to print about what was found behind the link.
fn describe(url: &Url, found: &Inspection, kind: Option<&str>) -> Result<String> {
    Ok(match found {
        Inspection::Media { info, pick, .. } => {
            media(info, pick.as_ref().map(|p| p.ids.as_slice()))
        }
        Inspection::File(file) => site_file(url, file),
        Inspection::Playlist(list) => playlist(url, list),
        Inspection::Plain {
            name,
            size,
            resumable,
            url: last,
            ..
        } => plain_file(url, name, *size, kind, *resumable, last),
        _ => {
            let why = "this version of amd can't describe what is behind this link";
            return Err(Stop::failed(why));
        }
    })
}

/// What is behind the link, and the type of an ordinary file.
async fn look_at(
    core: &CoreHandle,
    net: Net,
    url: &Url,
    headers: Vec<(String, String)>,
) -> std::result::Result<(Inspection, Option<String>), CoreError> {
    let mut found = core.inspect_with(url.as_str(), headers.clone()).await?;
    let mut kind = None;
    match &mut found {
        // Otherwise it is the site that would be asked again.
        Inspection::File(file) if file.size.is_none() && file.url != *url => {
            let answer = size_on_server(core, url, headers, file);
            file.size = timeout(EXTRA_WAIT, answer).await.ok().flatten();
        }
        Inspection::Plain { url: last, .. } => {
            let answer = type_on_server(net, url, headers, last);
            kind = timeout(EXTRA_WAIT, answer).await.ok().flatten();
        }
        _ => {}
    }
    Ok((found, kind))
}

/// Asks the server for the type it gives the file, without the file. The core
/// has read it by now, and doesn't tell. `last` is where the link led.
async fn type_on_server(
    net: Net,
    url: &Url,
    headers: Vec<(String, String)>,
    last: &Url,
) -> Option<String> {
    let mut last = last.clone();
    // The login in the user's link is for its own server, like the headers.
    if last.origin() == url.origin() && last.username().is_empty() {
        last.set_username(url.username()).ok()?;
        last.set_password(url.password()).ok()?;
    }
    let cx = ExtractCx::new(net).with_link_headers(url, &headers);
    if let Ok(reply) = cx.head(&last, &[]).await
        && let Some(kind) = type_in(&reply)
    {
        return Some(kind);
    }
    // Links that are signed for GET refuse the other question, and those are
    // the ones that run out and lead to a page. Nothing of the file is read.
    let reply = cx.get(&last, &[("Range", "bytes=0-0")]).await.ok()?;
    type_in(&reply)
}

/// The type that a reply names, without what may follow it, as in
/// `text/html; charset=utf-8`.
fn type_in(reply: &NetResponse) -> Option<String> {
    let kind = reply.headers().get(CONTENT_TYPE)?.to_str().ok()?;
    let kind = ui::one_line(kind.split(';').next()?);
    (!kind.is_empty()).then_some(kind)
}

/// Asks the server that has the file for its size. Many a site shows only a
/// rounded one, or none.
async fn size_on_server(
    core: &CoreHandle,
    url: &Url,
    headers: Vec<(String, String)>,
    file: &FileInfo,
) -> Option<u64> {
    let mut all: Vec<_> = file.http_headers.clone().into_iter().collect();
    // What the user gave is for the server in the link, and may be a login.
    if file.url.origin() == url.origin() {
        all.extend(headers);
    }
    match core.inspect_with(file.url.as_str(), all).await {
        Ok(Inspection::Plain { size, .. }) => size,
        _ => None,
    }
}

/// `pick` holds the ids of the formats a download takes, or why there is
/// nothing to download.
fn media(m: &MediaInfo, pick: std::result::Result<&[String], &Failure>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "title:       {}", ui::one_line(&m.title));
    let _ = writeln!(out, "site:        {}", m.extractor);
    if let Some(ms) = m.duration_ms {
        let _ = writeln!(out, "duration:    {}", ui::duration(ms / 1000));
    }
    if m.drm {
        out.push_str("drm:         yes (can't be downloaded)\n");
    }
    if let Some(missing) = ui::left_out(&m.left_out) {
        let _ = writeln!(out, "left out:    {missing}");
    }
    let mut rows = vec![["id", "ext", "resolution", "proto", "size", "note"].map(str::to_owned)];
    rows.extend(m.formats.iter().map(|f| row(f, m.duration_ms)));
    // By id: the tracks of one manifest all have its link.
    let is_picked = |f: &Format| pick.is_ok_and(|ids| ids.contains(&f.id));
    let marks = m.formats.iter().map(is_picked);
    out.push('\n');
    for (is_picked, line) in iter::once(false).chain(marks).zip(in_columns(&rows)) {
        let mark = if is_picked { "*" } else { " " };
        let _ = writeln!(out, "{mark} {line}");
    }
    out.push('\n');
    match pick {
        Ok(_) => {
            let _ = writeln!(
                out,
                "* = what the app downloads by default ({DEFAULT_FORMAT})"
            );
        }
        // What to do comes behind this.
        Err(why) if why.kind == FailureKind::NeedsFfmpeg => {
            let _ = writeln!(out, "{}", ui::sentence(ffmpeg::NEEDED));
        }
        Err(why) => {
            let _ = writeln!(out, "{}", ui::sentence(&why.message));
            // One file can be had even when the default finds none.
            if !m.drm && m.formats.iter().any(|f| f.protocol == Protocol::Http) {
                out.push_str("`amd get -f <id>` downloads the format you name.\n");
            }
        }
    }
    out
}

/// A format as the words of its line.
fn row(f: &Format, duration_ms: Option<u64>) -> [String; 6] {
    let resolution = match (f.width, f.height, f.kind) {
        (_, _, FormatKind::AudioOnly) => "audio only".to_owned(),
        (Some(w), Some(h), _) => format!("{w}x{h}"),
        (None, Some(h), _) => format!("{h}p"),
        _ => "?".to_owned(),
    };
    let proto = match f.protocol {
        Protocol::Http => "http",
        Protocol::Hls => "hls",
        Protocol::Dash => "dash",
    };
    [
        ui::one_line(&f.id),
        ui::one_line(&f.ext),
        resolution,
        proto.to_owned(),
        size(f, duration_ms),
        note(f),
    ]
}

/// What tells one format from another beside its size: that a picture has no
/// sound, what a sound track is made of, and the site's own words, unless
/// those say it already.
fn note(f: &Format) -> String {
    let own = ui::one_line(f.note.as_deref().unwrap_or_default());
    let said = own.to_lowercase();
    let mut parts = Vec::new();
    match f.kind {
        FormatKind::Muxed => {}
        FormatKind::VideoOnly if said.contains("no sound") || said.contains("no audio") => {}
        FormatKind::VideoOnly => parts.push("no sound".to_owned()),
        FormatKind::AudioOnly => {
            let codec = f.acodec.as_deref().map(ui::one_line);
            parts.extend(codec.filter(|codec| !said.contains(&codec.to_lowercase())));
            let has_rate = ["kbit", "kbps", "kb/s"]
                .iter()
                .any(|unit| said.contains(unit));
            let rate = f.tbr_kbps.filter(|_| !has_rate);
            parts.extend(rate.map(|rate| format!("{rate} kbit/s")));
            let language = f.language.as_deref().map(ui::one_line);
            let is_said = |language: &str| {
                let mut words = said.split(|c: char| !c.is_alphanumeric() && c != '-');
                words.any(|word| word == language.to_lowercase())
            };
            parts.extend(language.filter(|language| !is_said(language)));
        }
    }
    parts.push(own);
    parts.retain(|part| !part.is_empty());
    parts.join(", ")
}

/// Lines with their words below each other, however long one of them is. The
/// fifth column, which has numbers, is in line on the right.
fn in_columns(rows: &[[String; 6]]) -> impl Iterator<Item = String> {
    let mut widths = [0; 6];
    for row in rows {
        for (width, word) in widths.iter_mut().zip(row) {
            *width = word.chars().count().max(*width);
        }
    }
    rows.iter()
        .map(move |[id, ext, resolution, proto, size, note]| {
            let [a, b, c, d, e, _] = widths;
            let line =
                format!("{id:<a$}  {ext:<b$}  {resolution:<c$}  {proto:<d$}  {size:>e$}  {note}");
            line.trim_end().to_owned()
        })
}

/// The size, or what it is about: worked out from the bitrate and the duration.
fn size(f: &Format, duration_ms: Option<u64>) -> String {
    match (f.filesize, f.estimated_size(duration_ms)) {
        (Some(exact), _) => Size::Exact(exact).to_string(),
        (None, Some(guess)) => Size::About(guess).to_string(),
        (None, None) => "?".to_owned(),
    }
}

fn exact_size(size: Option<u64>) -> String {
    size.map_or_else(
        || "unknown".to_owned(),
        |t| format!("{} ({t} bytes)", ui::bytes(t)),
    )
}

/// The site's own link to the file is not shown. It is good for an hour or
/// so, for anybody.
fn site_file(url: &Url, f: &FileInfo) -> String {
    format!(
        "name:        {}\nsite:        {}\nsize:        {}\nlink:        {}\n",
        ui::one_line(&f.name),
        f.extractor,
        exact_size(f.size),
        without_login(url)
    )
}

/// One line per entry: its number, which is the one `--items` takes, its title
/// when the site gives one, and its link. All of them: one that is not there
/// could not be chosen. What the site didn't give has no number.
fn playlist(url: &Url, list: &Playlist) -> String {
    let title = list.title.as_deref().unwrap_or(&list.id);
    let count = list.entries.len();
    let mut out = format!(
        "playlist:    {}\nsite:        {}\nentries:     {count}\n",
        ui::one_line(title),
        list.extractor,
    );
    if let Some(missing) = ui::left_out(&list.left_out) {
        let _ = writeln!(out, "left out:    {missing}");
    }
    out.push('\n');
    let width = count.to_string().len();
    for (n, entry) in (1..).zip(&list.entries) {
        let (title, link) = match entry {
            PlaylistEntry::Media(m) => (ui::one_line(&m.title), &m.webpage_url),
            PlaylistEntry::Url { url, title, .. } => {
                (title.as_deref().map(ui::one_line).unwrap_or_default(), url)
            }
        };
        let link = of_site(link, url);
        let gap = if title.is_empty() { "" } else { "  " };
        let _ = writeln!(out, "  {n:>width$}  {title}{gap}{link}");
    }
    if count > 0 {
        out.push_str(
            "\n`amd get <link> --items 1,3-5` downloads the ones you name, `--items all` all.\n",
        );
    }
    out
}

/// `last` is where the link led after redirects.
///
/// A file whose size nobody knows is fetched on one connection, from the
/// start each time, even if the server honours ranges.
fn plain_file(
    url: &Url,
    name: &str,
    size: Option<u64>,
    kind: Option<&str>,
    resumable: bool,
    last: &Url,
) -> String {
    let mut out = format!(
        "name:        {}\nsize:        {}\n",
        ui::one_line(name),
        exact_size(size)
    );
    if let Some(kind) = kind {
        let is_page = ["text/html", "application/xhtml+xml"].contains(&&*kind.to_lowercase());
        let but = if is_page && kind::promises_no_page(Path::new(name)) {
            " (a web page, and not what the name says)"
        } else {
            ""
        };
        let _ = writeln!(out, "type:        {kind}{but}");
    }
    let _ = writeln!(
        out,
        "resumable:   {}",
        if resumable && size.is_some() {
            "yes (multi-connection)"
        } else {
            "no (single connection)"
        }
    );
    // The user's login is sent as a header and is not in the address that
    // answered. A redirect can lead to a link that holds another one.
    if without_login(last) != without_login(url) {
        let _ = writeln!(out, "final url:   {}", of_site(last, url));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;

    use allmedia_core::{FailureFacts, FailureKind, LeftOut, LeftOutReason};
    use allmedia_extract::{
        BoxFuture, ExtractError, Extraction, Extractor, PatchSet,
        util::{new_format, new_media},
    };
    use allmedia_net::NetConfig;
    use allmedia_testkit::{Page, ServerConfig, serve, serve_pages, serve_pages_logged};

    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn sample(formats: Vec<Format>) -> MediaInfo {
        new_media(
            "test",
            "1",
            "A title".to_owned(),
            url("https://x.test/watch"),
            formats,
        )
    }

    fn marked(text: &str) -> Vec<&str> {
        text.lines()
            .filter_map(|l| l.strip_prefix("* ")?.split_whitespace().next())
            .filter(|id| *id != "=")
            .collect()
    }

    fn failure(message: &str) -> Failure {
        Failure {
            kind: FailureKind::NeedsStreams,
            message: message.to_owned(),
            facts: FailureFacts::default(),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_server_is_asked_for_the_size_and_told_no_secrets() {
        let server = serve(ServerConfig::new(1536)).await;
        let mut file = FileInfo::new("site", "a.bin", server.url(), url("https://x.test/a"));
        file.http_headers.insert("Referer".into(), "r".into());
        let core = Core::spawn(CoreConfig::new(PathBuf::new())).await.unwrap();
        let mine = || vec![("Cookie".to_owned(), "a=b".to_owned())];
        for (link, cookie) in [
            (url("https://x.test/a"), None),
            // The page and the file are on one server.
            (server.url_for("/page"), Some("a=b")),
        ] {
            let before = server.state.requests_to("/file.bin").len();
            let size = size_on_server(&core, &link, mine(), &file).await;
            assert_eq!(size, Some(1536));
            let asked = server.state.requests_to("/file.bin").split_off(before);
            assert!(!asked.is_empty());
            for request in asked {
                assert_eq!(request.header("referer"), Some("r"));
                assert_eq!(request.header("cookie"), cookie);
            }
        }
        file.url = server.url_for("/nothing");
        let size = size_on_server(&core, &server.url(), mine(), &file).await;
        assert_eq!(size, None);
        core.shutdown().await.unwrap();
    }

    #[test]
    fn the_type_of_a_file_is_told_and_what_it_means() {
        let link = url("https://x.test/a");
        let line = |name, kind| {
            let text = plain_file(&link, name, None, Some(kind), true, &link);
            let line = text.lines().find_map(|l| l.strip_prefix("type:        "));
            line.unwrap().to_owned()
        };
        assert_eq!(line("a.zip", "application/zip"), "application/zip");
        assert_eq!(line("page.html", "text/html"), "text/html");
        assert_eq!(line("page", "text/html"), "text/html");
        for kind in ["text/html", "Text/HTML"] {
            let but = "(a web page, and not what the name says)";
            assert_eq!(line("login.zip", kind), format!("{kind} {but}"));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_server_is_asked_for_the_type_and_told_no_secrets() {
        let page = |path| Page::new(path, "text/html; charset=utf-8", "<html>");
        let server = serve_pages_logged(vec![page("/login.zip"), Page::new("/x", "", "")]).await;
        let at = |path: &str| url(&format!("{}{path}", server.base));
        let net = || Net::new(&Default::default()).unwrap();
        let mine = || vec![("Cookie".to_owned(), "a=b".to_owned())];
        let mut here = at("/start");
        here.set_username("alice").unwrap();
        for (link, is_told) in [(here, true), (url("https://alice@x.test/start"), false)] {
            let kind = type_on_server(net(), &link, mine(), &at("/login.zip")).await;
            assert_eq!(kind.as_deref(), Some("text/html"));
            let asked = server.requests_to("/login.zip").pop().unwrap();
            assert_eq!(asked.method, "HEAD", "the file isn't sent");
            assert_eq!(asked.header("cookie").is_some(), is_told);
            assert_eq!(asked.header("authorization").is_some(), is_told);
        }
        for path in ["/x", "/nothing"] {
            let link = at(path);
            assert_eq!(type_on_server(net(), &link, mine(), &link).await, None);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_answers_only_get_is_asked_for_one_byte() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = url(&format!(
            "http://{}/login.zip",
            listener.local_addr().unwrap()
        ));
        let server = std::thread::spawn(move || {
            [
                "403 Forbidden\r\nContent-Type: text/plain",
                "206 Partial Content\r\nContent-Type: text/html; charset=utf-8\r\n\
                 Content-Range: bytes 0-0/36",
            ]
            .map(|answer| {
                let (mut connection, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    connection.read_exact(&mut byte).unwrap();
                    request.extend(byte);
                }
                let request = String::from_utf8(request).unwrap().to_lowercase();
                let body = if request.starts_with("get") { "<" } else { "" };
                write!(
                    connection,
                    "HTTP/1.1 {answer}\r\nContent-Length: 1\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
                request
            })
        });
        let net = Net::new(&Default::default()).unwrap();
        let mine = vec![("Cookie".to_owned(), "a=b".to_owned())];
        let kind = type_on_server(net, &link, mine, &link).await;
        assert_eq!(kind.as_deref(), Some("text/html"));
        let [first, second] = server.join().unwrap();
        assert!(first.starts_with("head /login.zip "), "{first}");
        assert!(second.starts_with("get /login.zip "), "{second}");
        assert!(second.contains("\r\nrange: bytes=0-0\r\n"), "{second}");
        assert!(second.contains("\r\ncookie: a=b\r\n"), "{second}");
    }

    /// The columns are those of the heading, whatever is in them.
    #[test]
    fn the_table_stays_in_line() {
        let format = |id: &str, kind, set: &dyn Fn(&mut Format)| {
            let mut f = new_format(id, url("https://x.test/a"), "mp4");
            f.kind = kind;
            set(&mut f);
            f
        };
        let mut info = sample(vec![
            format(
                "hls-audio-en-original-high-128000",
                FormatKind::AudioOnly,
                &|f| {
                    f.ext = "m4a".into();
                    f.protocol = Protocol::Hls;
                    f.acodec = Some("mp4a.40.2".into());
                    f.tbr_kbps = Some(128);
                    f.language = Some("en".into());
                    f.note = Some("English, original".into());
                },
            ),
            format("opus", FormatKind::AudioOnly, &|f| {
                f.ext = "webm".into();
                f.acodec = Some("opus".into());
                f.tbr_kbps = Some(96);
                f.filesize = Some(1536);
                // The site has said all of it.
                f.note = Some("ak, Opus, 96 kbit/s, stereo".into());
            }),
            format("silent", FormatKind::VideoOnly, &|f| {
                f.ext = "mp4".into();
                (f.width, f.height) = (Some(3840), Some(2160));
                f.vcodec = Some("avc1.640033".into());
                f.note = Some("HD".into());
            }),
            format("gif", FormatKind::VideoOnly, &|f| {
                f.note = Some("No sound".into())
            }),
            format("é\u{202e}4\n", FormatKind::Muxed, &|f| {
                f.ext = "a-long-one".into();
                f.height = Some(720);
                f.filesize = Some(1);
            }),
        ]);
        info.title = "Holiday\u{202e}3pm.exe\u{1b}[2J\nand more".into();
        let text = media(&info, Ok(&["silent".to_owned()]));
        let want = "\
title:       Holiday3pm.exe [2J and more
site:        test

  id                                 ext         resolution  proto     size  note
  hls-audio-en-original-high-128000  m4a         audio only  hls          ?  mp4a.40.2, 128 kbit/s, en, English, original
  opus                               webm        audio only  http   1.50 KB  ak, Opus, 96 kbit/s, stereo
* silent                             mp4         3840x2160   http         ?  no sound, HD
  gif                                mp4         ?           http         ?  No sound
  é4                                 a-long-one  720p        http       1 B

* = what the app downloads by default (bv*+ba/b/ba)
";
        assert_eq!(text, want);
        // One with short words has a short table.
        let text = media(
            &sample(vec![format("18", FormatKind::Muxed, &|_| {})]),
            Ok(&[]),
        );
        assert!(
            text.contains(
                "\n  id  ext  resolution  proto  size  note\n  18  mp4  ?           http      ?\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_mark_goes_by_id_not_by_link() {
        // Two tracks of one manifest, which is the link of both.
        let track = |id: &str, height| {
            let mut f = new_format(id, url("https://x.test/a.mpd"), "mpd");
            f.track = Some(id.to_owned());
            f.height = Some(height);
            f
        };
        let info = sample(vec![track("v-1080", 1080), track("v-480", 480)]);
        let text = media(&info, Ok(&["v-480".to_owned()]));
        assert_eq!(marked(&text), ["v-480"]);
        assert!(text.contains("v-1080"), "{text}");
        assert!(text.contains("* = what the app downloads by default"));
        // A video and the sound that goes with it.
        let both = ["v-1080".to_owned(), "v-480".to_owned()];
        assert_eq!(marked(&media(&info, Ok(&both))), both);
    }

    #[test]
    fn nothing_to_download_is_said_below_the_list() {
        let stream = new_format("hls", url("https://x.test/a.m3u8"), "m3u8");
        let text = media(&sample(vec![stream]), Err(&failure("only a stream")));
        assert!(marked(&text).is_empty());
        assert!(text.ends_with("\n\nOnly a stream.\n"), "{text}");

        // Here the user can still take a file by its id.
        let file = new_format("v", url("https://x.test/a.mp4"), "mp4");
        let mut info = sample(vec![file]);
        let text = media(&info, Err(&failure("no sound")));
        assert!(marked(&text).is_empty());
        assert!(text.contains("\nNo sound.\n`amd get -f <id>`"), "{text}");

        info.drm = true;
        let text = media(&info, Err(&failure("protected")));
        assert!(text.contains("drm:         yes (can't be downloaded)"));
        assert!(text.ends_with("\nProtected.\n"), "{text}");
    }

    #[test]
    fn only_estimates_are_about_so_much() {
        let mut f = new_format("a", url("https://x.test/a.mp4"), "mp4");
        assert_eq!(size(&f, Some(60_000)), "?");
        f.tbr_kbps = Some(1000);
        assert_eq!(size(&f, Some(60_000)), "about 7.15 MB");
        f.filesize = Some(1536);
        assert_eq!(size(&f, Some(60_000)), "1.50 KB");
    }

    #[test]
    fn a_playlist_prints_titles_and_links() {
        let mut titled = sample(vec![]);
        titled.title = "First\nof two".into();
        let mut list = Playlist {
            extractor: "test".into(),
            id: "p".into(),
            title: None,
            webpage_url: url("https://x.test/p"),
            entries: vec![
                PlaylistEntry::Media(Box::new(titled)),
                PlaylistEntry::link(url("https://u:p@x.test/2?page=1")),
                PlaylistEntry::titled(
                    url("https://u:p@x.test/3?key=1"),
                    Some("Übung 1 &\n\u{1b}[31m2.txt".into()),
                ),
            ],
            left_out: vec![],
        };
        let given = url("https://x.test/p");
        assert_eq!(
            playlist(&given, &list),
            "playlist:    p\nsite:        test\nentries:     3\n\n  \
             1  First of two  https://x.test/watch\n  \
             2  https://x.test/2?page=1\n  \
             3  Übung 1 & [31m2.txt  https://x.test/3?…\n\n\
             `amd get <link> --items 1,3-5` downloads the ones you name, `--items all` all.\n"
        );

        // Each has a line, or nobody could name it.
        list.title = Some("Many".into());
        list.entries = (1..=23)
            .map(|n| PlaylistEntry::link(url(&format!("https://x.test/{n}"))))
            .collect();
        let why = (LeftOutReason::Protected, "DRM");
        list.left_out.push(LeftOut::new("x", 3, why.0, why.1));
        let text = playlist(&given, &list);
        let counts = "entries:     23\n\
                      left out:    1 video is DRM-protected and can't be downloaded\n\n";
        assert!(text.contains(counts), "{text}");
        assert!(text.contains("\n   1  https://x.test/1\n"), "{text}");
        assert!(text.contains("\n  23  https://x.test/23\n\n`amd"), "{text}");

        list.entries.clear();
        list.left_out.clear();
        assert!(playlist(&given, &list).ends_with("entries:     0\n\n"));
    }

    /// The pages are those of the services, trimmed. Their links have an id
    /// where a file has its name.
    #[tokio::test]
    async fn the_files_of_a_shared_folder_have_their_names() {
        macro_rules! fixture {
            ($name:literal) => {
                include_str!(concat!(
                    "../../../crates/allmedia-extractors/tests/fixtures/",
                    $name
                ))
            };
        }
        const JSON: &str = "application/json";
        const HTML: &str = "text/html; charset=utf-8";
        const TOP: &str = "1SampleSampleSampleSampleSampleTop";
        const SUB: &str = "1SampleSampleSampleSampleSampleSub";
        const IN_DRIVE: &str = "/drives/0123456789ABCDEF/items/0123456789ABCDEF!";
        const ASKED: &str = "children?%24top=1000&%24select=id%2Cname%2Cfile%2Cfolder%2C\
                             package%2CremoteItem";
        let base = serve_pages(vec![
            Page::new(
                &format!("/folder?id={TOP}"),
                HTML,
                fixture!("gdrive-folder.html"),
            ),
            Page::new(
                &format!("/folder?id={SUB}"),
                HTML,
                fixture!("gdrive-folder-empty.html"),
            ),
            Page::new(
                "/token",
                JSON,
                r#"{"authScheme": "badger", "token": "invented"}"#,
            ),
            Page::new(
                "/shares/u!aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM/driveItem",
                JSON,
                fixture!("onedrive-folder.json"),
            ),
            Page::new(
                &format!("{IN_DRIVE}105/{ASKED}"),
                JSON,
                fixture!("onedrive-folder-list.json"),
            ),
            Page::new(
                &format!("{IN_DRIVE}s00000000000000000000000000000001/{ASKED}"),
                JSON,
                r#"{"value": []}"#,
            ),
        ])
        .await;
        let mut patches = PatchSet::new();
        patches.set("gdrive", "folder_url", format!("{base}/folder").into());
        patches.set("onedrive", "token_url", format!("{base}/token").into());
        patches.set("onedrive", "api_base", base.into());
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).unwrap())
            .with_patches(Arc::new(patches));

        let registry = allmedia_extractors::registry();
        let drive = format!("https://drive.google.com/drive/folders/{TOP}");
        for (link, names) in [
            (&*drive, ["notes.txt", "map <old>.png"]),
            ("https://1drv.ms/u/s!abc", ["Übung 1 & 2.txt", "map.txt"]),
        ] {
            let found = registry.extract(&cx, &url(link)).await.unwrap();
            let Extraction::Playlist(list) = found else {
                panic!("expected a list: {link}");
            };
            let text = playlist(&url(link), &list);
            for (n, name) in (1..).zip(names) {
                let row = format!("\n  {n}  {name}  https://");
                assert!(text.contains(&row), "{text}");
            }
        }
    }

    /// OneDrive's link to a file lets anybody in who has it, for an hour.
    #[tokio::test]
    async fn a_file_on_onedrive_is_shown_without_the_query_of_its_link() {
        const REPLY: &str =
            include_str!("../../../crates/allmedia-extractors/tests/fixtures/onedrive-item.json");
        assert!(REPLY.contains("&tempauth="), "no key to leave out");
        const SHARED: &str = "/shares/u!aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM/driveItem";
        let token = r#"{"authScheme": "badger", "token": "invented"}"#;
        let base = serve_pages(vec![
            Page::new("/token", "application/json", token),
            Page::new(SHARED, "application/json", REPLY),
        ])
        .await;
        let mut patches = PatchSet::new();
        patches.set("onedrive", "token_url", format!("{base}/token").into());
        patches.set("onedrive", "api_base", base.into());
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).unwrap())
            .with_patches(Arc::new(patches));
        let link = url("https://1drv.ms/u/s!abc");
        let registry = allmedia_extractors::registry();
        let Extraction::File(file) = registry.extract(&cx, &link).await.unwrap() else {
            panic!("expected a file");
        };
        // The download still has all of it.
        assert!(file.url.query().is_some_and(|q| q.contains("tempauth=")));
        let text = describe(&link, &Inspection::File(file), None).unwrap();
        assert!(text.ends_with("\nlink:        https://1drv.ms/u/s!abc\n"));
        assert!(!text.contains(['?', '&', '=']), "{text}");
    }

    /// A site that shares a file and a folder. The links to the files have a
    /// key that is good for an hour.
    struct Share(Url);

    impl Extractor for Share {
        fn id(&self) -> &'static str {
            "share"
        }

        fn matches(&self, link: &Url) -> bool {
            link.path().starts_with("/s/")
        }

        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            link: &'a Url,
        ) -> BoxFuture<'a, std::result::Result<Extraction, ExtractError>> {
            let file = |name: &str| {
                let mut file = self.0.clone();
                file.set_query(Some(&format!("name={name}&tempauth=v1.tok3n")));
                file
            };
            Box::pin(async move {
                if link.path() == "/s/file" {
                    let file = FileInfo::new("share", "a.zip", file("a"), link.clone());
                    return Ok(Extraction::File(Box::new(file)));
                }
                let entries = ["a", "b"].map(|name| PlaylistEntry::link(file(name)));
                Ok(Extraction::Playlist(Playlist {
                    extractor: "share".into(),
                    id: "folder".into(),
                    title: Some("Shared".into()),
                    webpage_url: link.clone(),
                    entries: entries.into(),
                    left_out: vec![],
                }))
            })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_shared_file_or_folder_is_shown_without_the_key_to_it() {
        let server = serve(ServerConfig::new(10)).await;
        server.add_file("/file.bin?name=a&tempauth=v1.tok3n", 1536, "\"a\"");
        let mut config = CoreConfig::new(PathBuf::new());
        config.extractors.add(Share(server.url()));
        let core = Core::spawn(config).await.unwrap();
        let files = without_login(&server.url());
        for (link, end) in [
            (
                "https://u:p@x.test/s/file?e=mine",
                "size:        1.50 KB (1536 bytes)\nlink:        https://x.test/s/file?e=mine\n"
                    .to_owned(),
            ),
            (
                "https://x.test/s/folder?e=mine",
                format!(
                    "\n  1  {files}?…\n  2  {files}?…\n\n`amd get <link> --items 1,3-5` \
                     downloads the ones you name, `--items all` all.\n"
                ),
            ),
        ] {
            let link = url(link);
            let net = Net::new(&Default::default()).unwrap();
            let (found, kind) = look_at(&core, net, &link, Vec::new()).await.unwrap();
            let text = describe(&link, &found, kind.as_deref()).unwrap();
            assert!(text.ends_with(&end), "{text}");
            assert!(!text.contains("tok3n") && !text.contains("u:p"), "{text}");
        }
        core.shutdown().await.unwrap();
    }

    #[test]
    fn a_plain_file_names_another_address_only_if_there_is_one() {
        let asked = url("https://u:p@x.test/a.zip?key=1");
        let same = url("https://x.test/a.zip?key=1");
        let text = plain_file(&asked, "a.zip", Some(2048), None, true, &same);
        assert_eq!(
            text,
            "name:        a.zip\nsize:        2.00 KB (2048 bytes)\n\
             resumable:   yes (multi-connection)\n"
        );
        let moved = url("https://v:q@cdn.x.test/a.zip?key=2&n=1");
        let text = plain_file(&asked, "a.zip", None, None, true, &moved);
        assert_eq!(
            text,
            "name:        a.zip\nsize:        unknown\n\
             resumable:   no (single connection)\n\
             final url:   https://cdn.x.test/a.zip?…\n"
        );
    }
}
