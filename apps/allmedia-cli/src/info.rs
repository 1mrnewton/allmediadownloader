//! `amd info`: what is behind a link, without downloading it.
//!
//! Links are printed with their queries: they are what was asked for. Only a
//! login is left out.

use std::{fmt::Write, path::PathBuf, time::Duration};

use allmedia_core::{
    Core, CoreConfig, CoreError, CoreHandle, DEFAULT_FORMAT, Failure, FileInfo, Format, FormatKind,
    Inspection, MediaInfo, Playlist, PlaylistEntry, Protocol, Url,
};

use tokio::time::timeout;

use crate::{
    Result,
    args::InfoArgs,
    link::without_login,
    stop::{Stop, interrupts},
    ui::{self, Screen},
    wait::Look,
};

/// How many entries of a playlist are printed.
const MAX_ENTRIES: usize = 20;

/// How long to wait for a size that the site didn't tell.
const SIZE_WAIT: Duration = Duration::from_secs(10);

/// Looks at the link and returns the text to print.
pub(crate) async fn info(url: Url, args: InfoArgs) -> Result<String> {
    let mut interrupts = interrupts()?;
    let mut screen = Screen::new(args.verbose);
    let mut look = Look::start(&mut screen);
    // Everything stays in memory, and the download folder is never used:
    // this core only looks.
    let core = Core::spawn(CoreConfig::new(PathBuf::new())).await?;
    let answer = look_at(&core, &url, args.headers);
    let found = tokio::select! {
        found = look.wait_for(&mut screen, answer) => found,
        // Nothing is lost, so there is nothing to say.
        Some(()) = interrupts.recv() => return Err(Stop::Interrupted),
    };
    // An error means it has stopped already.
    let _ = core.shutdown().await;
    Ok(match found? {
        Inspection::Media { info, pick, .. } => {
            media(&info, pick.as_ref().map(|p| p.ids.as_slice()))
        }
        Inspection::File(file) => site_file(&file),
        Inspection::Playlist(list) => playlist(&list),
        Inspection::Plain {
            name,
            size,
            resumable,
            url: last,
            ..
        } => plain_file(&url, &name, size, resumable, &last),
        _ => {
            let why = "this version of amd can't describe what is behind this link";
            return Err(Stop::failed(why));
        }
    })
}

async fn look_at(
    core: &CoreHandle,
    url: &Url,
    headers: Vec<(String, String)>,
) -> std::result::Result<Inspection, CoreError> {
    let mut found = core.inspect_with(url.as_str(), headers.clone()).await?;
    if let Inspection::File(file) = &mut found
        && file.size.is_none()
        // Otherwise it is the site that would be asked again.
        && file.url != *url
    {
        let answer = size_on_server(core, url, headers, file);
        file.size = timeout(SIZE_WAIT, answer).await.ok().flatten();
    }
    Ok(found)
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
    let _ = writeln!(
        out,
        "\n  {:<20} {:<5} {:<11} {:<6} {:>10}  note",
        "id", "ext", "resolution", "proto", "size"
    );
    for f in &m.formats {
        // By id: the tracks of one manifest all have its link.
        let mark = if pick.is_ok_and(|ids| ids.contains(&f.id)) {
            "*"
        } else {
            " "
        };
        let res = match (f.width, f.height, f.kind) {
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
        let line = format!(
            "{mark} {:<20} {:<5} {res:<11} {proto:<6} {:>10}  {}",
            ui::one_line(&f.id),
            ui::one_line(&f.ext),
            size(f, m.duration_ms),
            ui::one_line(f.note.as_deref().unwrap_or(""))
        );
        let _ = writeln!(out, "{}", line.trim_end());
    }
    out.push('\n');
    match pick {
        Ok(_) => {
            let _ = writeln!(
                out,
                "* = what the app downloads by default ({DEFAULT_FORMAT})"
            );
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

/// The size; `~` marks one worked out from the bitrate and the duration.
fn size(f: &Format, duration_ms: Option<u64>) -> String {
    match (f.filesize, f.estimated_size(duration_ms)) {
        (Some(exact), _) => ui::bytes(exact),
        (None, Some(guess)) => format!("~{}", ui::bytes(guess)),
        (None, None) => "?".to_owned(),
    }
}

fn exact_size(size: Option<u64>) -> String {
    size.map_or_else(
        || "unknown".to_owned(),
        |t| format!("{} ({t} bytes)", ui::bytes(t)),
    )
}

fn site_file(f: &FileInfo) -> String {
    format!(
        "name:        {}\nsite:        {}\nsize:        {}\nlink:        {}\n",
        ui::one_line(&f.name),
        f.extractor,
        exact_size(f.size),
        without_login(&f.url)
    )
}

/// One line per entry: its number, its title when the site gives one, and
/// its link.
fn playlist(list: &Playlist) -> String {
    let title = list.title.as_deref().unwrap_or(&list.id);
    let count = list.entries.len();
    let mut out = format!(
        "playlist:    {}\nsite:        {}\nentries:     {count}\n\n",
        ui::one_line(title),
        list.extractor,
    );
    let width = count.min(MAX_ENTRIES).to_string().len();
    for (n, entry) in (1..).zip(list.entries.iter().take(MAX_ENTRIES)) {
        let (title, link) = match entry {
            PlaylistEntry::Media(m) => (ui::one_line(&m.title), &m.webpage_url),
            PlaylistEntry::Url { url } => (String::new(), url),
        };
        let link = without_login(link);
        let gap = if title.is_empty() { "" } else { "  " };
        let _ = writeln!(out, "  {n:>width$}  {title}{gap}{link}");
    }
    if count > MAX_ENTRIES {
        let _ = writeln!(out, "\nand {} more", count - MAX_ENTRIES);
    }
    out
}

/// `last` is where the link led after redirects.
///
/// A file whose size nobody knows is fetched on one connection, from the
/// start each time, even if the server honours ranges.
fn plain_file(url: &Url, name: &str, size: Option<u64>, resumable: bool, last: &Url) -> String {
    let mut out = format!(
        "name:        {}\nsize:        {}\nresumable:   {}\n",
        ui::one_line(name),
        exact_size(size),
        if resumable && size.is_some() {
            "yes (multi-connection)"
        } else {
            "no (single connection)"
        }
    );
    // The user's login is sent as a header and is not in the address that
    // answered. A redirect can lead to a link that holds another one.
    let last = without_login(last);
    if last != without_login(url) {
        let _ = writeln!(out, "final url:   {last}");
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_core::{FailureFacts, FailureKind};
    use allmedia_extract::util::{new_format, new_media};
    use allmedia_testkit::{ServerConfig, serve};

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
    fn only_estimates_carry_a_tilde() {
        let mut f = new_format("a", url("https://x.test/a.mp4"), "mp4");
        assert_eq!(size(&f, Some(60_000)), "?");
        f.tbr_kbps = Some(1000);
        assert_eq!(size(&f, Some(60_000)), "~7.2 MiB");
        f.filesize = Some(1536);
        assert_eq!(size(&f, Some(60_000)), "1.5 KiB");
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
                PlaylistEntry::Url {
                    url: url("https://u:p@x.test/2?key=1"),
                },
            ],
            left_out: vec![],
        };
        assert_eq!(
            playlist(&list),
            "playlist:    p\nsite:        test\nentries:     2\n\n  \
             1  First of two  https://x.test/watch\n  \
             2  https://x.test/2?key=1\n"
        );

        // A long one is cut, and says so.
        list.title = Some("Many".into());
        list.entries = (1..=23)
            .map(|n| PlaylistEntry::Url {
                url: url(&format!("https://x.test/{n}")),
            })
            .collect();
        let text = playlist(&list);
        assert!(text.contains("entries:     23\n"), "{text}");
        assert!(text.contains("\n   1  https://x.test/1\n"), "{text}");
        assert!(
            text.ends_with("\n  20  https://x.test/20\n\nand 3 more\n"),
            "{text}"
        );
    }

    #[test]
    fn the_file_of_a_site_is_shown_without_the_login() {
        let link = url("https://u:p@cdn.x.test/a.zip?key=1");
        let file = FileInfo::new("site", "a.zip", link, url("https://x.test/a"));
        assert_eq!(
            site_file(&file),
            "name:        a.zip\nsite:        site\nsize:        unknown\n\
             link:        https://cdn.x.test/a.zip?key=1\n"
        );
    }

    #[test]
    fn a_plain_file_names_another_address_only_if_there_is_one() {
        let asked = url("https://u:p@x.test/a.zip?key=1");
        let same = url("https://x.test/a.zip?key=1");
        let text = plain_file(&asked, "a.zip", Some(2048), true, &same);
        assert_eq!(
            text,
            "name:        a.zip\nsize:        2.0 KiB (2048 bytes)\n\
             resumable:   yes (multi-connection)\n"
        );
        let moved = url("https://v:q@cdn.x.test/a.zip?key=2");
        let text = plain_file(&asked, "a.zip", None, true, &moved);
        assert_eq!(
            text,
            "name:        a.zip\nsize:        unknown\n\
             resumable:   no (single connection)\n\
             final url:   https://cdn.x.test/a.zip?key=2\n"
        );
    }
}
