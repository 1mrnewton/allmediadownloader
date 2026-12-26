//! The first request of every download: how big is it, can it be split into
//! ranges, what is it called, and has it changed since last time.

use std::time::Duration;

use allmedia_net::{Net, NetError, NetResponse, SendOptions, StatusCode, Url, header};
use percent_encoding::percent_decode_str;
use tracing::{debug, warn};

use crate::packed::Encoding;
use crate::{EngineError, Packing, SourceRequest};

/// What the server said about a file before downloading it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    /// URL after redirects. Connections use this directly, so redirects
    /// aren't followed again by every connection. If it is on another origin
    /// than the source's link, or [`ProbeInfo::left_origin`] is set, none of
    /// the source's headers are sent to it, and neither are a user name and
    /// password written into the source's link. Those two are never part of
    /// this address.
    ///
    /// A redirect can name a login of its own
    /// (`Location: https://user:password@host/file`). That one is part of
    /// this address, because the file is fetched with it; the engine's
    /// errors and log lines leave it out. Do the same before showing the
    /// address anywhere.
    pub url: Url,
    /// A redirect led to another origin, and a later one perhaps back again.
    /// The source's headers stayed behind there, and the file was found
    /// without them.
    pub left_origin: bool,
    /// Size in bytes, if the server said.
    pub total: Option<u64>,
    /// The server honours `Range` requests, so the file can be split across
    /// connections and resumed.
    pub ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// A safe filename from `Content-Disposition` or the URL. If that has no
    /// extension, it gets the one of the `Content-Type`, for a few types
    /// that leave no doubt. A file the server has packed gets the extension
    /// that says so ([`ProbeInfo::packed`]).
    pub filename: String,
    /// What the server says the file is, as it says it, such as
    /// `text/html; charset=utf-8`.
    pub content_type: Option<String>,
    /// The server sends the file packed although it was asked not to, and
    /// the file isn't a packed one by its own name or type. The packed bytes
    /// are what is downloaded, and [`ProbeInfo::total`] counts them.
    /// `None`: what is sent is the file.
    pub packed: Option<Packing>,
    /// The packing the answer named, whoever did it, also one that isn't
    /// known. With [`ProbeInfo::ranges`], a range is known to be one of the
    /// packed bytes.
    pub(crate) encoding: Option<Encoding>,
}

impl ProbeInfo {
    /// The file can be split into segments and resumed.
    pub fn segmentable(&self) -> bool {
        self.ranges && self.total.is_some()
    }
}

/// Headers the engine sets itself. One from the source would be a second.
const OWN: [header::HeaderName; 3] = [header::ACCEPT_ENCODING, header::RANGE, header::IF_RANGE];

/// Where a request for the file goes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Target<'a> {
    /// The source's own link, or the address that link redirected to
    /// ([`ProbeInfo::url`]).
    pub(crate) url: &'a Url,
    /// See [`ProbeInfo::left_origin`].
    pub(crate) left_origin: bool,
}

/// Builds a request with the source's headers and no compression, and says
/// how it is to be sent. Compression is turned off on purpose: byte offsets
/// must match the file on disk.
///
/// The source's headers were given for its own link. When the request goes to
/// another origin (scheme, host or port) they are left out, and when a
/// redirect takes it to one the HTTP client drops them. So the second server
/// never gets them, whoever follows the redirect.
///
/// A user name and password written into the source's link
/// (`https://user:password@host/file`) are treated the same.
/// They go out as an `Authorization: Basic` header on every request to the
/// link's own host, the probe as much as each range, and never as part of
/// the address, so no error or log line that names the address shows them.
pub(crate) fn build(
    net: &Net,
    req: &SourceRequest,
    to: Target<'_>,
    range: Option<&str>,
) -> (allmedia_net::RequestBuilder, SendOptions) {
    let is_home = !to.left_origin && req.url.origin() == to.url.origin();
    // An address that names its own login (a redirect may) uses that one.
    let login = Login::of(to.url).or_else(|| Login::of(&req.url).filter(|_| is_home));
    let mut b = net
        .get(without_login(to.url))
        .header(header::ACCEPT_ENCODING, "identity");
    let mut options = SendOptions::new().file();
    let mut authorized = false;
    if is_home {
        let is_own = |name: &str| {
            OWN.iter()
                .any(|own| name.eq_ignore_ascii_case(own.as_str()))
        };
        let headers = req.headers.iter().map(|(k, v)| (k.trim(), v));
        for (name, value) in headers.filter(|(name, _)| !is_own(name)) {
            authorized |= name.eq_ignore_ascii_case("authorization");
            b = b.header(name, value.as_str());
            options = options.for_origin([name]);
        }
    }
    // An `Authorization` header the source gave outranks the link's login:
    // a server reads only one.
    if let Some(login) = login.filter(|_| !authorized) {
        b = b.basic_auth(login.user, login.password);
    }
    if let Some(range) = range {
        b = b.header(header::RANGE, range);
    }
    (b, options)
}

/// The user name and password written into a link.
struct Login {
    user: String,
    password: Option<String>,
}

impl Login {
    /// A link carries them percent-encoded; the server wants the characters
    /// that were meant.
    fn of(url: &Url) -> Option<Self> {
        if url.username().is_empty() && url.password().is_none() {
            return None;
        }
        let plain = |s: &str| percent_decode(s).unwrap_or_else(|| s.to_owned());
        Some(Self {
            user: plain(url.username()),
            password: url.password().map(plain),
        })
    }
}

/// `url` without a user name and password: what is sent as the address, and
/// what may be printed.
pub(crate) fn without_login(url: &Url) -> Url {
    let mut url = url.clone();
    // Both fail only for links that can't carry a login in the first place.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url
}

/// How long to wait before a refused probe is repeated.
const PROBE_WAITS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Finds out what a file is ([`ask`]). A server that turns the request away
/// with a `403` is asked again up to three times: one that allows a single
/// connection may still count the one that has just ended, from a look at the
/// link or from the download before this one.
///
/// Others say `429` or `503` to that. Those have been repeated already when
/// they get here, by `allmedia-net` and with the same waits by default
/// ([`allmedia_net::RetryPolicy`]). Repeats on top would multiply.
pub(crate) async fn probe(net: &Net, req: &SourceRequest) -> Result<ProbeInfo, EngineError> {
    for wait in PROBE_WAITS {
        match ask(net, req).await {
            Err(EngineError::Net(e)) if e.status() == Some(StatusCode::FORBIDDEN) => {
                debug!(error = %e, ?wait, "refused at first sight; asking again");
                tokio::time::sleep(wait).await;
            }
            result => return result,
        }
    }
    ask(net, req).await
}

/// Asks for the first byte only (`Range: bytes=0-0`). A `206` reveals range
/// support and the full size in one round trip; a `200` means no ranges.
///
/// So does a `206` that brings something else than one byte: a server that
/// packs each range by itself ([`Packing`]). What the file is without ranges
/// takes another question. An answer that names no packing has to bring as many
/// bytes as it says. They may be more than one: some servers send the rest of
/// the file as well.
async fn ask(net: &Net, req: &SourceRequest) -> Result<ProbeInfo, EngineError> {
    let to = Target {
        url: &req.url,
        left_origin: false,
    };
    let send = async |range| {
        let (request, options) = build(net, req, to, range);
        net.send_with(request.build()?, &options).await
    };
    let res = match send(Some("bytes=0-0")).await {
        Ok(mut res) => {
            let info = info_from_response(&res);
            let is_the_range = match info.encoding {
                _ if !info.ranges => true,
                Some(_) => is_one_byte(&mut res).await?,
                None => has_the_stated_length(&res),
            };
            if is_the_range {
                return Ok(info);
            }
            debug!("a range doesn't bring its bytes; going on without ranges");
            drop(res);
            send(None).await?
        }
        // An empty file has no byte 0, so a correct server answers 416.
        // Ask again without a range.
        Err(NetError::Status { status, .. }) if status == StatusCode::RANGE_NOT_SATISFIABLE => {
            send(None).await?
        }
        Err(e) => return Err(e.into()),
    };
    // Dropping `res` closes the connection, so a server that ignored the range
    // and started sending the whole file costs us nothing more.
    Ok(info_from_response(&res))
}

/// Whether the body of an answer is a single byte. Reads no more of it than
/// that takes.
async fn is_one_byte(res: &mut NetResponse) -> Result<bool, NetError> {
    if let Some(length) = res.content_length() {
        return Ok(length == 1);
    }
    let mut length = 0;
    while length <= 1 {
        match res.chunk().await? {
            Some(chunk) => length += chunk.len(),
            None => break,
        }
    }
    Ok(length == 1)
}

/// Whether the body of a `206` is as long as the range it is said to be.
/// `true` if the answer doesn't state both.
fn has_the_stated_length(res: &NetResponse) -> bool {
    let range = res.headers().get(header::CONTENT_RANGE);
    let range = range
        .and_then(|v| v.to_str().ok())
        .and_then(content_range_len);
    match (range, res.content_length()) {
        (Some(range), Some(length)) => range == length,
        _ => true,
    }
}

pub(crate) fn info_from_response(res: &NetResponse) -> ProbeInfo {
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

    let disposition = headers
        .get(header::CONTENT_DISPOSITION)
        .map(|v| text_from_bytes(v.as_bytes()))
        .unwrap_or_default();
    let [extended, plain] = names_from_disposition(&disposition);
    // The first with anything left once it is safe: a server may well send
    // `filename=""`.
    let filename = [extended, plain, filename_from_url(res.url())]
        .into_iter()
        .flatten()
        .map(|n| sanitize_filename(&n))
        .find(|n| !n.is_empty())
        .unwrap_or_else(|| "download".to_owned());
    let content_type = text(header::CONTENT_TYPE);
    let filename = with_extension(filename, content_type.as_deref());
    let encoding = text(header::CONTENT_ENCODING).and_then(|v| Encoding::named_by(&v));
    if let Some(Encoding::Other(name)) = &encoding {
        warn!(encoding = ?name, "the server names an encoding that isn't known; the file is saved as it is sent");
    }
    let packing = encoding.as_ref().and_then(Encoding::packing);
    let packed = packing.filter(|p| p.is_the_servers(&filename, content_type.as_deref()));
    let filename = match packed {
        Some(packed) => shorten(
            &format!("{filename}{}", packed.extension()),
            MAX_FILENAME_BYTES,
        ),
        None => filename,
    };

    ProbeInfo {
        url: res.url().clone(),
        left_origin: res.left_origin(),
        total,
        ranges,
        etag: text(header::ETAG),
        last_modified: text(header::LAST_MODIFIED),
        filename,
        content_type,
        packed,
        encoding,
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

/// `bytes 100-199/1000` → `Some(100)`, the number of bytes in the range.
pub(crate) fn content_range_len(value: &str) -> Option<u64> {
    let (range, _) = value.split_once('/')?;
    let last: u64 = range.rsplit_once('-')?.1.trim().parse().ok()?;
    last.checked_sub(content_range_start(value)?)?
        .checked_add(1)
}

/// The text of a name that doesn't say what charset it is in: one in a header
/// or a link. It is UTF-8 or, on older servers, ISO-8859-1. Text in the latter
/// is almost never valid UTF-8 by accident.
fn text_from_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => latin1(bytes),
    }
}

/// Decodes ISO-8859-1, in which every byte is the character of that number.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The names in a `Content-Disposition` header, the better one first: that of
/// `filename*` (RFC 6266), which says what charset it is in, then that of the
/// plain `filename`.
fn names_from_disposition(value: &str) -> [Option<String>; 2] {
    let (mut extended, mut plain) = (None, None);
    for part in split_params(value) {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        let (key, val) = (key.trim(), val.trim());
        if key.eq_ignore_ascii_case("filename*") {
            extended = extended.or_else(|| extended_name(val));
        } else if key.eq_ignore_ascii_case("filename") {
            plain = Some(unquote(val));
        }
    }
    [extended, plain]
}

/// The name in the value of a `filename*`: a charset, a language and the
/// percent-encoded name, with a `'` between them (RFC 8187). `None` if it is
/// anything else, or in a charset other than the two the standards name.
fn extended_name(value: &str) -> Option<String> {
    // Quotes don't belong here, but some servers put them.
    let value = unquote(value);
    let mut parts = value.splitn(3, '\'');
    let (charset, _language, name) = (parts.next()?, parts.next()?, parts.next()?);
    if charset.eq_ignore_ascii_case("utf-8") {
        percent_decode(name)
    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
        Some(latin1(&percent_decode_str(name).collect::<Vec<u8>>()))
    } else {
        None
    }
}

/// Splits on `;` outside double quotes.
fn split_params(value: &str) -> Vec<&str> {
    let (parts, closed) = split_outside_quotes(value, |_| true);
    if closed {
        return parts;
    }
    // One quote too many, as in `"19" rack.pdf"; size=3`: a name with a quote
    // in it that is not escaped. The one that ends it has a `;` or nothing
    // behind it.
    split_outside_quotes(value, |rest| rest.is_empty() || rest.starts_with(';')).0
}

/// Splits on `;` outside double quotes, and says whether the last quotes were
/// closed. `closes` tells from the text behind a quote whether it can be a
/// closing one.
fn split_outside_quotes(value: &str, closes: impl Fn(&str) -> bool) -> (Vec<&str>, bool) {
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
            '"' if !escaped => quoted = !quoted || !closes(value[i + 1..].trim_start()),
            ';' if !quoted => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        escaped = false;
    }
    parts.push(&value[start..]);
    (parts, !quoted)
}

/// A value without the quotes around it, if it has them. The closing one may be
/// missing. Quotes in between are part of the value, even unescaped: some
/// servers put a title between two quotes as it is.
fn unquote(val: &str) -> String {
    let Some(inner) = val.strip_prefix('"') else {
        return val.to_owned();
    };
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

fn filename_from_url(url: &Url) -> Option<String> {
    let last = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    Some(text_from_bytes(
        &percent_decode_str(last).collect::<Vec<u8>>(),
    ))
}

/// Decodes `%XX` escapes as UTF-8. A `%` that starts no escape stays. `None`
/// if the result isn't valid UTF-8.
fn percent_decode(input: &str) -> Option<String> {
    let text = percent_decode_str(input).decode_utf8().ok()?;
    Some(text.into_owned())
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
///
/// Characters that only set the direction of text are removed. They are not
/// seen, and they can show a name in another order than it has: an `.exe` as
/// something that ends in `.jpg`.
pub fn sanitize_filename(name: &str) -> String {
    const BAD: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
    let cleaned: String = name
        .chars()
        .filter(|&c| !sets_direction(c))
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

/// The invisible characters that change the direction of the text around them:
/// marks, embeddings, overrides and isolates. The joiners next to them in
/// Unicode are not among them: emoji and several scripts are written with those.
fn sets_direction(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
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

/// The types a name without an extension gets one from. Only types that say
/// what the file is, and have one usual extension. Not in it, on purpose:
/// `application/octet-stream` says nothing, `text/html` is as often an error
/// page as a file, and with `text/plain` a `README` is right as it is.
const EXTENSIONS: [(&str, &str); 24] = [
    ("video/mp4", ".mp4"),
    ("video/webm", ".webm"),
    ("video/x-matroska", ".mkv"),
    ("video/quicktime", ".mov"),
    ("audio/mpeg", ".mp3"),
    ("audio/mp4", ".m4a"),
    ("audio/ogg", ".ogg"),
    ("audio/flac", ".flac"),
    ("audio/x-flac", ".flac"),
    ("audio/wav", ".wav"),
    ("audio/x-wav", ".wav"),
    ("image/jpeg", ".jpg"),
    ("image/png", ".png"),
    ("image/gif", ".gif"),
    ("image/webp", ".webp"),
    ("application/pdf", ".pdf"),
    ("application/epub+zip", ".epub"),
    ("application/zip", ".zip"),
    ("application/x-zip-compressed", ".zip"),
    ("application/gzip", ".gz"),
    ("application/x-7z-compressed", ".7z"),
    ("application/vnd.rar", ".rar"),
    ("application/x-rar-compressed", ".rar"),
    ("application/x-tar", ".tar"),
];

/// `name`, with the extension that belongs to the `Content-Type` if it has
/// none and the type is one of [`EXTENSIONS`]. Never changes an extension
/// that is there: the name says more than the type does.
fn with_extension(name: String, content_type: Option<&str>) -> String {
    if !split_extension(&name).1.is_empty() {
        return name;
    }
    // What may follow is a parameter: `video/mp4; codecs="avc1"`.
    let essence = content_type.and_then(|t| t.split(';').next());
    let known = essence.and_then(|essence| {
        EXTENSIONS
            .iter()
            .find(|(t, _)| t.eq_ignore_ascii_case(essence.trim()))
    });
    match known {
        Some((_, ext)) => shorten(&format!("{name}{ext}"), MAX_FILENAME_BYTES),
        None => name,
    }
}

/// What is packed with `tar` and then compressed. Without the `.tar`, a
/// program that opens the file by its name would stop half way.
const TWO_PART_EXTENSIONS: [&str; 4] = [".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2"];

/// Splits `name` into its stem and its extension with the dot (`"a.mp4"`
/// gives `("a", ".mp4")`, `"a.tar.gz"` gives `("a", ".tar.gz")`). What
/// follows the last dot only counts as an extension if it is short and made
/// of letters and digits; otherwise the extension is empty.
pub(crate) fn split_extension(name: &str) -> (&str, &str) {
    for ext in TWO_PART_EXTENSIONS {
        let at = name.len().saturating_sub(ext.len());
        if at > 0
            && name
                .get(at..)
                .is_some_and(|end| end.eq_ignore_ascii_case(ext))
        {
            return name.split_at(at);
        }
    }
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
        assert_eq!(content_range_len("bytes 100-199/1000"), Some(100));
        assert_eq!(content_range_len("bytes 0-0/*"), Some(1));
        for odd in [
            "bytes 5-4/9",
            "bytes */9",
            "bytes 5",
            "bytes 0-18446744073709551615/*",
        ] {
            assert_eq!(content_range_len(odd), None, "{odd}");
        }
    }

    /// The name taken from a header, before it is made safe.
    fn disposition_name(value: &str) -> Option<String> {
        names_from_disposition(value).into_iter().flatten().next()
    }

    #[test]
    fn disposition_prefers_utf8_name() {
        let v = "attachment; filename=\"fallback.mp4\"; filename*=UTF-8''%E2%82%AC%20rates.mp4";
        assert_eq!(disposition_name(v).as_deref(), Some("€ rates.mp4"));
    }

    #[test]
    fn disposition_plain_forms() {
        assert_eq!(
            disposition_name("attachment; filename=\"a; b.zip\"").as_deref(),
            Some("a; b.zip"),
            "semicolon inside quotes is part of the name"
        );
        assert_eq!(
            disposition_name("attachment; filename=plain.bin").as_deref(),
            Some("plain.bin")
        );
        assert_eq!(
            disposition_name(r#"inline; filename="say \"hi\".txt""#).as_deref(),
            Some(r#"say "hi".txt"#)
        );
        assert_eq!(disposition_name("inline"), None);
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
        assert_eq!(percent_decode("%+5%-5").as_deref(), Some("%+5%-5"));
        assert_eq!(percent_decode("%ff"), None, "invalid UTF-8");
    }

    fn headers_sent(from: &str, to: &str) -> Vec<String> {
        headers_sent_after(from, to, false)
    }

    fn headers_sent_after(from: &str, to: &str, left_origin: bool) -> Vec<String> {
        let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
        let req = SourceRequest::new(Url::parse(from).unwrap())
            .header("Cookie", "a=1")
            .header("AUTHORIZATION", "Bearer x")
            .header("proxy-authorization", "Basic x")
            .header("Referer", "https://site.example/page")
            .header("User-Agent", "test")
            .header(" Range ", "bytes=5-")
            .header("Accept-Encoding", "br");
        let to = Url::parse(to).unwrap();
        let to = Target {
            url: &to,
            left_origin,
        };
        let (built, _) = build(&net, &req, to, Some("bytes=0-0"));
        let built = built.build().unwrap();
        // The engine's own are there once, as it set them.
        assert_eq!(built.headers()[header::RANGE], "bytes=0-0");
        assert_eq!(built.headers()[header::ACCEPT_ENCODING], "identity");
        assert_eq!(built.headers().len(), built.headers().keys_len());
        let mut names: Vec<String> = built.headers().keys().map(|k| k.to_string()).collect();
        names.sort();
        names
    }

    #[test]
    fn headers_go_only_to_the_origin_they_were_given_for() {
        let all = [
            "accept-encoding",
            "authorization",
            "cookie",
            "proxy-authorization",
            "range",
            "referer",
            "user-agent",
        ];
        let without = ["accept-encoding", "range"];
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
        // Back at the link's origin, but by way of another.
        assert_eq!(headers_sent_after(from, from, true), without);
        // Same host and port, but no longer encrypted.
        let secure = "https://site.example:8443/get";
        assert_eq!(
            headers_sent(secure, "http://site.example:8443/file"),
            without
        );
        assert_eq!(headers_sent(secure, "https://site.example:8443/file"), all);
    }

    /// The address and the `Authorization` values of the request that
    /// `build` makes for `to`, from a source at `from`.
    fn login_sent(from: SourceRequest, to: &str) -> (String, Vec<String>) {
        let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
        let to = Url::parse(to).unwrap();
        let to = Target {
            url: &to,
            left_origin: false,
        };
        let built = build(&net, &from, to, None).0.build().unwrap();
        let sent = built
            .headers()
            .get_all(header::AUTHORIZATION)
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect();
        (built.url().to_string(), sent)
    }

    fn source(url: &str) -> SourceRequest {
        SourceRequest::new(Url::parse(url).unwrap())
    }

    #[test]
    fn a_login_in_the_link_becomes_a_header_for_its_own_host() {
        // base64("user:pw")
        let basic = vec!["Basic dXNlcjpwdw==".to_owned()];
        let from = "https://user:pw@site.example/get";

        // The link itself: the header, and an address without the login.
        let (url, sent) = login_sent(source(from), from);
        assert_eq!(url, "https://site.example/get");
        assert_eq!(sent, basic);
        // Where the link led on the same host, as range requests go.
        let (url, sent) = login_sent(source(from), "https://site.example/files/a.bin");
        assert_eq!(url, "https://site.example/files/a.bin");
        assert_eq!(sent, basic);

        // Another host, port or scheme gets nothing.
        for other in [
            "https://cdn.example/a.bin",
            "https://site.example:8443/a.bin",
            "http://site.example/a.bin",
        ] {
            let (url, sent) = login_sent(source(from), other);
            assert_eq!(url, other);
            assert!(sent.is_empty(), "{other}: {sent:?}");
        }
        // No login, no header.
        let plain = "https://site.example/get";
        assert!(login_sent(source(plain), plain).1.is_empty());
    }

    #[test]
    fn a_login_is_decoded_and_may_lack_a_password() {
        // base64("us@er:p:ss w/rd")
        let from = "https://us%40er:p%3Ass%20w%2Frd@site.example/get";
        let (_, sent) = login_sent(source(from), from);
        assert_eq!(sent, ["Basic dXNAZXI6cDpzcyB3L3Jk"]);
        // base64("user:")
        let from = "https://user@site.example/get";
        let (url, sent) = login_sent(source(from), from);
        assert_eq!(url, "https://site.example/get");
        assert_eq!(sent, ["Basic dXNlcjo="]);
    }

    #[test]
    fn a_login_that_does_not_decode_goes_out_as_it_is_written() {
        for (login, basic) in [
            // Not UTF-8. base64("us%FFer:p%ss")
            ("us%FFer:p%ss", "Basic dXMlRkZlcjpwJXNz"),
            // A sign is not a hex digit. base64("user:5%+5")
            ("user:5%+5", "Basic dXNlcjo1JSs1"),
        ] {
            let from = format!("https://{login}@site.example/get");
            assert_eq!(login_sent(source(&from), &from).1, [basic], "{login}");
        }
    }

    #[test]
    fn one_authorization_header_at_most() {
        // A header from the source outranks the login in its link.
        let from = "https://user:pw@site.example/get";
        let explicit = source(from).header("authorization", "Bearer token");
        let (url, sent) = login_sent(explicit.clone(), from);
        assert_eq!(url, "https://site.example/get");
        assert_eq!(sent, ["Bearer token"]);
        // On another host neither is sent.
        assert!(login_sent(explicit, "https://cdn.example/a").1.is_empty());

        // An address with a login of its own (a redirect can name one) uses
        // that, not the source's.
        let (url, sent) = login_sent(source(from), "https://other:key@cdn.example/a");
        assert_eq!(url, "https://cdn.example/a");
        // base64("other:key")
        assert_eq!(sent, ["Basic b3RoZXI6a2V5"]);
    }

    #[test]
    fn sanitizing() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize_filename("a:b*c?.mp4"), "a_b_c_.mp4");
        assert_eq!(sanitize_filename("  .hidden. "), "hidden");
        assert_eq!(sanitize_filename("con.txt"), "_con.txt");
        assert_eq!(sanitize_filename("tab\there"), "tab_here");
    }

    #[test]
    fn text_direction_characters_are_removed() {
        // Shown as "exe.exe.jpg".
        assert_eq!(sanitize_filename("exe.\u{202E}gpj.exe"), "exe.gpj.exe");
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            let got = sanitize_filename(&format!("{c}a{c}{c}b.{c}zip{c}"));
            assert_eq!(got, "ab.zip", "{}", c.escape_unicode());
            // Nothing hides behind them, and nothing is left of them.
            assert_eq!(sanitize_filename(&format!("{c}..{c}x")), "x");
            assert_eq!(sanitize_filename(&format!("co{c}n.txt")), "_con.txt");
            assert_eq!(sanitize_filename(&c.to_string()), "");
        }
    }

    #[test]
    fn joiners_stay() {
        // A family, and Persian with a non-joiner. Hebrew needs no marks.
        for name in [
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}.jpg",
            "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}.mp3",
            "\u{05E9}\u{05DC}\u{05D5}\u{05DD}.pdf",
        ] {
            assert_eq!(sanitize_filename(name), name);
        }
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
    fn a_long_name_keeps_both_parts_of_a_packed_archive() {
        for ext in [".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2", ".TAR.GZ"] {
            let out = shortened(&format!("{}{ext}", "a".repeat(300)), ext);
            assert_eq!(out, format!("{}{ext}", "a".repeat(240 - ext.len())));
            // Also where the cut lands right behind a dot.
            let dotted = format!("{}.{}{ext}", "a".repeat(239 - ext.len()), "b".repeat(50));
            assert_eq!(
                sanitize_filename(&dotted),
                format!("{}{ext}", "a".repeat(239 - ext.len()))
            );
        }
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
    fn a_name_without_an_extension_gets_that_of_a_clear_type() {
        for (name, content_type, expected) in [
            ("clip", Some("video/mp4"), "clip.mp4"),
            ("clip", Some("Video/MP4 ; codecs=\"avc1\""), "clip.mp4"),
            ("download", Some("application/pdf"), "download.pdf"),
            ("v1.0 final cut", Some("audio/mpeg"), "v1.0 final cut.mp3"),
            ("_CON", Some("image/png"), "_CON.png"),
            // The name has one, right or wrong.
            ("clip.webm", Some("video/mp4"), "clip.webm"),
            ("a.tar.gz", Some("application/gzip"), "a.tar.gz"),
            ("report.2024", Some("application/pdf"), "report.2024"),
            // Types that don't say what the file is.
            ("setup", Some("application/octet-stream"), "setup"),
            ("page", Some("text/html; charset=utf-8"), "page"),
            ("README", Some("text/plain"), "README"),
            ("thing", Some("application/x-unheard-of"), "thing"),
            ("thing", Some(""), "thing"),
            ("thing", None, "thing"),
        ] {
            let got = with_extension(name.to_owned(), content_type);
            assert_eq!(got, expected, "{name:?} as {content_type:?}");
        }
    }

    #[test]
    fn an_added_extension_stays_within_the_limit() {
        let long = sanitize_filename(&"a".repeat(300));
        let got = with_extension(long, Some("video/webm"));
        assert_eq!(got, format!("{}.webm", "a".repeat(235)));
    }

    #[test]
    fn extensions() {
        assert_eq!(split_extension("a.mp4"), ("a", ".mp4"));
        assert_eq!(split_extension("a.tar.gz"), ("a", ".tar.gz"));
        assert_eq!(split_extension("a.b.TAR.Xz"), ("a.b", ".TAR.Xz"));
        assert_eq!(split_extension("a.tar.lz"), ("a.tar", ".lz"));
        assert_eq!(split_extension("tar.gz"), ("tar", ".gz"));
        assert_eq!(split_extension(".tar.gz"), (".tar", ".gz"));
        assert_eq!(split_extension("star.gz"), ("star", ".gz"));
        assert_eq!(split_extension("\u{1F3B5}tar.gz"), ("\u{1F3B5}tar", ".gz"));
        assert_eq!(split_extension("a.7z"), ("a", ".7z"));
        assert_eq!(split_extension("no extension"), ("no extension", ""));
        assert_eq!(split_extension("ends with dot."), ("ends with dot.", ""));
        assert_eq!(split_extension("v1.0 final cut"), ("v1.0 final cut", ""));
        assert_eq!(split_extension(".hidden"), (".hidden", ""));
    }
}
