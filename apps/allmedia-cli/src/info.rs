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
    Protocol, TorrentInfo, Url,
};
use allmedia_extract::{ExtractCx, Selection, Selector, util::percent_decode};
use allmedia_net::{Net, NetResponse, header::CONTENT_TYPE};
use allmedia_torrent::Metainfo;
use tokio::time::timeout;

use crate::{
    Result,
    args::InfoArgs,
    ffmpeg, kind,
    link::{Source, of_site, without_login},
    paths,
    stop::{Stop, interrupts},
    torrent,
    ui::{self, Screen, Size},
    wait::{self, Look},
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
pub(crate) async fn info(source: Source, args: InfoArgs) -> Result<String> {
    let text = match &source {
        Source::Link(url) => return of_link(url.clone(), args).await,
        Source::Magnet(magnet) => torrent::describe_magnet(magnet),
        Source::File(file) => torrent::describe(&file.info()),
    };
    match args.headers.is_empty() {
        true => Ok(text),
        false => Err(Stop::usage("`--header` doesn't go with a torrent")),
    }
}

async fn of_link(url: Url, args: InfoArgs) -> Result<String> {
    let mut interrupts = interrupts()?;
    let mut screen = Screen::new(args.verbose);
    let mut look = Look::start(&mut screen, wait::LINK);
    let config = config();
    let net = Net::new(&config.net).map_err(|e| Stop::failed(e.to_string()))?;
    let core = Core::spawn(config).await?;
    let answer = look_at(&core, net, &url, args.headers.clone());
    let found = tokio::select! {
        found = look.wait_for(&mut screen, &core, answer) => found,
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
        let advice = ffmpeg::advice(link, None, &[]);
        tokio::select! {
            advice = look.wait_for(&mut screen, &core, advice) => text = format!("{text}{advice}\n"),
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
        Inspection::Torrent(info) => torrent::describe(info),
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
        Inspection::Plain {
            name, url: last, ..
        } => {
            let answer = type_on_server(net.clone(), url, headers.clone(), last);
            kind = timeout(EXTRA_WAIT, answer).await.ok().flatten();
            // The core opens one only for a download.
            if torrent::is_one(name, kind.as_deref())
                && let Some(info) = torrent_on_server(net, url, headers, last).await
            {
                found = Inspection::Torrent(Box::new(info));
            }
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
    let last = with_login_of(url, last)?;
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

/// Reads the torrent file at `last`, where the link led. `None` if that is no
/// torrent file after all, or can't be had again.
async fn torrent_on_server(
    net: Net,
    url: &Url,
    headers: Vec<(String, String)>,
    last: &Url,
) -> Option<TorrentInfo> {
    let last = with_login_of(url, last)?;
    let cx = ExtractCx::new(net).with_link_headers(url, &headers);
    let mut reply = cx.get(&last, &[]).await.ok()?;
    let mut bytes = Vec::new();
    while let Some(more) = reply.chunk().await.ok()? {
        bytes.extend_from_slice(&more);
        if bytes.len() > torrent::MOST_BYTES {
            return None;
        }
    }
    Some(torrent::info(&Metainfo::from_bytes(&bytes).ok()?))
}

/// The address that the link led to, with the login in the user's link if it is
/// on the same server. It is for that one alone, like the headers.
fn with_login_of(url: &Url, last: &Url) -> Option<Url> {
    let mut last = last.clone();
    if last.origin() == url.origin() && last.username().is_empty() {
        last.set_username(url.username()).ok()?;
        last.set_password(url.password()).ok()?;
    }
    Some(last)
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

/// The items of a list, each as the words of its line: what it is called,
/// whether it is a video or a sound, how long and how large it is, and where
/// it is.
///
/// All that a page holds itself has the link of the page, which tells nobody
/// one from another. The end of the file's own link stands there instead, if
/// the page has no name for the item, or if nothing else is known of it.
fn rows(list: &Playlist, given: &Url) -> Vec<[String; 5]> {
    let of_page = list.entries.iter().map(|entry| match entry {
        PlaylistEntry::Media(m) if m.webpage_url == list.webpage_url => Some(&**m),
        _ => None,
    });
    let own: Vec<Option<&MediaInfo>> = of_page.collect();
    let ends = path_ends(own.iter().map(|m| Some(&m.as_ref()?.formats.last()?.url)));
    let page = list.title.as_deref().unwrap_or_default();
    let has_name = |m: &MediaInfo| {
        let alike = own.iter().flatten().filter(|other| other.title == m.title);
        !is_title_of(&m.title, page) && alike.count() == 1
    };
    let mut rows: Vec<_> = list.entries.iter().map(|e| entry(e, given)).collect();
    for ((row, m), end) in rows.iter_mut().zip(&own).zip(ends) {
        let Some(m) = m else {
            continue;
        };
        let [_, _, length, size, place] = row;
        let is_told = has_name(m) && !(length.is_empty() && size.is_empty());
        *place = if is_told { String::new() } else { end };
    }
    rows
}

fn entry(entry: &PlaylistEntry, given: &Url) -> [String; 5] {
    let m = match entry {
        PlaylistEntry::Media(m) => m,
        PlaylistEntry::Url { url, title, .. } => {
            let title = title.as_deref().map(ui::one_line).unwrap_or_default();
            let none = String::new;
            return [title, none(), none(), none(), of_site(url, given)];
        }
    };
    let kind = match &*m.formats {
        [] => "",
        all if all.iter().any(|f| f.kind.has_video()) => "video",
        _ => "sound",
    };
    let length = match m.duration_ms {
        _ if m.is_live => "live".to_owned(),
        Some(ms) => ui::duration(ms / 1000),
        None => String::new(),
    };
    let size = download_size(m).map_or_else(String::new, |size| size.to_string());
    let place = of_site(&m.webpage_url, given);
    [ui::one_line(&m.title), kind.to_owned(), length, size, place]
}

/// Whether an item is called what its page is, alone or with a number: that is
/// what one gets for which the page has no name.
fn is_title_of(title: &str, page: &str) -> bool {
    let Some(rest) = title.strip_prefix(page) else {
        return false;
    };
    let number = rest.strip_prefix(" (").and_then(|n| n.strip_suffix(')'));
    rest.is_empty() || number.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
}

/// The size of what is downloaded where nobody asks for a format.
fn download_size(m: &MediaInfo) -> Option<Size> {
    let selector = Selector::parse(DEFAULT_FORMAT).ok()?;
    let parts = match selector.select(&m.formats, m.duration_ms)? {
        Selection::Single(format) => vec![format],
        Selection::Merge { video, audio } => vec![video, audio],
    };
    let sizes = parts.iter().map(|f| f.estimated_size(m.duration_ms));
    let sum = sizes.reduce(|sum, size| sum?.checked_add(size?))??;
    Some(match parts.iter().all(|f| f.filesize.is_some()) {
        true => Size::Exact(sum),
        false => Size::About(sum),
    })
}

/// What the paths of these links end in: the name of the file, with as many of
/// the folders before it as it takes to tell it from the others. Every stream
/// of a site can be called `index.m3u8`.
fn path_ends<'a>(links: impl Iterator<Item = Option<&'a Url>>) -> Vec<String> {
    // Each from its end.
    let parts = links.map(|link| {
        let parts = link.and_then(Url::path_segments).into_iter().flatten();
        parts.rev().filter(|part| !part.is_empty()).collect()
    });
    let paths: Vec<Vec<&str>> = parts.collect();
    let end = |path: &Vec<&str>| {
        let others = paths.iter().filter(|other| *other != path);
        let same = others.map(|other| {
            let pairs = path.iter().zip(other);
            pairs.take_while(|(one, other)| one == other).count()
        });
        let count = 1 + same.max().unwrap_or(0);
        let mut shown: Vec<_> = path.iter().take(count).map(|p| percent_decode(p)).collect();
        shown.reverse();
        ui::one_line(&shown.join("/"))
    };
    paths.iter().map(end).collect()
}

/// The items of a list with their words below each other. A column in which
/// nobody has a word is left out, and a very long name moves only its own
/// line.
fn lines_of(rows: &[[String; 5]]) -> impl Iterator<Item = String> {
    const LONGEST: usize = 48;
    let length = |word: &String| word.chars().count();
    let widths: [usize; 5] = std::array::from_fn(|at| {
        let longest = rows.iter().map(|row| length(&row[at])).max();
        longest.unwrap_or(0).min(LONGEST)
    });
    rows.iter().map(move |row| {
        // The link of a page without a name stands at the start.
        let is_link_alone = row[..4].iter().all(String::is_empty);
        let columns = row.iter().zip(widths).enumerate();
        let words = columns.filter(|(at, (_, width))| *width > 0 && (!is_link_alone || *at == 4));
        let words = words.map(|(at, (word, width))| match at {
            // Numbers are in line on the right.
            2 | 3 => format!("{word:>width$}"),
            _ => format!("{word:<width$}"),
        });
        words.collect::<Vec<_>>().join("  ").trim_end().to_owned()
    })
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
    for (n, line) in (1..).zip(lines_of(&rows(list, url))) {
        let _ = writeln!(out, "  {n:>width$}  {line}");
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

    use allmedia_core::{FailureFacts, FailureKind, JobState, LeftOut, LeftOutReason};
    use allmedia_extract::{
        BoxFuture, ExtractError, Extraction, Extractor, PatchSet, Registry,
        util::{new_format, new_media},
    };
    use allmedia_net::NetConfig;
    use allmedia_testkit::{Page, ServerConfig, serve, serve_pages, serve_pages_logged};

    use super::*;
    use crate::failure;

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
             1  First of two         https://x.test/watch\n  \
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

    #[test]
    fn the_items_of_a_page_say_what_they_are() {
        let of_page = |title: &str, format: Format| {
            let mut one = sample(vec![format]);
            one.title = title.to_owned();
            one
        };
        let file = |name: &str, ext| new_format("1", url(&format!("https://c.test/{name}")), ext);
        let mut talk = of_page("Talk", file("a/talk.mp4?key=tok3n", "mp4"));
        (talk.duration_ms, talk.formats[0].filesize) = (Some(3_723_000), Some(1_572_864));
        let mut song = of_page("Song", file("song.m4a?key=tok3n", "m4a"));
        (song.duration_ms, song.formats[0].tbr_kbps) = (Some(60_000), Some(128));
        // Only its own link tells which one it is.
        let clip = of_page("Page (3)", file("x/My%20clip.webm?key=tok3n", "webm"));
        let folder = of_page("Page (4)", file("clips/7/?key=tok3n", "mp4"));
        let mut live = of_page("On air", file("live.m3u8?key=tok3n", "mp4"));
        live.is_live = true;
        let mut elsewhere = of_page(&"Long ".repeat(12), file("b.mp4", "mp4"));
        elsewhere.webpage_url = url("https://other.test/v/1?key=tok3n");
        let entries = [talk, song, clip, folder, live, elsewhere];
        let list = Playlist {
            extractor: "test".into(),
            id: "p".into(),
            title: Some("Page".into()),
            webpage_url: url("https://x.test/watch"),
            entries: entries
                .map(|one| PlaylistEntry::Media(Box::new(one)))
                .into(),
            left_out: vec![],
        };
        let text = playlist(&list.webpage_url, &list);
        let long = "Long ".repeat(12);
        let name = |name| format!("{name:<48}");
        let rows = format!(
            "\n\n  1  {}  video  1:02:03       1.50 MB\n  \
             2  {}  sound     1:00  about 938 KB\n  \
             3  {}  video                         My clip.webm\n  \
             4  {}  video                         7\n  \
             5  {}  video     live\n  \
             6  {}  video                         https://other.test/v/1?…\n\n`amd",
            name("Talk"),
            name("Song"),
            name("Page (3)"),
            name("Page (4)"),
            name("On air"),
            long.trim_end(),
        );
        assert!(text.contains(&rows), "{text}");
    }

    /// All of the same length, so only the link tells.
    #[test]
    fn items_without_a_name_have_as_much_of_their_link_as_it_takes() {
        let titles = ["Page (1)", "Page (2)", "Page", "Talk", "Talk", "Page (one)"];
        for (paths, ends) in [
            (
                ["a.mp4", "b.mp4", "c.mp4", "d.mp4", "e.mp4", "f.mp4"],
                ["a.mp4", "b.mp4", "c.mp4", "d.mp4", "e.mp4", ""],
            ),
            (
                [
                    "x/one/index.m3u8?key=tok3n",
                    "x/two/index.m3u8?key=tok3n",
                    "y/two/index.m3u8",
                    "index.m3u8",
                    "other.m3u8",
                    "x/f.m3u8",
                ],
                [
                    "one/index.m3u8",
                    "x/two/index.m3u8",
                    "y/two/index.m3u8",
                    "index.m3u8",
                    "other.m3u8",
                    "",
                ],
            ),
            // Only the query is another one, and that is not told.
            (
                ["get?id=1", "get?id=2", "get?id=3", "a/b", "c/b/", "get"],
                ["get", "get", "get", "a/b", "c/b", ""],
            ),
        ] {
            let items = titles.iter().zip(paths).map(|(title, path)| {
                let link = url(&format!("https://c.test/{path}"));
                let mut one = sample(vec![new_format("1", link, "mp4")]);
                (one.title, one.duration_ms) = ((*title).to_owned(), Some(90_000));
                PlaylistEntry::Media(Box::new(one))
            });
            let list = Playlist {
                extractor: "test".into(),
                id: "p".into(),
                title: Some("Page".into()),
                webpage_url: url("https://x.test/watch"),
                entries: items.collect(),
                left_out: vec![],
            };
            let rows = rows(&list, &list.webpage_url);
            let shown: Vec<_> = rows.iter().map(|[.., place]| place).collect();
            assert_eq!(shown, ends);
        }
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
                let row = text
                    .lines()
                    .find(|l| l.starts_with(&format!("  {n}  {name}  ")));
                assert!(row.is_some_and(|l| l.contains("  https://")), "{text}");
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

    /// YouTube as `allmedia-extractors` has it, except that its pages come from
    /// the server at this address.
    struct YouTubeAt(String);

    impl Extractor for YouTubeAt {
        fn id(&self) -> &'static str {
            allmedia_extractors::YouTube.id()
        }

        fn matches(&self, link: &Url) -> bool {
            allmedia_extractors::YouTube.matches(link)
        }

        fn extract<'a>(
            &'a self,
            cx: &'a ExtractCx,
            link: &'a Url,
        ) -> BoxFuture<'a, std::result::Result<Extraction, ExtractError>> {
            let mut patches = PatchSet::new();
            let watch = format!("{}/watch", self.0);
            patches.set(self.id(), "watch_url", watch.into());
            let cx = cx.clone().with_patches(Arc::new(patches));
            Box::pin(async move { allmedia_extractors::YouTube.extract(&cx, link).await })
        }
    }

    /// What `amd info` and `amd get` say of a video that YouTube doesn't give:
    /// only where a login would help is there a word of one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bot_check_is_not_told_as_a_missing_login() {
        macro_rules! reply {
            ($name:literal) => {
                include_str!(concat!(
                    "../../../crates/allmedia-extractors/tests/fixtures/youtube/",
                    $name
                ))
            };
        }
        let refusals = [
            (
                "aaaaaaaaaa1",
                reply!("sign-in-check.json"),
                "the site refused: YouTube refused this request. \
                 Downloads from YouTube don't work yet",
            ),
            (
                "aaaaaaaaaa2",
                reply!("age.json"),
                "this media requires signing in",
            ),
            (
                "aaaaaaaaaa3",
                reply!("private.json"),
                "what this link leads to is private, deleted or doesn't exist",
            ),
        ];
        let pages = refusals.iter().map(|(id, reply, _)| {
            let page = format!("<script>var ytInitialPlayerResponse = {reply};</script>");
            Page::new(&format!("/watch?v={id}"), "text/html; charset=utf-8", page)
        });
        let base = serve_pages(pages.collect()).await;
        let folder = paths::data().join("bot-check");
        let mut config = CoreConfig::new(folder.clone());
        config.extractors = Registry::new();
        config.extractors.add(YouTubeAt(base));
        let core = Core::spawn(config).await.unwrap();

        for (id, _, why) in refusals {
            let link = url(&format!("https://www.youtube.com/watch?v={id}"));
            let net = Net::new(&Default::default()).unwrap();
            let info = look_at(&core, net, &link, Vec::new()).await;
            let info = Stop::from(info.unwrap_err());
            assert_eq!(info, Stop::failed(why));

            let job = core.add(AddRequest::new(link)).await.unwrap();
            let (view, reason) = loop {
                let jobs = core.list().await.unwrap();
                let view = jobs.into_iter().find(|view| view.id == job).unwrap();
                if let JobState::Failed { reason } = &view.state {
                    let reason = reason.clone();
                    break (view, reason);
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            };
            let get = failure::explain(&view, &reason, false, &folder, None);
            assert_eq!(get.stop, Stop::failed(why));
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
