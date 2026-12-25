//! The first request of every download: how big is it, can it be split into
//! ranges, what is it called, and has it changed since last time.

use allmedia_net::{Net, NetError, NetResponse, StatusCode, Url, header};

use crate::{EngineError, SourceRequest};

/// What the server said about a file before downloading it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    /// URL after redirects. Connections use this directly, so redirects
    /// aren't followed again by every connection. If it is on another host
    /// than the source's link, the source's `Cookie`, `Authorization` and
    /// `Proxy-Authorization` headers are not sent to it.
    pub url: Url,
    /// Size in bytes, if the server said.
    pub total: Option<u64>,
    /// The server honours `Range` requests, so the file can be split across
    /// connections and resumed.
    pub ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// A safe filename from `Content-Disposition` or the URL.
    pub filename: String,
}

impl ProbeInfo {
    /// The file can be split into segments and resumed.
    pub fn segmentable(&self) -> bool {
        self.ranges && self.total.is_some()
    }
}

/// Builds a request with the source's headers and no compression. Compression
/// is turned off on purpose: byte offsets must match the file on disk.
///
/// `url` is where the request goes. It is the source's own link, or the
/// address that link redirected to ([`ProbeInfo::url`]). The source's
/// headers were given for its own link: when `url` is on another host (or
/// port, or scheme), the ones that carry credentials stay behind, as they do
/// when the HTTP client follows the redirect itself.
pub(crate) fn build(
    net: &Net,
    req: &SourceRequest,
    url: &Url,
    range: Option<&str>,
) -> allmedia_net::RequestBuilder {
    let mut b = net
        .get(url.clone())
        .header(header::ACCEPT_ENCODING, "identity");
    let other_host = !same_host(&req.url, url);
    for (k, v) in &req.headers {
        if other_host && is_credential(k) {
            continue;
        }
        b = b.header(k.as_str(), v.as_str());
    }
    if let Some(range) = range {
        b = b.header(header::RANGE, range);
    }
    b
}

/// Same scheme, host and port (the default port counts when none is
/// written). Another port is another server, and the same server over plain
/// HTTP is no place for what was given to it over HTTPS: neither gets the
/// credentials.
fn same_host(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Headers that identify the user to one site and must not travel to
/// another.
fn is_credential(name: &str) -> bool {
    ["cookie", "authorization", "proxy-authorization"]
        .iter()
        .any(|h| name.trim().eq_ignore_ascii_case(h))
}

/// Asks for the first byte only (`Range: bytes=0-0`). A `206` reveals range
/// support and the full size in one round trip; a `200` means no ranges.
pub(crate) async fn probe(net: &Net, req: &SourceRequest) -> Result<ProbeInfo, EngineError> {
    let res = match net
        .send_builder(build(net, req, &req.url, Some("bytes=0-0")))
        .await
    {
        Ok(res) => res,
        // An empty file has no byte 0, so a correct server answers 416.
        // Ask again without a range.
        Err(NetError::Status { status, .. }) if status == StatusCode::RANGE_NOT_SATISFIABLE => {
            net.send_builder(build(net, req, &req.url, None)).await?
        }
        Err(e) => return Err(e.into()),
    };
    // Dropping `res` closes the connection, so a server that ignored the range
    // and started sending the whole file costs us nothing more.
    Ok(info_from_response(&res))
}

fn info_from_response(res: &NetResponse) -> ProbeInfo {
    let headers = res.headers();
    let text = |name: header::HeaderName| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };

    let (ranges, total) = if res.status() == StatusCode::PARTIAL_CONTENT {
        let total = text(header::CONTENT_RANGE).and_then(|v| content_range_total(&v));
        (true, total)
    } else {
        (false, res.content_length())
    };

    let filename = text(header::CONTENT_DISPOSITION)
        .and_then(|v| filename_from_disposition(&v))
        .or_else(|| filename_from_url(res.url()))
        .map(|n| sanitize_filename(&n))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "download".to_owned());

    ProbeInfo {
        url: res.url().clone(),
        total,
        ranges,
        etag: text(header::ETAG),
        last_modified: text(header::LAST_MODIFIED),
        filename,
    }
}

/// `bytes 0-0/12345` → `Some(12345)`. `bytes 0-0/*` (size unknown) → `None`.
pub(crate) fn content_range_total(value: &str) -> Option<u64> {
    value.trim().rsplit_once('/')?.1.trim().parse().ok()
}

/// `bytes 100-199/1000` → `Some(100)`.
pub(crate) fn content_range_start(value: &str) -> Option<u64> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    rest.split_once('-')?.0.trim().parse().ok()
}

/// Reads the filename from a `Content-Disposition` header. Prefers the
/// RFC 6266 `filename*=UTF-8''...` form, which carries non-ASCII names.
pub(crate) fn filename_from_disposition(value: &str) -> Option<String> {
    let mut plain = None;
    for part in split_params(value) {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        if key == "filename*" {
            // charset'lang'percent-encoded
            let mut pieces = val.splitn(3, '\'');
            let charset = pieces.next()?.to_ascii_lowercase();
            let encoded = pieces.nth(1)?;
            if charset == "utf-8"
                && let Some(name) = percent_decode(encoded)
            {
                return Some(name);
            }
        } else if key == "filename" {
            plain = Some(unquote(val));
        }
    }
    plain
}

/// Splits on `;` outside double quotes.
fn split_params(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in value.char_indices() {
        match c {
            '\\' if quoted && !escaped => {
                escaped = true;
                continue;
            }
            '"' if !escaped => quoted = !quoted,
            ';' if !quoted => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        escaped = false;
    }
    parts.push(&value[start..]);
    parts
}

fn unquote(val: &str) -> String {
    let Some(inner) = val.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return val.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn filename_from_url(url: &Url) -> Option<String> {
    let last = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    percent_decode(last)
}

/// Decodes `%XX` escapes as UTF-8. `None` if the result isn't valid UTF-8.
pub(crate) fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// The longest name [`sanitize_filename`] returns, in bytes. Filesystems
/// allow 255 per name; the rest is room for what is attached to a name
/// while it downloads: the `.amdpart` suffix (8 bytes) and a ` (99)` counter
/// for names that are taken (5 bytes).
pub const MAX_FILENAME_BYTES: usize = 240;

/// The longest extension, without its dot, that survives shortening.
/// Anything longer after the last dot is the end of a sentence, not a type.
const MAX_EXTENSION_BYTES: usize = 16;

/// Makes a name safe on every OS: no path separators, no characters Windows
/// rejects, no control characters, no leading/trailing dots or spaces, not a
/// reserved Windows device name, and at most [`MAX_FILENAME_BYTES`] long. A
/// name that is too long loses the end of its stem, never its extension.
pub fn sanitize_filename(name: &str) -> String {
    const BAD: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || BAD.contains(&c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());

    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let out = if RESERVED.contains(&stem.as_str()) {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    };
    shorten(&out, MAX_FILENAME_BYTES)
}

/// Cuts a name down to `max` bytes by shortening its stem. The extension
/// stays, and the cut never lands inside a UTF-8 character.
fn shorten(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_owned();
    }
    let (stem, ext) = split_extension(name);
    let mut end = max.saturating_sub(ext.len()).min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    // The cut may land after a space or a dot; a name must not end in one,
    // and "title .mp4" reads badly.
    let stem = stem[..end].trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    format!("{stem}{ext}")
}

/// Splits `name` into its stem and its extension with the dot (`"a.tar.gz"`
/// gives `("a.tar", ".gz")`). What follows the last dot only counts as an
/// extension if it is short and made of letters and digits; otherwise the
/// extension is empty.
fn split_extension(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.').filter(|&i| i > 0) else {
        return (name, "");
    };
    let ext = &name[dot + 1..];
    let sensible = !ext.is_empty()
        && ext.len() <= MAX_EXTENSION_BYTES
        && ext
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    if sensible {
        name.split_at(dot)
    } else {
        (name, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range() {
        assert_eq!(content_range_total("bytes 0-0/12345"), Some(12345));
        assert_eq!(content_range_total("bytes 0-0/*"), None);
        assert_eq!(content_range_start("bytes 100-199/1000"), Some(100));
        assert_eq!(content_range_start("bytes  7-8/9"), Some(7));
        assert_eq!(content_range_start("items 1-2/3"), None);
    }

    #[test]
    fn disposition_prefers_utf8_name() {
        let v = "attachment; filename=\"fallback.mp4\"; filename*=UTF-8''%E2%82%AC%20rates.mp4";
        assert_eq!(filename_from_disposition(v).as_deref(), Some("€ rates.mp4"));
    }

    #[test]
    fn disposition_plain_forms() {
        assert_eq!(
            filename_from_disposition("attachment; filename=\"a; b.zip\"").as_deref(),
            Some("a; b.zip"),
            "semicolon inside quotes is part of the name"
        );
        assert_eq!(
            filename_from_disposition("attachment; filename=plain.bin").as_deref(),
            Some("plain.bin")
        );
        assert_eq!(
            filename_from_disposition(r#"inline; filename="say \"hi\".txt""#).as_deref(),
            Some(r#"say "hi".txt"#)
        );
        assert_eq!(filename_from_disposition("inline"), None);
    }

    #[test]
    fn url_names() {
        let u = Url::parse("https://cdn.example.com/files/My%20Video.mp4?sig=abc").unwrap();
        assert_eq!(filename_from_url(&u).as_deref(), Some("My Video.mp4"));
        let u = Url::parse("https://example.com/dir/").unwrap();
        assert_eq!(filename_from_url(&u).as_deref(), Some("dir"));
        let u = Url::parse("https://example.com/").unwrap();
        assert_eq!(filename_from_url(&u), None);
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode("100%").as_deref(), Some("100%"));
        assert_eq!(percent_decode("%zz").as_deref(), Some("%zz"));
        assert_eq!(percent_decode("%ff"), None, "invalid UTF-8");
    }

    fn headers_sent(from: &str, to: &str) -> Vec<String> {
        let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
        let req = SourceRequest::new(Url::parse(from).unwrap())
            .header("Cookie", "a=1")
            .header("AUTHORIZATION", "Bearer x")
            .header("proxy-authorization", "Basic x")
            .header("Referer", "https://site.example/page")
            .header("User-Agent", "test");
        let built = build(&net, &req, &Url::parse(to).unwrap(), Some("bytes=0-0"))
            .build()
            .unwrap();
        let mut names: Vec<String> = built.headers().keys().map(|k| k.to_string()).collect();
        names.sort();
        names
    }

    #[test]
    fn credentials_go_only_to_the_host_they_were_given_for() {
        let all = [
            "accept-encoding",
            "authorization",
            "cookie",
            "proxy-authorization",
            "range",
            "referer",
            "user-agent",
        ];
        let without = ["accept-encoding", "range", "referer", "user-agent"];
        let from = "https://site.example/get?id=1";

        assert_eq!(headers_sent(from, from), all);
        assert_eq!(headers_sent(from, "https://site.example/other/path"), all);
        assert_eq!(headers_sent(from, "https://site.example:443/x"), all);
        assert_eq!(headers_sent(from, "https://SITE.example/x"), all);

        assert_eq!(headers_sent(from, "https://cdn.example/file"), without);
        assert_eq!(headers_sent(from, "https://sub.site.example/file"), without);
        assert_eq!(
            headers_sent(from, "https://site.example:8443/file"),
            without
        );
        assert_eq!(headers_sent(from, "http://site.example/file"), without);
        // Same host and port, but no longer encrypted.
        let secure = "https://site.example:8443/get";
        assert_eq!(
            headers_sent(secure, "http://site.example:8443/file"),
            without
        );
        assert_eq!(headers_sent(secure, "https://site.example:8443/file"), all);
    }

    #[test]
    fn sanitizing() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize_filename("a:b*c?.mp4"), "a_b_c_.mp4");
        assert_eq!(sanitize_filename("  .hidden. "), "hidden");
        assert_eq!(sanitize_filename("con.txt"), "_con.txt");
        assert_eq!(sanitize_filename("tab\there"), "tab_here");
    }

    /// A name within the limit, valid UTF-8 by construction, that kept `ext`.
    #[track_caller]
    fn shortened(name: &str, ext: &str) -> String {
        let out = sanitize_filename(name);
        assert!(out.len() <= MAX_FILENAME_BYTES, "{} bytes", out.len());
        assert!(
            out.ends_with(ext),
            "lost {ext:?}: ...{}",
            &out[out.len() - 12..]
        );
        assert!(
            name.starts_with(out.strip_suffix(ext).unwrap()),
            "stem changed"
        );
        out
    }

    #[test]
    fn long_names_leave_room_for_what_gets_attached() {
        assert_eq!(MAX_FILENAME_BYTES, 240);
        assert!(MAX_FILENAME_BYTES + " (99)".len() + ".amdpart".len() <= 255);
    }

    #[test]
    fn long_ascii_name_keeps_its_extension() {
        let out = shortened(&format!("{}.mp4", "a".repeat(300)), ".mp4");
        assert_eq!(out, format!("{}.mp4", "a".repeat(236)));
        assert_eq!(out.len(), 240);
    }

    #[test]
    fn long_names_are_never_cut_inside_a_character() {
        // Two bytes each: 235 bytes are free for the stem, 117 whole letters fit.
        let out = shortened(&format!("{}.webm", "é".repeat(200)), ".webm");
        assert_eq!(out.chars().filter(|&c| c == 'é').count(), 117);
        assert_eq!(out.len(), 239);
        // Three bytes each: 236 free, 78 whole characters fit.
        let out = shortened(&format!("{}.mkv", "日".repeat(100)), ".mkv");
        assert_eq!(out.chars().filter(|&c| c == '日').count(), 78);
        // Four bytes each: 236 free, 59 fit exactly.
        let out = shortened(&format!("{}.mp3", "🎵".repeat(80)), ".mp3");
        assert_eq!(out.chars().filter(|&c| c == '🎵').count(), 59);
        assert_eq!(out.len(), 240);
        // No extension: 240 bytes of two-byte letters.
        assert_eq!(sanitize_filename(&"é".repeat(200)), "é".repeat(120));
    }

    #[test]
    fn long_name_without_an_extension_is_simply_cut() {
        assert_eq!(sanitize_filename(&"a".repeat(300)), "a".repeat(240));
        // The last dot belongs to a sentence, not to a file type.
        let title = format!("Part 1. {}", "word ".repeat(80));
        let out = sanitize_filename(&title);
        assert!(out.len() <= 240 && title.starts_with(&out), "{out}");
        assert!(!out.ends_with(' '));
        // Too long to be a file type.
        let odd = format!("a.{}", "x".repeat(300));
        assert_eq!(sanitize_filename(&odd).len(), 240);
    }

    #[test]
    fn name_that_is_only_an_extension() {
        // Leading dots go (a hidden file is never what a download wants).
        assert_eq!(sanitize_filename(".mp4"), "mp4");
        assert_eq!(
            sanitize_filename(&format!(".{}", "x".repeat(300))).len(),
            240
        );
    }

    #[test]
    fn names_within_the_limit_are_untouched() {
        let exact = format!("{}.mp4", "a".repeat(236));
        assert_eq!(sanitize_filename(&exact), exact);
        assert_eq!(sanitize_filename("archive.tar.gz"), "archive.tar.gz");
    }

    #[test]
    fn shortening_does_not_leave_a_space_or_dot_before_the_extension() {
        let name = format!("{} {}.mp4", "a".repeat(235), "b".repeat(50));
        assert_eq!(sanitize_filename(&name), format!("{}.mp4", "a".repeat(235)));
        let name = format!("{}...{}.mp4", "a".repeat(234), "b".repeat(50));
        assert_eq!(sanitize_filename(&name), format!("{}.mp4", "a".repeat(234)));
    }

    #[test]
    fn extensions() {
        assert_eq!(split_extension("a.mp4"), ("a", ".mp4"));
        assert_eq!(split_extension("a.tar.gz"), ("a.tar", ".gz"));
        assert_eq!(split_extension("a.7z"), ("a", ".7z"));
        assert_eq!(split_extension("no extension"), ("no extension", ""));
        assert_eq!(split_extension("ends with dot."), ("ends with dot.", ""));
        assert_eq!(split_extension("v1.0 final cut"), ("v1.0 final cut", ""));
        assert_eq!(split_extension(".hidden"), (".hidden", ""));
    }
}
