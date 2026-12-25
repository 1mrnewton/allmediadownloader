//! `amd info`: what is behind a link, without downloading it.

use std::fmt::Write;

use allmedia_core::DEFAULT_FORMAT;
use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Selection, Selector,
    types::{FileInfo, Format, FormatKind, MediaInfo, Playlist, PlaylistEntry, Protocol},
};
use allmedia_net::{Net, NetConfig, NetError, NetResponse, StatusCode, Url, header};

use crate::{Result, parse_url, ui};

/// Looks at the link and returns the text to print.
pub(crate) async fn info(url: &str) -> Result<String> {
    let url = parse_url(url)?;
    let net = Net::new(&NetConfig::default())?;
    let cx = ExtractCx::new(net.clone());
    match allmedia_extractors::registry().extract(&cx, &url).await {
        Ok(Extraction::Media(m)) => Ok(media(&m)),
        Ok(Extraction::File(f)) => Ok(site_file(&f)),
        Ok(Extraction::Playlist(list)) => Ok(playlist(&list)),
        Ok(Extraction::Redirect(to)) => Err(format!("redirected to {to}").into()),
        Err(ExtractError::PlainFile(_)) => Ok(plain_file(&url, &probe(&net, &url).await?)),
        Err(e) => Err(e.into()),
    }
}

/// The ids of what the app downloads by default: one format, or a video and
/// the sound that is joined to it. As the core chooses, DASH does not count.
/// The core also passes over what can't be put together on this machine,
/// which is not looked into here.
fn default_pick(m: &MediaInfo) -> Vec<String> {
    let formats: Vec<Format> = m
        .formats
        .iter()
        .filter(|f| is_offered(f))
        .cloned()
        .collect();
    let selection = Selector::parse(DEFAULT_FORMAT)
        .ok()
        .and_then(|selector| selector.select(&formats, m.duration_ms));
    match selection {
        Some(Selection::Single(f)) => vec![f.id.clone()],
        Some(Selection::Merge { video, audio }) => vec![video.id.clone(), audio.id.clone()],
        None => Vec::new(),
    }
}

/// Whether the app can download it, as far as the format tells.
fn is_offered(f: &Format) -> bool {
    f.protocol != Protocol::Dash && f.track.is_none()
}

fn media(m: &MediaInfo) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "title:       {}", ui::one_line(&m.title));
    let _ = writeln!(out, "site:        {}", m.extractor);
    if let Some(ms) = m.duration_ms {
        let _ = writeln!(out, "duration:    {}", ui::duration(ms / 1000));
    }
    if m.drm {
        out.push_str("drm:         yes (can't be downloaded)\n");
    }
    let pick = if m.drm { Vec::new() } else { default_pick(m) };
    let _ = writeln!(
        out,
        "\n  {:<20} {:<5} {:<11} {:<6} {:>10}  note",
        "id", "ext", "resolution", "proto", "size"
    );
    for f in &m.formats {
        let mark = if pick.contains(&f.id) { "*" } else { " " };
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
            f.id,
            f.ext,
            size(f, m.duration_ms),
            ui::one_line(f.note.as_deref().unwrap_or(""))
        );
        let _ = writeln!(out, "{}", line.trim_end());
    }
    if m.drm {
        return out;
    }
    out.push('\n');
    if !pick.is_empty() {
        let _ = writeln!(
            out,
            "* = what the app downloads by default ({DEFAULT_FORMAT})"
        );
    } else if m.formats.iter().any(is_offered) {
        let _ = writeln!(
            out,
            "No format matches the default ({DEFAULT_FORMAT}); pick one with `amd get -f <id>`."
        );
    } else {
        out.push_str("This media is only offered as a DASH stream and can't be downloaded yet.\n");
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
        f.url
    )
}

/// One line per entry: its number, then its title, or its link when the site
/// gives only that.
fn playlist(list: &Playlist) -> String {
    let title = list.title.as_deref().unwrap_or(&list.id);
    let mut out = format!(
        "playlist:    {}\nsite:        {}\nentries:     {}\n\n",
        ui::one_line(title),
        list.extractor,
        list.entries.len()
    );
    let width = list.entries.len().to_string().len();
    for (n, entry) in (1..).zip(&list.entries) {
        let what = match entry {
            PlaylistEntry::Media(m) if !m.title.trim().is_empty() => ui::one_line(&m.title),
            PlaylistEntry::Media(m) => m.webpage_url.to_string(),
            PlaylistEntry::Url { url } => url.to_string(),
        };
        let _ = writeln!(out, "  {n:>width$}  {what}");
    }
    out
}

/// What the server says about an ordinary file.
struct Probe {
    /// After redirects.
    url: Url,
    name: String,
    total: Option<u64>,
    /// It answers range requests, so the file can be split and resumed.
    ranges: bool,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// Asks for the first byte only: a `206` shows range support and the full
/// size in one answer.
async fn probe(net: &Net, url: &Url) -> std::result::Result<Probe, NetError> {
    let request = || {
        net.get(url.clone())
            .header(header::ACCEPT_ENCODING, "identity")
    };
    let first_byte = request().header(header::RANGE, "bytes=0-0");
    let response = match net.send_builder(first_byte).await {
        // An empty file has no first byte.
        Err(e) if e.status() == Some(StatusCode::RANGE_NOT_SATISFIABLE) => {
            net.send_builder(request()).await?
        }
        answer => answer?,
    };
    Ok(read_probe(&response))
}

fn read_probe(response: &NetResponse) -> Probe {
    let text = |name: header::HeaderName| {
        let value = response.headers().get(name)?.to_str().ok()?;
        Some(value.to_owned())
    };
    let ranges = response.status() == StatusCode::PARTIAL_CONTENT;
    let total = if ranges {
        // `bytes 0-0/12345`
        text(header::CONTENT_RANGE).and_then(|v| v.rsplit_once('/')?.1.trim().parse().ok())
    } else {
        response.content_length()
    };
    let url = response.url().clone();
    let name = text(header::CONTENT_DISPOSITION)
        .and_then(|v| disposition_name(&v))
        .or_else(|| {
            let last = url.path_segments()?.rev().find(|s| !s.is_empty())?;
            percent_decode(last)
        })
        .unwrap_or_else(|| "download".to_owned());
    Probe {
        name,
        total,
        ranges: ranges && total.is_some(),
        etag: text(header::ETAG),
        last_modified: text(header::LAST_MODIFIED),
        url,
    }
}

/// The filename in a `Content-Disposition` header. `filename*` carries names
/// that aren't plain ASCII, so it goes first.
fn disposition_name(value: &str) -> Option<String> {
    let param = |name: &str| {
        // ASCII lowercase keeps every offset.
        let at = value.to_ascii_lowercase().find(name)? + name.len();
        let rest = value[at..].trim_start();
        Some(match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or(quoted),
            None => rest.split(';').next().unwrap_or(rest).trim_end(),
        })
    };
    param("filename*=utf-8'")
        .and_then(|v| percent_decode(v.split_once('\'')?.1))
        .or_else(|| param("filename=").map(str::to_owned))
        .filter(|n| !n.is_empty())
}

/// `None` if the result isn't UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let digit = |i: usize| char::from(*tail.get(i)?).to_digit(16);
        if *first == b'%'
            && let (Some(high), Some(low)) = (digit(0), digit(1))
        {
            out.push((high * 16 + low) as u8);
            rest = &tail[2..];
        } else {
            out.push(*first);
            rest = tail;
        }
    }
    String::from_utf8(out).ok()
}

fn plain_file(url: &Url, p: &Probe) -> String {
    let mut out = format!(
        "name:        {}\nsize:        {}\nresumable:   {}\n",
        ui::one_line(&p.name),
        exact_size(p.total),
        if p.ranges {
            "yes (multi-connection)"
        } else {
            "no (single connection)"
        }
    );
    for (label, value) in [("etag:", &p.etag), ("modified:", &p.last_modified)] {
        if let Some(value) = value {
            let _ = writeln!(out, "{label:<12} {value}");
        }
    }
    if p.url != *url {
        let _ = writeln!(out, "final url:   {}", p.url);
    }
    out
}

#[cfg(test)]
mod tests {
    use allmedia_extract::util::{new_format, new_media};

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

    #[test]
    fn only_what_can_be_downloaded_takes_the_mark() {
        let mut stream = new_format("dash-1080", url("https://x.test/a.mpd"), "mpd");
        stream.height = Some(1080);
        let mut file = new_format("mp4-480", url("https://x.test/a.mp4"), "mp4");
        file.height = Some(480);
        let mut video = new_format("v720", url("https://x.test/v.mp4"), "mp4");
        (video.kind, video.height) = (FormatKind::VideoOnly, Some(720));
        let mut sound = new_format("a", url("https://x.test/a.m4a"), "m4a");
        sound.kind = FormatKind::AudioOnly;
        let text = media(&sample(vec![stream.clone(), file.clone()]));
        assert_eq!(marked(&text), ["mp4-480"]);
        assert!(text.contains("* = what the app downloads by default"));
        // A video and its sound are both part of the download.
        let text = media(&sample(vec![stream, file.clone(), video, sound]));
        assert_eq!(marked(&text), ["v720", "a"]);
        let mut hls = new_format("hls-1080", url("https://x.test/a.m3u8"), "m3u8");
        hls.height = Some(1080);
        assert_eq!(marked(&media(&sample(vec![file, hls]))), ["hls-1080"]);
    }

    #[test]
    fn nothing_to_mark_is_said() {
        let stream = new_format("dash", url("https://x.test/a.mpd"), "mpd");
        let text = media(&sample(vec![stream]));
        assert!(marked(&text).is_empty());
        assert!(text.contains("only offered as a DASH stream"));
        assert!(!text.contains("* ="));

        let mut silent = new_format("v", url("https://x.test/a.mp4"), "mp4");
        silent.kind = FormatKind::VideoOnly;
        let text = media(&sample(vec![silent.clone()]));
        assert!(marked(&text).is_empty());
        assert!(text.contains("No format matches the default"));

        let mut protected = sample(vec![new_format("a", url("https://x.test/a.mp4"), "mp4")]);
        protected.drm = true;
        assert!(marked(&media(&protected)).is_empty());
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
    fn a_playlist_prints_every_entry_on_one_line() {
        let mut titled = sample(vec![]);
        titled.title = "First\nof two".into();
        let list = Playlist {
            extractor: "test".into(),
            id: "p".into(),
            title: None,
            webpage_url: url("https://x.test/p"),
            entries: vec![
                PlaylistEntry::Media(Box::new(titled)),
                PlaylistEntry::Url {
                    url: url("https://x.test/2"),
                },
            ],
        };
        let text = playlist(&list);
        let lines: Vec<&str> = text.lines().skip(4).collect();
        assert_eq!(lines, ["  1  First of two", "  2  https://x.test/2"]);
    }

    #[test]
    fn names_from_headers() {
        let name = |v: &str| disposition_name(v);
        assert_eq!(name("attachment"), None);
        assert_eq!(
            name("attachment; filename=\"a; b.zip\"").as_deref(),
            Some("a; b.zip")
        );
        assert_eq!(
            name("attachment; filename=a.zip; size=3").as_deref(),
            Some("a.zip")
        );
        assert_eq!(
            name("attachment; filename=\"x.zip\"; filename*=UTF-8''na%C3%AFve.zip").as_deref(),
            Some("naïve.zip")
        );
        assert_eq!(percent_decode("100%"), Some("100%".into()));
        assert_eq!(percent_decode("a%20b%2"), Some("a b%2".into()));
        assert_eq!(percent_decode("%ff"), None);
    }
}
