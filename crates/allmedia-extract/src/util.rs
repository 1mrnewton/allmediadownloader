//! Small helpers most extractors need.

use allmedia_net::header::{self, HeaderMap};
use allmedia_types::{Format, FormatKind, Headers, MediaInfo, Protocol};
use serde_json::Value;
use url::Url;

const AUDIO_EXTS: &[&str] = &["mp3", "m4a", "aac", "opus", "ogg", "oga", "flac", "wav"];
const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "webm", "mkv", "mov", "avi", "flv", "ts", "3gp",
];

/// The lowercase extension of the URL's last path segment, if it looks like
/// one (1–5 letters or digits).
pub fn ext_from_url(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    let (_, ext) = last.rsplit_once('.')?;
    (!ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

/// A file extension for a media MIME type (parameters like `; codecs=` ignored).
pub fn ext_from_mime(mime: &str) -> Option<&'static str> {
    let essence = mime.split(';').next()?.trim().to_ascii_lowercase();
    Some(match essence.as_str() {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        "video/mp2t" => "ts",
        "video/x-flv" => "flv",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/aac" => "aac",
        "audio/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/webm" => "webm",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "application/vnd.apple.mpegurl"
        | "application/x-mpegurl"
        | "audio/mpegurl"
        | "audio/x-mpegurl" => "m3u8",
        "application/dash+xml" => "mpd",
        _ => return None,
    })
}

/// Whether a `Content-Type` is audio, video or a stream manifest.
pub fn is_media_mime(mime: &str) -> bool {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence.starts_with("video/")
        || essence.starts_with("audio/")
        || ext_from_mime(&essence).is_some()
}

/// HLS, DASH or a plain file, from the URL's extension.
pub fn protocol_from_ext(ext: &str) -> Protocol {
    match ext {
        "m3u8" => Protocol::Hls,
        "mpd" => Protocol::Dash,
        _ => Protocol::Http,
    }
}

/// Audio-only for audio extensions, otherwise video with audio (the safe
/// guess for a single file).
pub fn kind_from_ext(ext: &str) -> FormatKind {
    if AUDIO_EXTS.contains(&ext) {
        FormatKind::AudioOnly
    } else {
        FormatKind::Muxed
    }
}

/// Like [`kind_from_ext`], but believes a MIME type that says audio: WebM and
/// MP4 hold either, and an unknown extension says nothing. Stream manifests
/// stay "video with audio" even under their `audio/...` MIME types.
pub fn kind_from_mime(mime: &str, ext: &str) -> FormatKind {
    let is_audio = mime
        .trim_start()
        .get(..6)
        .is_some_and(|start| start.eq_ignore_ascii_case("audio/"));
    let is_manifest =
        protocol_from_ext(ext) != Protocol::Http || ext_from_mime(mime) == Some("m3u8");
    if is_audio && !is_manifest {
        FormatKind::AudioOnly
    } else {
        kind_from_ext(ext)
    }
}

/// True for extensions that are audio or video files or stream manifests.
pub fn is_media_ext(ext: &str) -> bool {
    AUDIO_EXTS.contains(&ext) || VIDEO_EXTS.contains(&ext) || matches!(ext, "m3u8" | "mpd")
}

/// ISO 8601 durations as used by JSON-LD and schema.org: `PT1H2M3.5S`,
/// `P1DT2H`, `PT45S`. Returns milliseconds.
pub fn parse_iso_duration(s: &str) -> Option<u64> {
    let rest = s.trim().strip_prefix('P')?;
    let (date, time) = match rest.split_once('T') {
        Some((d, t)) => (d, t),
        None => (rest, ""),
    };
    let mut total = 0.0f64;
    let mut any = false;
    for (part, units) in [
        (date, &[('W', 604_800.0), ('D', 86_400.0)][..]),
        (time, &[('H', 3_600.0), ('M', 60.0), ('S', 1.0)][..]),
    ] {
        let mut num = String::new();
        for c in part.chars() {
            if c.is_ascii_digit() || c == '.' || c == ',' {
                num.push(if c == ',' { '.' } else { c });
            } else {
                let (_, secs) = units.iter().find(|(u, _)| *u == c)?;
                total += num.parse::<f64>().ok()? * secs;
                num.clear();
                any = true;
            }
        }
        if !num.is_empty() {
            return None;
        }
    }
    any.then(|| (total * 1000.0).round() as u64)
}

/// A readable name from a URL: the last path segment without its extension,
/// percent-decoded, or the host.
pub fn name_from_url(url: &Url) -> String {
    let last = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .map(percent_decode);
    match last {
        Some(name) => match name.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
            _ => name,
        },
        None => url.host_str().unwrap_or("media").to_owned(),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (
                bytes.get(i + 1).and_then(|b| hex(*b)),
                bytes.get(i + 2).and_then(|b| hex(*b)),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A format with only the essentials set; kind and protocol are guessed
/// from the extension. Fill in the rest with struct update syntax.
pub fn new_format(id: impl Into<String>, url: Url, ext: &str) -> Format {
    Format {
        id: id.into(),
        kind: kind_from_ext(ext),
        protocol: protocol_from_ext(ext),
        url,
        ext: ext.to_owned(),
        vcodec: None,
        acodec: None,
        width: None,
        height: None,
        fps: None,
        tbr_kbps: None,
        filesize: None,
        language: None,
        note: None,
        http_headers: Headers::new(),
    }
}

/// A `MediaInfo` with only the essentials set.
pub fn new_media(
    extractor: &str,
    id: impl Into<String>,
    title: impl Into<String>,
    webpage_url: Url,
    formats: Vec<Format>,
) -> MediaInfo {
    MediaInfo {
        extractor: extractor.to_owned(),
        id: id.into(),
        title: title.into(),
        webpage_url,
        uploader: None,
        description: None,
        timestamp: None,
        duration_ms: None,
        thumbnails: Vec::new(),
        formats,
        subtitles: Vec::new(),
        http_headers: Headers::new(),
        drm: false,
        is_live: false,
    }
}

/// A short title from a caption or post text: the first non-empty line,
/// without trailing hashtags, cut at a word boundary to about `max` chars.
pub fn title_from_text(text: &str, max: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut words: Vec<&str> = line.split_whitespace().collect();
    while words.len() > 1 && words.last().is_some_and(|w| w.starts_with('#')) {
        words.pop();
    }
    let mut out = String::new();
    for word in words {
        let len = out.chars().count() + word.chars().count() + 1;
        if !out.is_empty() && len > max {
            out.push('…');
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.chars().count() > max + 1 {
        out = out.chars().take(max).collect::<String>() + "…";
    }
    Some(out)
}

/// The cookies a response set, as a `Cookie` header value (`a=1; b=2`).
/// Attributes such as `Path` and `Expires` are dropped.
pub fn cookies_set_by(headers: &HeaderMap) -> Option<String> {
    let pairs: Vec<&str> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .map(str::trim)
        .filter(|pair| {
            pair.split_once('=')
                .is_some_and(|(name, _)| !name.is_empty())
        })
        .collect();
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

/// A whole number from JSON, or a string holding one (sites use both, often
/// for the same field). Fractions are cut off; negative numbers are `None`.
pub fn number(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A non-empty string from JSON, trimmed, or a number written as one (ids).
pub fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// An absolute `http(s)` link from a JSON string.
pub fn link(v: &Value) -> Option<Url> {
    let url = Url::parse(v.as_str()?).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn extensions() {
        assert_eq!(
            ext_from_url(&url("https://x/a/b.MP4?x=1")).as_deref(),
            Some("mp4")
        );
        assert_eq!(ext_from_url(&url("https://x/a/b")), None);
        assert_eq!(ext_from_url(&url("https://x/a.b/c")), None);
        assert_eq!(ext_from_mime("video/mp4; codecs=avc1"), Some("mp4"));
        assert_eq!(ext_from_mime("application/vnd.apple.mpegURL"), Some("m3u8"));
        assert!(is_media_mime("audio/x-anything"));
        assert!(!is_media_mime("text/html; charset=utf-8"));
        assert_eq!(protocol_from_ext("m3u8"), Protocol::Hls);
        assert_eq!(kind_from_ext("m4a"), FormatKind::AudioOnly);
    }

    #[test]
    fn kinds_from_mime() {
        use FormatKind::{AudioOnly, Muxed};
        for (mime, ext, want) in [
            ("audio/webm", "webm", AudioOnly),
            ("Audio/WebM; codecs=opus", "webm", AudioOnly),
            ("audio/mp4", "mp4", AudioOnly),
            ("audio/x-anything", "bin", AudioOnly),
            ("video/webm", "webm", Muxed),
            ("video/mp4", "m4a", AudioOnly), // the extension is clear enough
            ("application/octet-stream", "mp3", AudioOnly),
            ("", "webm", Muxed),
            ("é", "webm", Muxed),
            ("audio/mpegurl", "m3u8", Muxed),
            ("audio/x-mpegurl", "bin", Muxed),
        ] {
            assert_eq!(kind_from_mime(mime, ext), want, "{mime} {ext}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_iso_duration("PT1M30S"), Some(90_000));
        assert_eq!(parse_iso_duration("PT1H2M3.5S"), Some(3_723_500));
        assert_eq!(parse_iso_duration("P1DT1S"), Some(86_401_000));
        assert_eq!(parse_iso_duration("PT"), None);
        assert_eq!(parse_iso_duration("90"), None);
        assert_eq!(parse_iso_duration("PT5X"), None);
    }

    #[test]
    fn titles_from_captions() {
        assert_eq!(
            title_from_text("\n  Guess my name 😍 #fyp #pets\nsecond line", 80).as_deref(),
            Some("Guess my name 😍")
        );
        assert_eq!(
            title_from_text("#onlytags", 80).as_deref(),
            Some("#onlytags")
        );
        assert_eq!(
            title_from_text("one two three four", 9).as_deref(),
            Some("one two…")
        );
        assert_eq!(title_from_text("   ", 80), None);
    }

    #[test]
    fn json_values() {
        assert_eq!(number(&json!(15)), Some(15));
        assert_eq!(number(&json!(" 1700000000 ")), Some(1_700_000_000));
        assert_eq!(number(&json!(29.97)), Some(29));
        assert_eq!(number(&json!(u64::MAX)), Some(u64::MAX));
        for none in [json!(-1), json!(-0.5), json!("1x"), json!(""), json!(null)] {
            assert_eq!(number(&none), None, "{none}");
        }

        assert_eq!(text(&json!(" a b ")).as_deref(), Some("a b"));
        assert_eq!(text(&json!(42)).as_deref(), Some("42"));
        for none in [json!("  "), json!(null), json!(true), json!(["a"])] {
            assert_eq!(text(&none), None, "{none}");
        }

        assert_eq!(
            link(&json!("https://cdn.example/a?b=1")),
            Some(url("https://cdn.example/a?b=1"))
        );
        for none in [json!(""), json!("/a"), json!("blob:https://x/1"), json!(3)] {
            assert_eq!(link(&none), None, "{none}");
        }
        // Missing keys read as null.
        assert_eq!(text(&json!({})["nope"]), None);
    }

    #[test]
    fn cookies() {
        let mut h = HeaderMap::new();
        h.append(header::SET_COOKIE, "a=1; Path=/; Secure".parse().unwrap());
        h.append(
            header::SET_COOKIE,
            "tok=x==; domain=.example".parse().unwrap(),
        );
        h.append(header::SET_COOKIE, "junk".parse().unwrap());
        assert_eq!(cookies_set_by(&h).as_deref(), Some("a=1; tok=x=="));
        assert_eq!(cookies_set_by(&HeaderMap::new()), None);
    }

    #[test]
    fn names() {
        assert_eq!(name_from_url(&url("https://x/v/My%20Clip.mp4")), "My Clip");
        assert_eq!(name_from_url(&url("https://cdn.example/")), "cdn.example");
    }
}
