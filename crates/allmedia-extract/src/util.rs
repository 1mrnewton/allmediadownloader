//! Small helpers most extractors need.

use allmedia_net::header::{self, HeaderMap};
use allmedia_types::{Format, FormatKind, Headers, MediaInfo, Protocol, Thumbnail};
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
    match last_segment(url) {
        Some(name) => match name.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
            _ => name,
        },
        None => url.host_str().unwrap_or("media").to_owned(),
    }
}

/// The last segment of a URL's path, percent-decoded. `None` if the path ends
/// in a slash.
pub fn last_segment(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    (!last.is_empty()).then(|| percent_decode(last))
}

/// The first value of query parameter `name` that isn't empty.
pub fn query_value(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, value)| key == name && !value.is_empty())
        .map(|(_, value)| value.into_owned())
}

/// Decodes `%XX`. Anything else stays as it is, a `+` and a broken escape
/// (`%zz`) included; bytes that aren't UTF-8 are replaced.
pub fn percent_decode(s: &str) -> String {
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

/// The file name in a `Content-Disposition` header. `filename*=UTF-8''...`
/// wins over `filename="..."`, which can't carry every character; some servers
/// put raw UTF-8 there all the same.
pub fn name_from_disposition(header: &[u8]) -> Option<String> {
    let header = String::from_utf8_lossy(header);
    let mut plain = None;
    for param in header_params(&header) {
        let Some((key, value)) = param.split_once('=') else {
            continue;
        };
        let value = unquote(value.trim());
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let mut parts = value.splitn(3, '\'');
                if let (Some(charset), Some(_language), Some(name)) =
                    (parts.next(), parts.next(), parts.next())
                    && charset.eq_ignore_ascii_case("utf-8")
                    && !name.is_empty()
                {
                    return Some(percent_decode(name));
                }
            }
            "filename" => plain = Some(value),
            _ => {}
        }
    }
    plain.filter(|name| !name.is_empty())
}

/// The `;`-separated parts of a header value; a `;` in quotes doesn't split.
fn header_params(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                out.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&value[start..]);
    out
}

/// A header value without the quotes around it, if it has them. The closing
/// one may be missing.
fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"') else {
        return value.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// Decodes base64 in either alphabet (`+/` or `-_`), padded or not. `None` if
/// `s` is anything else.
pub fn from_base64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() / 4 * 3 + 2);
    let (mut bits, mut held) = (0u32, 0u32);
    for byte in s {
        let six = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(six);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    Some(out)
}

/// Words for [`Format::note`] that say a sound track is not the original as it
/// was made. A note may hold more, with commas between (`Arabic, dubbed`).
/// Between tracks, the [`Selector`](crate::Selector) takes one without them.
///
/// Speech replaced by another language.
pub const DUBBED: &str = "dubbed";
/// The original with a voice that describes the picture.
pub const DESCRIBED: &str = "audio description";
/// Loud and quiet parts evened out (dynamic range compression).
pub const LEVELLED: &str = "DRC";
/// Voices made louder than the rest.
pub const VOICE_BOOST: &str = "voice boost";

/// Whether one of the comma-separated parts of a format's note is `word`.
pub fn is_noted(format: &Format, word: &str) -> bool {
    let note = format.note.as_deref().unwrap_or_default();
    note.split(',').any(|part| part.trim() == word)
}

/// A format with only the essentials set; kind and protocol are guessed
/// from the extension. Fill in the rest with struct update syntax.
pub fn new_format(id: impl Into<String>, url: Url, ext: &str) -> Format {
    Format {
        id: id.into(),
        kind: kind_from_ext(ext),
        protocol: protocol_from_ext(ext),
        url,
        track: None,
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

/// A picture whose size the site doesn't say.
pub fn new_thumbnail(url: Url) -> Thumbnail {
    Thumbnail {
        url,
        width: None,
        height: None,
    }
}

/// How long a title made from a caption may be, for [`title_from_text`].
pub const TITLE_CHARS: usize = 80;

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

/// Like [`number`], for what fits in 32 bits: a width, a height, a bitrate.
pub fn small_number(v: &Value) -> Option<u32> {
    number(v)?.try_into().ok()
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

/// Unix seconds of a UTC date (`(year, month, day)`, counted from 1) and time
/// of day (`(hour, minute, second)`). `None` for a day that is not in the
/// calendar, a year outside 0 to 9999 or a time past the end of the day. A
/// leap second (`:60`) counts as the first second after it.
pub fn unix_time(date: (i64, i64, i64), clock: (i64, i64, i64)) -> Option<i64> {
    let (year, month, day) = date;
    let (hour, minute, second) = clock;
    if !(0..=9999).contains(&year)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=last_day).contains(&day) {
        return None;
    }
    // Years are counted from March, so that a leap day comes last and the
    // months before it have a regular pattern: 153 days every 5 months.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let leap_days = y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400);
    // 719468 days lie between 0000-03-01 and 1970-01-01.
    let days = 365 * y + leap_days + (153 * m + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// The number of a month from its short English name (`Jan` is 1), as mail and
/// some sites write dates. For [`unix_time`].
pub fn month_number(name: &str) -> Option<i64> {
    let names = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    (1..).zip(names).find(|(_, n)| *n == name).map(|(i, _)| i)
}

/// Unix seconds of an RFC 3339 time such as `2024-10-21T15:06:12.244+02:00`.
/// Fractions of a second are dropped. `None` for anything else, also for a
/// time that doesn't say which zone it is in.
pub fn rfc3339(s: &str) -> Option<i64> {
    let (date, time) = s.trim().split_once(['T', 't', ' '])?;
    let (clock, zone) = time.split_at(time.find(['Z', 'z', '+', '-'])?);
    let clock = match clock.split_once('.') {
        Some((clock, fraction)) if is_digits(fraction) => clock,
        Some(_) => return None,
        None => clock,
    };
    let offset = match zone.split_at(1) {
        ("Z" | "z", "") => 0,
        (sign @ ("+" | "-"), zone) => {
            let [hours, minutes] = numbers(zone, ':', [2, 2])?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = hours * 3_600 + minutes * 60;
            if sign == "-" { -seconds } else { seconds }
        }
        _ => return None,
    };
    let [year, month, day] = numbers(date, '-', [4, 2, 2])?;
    let [hour, minute, second] = numbers(clock, ':', [2, 2, 2])?;
    Some(unix_time((year, month, day), (hour, minute, second))? - offset)
}

/// Exactly the numbers in `s`, with `by` between them, each written with as
/// many digits as `widths` says.
fn numbers<const N: usize>(s: &str, by: char, widths: [usize; N]) -> Option<[i64; N]> {
    let mut parts = s.split(by);
    let mut found = [0; N];
    for (number, width) in found.iter_mut().zip(widths) {
        let part = parts.next().filter(|p| p.len() == width && is_digits(p))?;
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(found)
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// One side of a frame that is scaled so that its side of `from` pixels
/// becomes `to` pixels. Rounded to an even number, as encoders need it.
pub fn scaled_side(side: u32, from: u32, to: u32) -> u32 {
    if side == from {
        return to;
    }
    let exact = f64::from(side) * f64::from(to) / f64::from(from.max(1));
    ((exact / 2.0).round() * 2.0) as u32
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

        assert_eq!(small_number(&json!("1080")), Some(1080));
        assert_eq!(small_number(&json!(u32::MAX)), Some(u32::MAX));
        for none in [json!(4_294_967_296_u64), json!(-1), json!(null)] {
            assert_eq!(small_number(&none), None, "{none}");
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
    fn calendar_dates_to_unix_time() {
        let midnight = (0, 0, 0);
        for (date, clock, want) in [
            ((1970, 1, 1), midnight, 0),
            ((1969, 12, 31), (23, 59, 59), -1),
            ((2000, 2, 29), midnight, 951_782_400),
            ((2000, 3, 1), midnight, 951_868_800),
            ((2024, 2, 29), (12, 0, 0), 1_709_208_000),
            ((2100, 3, 1), midnight, 4_107_542_400),
            // The last second a signed 32-bit count can hold.
            ((2038, 1, 19), (3, 14, 7), 2_147_483_647),
            // A leap second is the next day's first.
            ((2016, 12, 31), (23, 59, 60), 1_483_228_800),
            // The limits.
            ((0, 1, 1), midnight, -62_167_219_200),
            ((9999, 12, 31), (23, 59, 59), 253_402_300_799),
        ] {
            assert_eq!(unix_time(date, clock), Some(want), "{date:?} {clock:?}");
        }
        for (date, clock) in [
            ((2023, 2, 29), midnight),
            ((1900, 2, 29), midnight),
            ((2100, 2, 29), midnight),
            ((2024, 2, 30), midnight),
            ((2024, 4, 31), midnight),
            ((2024, 1, 32), midnight),
            ((2024, 1, 0), midnight),
            ((2024, 0, 1), midnight),
            ((2024, 13, 1), midnight),
            ((-1, 1, 1), midnight),
            ((10_000, 1, 1), midnight),
            ((i64::MAX, i64::MAX, i64::MAX), midnight),
            ((i64::MIN, 1, 1), midnight),
            ((2024, 1, 1), (24, 0, 0)),
            ((2024, 1, 1), (0, 60, 0)),
            ((2024, 1, 1), (0, 0, 61)),
            ((2024, 1, 1), (-1, 0, 0)),
            ((2024, 1, 1), (0, i64::MAX, 0)),
        ] {
            assert_eq!(unix_time(date, clock), None, "{date:?} {clock:?}");
        }
    }

    #[test]
    fn months() {
        assert_eq!(month_number("Jan"), Some(1));
        assert_eq!(month_number("Dec"), Some(12));
        for none in ["", "jan", "January", "Foo"] {
            assert_eq!(month_number(none), None, "{none}");
        }
    }

    #[test]
    fn written_times() {
        for (written, want) in [
            ("1970-01-01T00:00:00Z", 0),
            ("  1970-01-01T00:00:01Z\n", 1),
            ("1969-12-31T23:59:59.9Z", -1),
            // The same moment in different zones.
            ("2024-02-29T12:00:00Z", 1_709_208_000),
            ("2024-02-29t12:00:00z", 1_709_208_000),
            ("2024-02-29 12:00:00+00:00", 1_709_208_000),
            ("2024-02-29T12:00:00-00:00", 1_709_208_000),
            ("2024-02-29T14:00:00+02:00", 1_709_208_000),
            ("2024-02-29T06:30:00-05:30", 1_709_208_000),
            // An offset that leads into another day, month or year.
            ("2024-03-01T05:30:00+05:30", 1_709_251_200),
            ("2024-12-31T23:00:00-01:00", 1_735_689_600),
            ("2025-01-01T00:30:00+00:30", 1_735_689_600),
            ("2005-04-23T20:31:52-07:00", 1_114_313_512),
            // Fractions are dropped, however long they are.
            ("2024-02-29T12:00:00.5Z", 1_709_208_000),
            ("2024-02-29T12:00:00.999999999999999999999Z", 1_709_208_000),
            ("2024-02-29T14:00:00.244+02:00", 1_709_208_000),
            ("2000-12-31T23:59:59.75Z", 978_307_199),
            // Leap days, also in a year that ends a century.
            ("2000-02-29T00:00:00Z", 951_782_400),
            // A leap second is the next day's first.
            ("2016-12-31T23:59:60Z", 1_483_228_800),
        ] {
            assert_eq!(rfc3339(written), Some(want), "{written}");
        }
        for bad in [
            "",
            " ",
            "T",
            "TZ",
            "soon",
            "yesterday at 12:00:00Z",
            // Not every part is there.
            "2024-02-29",
            "2024-02-29T12:00:00",
            "2024-02-29T12:00Z",
            "2024-02T12:00:00Z",
            "2024-02-29T12:00:00.Z",
            "2024-02-29T12:00:00+07",
            "2024-02-29T12:00:00+",
            // More than there should be.
            "2024-02-29-01T12:00:00Z",
            "2024-02-29T12:00:00:00Z",
            "2024-02-29T12:00:00Z+",
            "2024-02-29T12:00:00Z07:00",
            "2024-02-29T12:00:00+07:00:00",
            "2024-02-29T12:00:00+07:00Z",
            // Not in the calendar or on the clock.
            "2023-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2024-02-30T00:00:00Z",
            "2024-04-31T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-00-01T00:00:00Z",
            "2024-01-00T00:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:60:00Z",
            "2024-01-01T00:00:61Z",
            "2024-01-01T00:00:00+24:00",
            "2024-01-01T00:00:00+00:60",
            // Not the digits they should be.
            "2024-1-01T00:00:00Z",
            "24-01-01T00:00:00Z",
            "-2024-01-01T00:00:00Z",
            "+024-01-01T00:00:00Z",
            "2024-01-01T+1:00:00Z",
            "2024-01-01T00:00:00+-1:00",
            "2024-01-01T00:00:00.5sZ",
            "2024-01-01T00:00:00,5Z",
            "2024-01-01T00:00:00é",
            "2024-01-01T00:00:0é+01:00",
            "2024-01-01T00:00:00+é:00",
            "٢٠٢٤-01-01T00:00:00Z",
            "9999999999999999999-01-01T00:00:00Z",
            "2024-01-01T9000000000000000000:00:00Z",
            "2024-01-01T00:00:00+9000000000000000000:00",
        ] {
            assert_eq!(rfc3339(bad), None, "{bad}");
        }
    }

    #[test]
    fn scaled_frames() {
        assert_eq!(scaled_side(1280, 720, 480), 854);
        assert_eq!(scaled_side(1920, 1080, 720), 1280);
        assert_eq!(scaled_side(720, 720, 481), 481);
        assert_eq!(scaled_side(100, 0, 50), 5000);
        assert_eq!(scaled_side(u32::MAX, 1, u32::MAX), u32::MAX);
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
    fn percent_escapes() {
        for (text, want) in [
            ("", ""),
            ("a+b c", "a+b c"),
            ("a%2Fb%2fc", "a/b/c"),
            ("caf%C3%A9", "café"),
            // Decoded once, not until nothing is left.
            ("%2541", "%41"),
            ("100%25 é%zz%4", "100% é%zz%4"),
            ("%", "%"),
            ("%%41", "%A"),
            ("%é1", "%é1"),
            ("%+1", "%+1"),
            ("x%FFy", "x\u{fffd}y"),
        ] {
            assert_eq!(percent_decode(text), want, "{text}");
        }
    }

    #[test]
    fn base64() {
        for (text, want) in [
            ("", &b""[..]),
            ("YQ==", b"a"),
            ("YQ", b"a"),
            ("YWI=", b"ab"),
            ("YWI", b"ab"),
            ("Zm9vYmE=", b"fooba"),
            ("eyJhIjoxfQ", b"{\"a\":1}"),
            ("+/8A", &[0xfb, 0xff, 0]),
            ("-_8A", &[0xfb, 0xff, 0]),
            ("+_8=", &[0xfb, 0xff]),
        ] {
            assert_eq!(from_base64(text).as_deref(), Some(want), "{text}");
        }
        // Longer than what the bits held back could overflow.
        let long = "/".repeat(4_000);
        assert_eq!(from_base64(&long), Some(vec![0xff; 3_000]));
        for bad in ["a b", "{}", "YQ==YQ==", "YQ\n", "é"] {
            assert_eq!(from_base64(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_in_headers() {
        for (header, want) in [
            ("attachment; filename=\"spam.txt\"", Some("spam.txt")),
            ("attachment; filename=plain.bin", Some("plain.bin")),
            ("attachment; FileName=a.zip; x=y", Some("a.zip")),
            ("attachment; filename=\"a; b.zip\"", Some("a; b.zip")),
            (
                "attachment; filename=\"a; \\\"b\\\".zip\"",
                Some("a; \"b\".zip"),
            ),
            ("attachment; filename=\"Übung 1.pdf\"", Some("Übung 1.pdf")),
            // The quotes don't close.
            ("attachment; filename=\"a b.zip", Some("a b.zip")),
            // The encoded name is the exact one, wherever it stands.
            (
                "attachment; filename=\"caf?.txt\"; filename*=UTF-8''caf%C3%A9%20+1.txt",
                Some("café +1.txt"),
            ),
            (
                "attachment;filename*=utf-8''C%2Emp4;filename=\"D.mp4\"",
                Some("C.mp4"),
            ),
            ("attachment; filename*=UTF-8'de'a%27b.txt", Some("a'b.txt")),
            (
                "attachment; filename*=\"UTF-8''a%20b.deb\"",
                Some("a b.deb"),
            ),
            // An encoded name that can't be read doesn't cost the plain one.
            (
                "attachment; filename*=latin1''x%E9; filename=\"x.txt\"",
                Some("x.txt"),
            ),
            (
                "attachment; filename*=UTF-8''; filename=\"x.txt\"",
                Some("x.txt"),
            ),
            ("attachment; filename*=x.txt", None),
            ("attachment; filename=\"\"", None),
            ("attachment", None),
            ("inline", None),
            ("", None),
        ] {
            let got = name_from_disposition(header.as_bytes());
            assert_eq!(got.as_deref(), want, "{header}");
        }
        // Bytes that aren't UTF-8 don't cost the encoded name.
        let header = b"attachment; filename=\"\xDCbung.pdf\"; filename*=UTF-8''%C3%9Cbung.pdf";
        assert_eq!(name_from_disposition(header).as_deref(), Some("Übung.pdf"));
    }

    #[test]
    fn parts_of_links() {
        let last = |s: &str| last_segment(&url(s));
        assert_eq!(
            last("https://x/a/b%2Fc%20d.zip?e=f"),
            Some("b/c d.zip".into())
        );
        assert_eq!(last("https://x/a/"), None);
        assert_eq!(last("https://x"), None);
        assert_eq!(last("data:text/plain,a"), None);

        let link = url("https://x/a?id=&ID=1&id=b%26+c&id=d&e");
        assert_eq!(query_value(&link, "id").as_deref(), Some("b& c"));
        assert_eq!(query_value(&link, "e"), None);
        assert_eq!(query_value(&link, "f"), None);
    }

    #[test]
    fn words_in_a_note() {
        let noted = |note: Option<&str>, word| {
            let format = Format {
                note: note.map(str::to_owned),
                ..new_format("1", url("https://x/a.m4a"), "m4a")
            };
            is_noted(&format, word)
        };
        assert!(noted(Some("dubbed"), DUBBED));
        assert!(noted(Some("Arabic, dubbed, DRC"), DUBBED));
        assert!(noted(Some("Arabic, dubbed,DRC"), LEVELLED));
        // Only a whole part counts: a note may hold a title.
        for note in [
            None,
            Some(""),
            Some("The dubbed one"),
            Some("DRCs, un-dubbed"),
        ] {
            assert!(!noted(note, DUBBED), "{note:?}");
            assert!(!noted(note, LEVELLED), "{note:?}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(name_from_url(&url("https://x/v/My%20Clip.mp4")), "My Clip");
        assert_eq!(name_from_url(&url("https://cdn.example/")), "cdn.example");
    }
}
